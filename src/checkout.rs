use crate::error::{AppError, Result};
use crate::gates::manager::{Events, GateManager};
use crate::settings::Settings;
use crate::types::{iso_date, now, vn_day_start, vn_zone, GateType, Payment, PaymentTarget};
use crate::webhooks::Conditions;
use axum::http::StatusCode;
use chrono::TimeDelta;
use chrono::{DateTime, Utc};
use futures::future::{BoxFuture, FutureExt, Shared};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::{sleep, sleep_until, timeout_at, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckoutStatus {
    Pending,
    Checking,
    Success,
    Failed,
    Expired,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRequest {
    pub id: String,
    pub amount: i64,
    pub description: String,
    pub status: CheckoutStatus,
    pub target: PaymentTarget,
    pub qr_url: String,
    #[serde(with = "iso_date")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "iso_date")]
    pub updated_at: DateTime<Utc>,
    #[serde(with = "iso_date")]
    pub expires_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment: Option<Payment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

type Verification = Shared<BoxFuture<'static, Result<CheckoutRequest>>>;

/// Shops often let every visitor create requests, and all of them are kept in memory.
const MAX_REQUESTS: usize = 20_000;
const NOT_STORED: &str = "Could not store the transaction, please try again";
const UNREADABLE: &str = "Could not read the bank history, try again later";

/// Which code each transfer has paid for, so that one transfer never pays for two orders.
/// Transfers are told apart by id and description, because banks use some ids again.
// shortcut: in memory like the requests, so a restart forgets it; store it in mypay.db if shops
// that only use `find_transfer` need more.
#[derive(Default)]
struct Claims(HashMap<[String; 2], (String, DateTime<Utc>)>);

impl Claims {
    /// False when another code already has the transfer.
    fn claim(&mut self, payment: &Payment, code: &str) -> bool {
        let transfer = [payment.transaction_id.clone(), payment.content.clone()];
        if let Some((owner, _)) = self.0.get(&transfer) {
            return owner == code;
        }
        // Longer than a transfer can be found by its code.
        self.0.retain(|_, (_, at)| *at >= now() - TimeDelta::days(3));
        self.0.insert(transfer, (code.to_owned(), now()));
        true
    }
}

#[derive(Default)]
struct State {
    requests: HashMap<String, CheckoutRequest>,
    claims: Claims,
    watched: HashSet<String>,
    watch_until: HashMap<String, Instant>,
    last_scans: HashMap<String, (Instant, Arc<Vec<Payment>>)>,
}

impl State {
    /// Claims a transfer for a shop's own code, unless it names a payment request of Mypay.
    fn claim_for_shop(&mut self, payment: &Payment, code: &str) -> bool {
        let requests = self.requests.values().filter(|request| request.matches(payment));
        let named: Vec<&str> = requests.map(|request| request.description.as_str()).collect();
        (named.is_empty() || named.iter().any(|description| code.contains(description)))
            && self.claims.claim(payment, code)
    }
}

/// VietQR payment requests, kept in memory for 24 hours.
pub struct Checkout {
    settings: Arc<Settings>,
    gates: Arc<GateManager>,
    events: Arc<dyn Events>,
    state: Mutex<State>,
    verifications: Mutex<HashMap<String, Verification>>,
}

impl Checkout {
    pub fn new(settings: Arc<Settings>, gates: Arc<GateManager>, events: Arc<dyn Events>) -> Arc<Self> {
        Arc::new(Self {
            settings,
            gates,
            events,
            state: Mutex::default(),
            verifications: Mutex::default(),
        })
    }

    pub fn targets(&self) -> Vec<PaymentTarget> {
        self.gates.targets()
    }

    /// `amount` is None when the caller sent something that is not an integer.
    pub fn create(self: &Arc<Self>, amount: Option<i64>, gateway_name: &str) -> Result<CheckoutRequest> {
        let amount = amount
            .filter(|n| (2000..=9_999_999_999_999).contains(n))
            .ok_or_else(|| {
                AppError::bad_request("Amount must be a whole number from 2,000 to 9,999,999,999,999 VND")
            })?;
        let target = self
            .targets()
            .into_iter()
            .find(|t| t.gateway_name == gateway_name)
            .ok_or_else(|| AppError::bad_request("Invalid receiving account"))?;
        let now = now();
        let mut bytes = [0; 9];
        getrandom::fill(&mut bytes).map_err(|_| AppError::internal("Could not create a payment code"))?;
        let alphabet = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut description = String::from("PAY");
        for b in bytes {
            description.push(alphabet[b as usize % alphabet.len()] as char);
        }
        let request = CheckoutRequest {
            id: uuid::Uuid::new_v4().to_string(),
            amount,
            qr_url: qr_url(&target, amount, &description),
            description,
            status: CheckoutStatus::Pending,
            target,
            created_at: now,
            updated_at: now,
            expires_at: now + TimeDelta::minutes(15),
            payment: None,
            failure_reason: None,
        };
        {
            let mut state = self.state.lock().unwrap();
            state
                .requests
                .retain(|_, r| r.created_at >= now - TimeDelta::days(1));
            if state.requests.len() >= MAX_REQUESTS {
                state
                    .requests
                    .retain(|_, r| r.status == CheckoutStatus::Success || r.expires_at > now);
            }
            if state.requests.len() >= MAX_REQUESTS {
                return Err(AppError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many payment requests are waiting, try again later",
                ));
            }
            state.requests.insert(request.id.clone(), request.clone());
        }
        self.watch(gateway_name);
        Ok(request)
    }

    pub fn get(&self, id: &str) -> Result<CheckoutRequest> {
        let mut state = self.state.lock().unwrap();
        let request = state.requests.get_mut(id).ok_or_else(not_found)?;
        let now = now();
        if request.status != CheckoutStatus::Success && request.expires_at < now {
            request.status = CheckoutStatus::Expired;
            request.updated_at = now;
            request.failure_reason = Some("The payment request has expired".into());
        }
        Ok(request.clone())
    }

    /// Scans the bank until the transfer shows up or time runs out.
    pub async fn verify(self: &Arc<Self>, id: &str) -> Result<CheckoutRequest> {
        let verification = self
            .verifications
            .lock()
            .unwrap()
            .entry(id.to_owned())
            .or_insert_with(|| {
                let (checkout, id) = (self.clone(), id.to_owned());
                // A disconnected HTTP client must not leave the request stuck at checking.
                let task = tokio::spawn(async move {
                    let result = checkout.verify_request(&id).await;
                    checkout.verifications.lock().unwrap().remove(&id);
                    result
                });
                async move {
                    task.await
                        .unwrap_or_else(|_| Err(AppError::internal("The payment check stopped unexpectedly")))
                }
                .boxed()
                .shared()
            })
            .clone();
        verification.await
    }

    async fn verify_request(&self, id: &str) -> Result<CheckoutRequest> {
        let request = self.get(id)?;
        {
            let mut state = self.state.lock().unwrap();
            let stored = state.requests.get_mut(id).ok_or_else(not_found)?;
            if matches!(stored.status, CheckoutStatus::Success | CheckoutStatus::Expired) {
                return Ok(stored.clone());
            }
            stored.status = CheckoutStatus::Checking;
            stored.failure_reason = None;
            stored.updated_at = now();
        }
        let name = &request.target.gateway_name;
        let deadline = Instant::now() + self.settings.payment_check_timeout;
        let attempts = self.settings.payment_check_max_attempts;
        for attempt in 1..=attempts {
            let until = deadline.min(Instant::now() + self.settings.payment_check_interval);
            let scan = self.gates.scan(name);
            let result = if until > Instant::now() {
                timeout_at(until, scan).await.ok()
            } else {
                Some(scan.await)
            };
            let payments = match result {
                Some(Err(error)) => {
                    tracing::error!("[{name}] Payment check failed: {error}");
                    // Shops may show this to customers, so the reason stays in the log.
                    return self.fail(id, UNREADABLE.into());
                }
                Some(Ok(payments)) => Some(payments),
                None => None,
            };
            let rows = payments.as_deref().map_or(&[][..], Vec::as_slice);
            let matched = rows.iter().find(|p| {
                request.matches(p) && self.state.lock().unwrap().claims.claim(p, &request.description)
            });
            tracing::info!(
                gateway = name,
                attempt,
                payments = rows.len(),
                matched = matched.is_some(),
                timed_out = payments.is_none(),
                "PaymentCheck"
            );
            if let Some(payment) = matched {
                if !self.events.transfers_seen(std::slice::from_ref(payment)) {
                    return self.fail(id, NOT_STORED.into());
                }
                let mut state = self.state.lock().unwrap();
                let stored = state.requests.get_mut(id).ok_or_else(not_found)?;
                stored.confirm(payment, now());
                return Ok(stored.clone());
            }
            if until > Instant::now() {
                sleep_until(until).await;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        tracing::warn!("[{name}] No matching transfer after {attempts} checks");
        self.fail(id, "No matching transfer was found, please check again".into())
    }

    fn fail(&self, id: &str, reason: String) -> Result<CheckoutRequest> {
        let mut state = self.state.lock().unwrap();
        let request = state.requests.get_mut(id).ok_or_else(not_found)?;
        // A concurrent fast scan may already have confirmed the transfer.
        if request.status == CheckoutStatus::Checking {
            request.status = CheckoutStatus::Failed;
            request.updated_at = now();
            request.failure_reason = Some(reason);
        }
        Ok(request.clone())
    }

    fn scan_interval(&self) -> Duration {
        Duration::from_secs_f64(self.gates.scan_settings().order_interval_in_sec)
    }

    fn watch(self: &Arc<Self>, name: &str) {
        let interval = self.scan_interval();
        if interval.is_zero() || !self.state.lock().unwrap().watched.insert(name.to_owned()) {
            return;
        }
        let weak = Arc::downgrade(self);
        let name = name.to_owned();
        tokio::spawn(async move {
            let mut delay = interval;
            let mut errors = 0;
            let mut scans = 0;
            tracing::info!("[{name}] Fast scan started, every {}s", interval.as_secs_f64());
            loop {
                let Some(checkout) = weak.upgrade() else {
                    return;
                };
                let waiting = {
                    let mut state = checkout.state.lock().unwrap();
                    let now = now();
                    let waiting: Vec<_> = state
                        .requests
                        .values()
                        .filter(|r| {
                            r.target.gateway_name == name
                                && !matches!(r.status, CheckoutStatus::Success | CheckoutStatus::Expired)
                                && r.expires_at > now
                        })
                        .map(|r| r.id.clone())
                        .collect();
                    if waiting.is_empty()
                        && state
                            .watch_until
                            .get(&name)
                            .is_none_or(|until| *until <= Instant::now())
                    {
                        state.watched.remove(&name);
                        state.watch_until.remove(&name);
                        tracing::info!("[{name}] Fast scan stopped after {scans} scans");
                        return;
                    }
                    waiting
                };
                let gates = checkout.gates.clone();
                drop(checkout);
                scans += 1;
                let result = gates.scan(&name).await;
                drop(gates);
                let Some(checkout) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(payments) => {
                        delay = checkout.scan_interval();
                        errors = 0;
                        // Not stored: keep scanning, or its webhook would never be sent.
                        let stored = checkout.publish(&name, &payments);
                        let mut state = checkout.state.lock().unwrap();
                        let state = &mut *state;
                        for id in waiting.into_iter().filter(|_| stored) {
                            let Some(request) = state.requests.get_mut(&id) else {
                                continue;
                            };
                            let paid = |p: &&Payment| {
                                request.matches(p) && state.claims.claim(p, &request.description)
                            };
                            if let Some(payment) = payments.iter().find(paid) {
                                request.confirm(payment, now());
                                tracing::info!(
                                    gateway = name,
                                    source = "fast-scan",
                                    matched = true,
                                    "PaymentCheck"
                                );
                            }
                        }
                    }
                    Err(error) if error.is_not_found() => {
                        checkout.state.lock().unwrap().watched.remove(&name);
                        return;
                    }
                    Err(error) => {
                        errors += 1;
                        delay = delay.saturating_mul(2).min(Duration::from_secs(60));
                        tracing::error!("[{name}] Fast scan failed ({errors}): {error}");
                    }
                }
                // Turned off on the dashboard meanwhile.
                if checkout.scan_interval().is_zero() {
                    checkout.state.lock().unwrap().watched.remove(&name);
                    return;
                }
                drop(checkout);
                sleep(delay).await;
            }
        });
    }

    /// False when the transfers could not be stored: nobody was told about them, so they must
    /// not pay for anything yet.
    fn publish(&self, name: &str, payments: &Arc<Vec<Payment>>) -> bool {
        let stored = self.events.transfers_seen(payments);
        if stored {
            let scan = (Instant::now(), payments.clone());
            let mut state = self.state.lock().unwrap();
            state.last_scans.insert(name.to_owned(), scan);
        }
        stored
    }

    async fn recent(&self, name: &str) -> Result<Arc<Vec<Payment>>> {
        if let Some((at, payments)) = self.state.lock().unwrap().last_scans.get(name) {
            if at.elapsed() < Duration::from_secs(10) {
                return Ok(payments.clone());
            }
        }
        let payments = self.gates.scan(name).await?;
        if !self.publish(name, &payments) {
            return Err(AppError::internal(NOT_STORED));
        }
        Ok(payments)
    }

    /// Finds a transfer of the last 24 hours by content and exact amount. Only accounts and
    /// transfers that fit the conditions are looked at.
    pub async fn find_transfer(
        self: &Arc<Self>,
        content: &str,
        amount: Option<i64>,
        conditions: Option<&Conditions>,
    ) -> Result<Option<Payment>> {
        let code = normalize(content);
        if code.len() < 6 {
            return Err(AppError::bad_request(
                "content needs at least 6 letters or digits (a unique order code)",
            ));
        }
        let amount = amount
            .filter(|n| (1..=(1 << 53) - 1).contains(n))
            .ok_or_else(|| AppError::bad_request("amount must be a positive whole number (VND)"))?;
        let since = now() - TimeDelta::days(1);
        let mut targets = self.targets();
        targets.retain(|target| conditions.is_none_or(|c| c.matches_account(&target.account_no)));
        for target in &targets {
            self.state.lock().unwrap().watch_until.insert(
                target.gateway_name.clone(),
                Instant::now() + Duration::from_secs(300),
            );
            self.watch(&target.gateway_name);
        }
        let mut failures = 0;
        for target in &targets {
            let name = &target.gateway_name;
            match self.recent(name).await {
                Ok(payments) => {
                    if let Some(payment) = payments.iter().find(|p| {
                        p.amount == amount
                            && names(&p.content, &code)
                            && is_since(p, since)
                            && conditions.is_none_or(|c| c.matches(p))
                            && self.state.lock().unwrap().claim_for_shop(p, &code)
                    }) {
                        return Ok(Some(payment.clone()));
                    }
                }
                Err(error) => {
                    failures += 1;
                    tracing::error!("[{name}] Merchant check failed: {error}");
                }
            }
        }
        if failures > 0 && failures == targets.len() {
            return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE));
        }
        Ok(None)
    }
}

fn not_found() -> AppError {
    AppError::not_found("Payment request not found")
}

fn normalize(s: &str) -> String {
    s.to_uppercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// Whether a transfer description holds this normalized code. A number that goes on is another
/// one: "DH1234" is not in "DH12345", and "123456" not in a reference such as "9123456".
fn names(content: &str, code: &str) -> bool {
    let all: Vec<char> = content.to_uppercase().chars().collect();
    let letters: Vec<usize> = (0..all.len())
        .filter(|&at| all[at].is_ascii_alphanumeric())
        .collect();
    let digit = |at: Option<usize>| at.and_then(|at| all.get(at)).is_some_and(char::is_ascii_digit);
    letters.windows(code.len()).any(|found| {
        let (first, last) = (found[0], found[found.len() - 1]);
        found.iter().map(|&at| all[at]).eq(code.chars())
            && !(digit(Some(first)) && digit(first.checked_sub(1)))
            && !(digit(Some(last)) && digit(Some(last + 1)))
    })
}

/// Some banks give only the day, which reads as midnight: that transfer counts all day.
fn is_since(payment: &Payment, since: DateTime<Utc>) -> bool {
    let day = |date: DateTime<Utc>| vn_day_start(date.with_timezone(&vn_zone()).date_naive());
    let since = if payment.date == day(payment.date) {
        day(since)
    } else {
        since
    };
    payment.date.timestamp_millis() >= since.timestamp_millis()
}

impl CheckoutRequest {
    fn matches(&self, p: &Payment) -> bool {
        p.amount == self.amount
            && normalize(&p.account_receiver) == normalize(&self.target.account_no)
            && normalize(&p.content).contains(&self.description)
            && is_since(p, self.created_at - TimeDelta::minutes(2))
    }

    fn confirm(&mut self, payment: &Payment, now: DateTime<Utc>) {
        if self.status != CheckoutStatus::Success {
            self.status = CheckoutStatus::Success;
            self.payment = Some(payment.clone());
            self.failure_reason = None;
            self.updated_at = now;
        }
    }
}

fn qr_url(target: &PaymentTarget, amount: i64, description: &str) -> String {
    const COMPONENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    if target.gate_type == GateType::Test {
        // Never show a scannable QR for a simulated transfer.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="240"><rect width="240" height="240" fill="#f1e8d8"/><text x="120" y="112" text-anchor="middle" font-family="sans-serif" font-size="22" font-weight="bold">SIMULATED QR</text><text x="120" y="142" text-anchor="middle" font-family="sans-serif" font-size="14">Do not send real money</text></svg>"##;
        return format!("data:image/svg+xml,{}", utf8_percent_encode(svg, COMPONENT));
    }
    let bank = utf8_percent_encode(&target.bank_id, COMPONENT);
    let account = utf8_percent_encode(&target.account_no, COMPONENT);
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("amount", &amount.to_string())
        .append_pair("addInfo", description);
    if !target.account_name.is_empty() {
        query.append_pair("accountName", &target.account_name);
    }
    format!(
        "https://img.vietqr.io/image/{bank}-{account}-qr_only.png?{}",
        query.finish()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::captcha::CaptchaSolver;
    use crate::gates::{config::GateConfig, Bank, GateContext};
    use crate::proxy::Proxies;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use CheckoutStatus::*;

    #[derive(Default)]
    struct Fake {
        payments: Mutex<Vec<Payment>>,
        seen: Mutex<Vec<Payment>>,
        calls: AtomicUsize,
        failures: AtomicUsize,
        delay: Mutex<Duration>,
        full_disk: std::sync::atomic::AtomicBool,
    }

    impl Fake {
        fn scans(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
        fn set(&self, payments: Vec<Payment>) {
            *self.payments.lock().unwrap() = payments;
        }
    }

    impl Events for Fake {
        fn transfers_seen(&self, payments: &[Payment]) -> bool {
            self.seen.lock().unwrap().extend_from_slice(payments);
            !self.full_disk.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl CaptchaSolver for Fake {
        async fn solve(&self, _: &str) -> anyhow::Result<String> {
            anyhow::bail!("no captcha")
        }
    }

    #[async_trait]
    impl Bank for Arc<Fake> {
        async fn history(&mut self, _: &GateContext) -> anyhow::Result<Vec<Payment>> {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            let delay = *self.delay.lock().unwrap();
            if !delay.is_zero() {
                sleep(delay).await;
            }
            if n < self.failures.load(Ordering::Relaxed) {
                return Err(AppError::bad_request("VCB down").into());
            }
            Ok(self.payments.lock().unwrap().clone())
        }
    }

    fn setup(fast: u64) -> (Arc<Checkout>, Arc<Fake>) {
        let mut settings = Settings::for_embedding("config.yml".into());
        settings.payment_fast_scan_interval = Duration::from_secs(fast);
        let settings = Arc::new(settings);
        let fake = Arc::new(Fake::default());
        let gates = GateManager::new(settings.clone(), fake.clone(), Proxies::default(), fake.clone());
        let mut config = GateConfig::for_test(GateType::Mbbank);
        config.account_name = Some("NGUYEN VAN A".into());
        gates.add_for_test(config, Box::new(fake.clone()));
        (Checkout::new(settings, gates, fake.clone()), fake)
    }

    fn transfer(content: &str) -> Payment {
        Payment {
            transaction_id: "FT1".into(),
            content: format!("NAPAS TRANSFER {content}"),
            amount: 50000,
            date: Utc::now(),
            gate: GateType::Mbbank,
            account_receiver: "123 456-789".into(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn create_qr_and_expire_requests() {
        let (c, _) = setup(0);
        for amount in [None, Some(1999), Some(10_000_000_000_000)] {
            assert!(c
                .create(amount, "gate_1")
                .unwrap_err()
                .message
                .contains("Amount must be a whole number from 2,000"));
        }
        assert_eq!(
            c.create(Some(2000), "missing").unwrap_err().message,
            "Invalid receiving account"
        );
        let r = c.create(Some(125000), "gate_1").unwrap();
        assert_eq!(r.status, Pending);
        assert!(fancy_regex::Regex::new("^PAY[A-HJ-NP-Z2-9]{9}$")
            .unwrap()
            .is_match(&r.description)
            .unwrap());
        assert_eq!(r.qr_url,format!("https://img.vietqr.io/image/970422-123456789-qr_only.png?amount=125000&addInfo={}&accountName=NGUYEN+VAN+A",r.description));
        let mut target = r.target.clone();
        target.bank_id = "!~*'()_-. /".into();
        target.account_no = "đ+".into();
        target.account_name = "A B+~!".into();
        assert_eq!(qr_url(&target,2000,"CODE"),"https://img.vietqr.io/image/!~*'()_-.%20%2F-%C4%91%2B-qr_only.png?amount=2000&addInfo=CODE&accountName=A+B%2B%7E%21");
        target.gate_type = GateType::Test;
        let svg = qr_url(&target, 2000, "CODE");
        assert!(svg.starts_with("data:image/svg+xml,%3Csvg%20") && svg.contains("SIMULATED%20QR"));
        sleep(Duration::from_secs(901)).await;
        assert_eq!(c.get(&r.id).unwrap().status, Expired);
        assert_eq!(
            c.verify(&r.id).await.unwrap().failure_reason.as_deref(),
            Some("The payment request has expired")
        );
        sleep(Duration::from_secs(86400)).await;
        assert_eq!(c.create(Some(2000), "gate_1").unwrap().amount, 2000);
        assert!(c.get(&r.id).unwrap_err().is_not_found());
    }

    #[tokio::test(start_paused = true)]
    async fn shared_verification_matches_account_amount_code_and_date() {
        let (c, bank) = setup(0);
        let r = c.create(Some(50000), "gate_1").unwrap();
        let p = transfer(&r.description.to_lowercase());
        bank.set(vec![
            Payment {
                amount: 49000,
                ..p.clone()
            },
            Payment {
                account_receiver: "other".into(),
                ..p.clone()
            },
            Payment {
                date: r.created_at - TimeDelta::seconds(121),
                ..p.clone()
            },
            transfer("other"),
            p.clone(),
        ]);
        let (a, b) = tokio::join!(c.verify(&r.id), c.verify(&r.id));
        assert_eq!(a.unwrap().payment, Some(p.clone()));
        assert_eq!(b.unwrap().status, Success);
        assert_eq!(r.status, Pending);
        assert_eq!(*bank.seen.lock().unwrap(), vec![p]);
        sleep(Duration::from_secs(901)).await;
        assert_eq!(c.verify(&r.id).await.unwrap().status, Success);
        assert_eq!(bank.scans(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_verification_waits_for_attempts_and_hides_scan_errors() {
        let (c, bank) = setup(0);
        let r = c.create(Some(50000), "gate_1").unwrap();
        let start = Instant::now();
        let failed = c.verify(&r.id).await.unwrap();
        assert_eq!(failed.status, Failed);
        assert_eq!(
            failed.failure_reason.as_deref(),
            Some("No matching transfer was found, please check again")
        );
        assert_eq!(bank.scans(), 2);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
        bank.failures.store(3, Ordering::Relaxed);
        let failed = c.verify(&r.id).await.unwrap();
        assert_eq!(
            failed.failure_reason.as_deref(),
            Some("Could not read the bank history, try again later")
        );
        assert_eq!(bank.scans(), 3);
        *bank.delay.lock().unwrap() = Duration::from_secs(60);
        sleep(Duration::from_secs(10)).await;
        assert_eq!(c.verify(&r.id).await.unwrap().status, Failed);
        assert_eq!(start.elapsed(), Duration::from_secs(70));
        assert_eq!(bank.scans(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_check_does_not_undo_what_the_fast_loop_confirmed() {
        let (c, bank) = setup(5);
        let r = c.create(Some(50000), "gate_1").unwrap();
        let check = tokio::spawn({
            let (c, id) = (c.clone(), r.id.clone());
            async move { c.verify(&id).await }
        });
        sleep(Duration::from_secs(1)).await;
        let paid = transfer(&r.description);
        bank.set(vec![paid.clone()]);
        sleep(Duration::from_secs(10)).await;
        assert_eq!(c.get(&r.id).unwrap().status, Success);
        // The check still waits for its second attempt, which fails.
        assert!(!check.is_finished());
        let scans = bank.scans();
        bank.failures.store(usize::MAX, Ordering::Relaxed);
        let checked = check.await.unwrap().unwrap();
        assert_eq!(bank.scans(), scans + 1);
        assert_eq!((checked.status, checked.payment), (Success, Some(paid)));
        assert_eq!(checked.failure_reason, None);
    }

    #[tokio::test(start_paused = true)]
    async fn one_fast_loop_confirms_waiting_requests_publishes_everything_and_stops() {
        let (c, bank) = setup(5);
        let a = c.create(Some(50000), "gate_1").unwrap();
        let b = c.create(Some(50000), "gate_1").unwrap();
        sleep(Duration::from_secs(1)).await;
        assert_eq!(bank.scans(), 1);
        let payments = vec![
            transfer(&a.description),
            transfer(&b.description),
            transfer("other"),
        ];
        bank.set(payments.clone());
        sleep(Duration::from_secs(25)).await;
        assert_eq!(c.get(&a.id).unwrap().payment.as_ref(), payments.first());
        assert_eq!(c.get(&b.id).unwrap().status, Success);
        assert_eq!(a.status, Pending);
        assert_eq!(*bank.seen.lock().unwrap(), payments);
        assert_eq!(bank.scans(), 2);
        assert!(c.state.lock().unwrap().watched.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn fast_loop_backs_off_and_releases_checkout() {
        let (c, bank) = setup(10);
        bank.failures.store(4, Ordering::Relaxed);
        c.create(Some(50000), "gate_1").unwrap();
        sleep(Duration::from_secs(59)).await;
        assert_eq!(bank.scans(), 2);
        sleep(Duration::from_secs(62)).await;
        assert_eq!(bank.scans(), 4);
        c.gates.close();
        sleep(Duration::from_secs(61)).await;
        assert!(c.state.lock().unwrap().watched.is_empty());
        let (c, _) = setup(5);
        c.create(Some(50000), "gate_1").unwrap();
        sleep(Duration::from_secs(1)).await;
        let weak = Arc::downgrade(&c);
        drop(c);
        assert!(weak.upgrade().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn merchant_watch_extends_five_minutes_from_last_check() {
        let (c, bank) = setup(5);
        for _ in 0..2 {
            c.find_transfer("DH12345", Some(1000), None).await.unwrap();
            sleep(Duration::from_secs(200)).await;
        }
        assert!(bank.scans() > 70);
        sleep(Duration::from_secs(105)).await;
        let count = bank.scans();
        sleep(Duration::from_secs(30)).await;
        assert_eq!(bank.scans(), count);
        assert!(c.state.lock().unwrap().watched.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn merchant_filters_recent_allowed_transfers_and_caches_ten_seconds() {
        let (c, bank) = setup(0);
        let p = transfer("NGUYEN VAN B CK DH-12345");
        bank.set(vec![
            Payment {
                amount: 49000,
                ..p.clone()
            },
            Payment {
                date: now() - TimeDelta::hours(25),
                ..p.clone()
            },
            p.clone(),
        ]);
        let found = c.find_transfer("dh12345", Some(50000), None).await.unwrap();
        assert_eq!(found, Some(p));
        sleep(Duration::from_secs(9)).await;
        assert!(c
            .find_transfer(
                "DH12345",
                Some(50000),
                Some(&Conditions::new("^x$".into(), ".*".into()))
            )
            .await
            .unwrap()
            .is_none());
        assert_eq!(bank.scans(), 1);
        sleep(Duration::from_secs(1)).await;
        bank.failures.store(2, Ordering::Relaxed);
        let e = c.find_transfer("DH12345", Some(1000), None).await.unwrap_err();
        assert_eq!(e.status, 503);
        assert!(e.message.contains("Could not read"));
        assert!(c
            .find_transfer("DH1", Some(1000), None)
            .await
            .unwrap_err()
            .message
            .contains("6 letters or digits"));
        for amount in [None, Some(-1), Some(1 << 53)] {
            assert!(c
                .find_transfer("DH12345", amount, None)
                .await
                .unwrap_err()
                .message
                .contains("amount"));
        }
        assert_eq!(bank.scans(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn succeeds_only_once_the_transfer_is_stored() {
        let (checkout, fake) = setup(5);
        let name = checkout.targets()[0].gateway_name.clone();
        let request = checkout.create(Some(50000), &name).unwrap();
        fake.full_disk.store(true, Ordering::Relaxed);
        fake.set(vec![transfer(&request.description)]);
        let failed = checkout.verify(&request.id).await.unwrap();
        assert_eq!(failed.status, CheckoutStatus::Failed);
        sleep(Duration::from_secs(12)).await;
        assert_ne!(checkout.get(&request.id).unwrap().status, CheckoutStatus::Success);
        fake.full_disk.store(false, Ordering::Relaxed);
        sleep(Duration::from_secs(12)).await;
        assert_eq!(checkout.get(&request.id).unwrap().status, CheckoutStatus::Success);
    }

    #[tokio::test(start_paused = true)]
    async fn one_transfer_pays_for_one_order() {
        let (c, bank) = setup(0);
        let a = c.create(Some(50000), "gate_1").unwrap();
        let b = c.create(Some(50000), "gate_1").unwrap();
        bank.set(vec![transfer(&format!("{} {}", a.description, b.description))]);
        assert_eq!(c.verify(&a.id).await.unwrap().status, CheckoutStatus::Success);
        assert_eq!(c.verify(&b.id).await.unwrap().status, CheckoutStatus::Failed);
        let mut found = Vec::new();
        // Asking again for the paid order still finds it.
        for request in [&a, &b, &a] {
            let transfer = c.find_transfer(&request.description, Some(50000), None);
            found.push(transfer.await.unwrap().is_some());
        }
        assert_eq!(found, [true, false, true]);
    }

    #[test]
    fn a_longer_number_is_another_code() {
        for (content, code, expected) in [
            ("CK DH-1234", "DH1234", true),
            ("CKDH1234 xong", "DH1234", true),
            ("CK DH12345", "DH1234", false),
            ("CK DH12345 DH1234", "DH1234", true),
            ("ref 9123456", "123456", false),
            ("ref 9 123456", "123456", true),
            ("123456.789", "123456", true),
            ("đơn dh 1234", "DH1234", true),
            ("DH123", "DH1234", false),
        ] {
            assert_eq!(names(content, code), expected, "{content} {code}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_shop_code_does_not_take_the_transfer_of_a_payment_request() {
        let (c, bank) = setup(0);
        let request = c.create(Some(50000), "gate_1").unwrap();
        bank.set(vec![transfer(&format!("DONHANG {}", request.description))]);
        let shop = c.find_transfer("DONHANG", Some(50000), None).await.unwrap();
        assert_eq!(shop, None);
        assert_eq!(c.verify(&request.id).await.unwrap().status, Success);
    }

    #[tokio::test(start_paused = true)]
    async fn a_shop_only_reads_its_own_accounts() {
        let (c, bank) = setup(5);
        let conditions = Conditions::new(".*".into(), "^999$".into());
        let found = c.find_transfer("DH12345", Some(1000), Some(&conditions)).await;
        assert_eq!(found.unwrap(), None);
        sleep(Duration::from_secs(60)).await;
        assert_eq!(bank.scans(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unstored_transfer_pays_no_shop_code() {
        let (c, bank) = setup(0);
        bank.set(vec![transfer("DH12345")]);
        bank.full_disk.store(true, Ordering::Relaxed);
        for _ in 0..2 {
            let error = c.find_transfer("DH12345", Some(50000), None).await.unwrap_err();
            assert_eq!(error.status, 503);
        }
        bank.full_disk.store(false, Ordering::Relaxed);
        assert!(c
            .find_transfer("DH12345", Some(50000), None)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_requests_are_limited() {
        let (c, _) = setup(0);
        let request = c.create(Some(50000), "gate_1").unwrap();
        let mut state = c.state.lock().unwrap();
        for id in 1..MAX_REQUESTS {
            let copy = CheckoutRequest {
                id: id.to_string(),
                ..request.clone()
            };
            state.requests.insert(copy.id.clone(), copy);
        }
        drop(state);
        assert_eq!(c.create(Some(50000), "gate_1").unwrap_err().status, 429);
        // Expired ones make room, paid ones stay.
        for request in c.state.lock().unwrap().requests.values_mut().take(100) {
            request.expires_at = now() - TimeDelta::seconds(1);
        }
        c.create(Some(50000), "gate_1").unwrap();
        assert_eq!(c.state.lock().unwrap().requests.len(), MAX_REQUESTS - 99);
    }

    #[tokio::test(start_paused = true)]
    async fn a_transfer_without_a_time_counts_all_day() {
        let (c, bank) = setup(0);
        let r = c.create(Some(50000), "gate_1").unwrap();
        let today = vn_day_start(crate::types::vn_now().date_naive());
        for (date, status) in [
            (today - TimeDelta::days(1), CheckoutStatus::Failed),
            (today, CheckoutStatus::Success),
        ] {
            bank.set(vec![Payment {
                date,
                ..transfer(&r.description)
            }]);
            assert_eq!(c.verify(&r.id).await.unwrap().status, status);
        }
    }
}
