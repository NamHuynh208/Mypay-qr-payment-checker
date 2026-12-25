use super::exchange::ExchangeRate;
use super::{Bank, GateContext};
use crate::http::{self, header};
use crate::types::{self, GateType, Payment};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;

const API_BASE_URL: &str = "https://api.trongrid.io";
const TETHER_USD_CONTRACT_ADDRESS: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";
const MS_PER_DAY: i64 = 86_400_000;

pub struct TronUsdt {
    base_url: String,
    exchange: ExchangeRate,
}

impl TronUsdt {
    pub fn new() -> Self {
        Self {
            base_url: API_BASE_URL.to_string(),
            exchange: ExchangeRate::new(),
        }
    }

    #[cfg(test)]
    fn with_urls(base_url: String, exchange_url: String) -> Self {
        Self {
            base_url,
            exchange: ExchangeRate::with_url(exchange_url),
        }
    }

    async fn fetch(&mut self, cx: &GateContext) -> Result<Vec<Payment>> {
        self.exchange.update().await?;
        let account = utf8_percent_encode(&cx.config.account, NON_ALPHANUMERIC);
        let url = format!("{}/v1/accounts/{account}/transactions/trc20", self.base_url);
        let response = http::client(cx.proxy.as_ref())?
            .get(url)
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .send()
            .await
            .map_err(|error| error.without_uri())?;

        let payload: Value = http::check_status(response)?
            .json()
            .await
            .map_err(|error| error.without_uri())?;
        if payload.get("success") == Some(&Value::Bool(false)) {
            bail!("API returned success=false");
        }
        let rows = payload
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("missing data array"))?;

        Ok(map_transactions(
            rows,
            &cx.config.account,
            i64::from(cx.config.get_transaction_day_limit),
            &self.exchange,
            Utc::now().timestamp_millis(),
        ))
    }
}

#[async_trait]
impl Bank for TronUsdt {
    async fn history(&mut self, cx: &GateContext) -> Result<Vec<Payment>> {
        match self.fetch(cx).await {
            Ok(payments) => Ok(payments),
            Err(error) => {
                tracing::error!("Error while fetching transaction history: {error}");
                bail!("Error while fetching transaction history")
            }
        }
    }
}

// Parse big integer strings as f64 so large token values do not overflow u64 and match JS math.
pub(crate) fn value_to_usdt(value: &str, decimals: u32) -> Option<f64> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let raw: f64 = trimmed.parse().ok()?;
    let scale = 10_f64.powi(i32::try_from(decimals).ok()?);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let usdt = raw / scale;
    usdt.is_finite().then_some(usdt)
}

