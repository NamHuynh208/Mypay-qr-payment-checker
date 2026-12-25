use super::exchange::ExchangeRate;
use super::{Bank, GateContext};
use crate::http::{self, header};
use crate::types::{self, GateType, Payment};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;

const API_BASE_URL: &str = "https://api.etherscan.io";
const TETHER_USD_CONTRACT_ADDRESS: &str = "0x55d398326f99059ff775485246999027b3197955";
const MS_PER_DAY: i64 = 86_400_000;

pub struct Bep20Usdt {
    base_url: String,
    exchange: ExchangeRate,
}

impl Bep20Usdt {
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
        let offset = cx.config.get_transaction_count_limit.to_string();
        let response = http::client(cx.proxy.as_ref())?
            .get(format!("{}/v2/api", self.base_url))
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .query(&[
                ("chainid", "56"),
                ("module", "account"),
                ("action", "tokentx"),
                ("address", cx.config.account.as_str()),
                ("sort", "desc"),
                ("apikey", cx.config.password()),
                ("page", "1"),
                ("offset", offset.as_str()),
            ])
            .send()
            .await
            // The URL contains the API key, so strip it from any error.
            .map_err(|error| error.without_uri())?;

        let payload: Value = http::check_status(response)?
            .json()
            .await
            .map_err(|error| error.without_uri())?;
        if payload.get("status").and_then(Value::as_str) == Some("0")
            && payload.get("message").and_then(Value::as_str) == Some("NOTOK")
        {
            bail!("API returned NOTOK");
        }
        let rows = payload
            .get("result")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("invalid result array"))?;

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
impl Bank for Bep20Usdt {
    async fn history(&mut self, cx: &GateContext) -> Result<Vec<Payment>> {
        match self.fetch(cx).await {
            Ok(payments) => Ok(payments),
            Err(error) => {
                tracing::error!("Error while fetching BEP20 transaction history: {error}");
                bail!("Error while fetching BEP20 transaction history")
            }
        }
    }
}

