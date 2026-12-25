//! USDT to VND rate from Binance P2P.
use crate::http;
use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::time::Duration;
use tokio::time::Instant;

const BINANCE_P2P_URL: &str = "https://p2p.binance.com/bapi/c2c/v2/friendly/c2c/adv/search";
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MIN_VALID_RATE: f64 = 20_000.0;
const MAX_SAFE_INT: f64 = 9e15;

pub struct ExchangeRate {
    url: String,
    rate: Option<i64>,
    last_updated: Option<Instant>,
}

impl ExchangeRate {
    pub fn new() -> Self {
        Self {
            url: BINANCE_P2P_URL.to_string(),
            rate: None,
            last_updated: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_url(url: String) -> Self {
        Self { url, ..Self::new() }
    }

    pub async fn update(&mut self) -> Result<()> {
        if self.last_updated.is_some_and(|at| at.elapsed() < CACHE_TTL) {
            return Ok(());
        }

        match self.fetch_rate().await {
            Ok(price) => {
                self.rate = Some(price);
                self.last_updated = Some(Instant::now());
                tracing::info!("Updated exchange rate tether to vnd: {price}");
                Ok(())
            }
            Err(error) => {
                tracing::error!("Error while fetching exchange rate: {error}");
                Err(anyhow!("Error while fetching exchange rate"))
            }
        }
    }

    async fn fetch_rate(&self) -> Result<i64> {
        let body = serde_json::json!({
            "fiat": "VND",
            "page": 1,
            "rows": 10,
            "transAmount": 10000000,
            "tradeType": "SELL",
            "asset": "USDT",
            "countries": [],
            "proMerchantAds": false,
            "shieldMerchantAds": false,
            "filterType": "tradable",
            "periods": [],
            "additionalKycVerifyFilter": 0,
            "publisherType": "merchant",
            "payTypes": [],
            "classifies": ["mass", "profession", "fiat_trade"],
            "tradedWith": false,
            "followed": false,
        });

        let response = http::client(None)?
            .post(&self.url)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::ACCEPT, "*/*")
            .json(&body)
            .send()
            .await
            .map_err(|error| error.without_uri())?;

        let payload: Value = http::check_status(response)?
            .json()
            .await
            .map_err(|error| error.without_uri())?;
        parse_p2p_rate(&payload)
    }

    pub fn usdt_to_vnd(&self, usdt: f64) -> Result<i64> {
        let rate = self
            .rate
            .ok_or_else(|| anyhow!("Please call updateExchangeRate first"))?;
        let vnd = (usdt * rate as f64).floor();
        if !vnd.is_finite() || vnd.abs() >= MAX_SAFE_INT {
            bail!("Invalid VND amount");
        }
        Ok(vnd as i64)
    }
}

fn parse_p2p_rate(payload: &Value) -> Result<i64> {
    let items = payload
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("No data found"))?;
    if items.is_empty() {
        bail!("No data found");
    }

    let mut total = 0.0;
    let mut count = 0usize;
    for item in items {
        let Some(adv) = item.get("adv").and_then(Value::as_object) else {
            continue;
        };
        if adv.get("asset").and_then(Value::as_str) != Some("USDT")
            || adv.get("fiatUnit").and_then(Value::as_str) != Some("VND")
        {
            continue;
        }
        let Some(price) = adv.get("price").and_then(parse_price) else {
            continue;
        };
        total += price;
        count += 1;
    }

    if count == 0 {
        bail!("Calc exchange rate failed");
    }
    let price = (total / count as f64).floor();
    if !price.is_finite() || !(MIN_VALID_RATE..MAX_SAFE_INT).contains(&price) {
        bail!("Calc exchange rate failed");
    }
    Ok(price as i64)
}

