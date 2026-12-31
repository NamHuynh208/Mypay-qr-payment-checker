use crate::db::Db;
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
    /// Bank checks that are running for this request.
    #[serde(skip)]
    checks: isize,
}

type Verification = Shared<BoxFuture<'static, Result<CheckoutRequest>>>;

/// Shops often let every visitor create requests, and all of them are kept in memory.
const MAX_REQUESTS: usize = 20_000;
const NOT_STORED: &str = "Could not store the transaction, please try again";
const UNREADABLE: &str = "Could not read the bank history, try again later";

/// How long a claimed transfer is remembered in SQLite (longer than `find_transfer`'s window).
const CLAIM_RETENTION: TimeDelta = TimeDelta::days(3);

#[derive(Default)]
struct State {
    requests: HashMap<String, CheckoutRequest>,
    watched: HashSet<String>,
    watch_until: HashMap<String, Instant>,
    last_scans: HashMap<String, (Instant, Arc<Vec<Payment>>)>,
}

impl State {
    /// Checks whether a shop's own code is allowed to claim a transfer (it must not take one
    /// that names an active payment request of Mypay).
    fn allows_shop_claim(&self, payment: &Payment, code: &str) -> bool {
        let requests = self.requests.values().filter(|request| request.matches(payment));
        let named: Vec<&str> = requests.map(|request| request.description.as_str()).collect();
        named.is_empty() || named.iter().any(|description| code.contains(description))
    }
}

/// VietQR payment requests, kept in memory for 24 hours. Transfer claims are stored in SQLite
/// so that one transfer can never pay for two orders across a restart.
pub struct Checkout {
    settings: Arc<Settings>,
    gates: Arc<GateManager>,
    events: Arc<dyn Events>,
    db: Arc<Db>,
    state: Mutex<State>,
    verifications: Mutex<HashMap<String, Verification>>,
}