fn value_to_usdt(value: &str, decimals: u32) -> Option<f64> {
    let raw = super::usdt_tron::value_to_usdt(value, decimals)?;
    let factor = 10_f64.powi(10);
    let rounded = (raw * factor).round() / factor;
    rounded.is_finite().then_some(rounded)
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
            if tx.get("contractAddress").and_then(Value::as_str) != Some(TETHER_USD_CONTRACT_ADDRESS) {
                return None;
            }
            if !tx
                .get("to")
                .and_then(Value::as_str)
                .is_some_and(|to| to.eq_ignore_ascii_case(account))
            {
                return None;
            }
            let ts_secs = tx.get("timeStamp").and_then(types::integer)?;
            let ts_ms = ts_secs.checked_mul(1000)?;
            if now_ms.saturating_sub(ts_ms) / MS_PER_DAY > day_limit {
                return None;
            }
            let date = DateTime::<Utc>::from_timestamp_millis(ts_ms)?;
            let hash = tx
                .get("hash")
                .and_then(Value::as_str)
                .filter(|hash| !hash.is_empty())?;
            let decimals = u32::try_from(tx.get("tokenDecimal").and_then(types::integer)?).ok()?;
            let value = tx.get("value").and_then(Value::as_str)?;
            let usdt = value_to_usdt(value, decimals)?;
            let vnd = exchange.usdt_to_vnd(usdt).ok()?;
            let from = tx.get("from").and_then(Value::as_str).unwrap_or("");
            Some(Payment {
                transaction_id: hash.to_string(),
                content: format!("Received {usdt} usdt ({vnd} vnd) from {from}"),
                amount: vnd,
                date,
                gate: GateType::Bep20UsdtBlockchain,
                account_receiver: account.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn behaves_like_node() {
        crate::gates::golden::replay("usdt_bep20", None, |base, _| {
            Box::new(Bep20Usdt::with_urls(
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
    use axum::extract::{Query, State};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    struct NoCaptcha;
    #[async_trait]
    impl CaptchaSolver for NoCaptcha {
        async fn solve(&self, _: &str) -> Result<String> {
            bail!("no captcha")
        }
    }

    const WALLET: &str = "0xAbCdEf0123456789";
    const API_KEY: &str = "SECRET_BSC_API_KEY_987654";

    fn test_cx() -> GateContext {
        let mut config = GateConfig::for_test(GateType::Bep20UsdtBlockchain);
        config.account = WALLET.into();
        config.login_id = None;
        config.password = Some(API_KEY.into());
        config.device_id = None;
        config.get_transaction_day_limit = 7;
        config.get_transaction_count_limit = 50;
        GateContext {
            config,
            settings: Arc::new(Settings::for_embedding("config.yml".into())),
            captcha: Arc::new(NoCaptcha),
            proxy: None,
        }
    }

    async fn spawn_server(
        bsc_resp: (axum::http::StatusCode, Value),
        rate_resp: (axum::http::StatusCode, Value),
    ) -> (String, String, Arc<Mutex<Vec<HashMap<String, String>>>>) {
        let seen_query = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/v2/api",
                get(
                    |State((bsc_resp, seen_query)): State<(
                        (axum::http::StatusCode, Value),
                        Arc<Mutex<Vec<HashMap<String, String>>>>,
                    )>,
                     Query(params): Query<HashMap<String, String>>| async move {
                        seen_query.lock().unwrap().push(params);
                        (bsc_resp.0, Json(bsc_resp.1))
                    },
                ),
            )
            .with_state((bsc_resp, seen_query.clone()))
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
            seen_query,
        )
    }

    fn p2p_rate(price: &str) -> Value {
        json!({
            "data": [{ "adv": { "asset": "USDT", "fiatUnit": "VND", "price": price } }]
        })
    }

    fn bsc_tx(hash: &str, to: &str, value: &str, decimals: Value, ts_secs: i64) -> Value {
        json!({
            "hash": hash,
            "timeStamp": ts_secs.to_string(),
            "from": "0xSender",
            "to": to,
            "value": value,
            "tokenName": "Tether USD",
            "tokenSymbol": "USDT",
            "tokenDecimal": decimals,
            "contractAddress": TETHER_USD_CONTRACT_ADDRESS
        })
    }

    #[test]
    fn rounds_bep20_usdt_to_ten_decimals_like_old() {
        assert_eq!(value_to_usdt("38845405000000000000", 18), Some(38.845405));
        assert_eq!(value_to_usdt("1000000000000000000", 18), Some(1.0));
        assert!(value_to_usdt("bad", 18).is_none());
        assert!(value_to_usdt("100", 999).is_none());
    }

    #[tokio::test]
    async fn filters_inbound_usdt_sends_query_and_matches_js_vnd() {
        let now_secs = Utc::now().timestamp();
        let data = json!({
            "status": "1",
            "message": "OK",
            "result": [
                // Matches case-insensitive `to`, string tokenDecimal, big integer value (> u64::MAX).
                bsc_tx("0xhash1", &WALLET.to_lowercase(), "38845405000000000000", json!("18"), now_secs - 60),
                // Outgoing transfer ignored
                bsc_tx("0xout", "0xOther", "1000000000000000000", json!(18), now_secs),
                // Older than day limit ignored
                bsc_tx("0xold", WALLET, "1000000000000000000", json!(18), now_secs - 8 * 86_400),
                // Wrong contract ignored
                {
                    "hash": "0xfake",
                    "timeStamp": now_secs.to_string(),
                    "from": "0xSender",
                    "to": WALLET,
                    "value": "1000000000000000000",
                    "tokenDecimal": "18",
                    "contractAddress": "0x0000"
                },
                // Malformed rows ignored
                null,
                bsc_tx("", WALLET, "1000000000000000000", json!(18), now_secs),
                bsc_tx("0xbadts", WALLET, "1000000000000000000", json!(18), now_secs),
            ]
        });
        // Corrupt the last row's timestamp.
        let mut data = data;
        data["result"][6]["timeStamp"] = json!("not-a-ts");

        let (base_url, exchange_url, seen_query) = spawn_server(
            (axum::http::StatusCode::OK, data),
            (axum::http::StatusCode::OK, p2p_rate("25100")),
        )
        .await;

        let mut gate = Bep20Usdt::with_urls(base_url, exchange_url);
        let payments = gate.history(&test_cx()).await.unwrap();
        assert_eq!(payments.len(), 1);
        assert_eq!(payments[0].transaction_id, "0xhash1");
        let expected_vnd = (38.845405_f64 * 25_100.0).floor() as i64;
        assert_eq!(payments[0].amount, expected_vnd);
        assert_eq!(
            payments[0].content,
            format!("Received 38.845405 usdt ({expected_vnd} vnd) from 0xSender")
        );
        assert_eq!(payments[0].gate, GateType::Bep20UsdtBlockchain);
        assert_eq!(payments[0].account_receiver, WALLET);

        let params = &seen_query.lock().unwrap()[0];
        assert_eq!(params.get("chainid").map(String::as_str), Some("56"));
        assert_eq!(params.get("module").map(String::as_str), Some("account"));
        assert_eq!(params.get("action").map(String::as_str), Some("tokentx"));
        assert_eq!(params.get("address").map(String::as_str), Some(WALLET));
        assert_eq!(params.get("sort").map(String::as_str), Some("desc"));
        assert_eq!(params.get("apikey").map(String::as_str), Some(API_KEY));
        assert_eq!(params.get("page").map(String::as_str), Some("1"));
        assert_eq!(params.get("offset").map(String::as_str), Some("50"));
    }

    #[tokio::test]
    async fn handles_empty_list_error_payloads_and_never_leaks_api_key() {
        let (base_url, exchange_url, _) = spawn_server(
            (
                axum::http::StatusCode::OK,
                json!({ "status": "0", "message": "No transactions found", "result": [] }),
            ),
            (axum::http::StatusCode::OK, p2p_rate("25000")),
        )
        .await;
        let mut gate = Bep20Usdt::with_urls(base_url, exchange_url);
        assert!(gate.history(&test_cx()).await.unwrap().is_empty());

        let (base_url, exchange_url, _) = spawn_server(
            (
                axum::http::StatusCode::OK,
                json!({ "status": "0", "message": "NOTOK", "result": format!("Invalid API Key {API_KEY}") }),
            ),
            (axum::http::StatusCode::OK, p2p_rate("25000")),
        )
        .await;
        let mut gate = Bep20Usdt::with_urls(base_url, exchange_url);
        let err = gate.history(&test_cx()).await.unwrap_err().to_string();
        assert_eq!(err, "Error while fetching BEP20 transaction history");
        assert!(!err.contains(API_KEY));

        // Closed port transport error must also never leak the API key.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = listener.local_addr().unwrap();
        drop(listener);
        let (_, exchange_url, _) = spawn_server(
            (axum::http::StatusCode::OK, json!({})),
            (axum::http::StatusCode::OK, p2p_rate("25000")),
        )
        .await;
        let mut gate = Bep20Usdt::with_urls(format!("http://{closed_addr}"), exchange_url);
        let err = gate.fetch(&test_cx()).await.unwrap_err().to_string();
        assert!(!err.contains(API_KEY));
    }
}
