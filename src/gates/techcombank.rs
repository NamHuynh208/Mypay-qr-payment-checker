use super::{refused, Bank, GateContext, LoginRefused};
use crate::{
    browser::{line_with, wait, Tab},
    types::{bank_date, integer, vn_now, GateType, Payment},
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
}

impl Techcombank {
    pub fn new() -> Self {
        Self {
            base: "https://onlinebanking.techcombank.com.vn".into(),
            tab: None,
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

    async fn has_token(&self, tab: &Tab) -> bool {
        let js = format!(
            "location.origin === {} && !!sessionStorage.getItem('access_token')",
            json!(self.base)
        );
        matches!(tab.eval(&js).await, Ok(Value::Bool(true)))
    }

    /// Loads the dashboard and waits for a session. `refresh` never types the password again.
    async fn dashboard(&self, tab: &Tab, cx: &GateContext, refresh: bool) -> Result<()> {
        tab.goto(&format!("{}/dashboard", self.base), if refresh { 60 } else { 45 })
            .await?;
        let mut submitted = refresh;
        wait(
            cx.settings.techcombank_login_timeout,
            "Techcombank Mobile approval or browser session token",
            async {
                while !self.has_token(tab).await {
                    if !submitted && tab.visible(USER).await {
                        submitted = true;
                        self.submit(tab, cx).await?;
                    }
                    if !refresh {
                        let text = tab.text().await.unwrap_or_default();
                        if let Some(reason) = line_with(&text, &REFUSED) {
                            return Err(refused(format!("Techcombank login failed: {reason}")));
                        }
                    }
                    sleep(Duration::from_millis(250)).await;
                }
                Ok(())
            },
        )
        .await
    }

    async fn submit(&self, tab: &Tab, cx: &GateContext) -> Result<()> {
        let user = cx.config.login_id().trim();
        if user.is_empty() || cx.config.password().is_empty() {
            ensure!(
                !cx.settings.techcombank_headless,
                "Techcombank headless login requires login_id and password in config.yml"
            );
            tracing::info!(
                "Complete Techcombank login in the opened Chromium window, then approve in Techcombank Mobile..."
            );
            return Ok(());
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
        Ok(())
    }

    async fn fetch(&self, tab: &Tab, path: &str) -> Result<Value> {
        let js = format!(
            r#"(async()=>{{
            if(location.origin !== {}) return {{status:0}};
            const token = sessionStorage.getItem('access_token');
            if (!token) return {{status:0}};
            const response = await fetch({}, {{credentials:'include',headers:{{Accept:'application/json',Authorization:'Bearer '+token}}}});
            return {{status:response.status,data:response.ok ? await response.json() : null}};
        }})()"#,
            json!(self.base),
            json!(path)
        );
        wait(Duration::from_secs(30), "API Techcombank", tab.eval(&js)).await
    }

    async fn read(&self, tab: &Tab, cx: &GateContext) -> Result<Vec<Payment>> {
        if !self.has_token(tab).await {
            self.dashboard(tab, cx, false).await?;
        }
        let now = vn_now();
        let from = now - Days::new(cx.config.get_transaction_day_limit.into());
        let path = format!("/api/transaction-manager/client-api/v3/transactions?bookingDateGreaterThan={}&bookingDateLessThan={}&from=0&size={}&orderBy=bookingDate&direction=DESC",from.date_naive(),now.date_naive(),cx.config.get_transaction_count_limit);
        let (mut accounts, mut transactions) =
            tokio::try_join!(self.fetch(tab, ARRANGEMENTS), self.fetch(tab, &path))?;
        if accounts["status"] == 401 || transactions["status"] == 401 {
            self.dashboard(tab, cx, true).await?;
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
fn transaction_date(tx: &Value, now: DateTime<FixedOffset>) -> DateTime<Utc> {
    let raw = ["creationTime", "valueDate", "bookingDate"]
        .iter()
        .find_map(|key| text(&tx[*key]));
    bank_date(raw, now)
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
            let id = text(&tx["id"])
                .or(reference)
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
            let amount = &tx["transactionAmountCurrency"]["amount"];
            Some(Payment {
                transaction_id: format!("techcombank-{id}"),
                amount: if amount.is_null() || amount == "" {
                    0
                } else {
                    integer(amount)?
                },
                content: [text(&tx["description"]), text(&info["PAY.DETAILS"]), reference]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" "),
                date: transaction_date(tx, now),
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
        for tx in [
            json!({"bookingDate":"2026-06-13"}),
            json!({"creationTime":"invalid"}),
            json!({}),
        ] {
            assert_eq!(transaction_date(&tx, now), now.to_utc());
        }
        assert_eq!(
            transaction_date(&json!({"valueDate":"2026-06-10","bookingDate":"2026-06-13"}), now).to_rfc3339(),
            "2026-06-09T17:00:00+00:00"
        );
        assert_eq!(
            transaction_date(&json!({"creationTime":"2026-06-13T03:15:00.123"}), now).to_rfc3339(),
            "2026-06-12T20:15:00.123+00:00"
        );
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
            if page_count.fetch_add(1,SeqCst)==0 {Html(LOGIN)} else {Html("<script>sessionStorage.access_token='two'</script>")}
        })).route("/api/arrangement-manager/client-api/v2/productsummary/context/arrangements",get(move |headers:HeaderMap|async move {
            count.fetch_add(1,SeqCst);
            assert!(["Bearer one","Bearer two"].contains(&headers["authorization"].to_str().unwrap()));
            Json(json!([{"id":"a","number":"123-456789"}]))
        })).route("/api/transaction-manager/client-api/v3/transactions",get(|headers:HeaderMap|async move {
            assert_eq!(headers["accept"],"application/json");
            if headers["authorization"]!="Bearer two" {return (StatusCode::UNAUTHORIZED,Json(json!(null)));}
            (StatusCode::OK,Json(json!([{"type":"CRDT","reference":"r","transactionAmountCurrency":{"amount":"1500.00"},"arrangementId":"a","additions":{"additionalInfo":"bad"}}])))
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
}