fn parse_price(value: &Value) -> Option<f64> {
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    number.is_finite().then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    fn sample_p2p(prices: &[&str]) -> Value {
        let data: Vec<Value> = prices
            .iter()
            .map(|price| {
                json!({
                    "adv": {
                        "asset": "USDT",
                        "fiatUnit": "VND",
                        "price": price,
                    }
                })
            })
            .collect();
        json!({ "code": "000000", "data": data, "success": true })
    }

    async fn spawn_server(
        responses: Vec<(axum::http::StatusCode, Value)>,
    ) -> (
        String,
        Arc<AtomicUsize>,
        Arc<Mutex<Vec<(String, Option<String>, Value)>>>,
    ) {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(responses));
        let app = Router::new()
            .route(
                "/bapi/c2c/v2/friendly/c2c/adv/search",
                post(
                    |State((hits, seen, queue)): State<(
                        Arc<AtomicUsize>,
                        Arc<Mutex<Vec<(String, Option<String>, Value)>>>,
                        Arc<Mutex<Vec<(axum::http::StatusCode, Value)>>>,
                    )>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        let idx = hits.fetch_add(1, Ordering::SeqCst);
                        let ct = headers
                            .get(axum::http::header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        seen.lock().unwrap().push(("POST".to_string(), ct, body));
                        let queue = queue.lock().unwrap();
                        let (status, payload) = queue
                            .get(idx)
                            .or_else(|| queue.last())
                            .cloned()
                            .unwrap_or((axum::http::StatusCode::INTERNAL_SERVER_ERROR, json!({})));
                        (status, Json(payload))
                    },
                ),
            )
            .with_state((hits.clone(), seen.clone(), queue));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (
            format!("http://{addr}/bapi/c2c/v2/friendly/c2c/adv/search"),
            hits,
            seen,
        )
    }

    #[test]
    fn parses_average_rounded_down_and_filters_pair() {
        let payload = json!({
            "data": [
                { "adv": { "asset": "USDT", "fiatUnit": "VND", "price": "25000.9" } },
                { "adv": { "asset": "USDT", "fiatUnit": "VND", "price": "25002.0" } },
                { "adv": { "asset": "BTC", "fiatUnit": "VND", "price": "99999999" } },
                { "adv": { "asset": "USDT", "fiatUnit": "USD", "price": "1" } },
                { "adv": null },
                { "adv": { "asset": "USDT", "fiatUnit": "VND", "price": "bad" } }
            ]
        });
        // (25000.9 + 25002.0) / 2 = 25001.45 -> 25001
        assert_eq!(parse_p2p_rate(&payload).unwrap(), 25001);
    }

    #[test]
    fn rejects_empty_missing_and_below_20000_rates() {
        assert!(parse_p2p_rate(&json!({})).is_err());
        assert!(parse_p2p_rate(&json!({ "data": [] })).is_err());
        assert!(parse_p2p_rate(&sample_p2p(&["19999.9"])).is_err());
        assert!(parse_p2p_rate(&sample_p2p(&["bad"])).is_err());
        assert!(parse_p2p_rate(&sample_p2p(&["20000"])).is_ok());
    }

    #[test]
    fn usdt_to_vnd_matches_js_floor_semantics() {
        let mut ex = ExchangeRate::new();
        assert!(ex.usdt_to_vnd(1.0).is_err());
        ex.rate = Some(25_100);
        assert_eq!(
            ex.usdt_to_vnd(0.29).unwrap(),
            (0.29_f64 * 25_100.0).floor() as i64
        );
        assert_eq!(
            ex.usdt_to_vnd(38.845405).unwrap(),
            (38.845405_f64 * 25_100.0).floor() as i64
        );
        assert!(ex.usdt_to_vnd(f64::NAN).is_err());
        assert!(ex.usdt_to_vnd(f64::INFINITY).is_err());
    }

    #[tokio::test]
    async fn sends_expected_binance_p2p_request_and_caches_for_five_minutes() {
        let (url, hits, seen) = spawn_server(vec![
            (axum::http::StatusCode::OK, sample_p2p(&["25000", "25003"])),
            (axum::http::StatusCode::OK, sample_p2p(&["26000"])),
        ])
        .await;

        let mut ex = ExchangeRate::with_url(url);
        ex.update().await.unwrap();
        assert_eq!(ex.usdt_to_vnd(2.0).unwrap(), 50_002);

        // Within cache TTL: no second HTTP call.
        ex.update().await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let recorded = seen.lock().unwrap();
        assert_eq!(recorded[0].0, "POST");
        assert_eq!(recorded[0].1.as_deref(), Some("application/json"));
        assert_eq!(
            recorded[0].2,
            json!({
                "fiat": "VND",
                "page": 1,
                "rows": 10,
                "transAmount": 10000000,
                "tradeType": "SELL",
                "asset": "USDT",
                "countries": [],
                "proMerchantAds": false,
                "shieldMerchantAds": false,
                "filterType": "tradable",
                "periods": [],
                "additionalKycVerifyFilter": 0,
                "publisherType": "merchant",
                "payTypes": [],
                "classifies": ["mass", "profession", "fiat_trade"],
                "tradedWith": false,
                "followed": false,
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn refreshes_after_five_minute_cache_expires() {
        let (url, hits, _) = spawn_server(vec![
            (axum::http::StatusCode::OK, sample_p2p(&["25000"])),
            (axum::http::StatusCode::OK, sample_p2p(&["26000"])),
        ])
        .await;

        let mut ex = ExchangeRate::with_url(url);
        ex.update().await.unwrap();
        assert_eq!(ex.usdt_to_vnd(1.0).unwrap(), 25_000);

        tokio::time::advance(Duration::from_secs(4 * 60 + 59)).await;
        ex.update().await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        tokio::time::advance(Duration::from_secs(2)).await;
        ex.update().await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(ex.usdt_to_vnd(1.0).unwrap(), 26_000);
    }

    #[tokio::test]
    async fn returns_error_on_http_error_or_bad_payload() {
        let (url, _, _) = spawn_server(vec![
            (axum::http::StatusCode::BAD_GATEWAY, json!({ "error": "down" })),
            (axum::http::StatusCode::OK, sample_p2p(&["10000"])),
        ])
        .await;

        let mut ex = ExchangeRate::with_url(url);
        assert_eq!(
            ex.update().await.unwrap_err().to_string(),
            "Error while fetching exchange rate"
        );
        assert_eq!(
            ex.update().await.unwrap_err().to_string(),
            "Error while fetching exchange rate"
        );
        assert!(ex.usdt_to_vnd(1.0).is_err());
    }
}
