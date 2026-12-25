use crate::error::Result;
use crate::payment_config::PaymentConfig;
use serde::{Deserialize, Deserializer};
use serde_norway::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub name: String,
    pub schema: String,
    pub ip: String,
    #[serde(deserialize_with = "crate::gates::config::text_or_number")]
    pub port: String,
    #[serde(deserialize_with = "text")]
    pub username: String,
    #[serde(deserialize_with = "text")]
    pub password: String,
    #[serde(deserialize_with = "text")]
    pub change_url: String,
    #[serde(deserialize_with = "seconds")]
    pub change_interval_in_sec: f64,
}

/// Blank and unquoted numeric values are common in hand-written files.
fn text<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    match Value::deserialize(d)? {
        Value::Null => Ok(String::new()),
        Value::String(text) => Ok(text),
        Value::Number(number) => Ok(number.to_string()),
        _ => Err(serde::de::Error::custom("expected a string or a number")),
    }
}
fn seconds<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<f64, D::Error> {
    // Not "inf" either, which no Duration can hold.
    let seconds = text(d)?.trim().parse().ok();
    Ok(seconds
        .filter(|s| Duration::try_from_secs_f64(*s).is_ok())
        .unwrap_or(0.0))
}

// Hand-written so a log line can never show the password.
impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ProxyConfig({})", self.name)
    }
}

impl ProxyConfig {
    /// scheme://ip:port, without credentials.
    pub fn server(&self) -> String {
        format!("{}://{}:{}", self.schema, self.ip, self.port)
    }

    /// Written percent-encoded in config.yml when they hold special characters.
    pub fn credentials(&self) -> Option<(String, String)> {
        let plain = |text| {
            let text = percent_encoding::percent_decode_str(text);
            text.decode_utf8_lossy().into_owned()
        };
        (!self.username.is_empty()).then(|| (plain(&self.username), plain(&self.password)))
    }
}

/// Proxies from config.yml, loaded once at startup.
#[derive(Default)]
pub struct Proxies {
    items: Vec<ProxyConfig>,
    changed_at: Mutex<std::collections::HashMap<String, Instant>>,
}

impl Proxies {
    pub fn load(config: &PaymentConfig) -> Result<Self> {
        Ok(Self::new(config.typed_section("proxies")?))
    }

    pub fn new(items: Vec<ProxyConfig>) -> Self {
        Self {
            items,
            changed_at: Mutex::default(),
        }
    }

    /// The proxy, after asking its provider for a new IP when that is due.
    pub async fn get(&self, name: Option<&str>) -> Option<ProxyConfig> {
        let name = name.filter(|name| !name.is_empty())?;
        let proxy = self
            .items
            .iter()
            .find(|proxy| proxy.name.eq_ignore_ascii_case(name))?;
        if !proxy.change_url.is_empty() && proxy.change_interval_in_sec > 0.0 {
            let due = {
                let mut changed_at = self.changed_at.lock().unwrap();
                let last = changed_at.entry(proxy.name.clone()).or_insert_with(Instant::now);
                let due = last.elapsed() > Duration::from_secs_f64(proxy.change_interval_in_sec);
                if due {
                    *last = Instant::now();
                }
                due
            };
            if due {
                let result =
                    async { anyhow::Ok(crate::http::client(None)?.get(&proxy.change_url).send().await?) };
                match result.await {
                    Ok(_) => tracing::info!("Refresh ip of proxy {} success", proxy.name),
                    Err(_) => tracing::error!("Error while refresh ip of proxy {}", proxy.name),
                }
            }
        }
        Some(proxy.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_hand_written_entries_and_logs_in() {
        use axum::http::{HeaderMap, StatusCode};
        let base =
            crate::browser::tests::serve(axum::Router::new().fallback(|headers: HeaderMap| async move {
                let known = headers
                    .get("proxy-authorization")
                    .is_some_and(|login| login == "Basic dXNlcjpwQHNz");
                if known {
                    StatusCode::OK
                } else {
                    StatusCode::PROXY_AUTHENTICATION_REQUIRED
                }
            }))
            .await;
        let port = base.rsplit(':').next().unwrap();
        let yaml = format!("{{name: p, schema: http, ip: 127.0.0.1, port: {port}, username: user, password: p%40ss, change_url: , change_interval_in_sec: '1800'}}");
        let mut proxy: ProxyConfig = serde_norway::from_str(&yaml).unwrap();
        assert_eq!(proxy.change_interval_in_sec, 1800.0);
        let get = |proxy: &ProxyConfig| {
            crate::http::client(Some(proxy))
                .unwrap()
                .get("http://bank.test/")
                .send()
        };
        assert_eq!(get(&proxy).await.unwrap().status(), 200);
        proxy.password = "wrong".into();
        assert_eq!(get(&proxy).await.unwrap().status(), 407);

        let blank: ProxyConfig = serde_norway::from_str("{name: p, username: , password: 123456}").unwrap();
        assert_eq!((blank.username.as_str(), blank.password.as_str()), ("", "123456"));
        // No Duration can hold these.
        for number in ["inf", "'1e300'", "-1", "nan"] {
            let proxy: ProxyConfig =
                serde_norway::from_str(&format!("{{change_interval_in_sec: {number}}}")).unwrap();
            assert_eq!(proxy.change_interval_in_sec, 0.0, "{number}");
        }
    }
}
