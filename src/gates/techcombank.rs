use super::{refused, timo::sha256, Bank, GateContext, LoginRefused};
use crate::{
    browser::{line_with, wait, Tab},
    types::{bank_date, integer, js_string, vn_now, GateType, Payment},
};
use anyhow::{anyhow, ensure, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Days, FixedOffset, Utc};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tokio::time::sleep;

const REFUSED: [&str; 7] = [
    "không đúng",
    "không hợp lệ",
    "bị khóa",
    "tạm khóa",
    "hết hạn",
    "invalid",
    "incorrect",
];
const USER: &str = "#username, input[name=username]";
const ARRANGEMENTS:&str = "/api/arrangement-manager/client-api/v2/productsummary/context/arrangements?businessFunction=Product+Summary&resourceName=Product+Summary&privilege=view&productKindName=Current+Account&from=0&size=1000000";

/// The bank's page renews the session by itself, so its tab stays open between scans:
/// closing it would cost the owner another approval on the phone.
pub struct Techcombank {
    base: String,
    tab: Option<Tab>,
    /// The token that the bank refused. The page may keep it although its session is over.
    ended: Option<String>,
}

impl Techcombank {
    pub fn new() -> Self {
        Self {
            base: "https://onlinebanking.techcombank.com.vn".into(),
            tab: None,
            ended: None,
        }
    }

    /// The open tab, or a new one when Chrome was closed or crashed. Put it back after use.
    async fn take_tab(&mut self, cx: &GateContext) -> Result<Tab> {
        if let Some(tab) = self.tab.take() {
            if tab.eval("1").await.is_ok() {
                return Ok(tab);
            }
        }
        Tab::open(cx).await
    }

    async fn token(&self, tab: &Tab) -> Option<String> {
        let js = format!(
            "location.origin === {} && sessionStorage.getItem('access_token') || ''",
            json!(self.base)
        );
        let token = tab.eval(&js).await.ok()?;
        text(&token)
            .map(str::to_owned)
            .filter(|token| Some(token) != self.ended.as_ref())
    }

    async fn has_token(&self, tab: &Tab) -> bool {
        self.token(tab).await.is_some()
    }

    /// Loads the dashboard and waits for a session. `refresh` never types the password again.
    async fn dashboard(&self, tab: &Tab, cx: &GateContext, refresh: bool) -> Result<()> {
        tab.goto(&format!("{}/dashboard", self.base), if refresh { 60 } else { 45 })
            .await?;
        let timeout = cx.settings.techcombank_login_timeout;
        let (mut submitted, mut typed) = (false, false);
        wait(
            if refresh {
                timeout.min(Duration::from_secs(60))
            } else {
                timeout
            },
            "Techcombank Mobile approval or browser session token",
            async {
                loop {
                    if self.has_token(tab).await {
                        return Ok(());
                    }
                    if !submitted && tab.visible(USER).await {
                        // The next scan logs in.
                        ensure!(!refresh, "The Techcombank session has ended");
                        submitted = true;
                        typed = self.submit(tab, cx).await?;
                    }
                    // An owner who mistypes it in the window can try again there.
                    if typed {
                        let text = tab.text().await.unwrap_or_default();
                        if let Some(reason) = line_with(&text, &REFUSED) {
                            return Err(refused(format!("Techcombank login failed: {reason}")));
                        }
                    }
                    sleep(Duration::from_millis(250)).await;
                }
            },
        )
        .await
    }