fn map_transactions(
    rows: &[Value],
    account: &str,
    day_limit: i64,
    exchange: &ExchangeRate,
    now_ms: i64,
) -> Vec<Payment> {
    rows.iter()
        .filter_map(|item| {
            let tx = item.as_object()?;
            let token_info = tx.get("token_info").and_then(Value::as_object)?;
            if token_info.get("symbol").and_then(Value::as_str) != Some("USDT") {
                return None;
            }
            if token_info.get("address").and_then(Value::as_str) != Some(TETHER_USD_CONTRACT_ADDRESS) {
                return None;
            }
            if tx.get("to").and_then(Value::as_str) != Some(account) {
                return None;
            }
            let ts = tx.get("block_timestamp").and_then(types::integer)?;
            if now_ms.saturating_sub(ts) / MS_PER_DAY > day_limit {
                return None;
            }
            let date = DateTime::<Utc>::from_timestamp_millis(ts)?;
            let tx_id = tx
                .get("transaction_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?;
            let decimals = u32::try_from(token_info.get("decimals").and_then(types::integer)?).ok()?;
            let value = tx.get("value").and_then(Value::as_str)?;
            let usdt = value_to_usdt(value, decimals)?;
            let vnd = exchange.usdt_to_vnd(usdt).ok()?;
            let from = tx.get("from").and_then(Value::as_str).unwrap_or("");
            Some(Payment {
                transaction_id: tx_id.to_string(),
                content: format!("Received {usdt} usdt ({vnd} vnd) from {from}"),
                amount: vnd,
                date,
                gate: GateType::TronUsdtBlockchain,
                account_receiver: account.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn behaves_like_node() {
        crate::gates::golden::replay("usdt_tron", None, |base, _| {
            Box::new(TronUsdt::with_urls(
                base.clone(),
                format!("{base}/bapi/c2c/v2/friendly/c2c/adv/search"),
            ))
        })
        .await;
    }

    use super::*;
    use crate::captcha::CaptchaSolver;
    use crate::gates::config::GateConfig;
    use crate::settings::Settings;
    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    struct NoCaptcha;
    #[async_trait]
    impl CaptchaSolver for NoCaptcha {
        async fn solve(&self, _: &str) -> Result<String> {
            bail!("no captcha")
        }
    }

    const WALLET: &str = "TReceiverWallet1234567890";

    fn test_cx() -> GateContext {
        let mut config = GateConfig::for_test(GateType::TronUsdtBlockchain);
        config.account = WALLET.into();
        config.login_id = None;
        config.password = None;
        config.device_id = None;
        config.get_transaction_day_limit = 7;
        GateContext {
            config,
            settings: Arc::new(Settings::for_embedding("config.yml".into())),
            captcha: Arc::new(NoCaptcha),
            proxy: None,
        }
    }

    async fn spawn_server(
        tron_resp: (axum::http::StatusCode, Value),
        rate_resp: (axum::http::StatusCode, Value),
    ) -> (String, String, Arc<Mutex<Vec<String>>>) {
        let seen_paths = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/v1/accounts/{account}/transactions/trc20",
                get(
                    |State((tron_resp, seen_paths)): State<(
                        (axum::http::StatusCode, Value),
                        Arc<Mutex<Vec<String>>>,
                    )>,
                     uri: axum::http::Uri| async move {
                        seen_paths.lock().unwrap().push(uri.path().to_string());
                        (tron_resp.0, Json(tron_resp.1))
                    },
                ),
            )
            .with_state((tron_resp, seen_paths.clone()))
            .route(
                "/bapi/c2c/v2/friendly/c2c/adv/search",
                post(move || {
                    let rate_resp = rate_resp.clone();
                    async move { (rate_resp.0, Json(rate_resp.1)) }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (
            format!("http://{addr}"),
            format!("http://{addr}/bapi/c2c/v2/friendly/c2c/adv/search"),
            seen_paths,
        )
    }

    fn p2p_rate(price: &str) -> Value {
        json!({
            "data": [{ "adv": { "asset": "USDT", "fiatUnit": "VND", "price": price } }]
        })
    }

    fn tron_tx(id: &str, to: &str, value: &str, decimals: u32, ts: i64) -> Value {
        json!({
            "transaction_id": id,
            "token_info": {
                "symbol": "USDT",
                "address": TETHER_USD_CONTRACT_ADDRESS,
                "decimals": decimals,
                "name": "Tether USD"
            },
            "block_timestamp": ts,
            "from": "TSenderWallet",
            "to": to,
            "type": "Transfer",
            "value": value
        })
    }

    #[test]
    fn converts_big_integer_text_without_losing_cents_or_matching_js_differently() {
        let usdt = value_to_usdt("38845405000000000000", 18).unwrap();
        // The same rounding as JavaScript.
        assert_eq!(usdt, 38.84540499999999);
        let big = value_to_usdt("1234567890123456789012345", 18).unwrap();
        assert_eq!(big, "1234567890123456789012345".parse::<f64>().unwrap() / 1e18);
        assert!(big > 1_234_567.89 && big < 1_234_567.90);
        assert!(value_to_usdt("", 6).is_none());
        assert!(value_to_usdt("-100", 6).is_none());
        assert!(value_to_usdt("100", 999).is_none());
        assert!(value_to_usdt("abc", 6).is_none());
    }

    #[tokio::test]
    async fn filters_inbound_usdt_and_computes_vnd_content_and_id() {
        let now_ms = Utc::now().timestamp_millis();
        let old_ms = now_ms - 8 * MS_PER_DAY;
        let data = json!({
            "success": true,
            "data": [
                tron_tx("tx-in", WALLET, "38845405", 6, now_ms - 1000),
                // Outgoing transfer ignored
                tron_tx("tx-out", "TOtherWallet", "5000000", 6, now_ms - 1000),
                // Case mismatch ignored (Tron base58 is case-sensitive)
                tron_tx("tx-case", &WALLET.to_lowercase(), "5000000", 6, now_ms - 1000),
                // Older than day limit ignored
                tron_tx("tx-old", WALLET, "5000000", 6, old_ms),
                // Wrong contract or symbol ignored
                {
                    "transaction_id": "tx-fake-contract",
                    "token_info": { "symbol": "USDT", "address": "TFake", "decimals": 6 },
                    "block_timestamp": now_ms,
                    "from": "TSender",
                    "to": WALLET,
                    "value": "5000000"
                },
                {
                    "transaction_id": "tx-fake-symbol",
                    "token_info": { "symbol": "USDC", "address": TETHER_USD_CONTRACT_ADDRESS, "decimals": 6 },
                    "block_timestamp": now_ms,
                    "from": "TSender",
                    "to": WALLET,
                    "value": "5000000"
                },
                // Malformed rows ignored
                null,
                { "transaction_id": "", "token_info": { "symbol": "USDT", "address": TETHER_USD_CONTRACT_ADDRESS, "decimals": 6 }, "block_timestamp": now_ms, "to": WALLET, "value": "1000000" },
                tron_tx("tx-bad-val", WALLET, "not-a-number", 6, now_ms)
            ]
        });

        let (base_url, exchange_url, seen_paths) = spawn_server(
            (axum::http::StatusCode::OK, data),
            (axum::http::StatusCode::OK, p2p_rate("25100")),
        )
        .await;

        let mut gate = TronUsdt::with_urls(base_url, exchange_url);
        let payments = gate.history(&test_cx()).await.unwrap();
        assert_eq!(payments.len(), 1);
        assert_eq!(payments[0].transaction_id, "tx-in");
        assert_eq!(payments[0].amount, (38.845405_f64 * 25_100.0).floor() as i64);
        assert_eq!(
            payments[0].content,
            format!(
                "Received 38.845405 usdt ({} vnd) from TSenderWallet",
                payments[0].amount
            )
        );
        assert_eq!(payments[0].gate, GateType::TronUsdtBlockchain);
        assert_eq!(payments[0].account_receiver, WALLET);
        assert_eq!(
            seen_paths.lock().unwrap().as_slice(),
            &[format!("/v1/accounts/{WALLET}/transactions/trc20")]
        );
    }

    #[tokio::test]
    async fn handles_empty_list_and_error_payloads() {
        let (base_url, exchange_url, _) = spawn_server(
            (axum::http::StatusCode::OK, json!({ "success": true, "data": [] })),
            (axum::http::StatusCode::OK, p2p_rate("25000")),
        )
        .await;
        let mut gate = TronUsdt::with_urls(base_url, exchange_url);
        assert!(gate.history(&test_cx()).await.unwrap().is_empty());

        let (base_url, exchange_url, _) = spawn_server(
            (
                axum::http::StatusCode::OK,
                json!({ "success": false, "error": "rate limit" }),
            ),
            (axum::http::StatusCode::OK, p2p_rate("25000")),
        )
        .await;
        let mut gate = TronUsdt::with_urls(base_url, exchange_url);
        assert_eq!(
            gate.history(&test_cx()).await.unwrap_err().to_string(),
            "Error while fetching transaction history"
        );

        let (base_url, exchange_url, _) = spawn_server(
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "boom" }),
            ),
            (axum::http::StatusCode::OK, p2p_rate("25000")),
        )
        .await;
        let mut gate = TronUsdt::with_urls(base_url, exchange_url);
        assert_eq!(
            gate.history(&test_cx()).await.unwrap_err().to_string(),
            "Error while fetching transaction history"
        );
    }
}