impl Checkout {
    pub fn new(
        settings: Arc<Settings>,
        gates: Arc<GateManager>,
        events: Arc<dyn Events>,
        db: Arc<Db>,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            gates,
            events,
            db,
            state: Mutex::default(),
            verifications: Mutex::default(),
        })
    }

    /// Records or checks the SQLite claim for `payment` under `code`.
    /// Returns `Ok(false)` when another code already owns the transfer, and `Err` on DB failures
    /// so callers always fail closed.
    fn claim_transfer(&self, payment: &Payment, code: &str) -> anyhow::Result<bool> {
        let current = now();
        let now_ms = current.timestamp_millis();
        let retain_since_ms = (current - CLAIM_RETENTION).timestamp_millis();
        self.db.claim_transfer(
            &payment.transaction_id,
            &payment.content,
            code,
            now_ms,
            retain_since_ms,
        )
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
            checks: 0,
        };
        {
            let mut state = self.state.lock().unwrap();
            state
                .requests
                .retain(|_, r| r.created_at >= now - TimeDelta::days(1));
            if state.requests.len() >= MAX_REQUESTS {
                state.requests.retain(|_, r| !self.expire(r));
            }
            if state.requests.len() >= MAX_REQUESTS {
                return Err(AppError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many payment requests are waiting, try again later",
                ));
            }
            // Practically impossible, but one transfer would pay for both.
            if state
                .requests
                .values()
                .any(|r| r.description == request.description)
            {
                return Err(AppError::internal("Could not create a payment code"));
            }
            state.requests.insert(request.id.clone(), request.clone());
        }
        self.watch(gateway_name);
        Ok(request)
    }

    pub fn get(&self, id: &str) -> Result<CheckoutRequest> {
        let mut state = self.state.lock().unwrap();
        let request = state.requests.get_mut(id).ok_or_else(not_found)?;
        self.expire(request);
        Ok(request.clone())
    }

    /// Whether the request has expired, which is final. A check that is still running at the
    /// deadline may finish first, or a customer who paid in time would see an expired request
    /// become paid.
    fn expire(&self, request: &mut CheckoutRequest) -> bool {
        let now = now();
        let late = now - request.expires_at;
        let waits = request.checks > 0
            && late
                .to_std()
                .is_ok_and(|late| late <= self.settings.payment_check_timeout);
        let is_final = matches!(request.status, CheckoutStatus::Success | CheckoutStatus::Expired);
        if !is_final && late > TimeDelta::zero() && !waits {
            request.status = CheckoutStatus::Expired;
            request.updated_at = now;
            request.failure_reason = Some("The payment request has expired".into());
        }
        request.status == CheckoutStatus::Expired
    }

    /// Counts bank checks that start (1) or end (-1).
    fn count_checks(&self, ids: &[String], change: isize) {
        let mut state = self.state.lock().unwrap();
        for id in ids {
            if let Some(request) = state.requests.get_mut(id) {
                request.checks += change;
            }
        }
    }

    /// Lets a transfer pay for the request. The caller holds the lock of the state, so the
    /// request cannot expire between the claim and the confirmation.
    fn pay(&self, request: &mut CheckoutRequest, payment: &Payment) -> anyhow::Result<bool> {
        if self.expire(request) || !self.claim_transfer(payment, &request.description)? {
            return Ok(false);
        }
        request.confirm(payment, now());
        Ok(true)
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
        let request = {
            let mut state = self.state.lock().unwrap();
            let stored = state.requests.get_mut(id).ok_or_else(not_found)?;
            if self.expire(stored) || stored.status == CheckoutStatus::Success {
                return Ok(stored.clone());
            }
            stored.status = CheckoutStatus::Checking;
            stored.failure_reason = None;
            stored.updated_at = now();
            stored.checks += 1;
            stored.clone()
        };
        let result = self.check_bank(&request).await;
        self.count_checks(&[id.to_owned()], -1);
        result?;
        self.get(id)
    }

    async fn check_bank(&self, request: &CheckoutRequest) -> Result<()> {
        let id = &request.id;
        let name = &request.target.gateway_name;
        let deadline = Instant::now() + self.settings.payment_check_timeout;
        let attempts = self.settings.payment_check_max_attempts;
        for attempt in 1..=attempts {
            let until = deadline.min(Instant::now() + self.settings.payment_check_interval);
            // Without an interval the next attempt follows as soon as the bank answers.
            let limit = if until > Instant::now() { until } else { deadline };
            let payments = match timeout_at(limit, self.gates.scan(name)).await.ok() {
                Some(Err(error)) => {
                    tracing::error!("[{name}] Payment check failed: {error}");
                    // Shops may show this to customers, so the reason stays in the log.
                    return self.fail(id, UNREADABLE.into());
                }
                Some(Ok(payments)) => Some(payments),
                None => None,
            };
            let rows = payments.as_deref().map_or(&[][..], Vec::as_slice);
            let mut matched = false;
            for payment in rows.iter().filter(|p| request.matches(p)) {
                if !self.events.transfers_seen(std::slice::from_ref(payment)) {
                    return self.fail(id, NOT_STORED.into());
                }
                let payment = self.events.stored(payment);
                let paid = {
                    let mut state = self.state.lock().unwrap();
                    let stored = state.requests.get_mut(id).ok_or_else(not_found)?;
                    self.pay(stored, &payment)
                };
                match paid {
                    Ok(true) => {
                        matched = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::error!("Could not record transfer claim: {error}");
                        return self.fail(id, NOT_STORED.into());
                    }
                }
            }
            tracing::info!(
                gateway = name,
                attempt,
                payments = rows.len(),
                matched,
                timed_out = payments.is_none(),
                "PaymentCheck"
            );
            if matched {
                return Ok(());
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

    fn fail(&self, id: &str, reason: String) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let request = state.requests.get_mut(id).ok_or_else(not_found)?;
        // A concurrent fast scan may already have confirmed the transfer.
        if request.status == CheckoutStatus::Checking {
            request.status = CheckoutStatus::Failed;
            request.updated_at = now();
            request.failure_reason = Some(reason);
        }
        Ok(())
    }

    fn scan_interval(&self) -> Duration {
        Duration::from_secs_f64(self.gates.scan_settings().order_interval_in_sec)
    }

    fn watch(self: &Arc<Self>, name: &str) {
        if !self.state.lock().unwrap().watched.insert(name.to_owned()) {
            return;
        }
        let weak = Arc::downgrade(self);
        let name = name.to_owned();
        tokio::spawn(async move {
            let mut delay = Duration::ZERO;
            let mut errors = 0;
            let mut scans = 0;
            tracing::info!("[{name}] Fast scan started");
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
                let interval = checkout.scan_interval();
                if interval.is_zero() {
                    // Turned off; the owner may turn it on again while the customer pays.
                    drop(checkout);
                    sleep(Duration::from_secs(5)).await;
                    continue;
                }
                checkout.count_checks(&waiting, 1);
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
                        delay = interval;
                        errors = 0;
                        // Not stored: keep scanning, or its webhook would never be sent.
                        let stored = checkout.publish(&name, &payments);
                        let mut state = checkout.state.lock().unwrap();
                        let state = &mut *state;
                        for id in waiting.iter().filter(|_| stored) {
                            let Some(request) = state.requests.get_mut(id) else {
                                continue;
                            };
                            let paying: Vec<_> = payments
                                .iter()
                                .filter(|p| request.matches(p))
                                .map(|p| checkout.events.stored(p))
                                .collect();
                            for candidate in paying {
                                match checkout.pay(request, &candidate) {
                                    Ok(true) => {
                                        tracing::info!(
                                            gateway = name,
                                            source = "fast-scan",
                                            matched = true,
                                            "PaymentCheck"
                                        );
                                        break;
                                    }
                                    Ok(false) => {}
                                    Err(error) => {
                                        tracing::error!("Could not record transfer claim: {error}");
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    // Also for a bank that is off: its owner may turn it on again in time.
                    Err(error) => {
                        errors += 1;
                        delay = (delay.max(interval) * 2).min(Duration::from_secs(60));
                        tracing::error!("[{name}] Fast scan failed ({errors}): {error}");
                    }
                }
                checkout.count_checks(&waiting, -1);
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
                    let found = payments
                        .iter()
                        .filter(|p| {
                            p.amount == amount
                                && names(&p.content, &code)
                                && is_since(p, since)
                                && conditions.is_none_or(|c| c.matches(p))
                        })
                        .map(|p| self.events.stored(p));
                    for payment in found {
                        if !self.state.lock().unwrap().allows_shop_claim(&payment, &code) {
                            continue;
                        }
                        match self.claim_transfer(&payment, &code) {
                            Ok(true) => return Ok(Some(payment)),
                            Ok(false) => {}
                            Err(error) => {
                                tracing::error!("Could not record transfer claim: {error}");
                                return Err(AppError::internal(NOT_STORED));
                            }
                        }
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

    fn setup_with_db(fast: u64, db: Arc<Db>) -> (Arc<Checkout>, Arc<Fake>) {
        let mut settings = Settings::for_embedding("config.yml".into());
        settings.payment_fast_scan_interval = Duration::from_secs(fast);
        let settings = Arc::new(settings);
        let fake = Arc::new(Fake::default());
        let gates = GateManager::new(settings.clone(), fake.clone(), Proxies::default(), fake.clone());
        let mut config = GateConfig::for_test(GateType::Mbbank);
        config.account_name = Some("NGUYEN VAN A".into());
        gates.add_for_test(config, Box::new(fake.clone()));
        (Checkout::new(settings, gates, fake.clone(), db), fake)
    }

    fn setup(fast: u64) -> (Arc<Checkout>, Arc<Fake>) {
        setup_with_db(fast, Arc::new(Db::in_memory().unwrap()))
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
    async fn a_check_running_at_the_deadline_finishes_first() {
        // By a fast scan, then by the shop's own check.
        for fast in [5, 0] {
            for (paid, status) in [(true, Success), (false, Expired)] {
                let (c, bank) = setup(fast);
                let r = c.create(Some(50000), "gate_1").unwrap();
                sleep(Duration::from_secs(890)).await;
                *bank.delay.lock().unwrap() = Duration::from_secs(14);
                if paid {
                    bank.set(vec![Payment {
                        date: now(),
                        ..transfer(&r.description)
                    }]);
                }
                let check = (fast == 0).then(|| {
                    let (c, id) = (c.clone(), r.id.clone());
                    tokio::spawn(async move { c.verify(&id).await.unwrap().status })
                });
                sleep(Duration::from_secs(11)).await;
                let waiting = c.get(&r.id).unwrap().status;
                assert!(matches!(waiting, Pending | Checking), "{fast} {paid} {waiting:?}");
                sleep(Duration::from_secs(40)).await;
                assert_eq!(c.get(&r.id).unwrap().status, status, "{fast} {paid}");
                if let Some(check) = check {
                    assert_eq!(check.await.unwrap(), status);
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_request_never_becomes_paid() {
        let (c, bank) = setup(5);
        let r = c.create(Some(50000), "gate_1").unwrap();
        let payment = transfer(&r.description);
        sleep(Duration::from_secs(890)).await;
        *bank.delay.lock().unwrap() = Duration::from_secs(60);
        bank.set(vec![payment.clone()]);
        sleep(Duration::from_secs(41)).await;
        assert_eq!(c.get(&r.id).unwrap().status, Expired);
        sleep(Duration::from_secs(60)).await;
        // The transfer is still reported, and it is free to pay for something else.
        assert!(bank.seen.lock().unwrap().contains(&payment));
        assert_eq!(c.get(&r.id).unwrap().status, Expired);
        assert!(c.claim_transfer(&payment, "OTHERCODE").unwrap());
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
        sleep(Duration::from_secs(900)).await;
        assert!(c.state.lock().unwrap().watched.is_empty());
        let (c, _) = setup(5);
        c.create(Some(50000), "gate_1").unwrap();
        sleep(Duration::from_secs(1)).await;
        let weak = Arc::downgrade(&c);
        drop(c);
        assert!(weak.upgrade().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_is_watched_again_when_its_bank_or_the_scans_are_back() {
        let (c, bank) = setup(5);
        let settings = |order_interval_in_sec| crate::settings::ScanSettings {
            order_interval_in_sec,
            ..c.gates.scan_settings()
        };
        let a = c.create(Some(50000), "gate_1").unwrap();
        c.gates.close();
        sleep(Duration::from_secs(20)).await;
        c.gates
            .add_for_test(GateConfig::for_test(GateType::Mbbank), Box::new(bank.clone()));
        c.gates.set_scan_settings(settings(0.0));
        let b = c.create(Some(50000), "gate_1").unwrap();
        bank.set(vec![transfer(&a.description), transfer(&b.description)]);
        sleep(Duration::from_secs(120)).await;
        assert_eq!(c.get(&a.id).unwrap().status, Pending);
        c.gates.set_scan_settings(settings(5.0));
        sleep(Duration::from_secs(10)).await;
        assert_eq!(c.get(&a.id).unwrap().status, Success);
        assert_eq!(c.get(&b.id).unwrap().status, Success);
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_without_an_interval_still_ends_in_time() {
        let (c, bank) = setup(0);
        let mut settings = Settings::for_embedding("config.yml".into());
        settings.payment_check_interval = Duration::ZERO;
        let c = Checkout::new(
            Arc::new(settings),
            c.gates.clone(),
            bank.clone(),
            Arc::new(Db::in_memory().unwrap()),
        );
        let r = c.create(Some(50000), "gate_1").unwrap();
        *bank.delay.lock().unwrap() = Duration::from_secs(3600);
        let start = Instant::now();
        assert_eq!(c.verify(&r.id).await.unwrap().status, Failed);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn a_shop_gets_the_id_that_the_webhook_tells() {
        struct Stored(crate::payments::Payments);
        impl Events for Stored {
            fn transfers_seen(&self, payments: &[Payment]) -> bool {
                self.0.add(payments, |_| vec![]).is_ok()
            }
            fn stored(&self, payment: &Payment) -> Payment {
                self.0.stored(payment)
            }
        }
        let (c, bank) = setup(0);
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let store = Arc::new(Stored(crate::payments::Payments::open(db.clone()).unwrap()));
        let c = Checkout::new(c.settings.clone(), c.gates.clone(), store.clone(), db);
        // The bank uses the number of an older transfer again.
        assert!(store.transfers_seen(&[Payment {
            date: Utc::now() - TimeDelta::days(7),
            ..transfer("DH111111")
        }]));
        let a = c.create(Some(50000), "gate_1").unwrap();
        let b = c.create(Some(50000), "gate_1").unwrap();
        let both = format!("{} {}", a.description, b.description);
        bank.set(vec![transfer(&both)]);
        let paid = c.verify(&a.id).await.unwrap().payment.unwrap();
        assert_eq!(paid.transaction_id, store.0.list()[0].transaction_id);
        assert_ne!(paid.transaction_id, "FT1");
        let found = c.find_transfer(&a.description, Some(50000), None).await.unwrap();
        assert_eq!(found, Some(paid));
        // Nor does it pay for another request once the bank writes the description differently.
        bank.set(vec![transfer(&format!("{both} FT99"))]);
        assert_eq!(c.verify(&b.id).await.unwrap().status, Failed);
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
                Some(&Conditions::new("^x$".into(), ".*".into()).unwrap())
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
        let conditions = Conditions::new(".*".into(), "^999$".into()).unwrap();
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

    fn bank_gates(fake: Arc<Fake>) -> Arc<GateManager> {
        let settings = Arc::new(Settings::for_embedding("config.yml".into()));
        let gates = GateManager::new(settings, fake.clone(), Proxies::default(), fake.clone());
        let mut config = GateConfig::for_test(GateType::Mbbank);
        config.account_name = Some("NGUYEN VAN A".into());
        gates.add_for_test(config, Box::new(fake));
        gates
    }

    #[tokio::test(start_paused = true)]
    async fn claims_persist_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mypay.db");
        let db1 = Arc::new(Db::open(&db_path).unwrap());
        let (c1, bank) = setup_with_db(0, db1);
        bank.set(vec![transfer("ORDER1 ORDER2")]);
        assert!(c1
            .find_transfer("ORDER1", Some(50000), None)
            .await
            .unwrap()
            .is_some());
        drop(c1);

        // Simulate restart: reopen the same SQLite database with a fresh Checkout instance.
        let db2 = Arc::new(Db::open(&db_path).unwrap());
        let c2 = Checkout::new(
            Arc::new(Settings::for_embedding(dir.path().join("config.yml"))),
            bank_gates(bank.clone()),
            bank.clone(),
            db2,
        );
        assert!(c2
            .find_transfer("ORDER2", Some(50000), None)
            .await
            .unwrap()
            .is_none());
        // Asking again for the original order still returns the transfer.
        assert!(c2
            .find_transfer("ORDER1", Some(50000), None)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn cross_flow_claims_block_replay_between_checkout_and_find_transfer() {
        // (1) verify claims a transfer -> find_transfer on same and fresh Checkout rejects replay.
        let db = Arc::new(Db::in_memory().unwrap());
        let (c1, bank) = setup_with_db(0, db.clone());
        let a = c1.create(Some(50000), "gate_1").unwrap();
        bank.set(vec![transfer(&format!("{} ORDER2", a.description))]);
        assert_eq!(c1.verify(&a.id).await.unwrap().status, Success);
        assert!(c1
            .find_transfer("ORDER2", Some(50000), None)
            .await
            .unwrap()
            .is_none());
        let c2 = Checkout::new(
            c1.settings.clone(),
            bank_gates(bank.clone()),
            bank.clone(),
            db.clone(),
        );
        assert!(c2
            .find_transfer("ORDER2", Some(50000), None)
            .await
            .unwrap()
            .is_none());
        assert!(c2
            .find_transfer(&a.description, Some(50000), None)
            .await
            .unwrap()
            .is_some());

        // (2) watch fast-scan claims a transfer -> find_transfer on fresh Checkout rejects replay.
        let db_watch = Arc::new(Db::in_memory().unwrap());
        let (c_watch, bank_watch) = setup_with_db(5, db_watch.clone());
        let w = c_watch.create(Some(50000), "gate_1").unwrap();
        bank_watch.set(vec![transfer(&format!("{} ORDER3", w.description))]);
        sleep(Duration::from_secs(12)).await;
        assert_eq!(c_watch.get(&w.id).unwrap().status, Success);
        let c_shop_watch = Checkout::new(
            Arc::new(Settings::for_embedding("config.yml".into())),
            bank_gates(bank_watch.clone()),
            bank_watch.clone(),
            db_watch,
        );
        assert!(c_shop_watch
            .find_transfer("ORDER3", Some(50000), None)
            .await
            .unwrap()
            .is_none());
        c_watch.gates.close();

        // (3) Reverse direction: find_transfer claims -> watch and verify must both reject.
        let db_rev = Arc::new(Db::in_memory().unwrap());
        let (c_fast, bank_rev) = setup_with_db(5, db_rev.clone());
        let paused = crate::settings::ScanSettings {
            order_interval_in_sec: 0.0,
            ..c_fast.gates.scan_settings()
        };
        let running = crate::settings::ScanSettings {
            order_interval_in_sec: 5.0,
            ..c_fast.gates.scan_settings()
        };
        c_fast.gates.set_scan_settings(paused);
        let b = c_fast.create(Some(50000), "gate_1").unwrap();
        bank_rev.set(vec![transfer(&format!("ORDER4 {}", b.description))]);
        let c_shop = Checkout::new(
            Arc::new(Settings::for_embedding("config.yml".into())),
            bank_gates(bank_rev.clone()),
            bank_rev.clone(),
            db_rev,
        );
        assert!(c_shop
            .find_transfer("ORDER4", Some(50000), None)
            .await
            .unwrap()
            .is_some());
        c_fast.gates.set_scan_settings(running);
        sleep(Duration::from_secs(12)).await;
        assert_eq!(c_fast.get(&b.id).unwrap().status, Pending);
        assert_eq!(c_fast.verify(&b.id).await.unwrap().status, Failed);
        c_fast.gates.close();
    }

    #[tokio::test(start_paused = true)]
    async fn claim_failures_are_fail_closed() {
        let db = Arc::new(Db::in_memory().unwrap());
        let (c, bank) = setup_with_db(0, db.clone());
        let r = c.create(Some(50000), "gate_1").unwrap();
        let paid = transfer(&format!("{} ORDER1", r.description));
        bank.set(vec![paid.clone()]);
        let c_shop = Checkout::new(
            Arc::new(Settings::for_embedding("config.yml".into())),
            bank_gates(bank.clone()),
            bank.clone(),
            db.clone(),
        );

        db.connection
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = ON;")
            .unwrap();

        let err = c_shop
            .find_transfer("ORDER1", Some(50000), None)
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);

        let verified = c.verify(&r.id).await.unwrap();
        assert_eq!(verified.status, Failed);
        assert!(verified.payment.is_none());

        // Fast scan also fails closed when SQLite rejects writes.
        let (c_fast, bank_fast) = setup_with_db(5, db.clone());
        let r2 = c_fast.create(Some(50000), "gate_1").unwrap();
        let paid2 = transfer(&format!("{} ORDER2", r2.description));
        bank_fast.set(vec![paid2.clone()]);
        let c_shop_fast = Checkout::new(
            Arc::new(Settings::for_embedding("config.yml".into())),
            bank_gates(bank_fast.clone()),
            bank_fast.clone(),
            db.clone(),
        );
        sleep(Duration::from_secs(12)).await;
        assert_eq!(c_fast.get(&r2.id).unwrap().status, Pending);
        assert!(c_fast.get(&r2.id).unwrap().payment.is_none());

        // Re-enable writes, pre-claim in SQLite, and confirm both flows reject.
        db.connection
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = OFF;")
            .unwrap();
        let now_ms = now().timestamp_millis();
        assert!(db
            .claim_transfer(
                &paid2.transaction_id,
                &paid2.content,
                "PRECLAIMED",
                now_ms,
                now_ms - 1000
            )
            .unwrap());
        assert!(c_shop_fast
            .find_transfer("ORDER2", Some(50000), None)
            .await
            .unwrap()
            .is_none());
        let verified2 = c_fast.verify(&r2.id).await.unwrap();
        assert_eq!(verified2.status, Failed);
        assert!(verified2.payment.is_none());
        c_fast.gates.close();
    }
}