    /// Whether it typed the password. Without one the owner does it in the window.
    async fn submit(&self, tab: &Tab, cx: &GateContext) -> Result<bool> {
        let user = cx.config.login_id().trim();
        if user.is_empty() || cx.config.password().is_empty() {
            ensure!(
                !cx.settings.techcombank_headless,
                "Techcombank headless login requires login_id and password in config.yml"
            );
            tracing::info!(
                "Complete Techcombank login in the opened Chromium window, then approve in Techcombank Mobile..."
            );
            return Ok(false);
        }
        tab.fill(USER, user).await?;
        tab.fill("#password, input[name=password]", cx.config.password())
            .await?;
        tab.eval("window.__mypayForm = true").await?;
        tab.click("#kc-login, input[name=login]").await?;
        // The old page may still show an earlier refusal; reading it would send the password again.
        let _ = wait(Duration::from_secs(15), "the page after login", async {
            let loaded = "!window.__mypayForm && document.readyState !== 'loading'";
            while !self.has_token(tab).await && !tab.eval(loaded).await.is_ok_and(|loaded| loaded == true) {
                sleep(Duration::from_millis(100)).await;
            }
            Ok(())
        })
        .await;
        tracing::info!("TechcombankService submitted login, approve the request in Techcombank Mobile...");
        Ok(true)
    }

    async fn fetch(&self, tab: &Tab, path: &str) -> Result<Value> {
        let js = format!(
            r#"(async()=>{{
            if(location.origin !== {}) return {{status:0}};
            const token = sessionStorage.getItem('access_token');
            if (!token) return {{status:0}};
            const response = await fetch({}, {{credentials:'include',headers:{{Accept:'application/json',Authorization:'Bearer '+token}}}});
            return {{status:response.status,token,data:response.ok ? await response.json() : null}};
        }})()"#,
            json!(self.base),
            json!(path)
        );
        wait(Duration::from_secs(30), "API Techcombank", tab.eval(&js)).await
    }

    async fn read(&mut self, tab: &Tab, cx: &GateContext) -> Result<Vec<Payment>> {
        if !self.has_token(tab).await {
            self.dashboard(tab, cx, false).await?;
        }
        let now = vn_now();
        let from = now - Days::new(cx.config.get_transaction_day_limit.into());
        let path = format!("/api/transaction-manager/client-api/v3/transactions?bookingDateGreaterThan={}&bookingDateLessThan={}&from=0&size={}&orderBy=bookingDate&direction=DESC",from.date_naive(),now.date_naive(),cx.config.get_transaction_count_limit);
        let (mut accounts, mut transactions) =
            tokio::try_join!(self.fetch(tab, ARRANGEMENTS), self.fetch(tab, &path))?;
        let refused = [&accounts, &transactions]
            .iter()
            .find(|answer| answer["status"] == 401)
            .map(|answer| js_string(&answer["token"]));
        if refused.is_some() {
            self.ended = refused;
            // The page may have renewed it meanwhile.
            if !self.has_token(tab).await {
                let refreshed = self.dashboard(tab, cx, true).await;
                if refreshed.is_err() && !tab.visible(USER).await {
                    // No login page either, so perhaps the bank only had a bad moment.
                    self.ended = None;
                }
                refreshed?;
            }
            if accounts["status"] == 401 {
                accounts = self.fetch(tab, ARRANGEMENTS).await?;
            }
            if transactions["status"] == 401 {
                transactions = self.fetch(tab, &path).await?;
            }
        }
        Ok(map_transactions(
            rows(&transactions)?,
            rows(&accounts)?,
            &cx.config.account,
        ))
    }
}

fn rows(result: &Value) -> Result<&[Value]> {
    let status = result["status"].as_u64().unwrap_or_default();
    ensure!((200..300).contains(&status), "Techcombank API failed ({status})");
    result["data"]
        .as_array()
        .map(Vec::as_slice)
        .context("Techcombank API response is invalid")
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}
fn transaction_date(tx: &Value, now: DateTime<FixedOffset>) -> Option<DateTime<Utc>> {
    bank_date([&tx["creationTime"], &tx["valueDate"], &tx["bookingDate"]], now)
}
fn map_transactions(transactions: &[Value], arrangements: &[Value], account: &str) -> Vec<Payment> {
    let accounts: HashMap<_, _> = arrangements
        .iter()
        .filter_map(|a| {
            Some((
                text(&a["id"])?,
                text(&a["BBAN"])
                    .or_else(|| text(&a["number"]))
                    .or_else(|| text(&a["additions"]["creditAcctNo"]))?,
            ))
        })
        .collect();
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let expected = digits(account);
    let now = vn_now();
    transactions
        .iter()
        .filter_map(|tx| {
            if tx["creditDebitIndicator"] != "CRDT" && tx["type"] != "CRDT" && tx["category"] != "Income" {
                return None;
            }
            let receiver = text(&tx["additions"]["creditAcctNo"])
                .or_else(|| accounts.get(text(&tx["arrangementId"])?).copied())?;
            if expected.is_empty() || digits(receiver) != expected {
                return None;
            }
            let info = text(&tx["additions"]["additionalInfo"])
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_default();
            let reference = text(&tx["reference"]);
            let amount = &tx["transactionAmountCurrency"]["amount"];
            let content = [text(&tx["description"]), text(&info["PAY.DETAILS"]), reference]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            let id = match (text(&tx["id"]).or(reference), js_string(&tx["id"])) {
                (Some(id), _) => id.to_owned(),
                (None, number) if !number.is_empty() => number,
                // Has to be the same at the next scan.
                _ => sha256(&format!(
                    "{}|{}|{}|{amount}|{content}",
                    tx["creationTime"], tx["valueDate"], tx["bookingDate"]
                )),
            };
            Some(Payment {
                transaction_id: format!("techcombank-{id}"),
                amount: if amount.is_null() || amount == "" {
                    0
                } else {
                    integer(amount)?
                },
                content,
                date: transaction_date(tx, now)?,
                gate: GateType::Techcombank,
                account_receiver: account.into(),
            })
        })
        .collect()
}

#[async_trait]
impl Bank for Techcombank {
    async fn prepare(&mut self, cx: &GateContext) -> Result<()> {
        let tab = self.take_tab(cx).await?;
        let result = match self.has_token(&tab).await {
            true => Ok(()),
            false => self.dashboard(&tab, cx, false).await,
        };
        self.tab = Some(tab);
        result
    }
    async fn history(&mut self, cx: &GateContext) -> Result<Vec<Payment>> {
        let result = async {
            let tab = self.take_tab(cx).await?;
            let result = self.read(&tab, cx).await;
            self.tab = Some(tab);
            result
        }
        .await;
        result.map_err(|error| {
            tracing::error!("TechcombankService transaction history failed: {error:#}");
            if error.is::<LoginRefused>() {
                return error;
            }
            anyhow!("Error while fetching Techcombank transaction history")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::tests::{context, serve};
    use axum::{
        http::{HeaderMap, StatusCode},
        response::Html,
        routing::get,
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc,
    };

    #[test]
    fn incoming_transfers_only() {
        let tx = json!({"id":"tx-1","arrangementId":"arrangement-1","reference":"FT26164940582071\\BNK","description":"NGUYEN VAN A CHUYEN KHOAN PAYABC123","creditDebitIndicator":"CRDT","transactionAmountCurrency":{"amount":"11568","currencyCode":"VND"},"creationTime":"2026-06-13T16:18:32+07:00","additions":{"additionalInfo":"{\"PAY.DETAILS\":\"NGUYEN VAN A CHUYEN KHOAN PAYABC123\"}"}});
        let accounts = [
            json!({"id":"arrangement-1","BBAN":"1234567890"}),
            json!({"id":"arrangement-2","BBAN":"9988776655"}),
        ];
        let mut debit = tx.clone();
        debit["creditDebitIndicator"] = json!("DBIT");
        let mut other = tx.clone();
        other["arrangementId"] = json!("arrangement-2");
        assert_eq!(map_transactions(&[tx,debit,other,json!({})],&accounts,"1234567890"),vec![Payment {
            transaction_id:"techcombank-tx-1".into(),amount:11568,content:"NGUYEN VAN A CHUYEN KHOAN PAYABC123 NGUYEN VAN A CHUYEN KHOAN PAYABC123 FT26164940582071\\BNK".into(),date:"2026-06-13T09:18:32Z".parse().unwrap(),account_receiver:"1234567890".into(),gate:GateType::Techcombank,
        }]);
    }

    #[test]
    fn maps_like_node() {
        let recorded: Value =
            serde_json::from_str(include_str!("../../tests/golden/techcombank.json")).unwrap();
        for case in recorded.as_array().unwrap() {
            let list = |key: &str| case[key].as_array().unwrap().clone();
            let account = case["config"]["account"].as_str().unwrap();
            let found = map_transactions(&list("transactions"), &list("arrangements"), account);
            assert_eq!(serde_json::to_value(found).unwrap(), case["payments"]);
        }
    }

    #[test]
    fn date_fallbacks() {
        let now = "2026-06-13T17:20:00+07:00".parse().unwrap();
        let date = |tx: Value| transaction_date(&tx, now).map(|date| date.to_rfc3339());
        for tx in [
            json!({"bookingDate":"2026-06-13"}),
            json!({"creationTime":"invalid","valueDate":"","bookingDate":"2026-06-13"}),
        ] {
            assert_eq!(date(tx).unwrap(), "2026-06-13T10:20:00+00:00");
        }
        assert_eq!(date(json!({"creationTime":"invalid"})), None);
        assert_eq!(
            date(json!({"valueDate":"2026-06-10","bookingDate":"2026-06-13"})).unwrap(),
            "2026-06-09T17:00:00+00:00"
        );
        assert_eq!(
            date(json!({"creationTime":"2026-06-13T03:15:00.123"})).unwrap(),
            "2026-06-12T20:15:00.123+00:00"
        );
    }

    #[test]
    fn a_row_without_an_id_keeps_the_same_one() {
        let accounts = [json!({"id":"a","BBAN":"123"})];
        let row = |id: Value, amount: u32| json!({"id":id,"type":"CRDT","arrangementId":"a","description":"DH1","creationTime":"2026-06-13T03:15:00","transactionAmountCurrency":{"amount":amount}});
        let ids = |rows: &[Value]| {
            map_transactions(rows, &accounts, "123")
                .into_iter()
                .map(|payment| payment.transaction_id)
                .collect::<Vec<_>>()
        };
        let rows = [
            row(json!(null), 1000),
            row(json!(null), 2000),
            row(json!(77), 1000),
        ];
        let first = ids(&rows);
        assert_eq!(first, ids(&rows));
        assert_ne!(first[0], first[1]);
        assert_eq!(first[2], "techcombank-77");
    }

    const LOGIN: &str = r#"<input name=username oninput='window.user=this.value'><input type=password name=password oninput='window.pass=this.value'>
      <button id=kc-login onclick="if(window.user==='user' && window.pass==='pass' && navigator.userAgent==='test UA') setTimeout(()=>sessionStorage.access_token='one',80)">login</button>
"#;

    #[tokio::test]
    async fn logs_in_once_and_keeps_the_page_open() -> Result<()> {
        let (mut cx, _dir) = context(GateType::Techcombank);
        cx.config.user_agent = Some(" test UA ".into());
        let accounts = Arc::new(AtomicUsize::new(0));
        let count = accounts.clone();
        let pages = Arc::new(AtomicUsize::new(0));
        let page_count = pages.clone();
        let mut bank = Techcombank::new();
        bank.base = serve(Router::new().route("/dashboard",get(move || async move {
            match page_count.fetch_add(1,SeqCst) {
                // The page renews its session a moment after it is there.
                1 => Html("<script>setTimeout(()=>sessionStorage.access_token='two',400)</script>"),
                2 => Html("<input name=username>"),
                _ => Html(LOGIN),
            }
        })).route("/api/arrangement-manager/client-api/v2/productsummary/context/arrangements",get(move |headers:HeaderMap|async move {
            count.fetch_add(1,SeqCst);
            assert!(["Bearer one","Bearer two","Bearer old"].contains(&headers["authorization"].to_str().unwrap()));
            Json(json!([{"id":"a","number":"123-456789"}]))
        })).route("/api/transaction-manager/client-api/v3/transactions",get(|headers:HeaderMap|async move {
            assert_eq!(headers["accept"],"application/json");
            if headers["authorization"]!="Bearer two" {return (StatusCode::UNAUTHORIZED,Json(json!(null)));}
            (StatusCode::OK,Json(json!([{"type":"CRDT","reference":"r","transactionAmountCurrency":{"amount":"1500.00"},"arrangementId":"a","creationTime":"2026-06-13T03:15:00","additions":{"additionalInfo":"bad"}}])))
        }))).await;
        bank.prepare(&cx).await?;
        let tx = bank.history(&cx).await?;
        assert_eq!(tx.len(), 1);
        assert_eq!(tx[0].transaction_id, "techcombank-r");
        assert_eq!(tx[0].amount, 1500);
        assert_eq!(pages.load(SeqCst), 2);
        assert_eq!(accounts.load(SeqCst), 1);
        assert_eq!(bank.history(&cx).await?.len(), 1);
        assert_eq!(pages.load(SeqCst), 2);
        assert_eq!(accounts.load(SeqCst), 2);

        // The page renewed the session while the bank refused the token before: no new page.
        let tab = bank.tab.take().unwrap();
        bank.ended = None;
        let renew = "sessionStorage.access_token='old'; const plain = window.fetch;
            window.fetch = (path, options) => {
                if (path.includes('/transactions')) sessionStorage.access_token='two';
                return plain(path, options);
            }; true";
        tab.eval(renew).await?;
        assert_eq!(bank.read(&tab, &cx).await?.len(), 1);
        assert_eq!(bank.ended.as_deref(), Some("old"));
        assert_eq!(pages.load(SeqCst), 2);

        // Only the next scan logs in when the page asks for the password again, although the page
        // still has the token that ended.
        tab.eval("sessionStorage.access_token='old'").await?;
        let error = bank.dashboard(&tab, &cx, true).await.unwrap_err();
        assert_eq!(error.to_string(), "The Techcombank session has ended");
        assert!(!bank.has_token(&tab).await);
        bank.tab = Some(tab);
        bank.prepare(&cx).await?;
        assert_eq!(pages.load(SeqCst), 4);
        Ok(())
    }

    #[tokio::test]
    async fn headless_needs_credentials_and_approval() {
        let (mut cx, _dir) = context(GateType::Techcombank);
        let mut bank = Techcombank::new();
        bank.base = serve(Router::new().route("/dashboard", get(|| async { Html(LOGIN) }))).await;
        cx.config.password = None;
        assert!(bank
            .prepare(&cx)
            .await
            .unwrap_err()
            .to_string()
            .contains("headless login requires"));
        cx.config.password = Some("pass".into());
        Arc::make_mut(&mut cx.settings).techcombank_login_timeout = Duration::from_millis(600);
        assert!(bank
            .prepare(&cx)
            .await
            .unwrap_err()
            .to_string()
            .contains("Techcombank Mobile approval"));
    }

    #[tokio::test]
    async fn a_refused_login_is_told_apart() {
        let (cx, _dir) = context(GateType::Techcombank);
        // The page after the login shows the form again, with the reason.
        const PAGE: &str = "<div></div><input name=username><input type=password name=password>
            <button id=kc-login onclick=\"sessionStorage.sent=1; location.reload()\">login</button>
            <script>if (sessionStorage.sent) document.querySelector('div').textContent = 'Tên đăng nhập hoặc mật khẩu không đúng'</script>";
        let mut bank = Techcombank::new();
        bank.base = serve(Router::new().route("/dashboard", get(|| async { Html(PAGE) }))).await;
        let error = bank.prepare(&cx).await.unwrap_err();
        assert!(error.is::<LoginRefused>(), "{error:#}");

        // The owner, who types it in the window, may try again there.
        let (mut cx, _dir) = context(GateType::Techcombank);
        let tab = Tab::open(&cx).await.unwrap();
        cx.config.password = None;
        let settings = Arc::make_mut(&mut cx.settings);
        settings.techcombank_headless = false;
        settings.techcombank_login_timeout = Duration::from_secs(1);
        tab.goto(&format!("{}/dashboard", bank.base), 5).await.unwrap();
        tab.eval("sessionStorage.sent=1").await.unwrap();
        bank.tab = Some(tab);
        let error = bank.prepare(&cx).await.unwrap_err();
        assert!(!error.is::<LoginRefused>(), "{error:#}");
    }
}
