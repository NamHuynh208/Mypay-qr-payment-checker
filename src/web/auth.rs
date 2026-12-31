use super::bearer;
use crate::db::Db;
use crate::error::{AppError, Result};
use crate::http;
use crate::settings::{same_secret, Settings};
use axum::http::{header, HeaderMap, StatusCode};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::signature::Verifier;
use rsa::{BoxedUint, PublicKey};
use serde_json::Value;
use sha2::Sha256;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const SESSION_COOKIE: &str = "mypay_session";
const SESSION_SECONDS: i64 = 7 * 24 * 60 * 60;
/// The browser keeps the cookie longer than the session: it shows that the owner has used this
/// browser before, see `AdminAuth::failures`.
const COOKIE_SECONDS: i64 = 365 * 24 * 60 * 60;
const MAX_FAILURES: usize = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Nobody guesses a password of this length, so the right one also works while strangers use up
/// the attempts. MCP clients need that: they have no cookie that sets them apart.
const UNGUESSABLE: usize = 24;

/// Who may in: apps with GATEWAY_API_TOKEN, and the owner through Cloudflare Access when it is
/// configured, otherwise with ADMIN_PASSWORD (session cookie for browsers, Bearer for MCP).
pub struct AdminAuth {
    settings: Arc<Settings>,
    db: Arc<Db>,
    /// Shared by all clients, because behind a tunnel every request has the same IP. Browsers the
    /// owner has logged in with count on their own, so strangers cannot lock the owner out.
    failures: [Mutex<Vec<Instant>>; 2],
    access: CfAccess,
}

impl AdminAuth {
    pub fn new(settings: Arc<Settings>, db: Arc<Db>) -> Self {
        Self {
            access: CfAccess::new(settings.cf_access_team_domain.as_deref().unwrap_or_default()),
            settings,
            db,
            failures: Default::default(),
        }
    }

    pub fn check_api_token(&self, headers: &HeaderMap) -> Result<()> {
        match bearer(headers) {
            Some(token) if same_secret(token, &self.settings.gateway_api_token) => Ok(()),
            _ => Err(AppError::unauthorized("Invalid API token")),
        }
    }

    pub fn uses_password(&self) -> bool {
        let settings = &self.settings;
        !settings.admin_auth_disabled
            && settings.admin_password.is_some()
            && (settings.cf_access_team_domain.is_none() || settings.cf_access_aud.is_none())
    }

    /// The name of the signed-in owner.
    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<String> {
        if self.settings.admin_auth_disabled {
            self.check_host(headers)?;
            return Ok("local-dev".into());
        }
        if !self.uses_password() {
            let token = headers
                .get("cf-access-jwt-assertion")
                .and_then(|token| token.to_str().ok());
            return match (&self.settings.cf_access_aud, token) {
                (Some(audience), Some(token)) => self.access.verify(token, audience).await,
                _ => None,
            }
            .ok_or_else(unauthorized);
        }

        let expires_at = self.session(headers);
        if let Some(at) = expires_at.filter(|at| *at > Utc::now().timestamp_millis()) {
            if !self.db.has_ended(at)? {
                return Ok("admin".into());
            }
        }
        let password = bearer(headers).ok_or_else(unauthorized)?;
        self.check_password(Some(password), headers)?;
        Ok("admin".into())
    }

    /// The Set-Cookie value of a new session.
    pub fn login(&self, password: Option<&str>, headers: &HeaderMap) -> Result<String> {
        if !self.uses_password() {
            return Err(unauthorized());
        }
        self.check_password(password, headers)?;
        Ok(self.cookie(Utc::now().timestamp_millis() + SESSION_SECONDS * 1000, headers))
    }

    /// Ends the session and gives the Set-Cookie value for a browser that stays known. None
    /// without a session, as when another website sends the browser here: the cookie stays.
    pub fn logout(&self, headers: &HeaderMap) -> Option<String> {
        let expires_at = self.session(headers)?;
        if let Err(error) = self.db.end_session(expires_at) {
            tracing::error!("Could not store the end of a session: {error}");
        }
        Some(self.cookie(0, headers))
    }

    fn cookie(&self, expires_at: i64, headers: &HeaderMap) -> String {
        let signature = self.sign(&expires_at.to_string());
        // Not every proxy sends the first one; the browser itself sends the second one.
        let https = ["x-forwarded-proto", "origin"].iter().any(|name| {
            let value = headers.get(*name).and_then(|value| value.to_str().ok());
            value.is_some_and(|value| value.starts_with("https"))
        });
        let secure = if https { " Secure;" } else { "" };
        format!(
            "{SESSION_COOKIE}={expires_at}.{signature}; Max-Age={COOKIE_SECONDS}; Path=/; HttpOnly;{secure} SameSite=Strict"
        )
    }

    fn check_password(&self, password: Option<&str>, headers: &HeaderMap) -> Result<()> {
        let known = usize::from(self.session(headers).is_some());
        let expected = self.settings.admin_password.as_deref().unwrap_or_default();
        let right = !expected.is_empty() && password.is_some_and(|given| same_secret(given, expected));
        let mut failures = self.failures[known].lock().unwrap();
        failures.retain(|at| at.elapsed() < FAILURE_WINDOW);
        let blocked = failures.len() >= MAX_FAILURES;
        if right && (!blocked || expected.chars().count() >= UNGUESSABLE) {
            return Ok(());
        }
        if blocked {
            return Err(AppError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many wrong passwords, wait a minute and try again",
            ));
        }
        failures.push(Instant::now());
        Err(AppError::unauthorized("Wrong password"))
    }

    /// Without a login, any website could point a name of its own at this computer and use Mypay
    /// through the browser of its visitor. That needs a name, so IP addresses are safe. Other names
    /// of the home network are only answered when they are in `ADMIN_ALLOWED_HOSTS`, also in
    /// Docker, where Mypay listens on `0.0.0.0`.
    fn check_host(&self, headers: &HeaderMap) -> Result<()> {
        let forbidden = || {
            AppError::new(
                StatusCode::FORBIDDEN,
                "With ADMIN_AUTH_DISABLED=true the dashboard only opens at localhost, an IP address, SERVICE_DOMAIN or ADMIN_ALLOWED_HOSTS",
            )
        };
        let Some(raw) = headers.get(header::HOST) else {
            return Ok(());
        };
        let Ok(host) = raw.to_str() else {
            return Err(forbidden());
        };
        let (name, bracketed_ipv6) = if let Some(rest) = host.strip_prefix('[') {
            let Some((inner, after)) = rest.split_once(']') else {
                return Err(forbidden());
            };
            if !after.is_empty()
                && !after
                    .strip_prefix(':')
                    .is_some_and(|port| !port.is_empty() && port.bytes().all(|d| d.is_ascii_digit()))
            {
                return Err(forbidden());
            }
            let Ok(ip) = inner.parse::<std::net::Ipv6Addr>() else {
                return Err(forbidden());
            };
            (ip.to_string(), Some(ip))
        } else {
            let name = match host.rsplit_once(':') {
                Some((name, port)) if !port.is_empty() && port.bytes().all(|d| d.is_ascii_digit()) => name,
                Some(_) => return Err(forbidden()),
                None => host,
            };
            if name.contains(':') {
                return Err(forbidden());
            }
            (name.to_ascii_lowercase(), None)
        };
        if name.is_empty() {
            return Err(forbidden());
        }
        if self
            .settings
            .service_domain
            .as_ref()
            .is_some_and(|domain| domain.eq_ignore_ascii_case(&name))
        {
            return Ok(());
        }
        let matches_suffix = |suffix: &str| {
            name.len() > suffix.len()
                && name.ends_with(suffix)
                && !name.starts_with('.')
                && !name.contains("..")
        };
        let is_safe = name == "localhost"
            || matches_suffix(".localhost")
            || name.parse::<Ipv4Addr>().is_ok()
            || bracketed_ipv6.is_some();
        if is_safe {
            return Ok(());
        }
        let allowed = self.settings.admin_allowed_hosts.iter().any(|entry| {
            let entry = entry.trim();
            if entry.is_empty() {
                return false;
            }
            let entry_ip = entry
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .unwrap_or(entry);
            if let Ok(want) = entry_ip.parse::<std::net::Ipv6Addr>() {
                return bracketed_ipv6 == Some(want);
            }
            if entry.starts_with('.') && entry.len() > 1 {
                return matches_suffix(&entry.to_ascii_lowercase());
            }
            entry.eq_ignore_ascii_case(&name)
        });
        if allowed {
            Ok(())
        } else {
            Err(forbidden())
        }
    }

    /// When the session in the cookies ends or ended; None without one that this server signed.
    fn session(&self, headers: &HeaderMap) -> Option<i64> {
        let session = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|cookies| cookies.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .find_map(|cookie| cookie.trim().strip_prefix(SESSION_COOKIE)?.strip_prefix('='))?;
        let (expires_at, signature) = session.split_once('.')?;
        same_secret(signature, &self.sign(expires_at))
            .then(|| expires_at.parse().ok())
            .flatten()
    }

    /// Changing either secret signs everyone out.
    fn sign(&self, expires_at: &str) -> String {
        let key = format!(
            "{}:{}",
            self.settings.gateway_api_token,
            self.settings.admin_password.as_deref().unwrap_or_default()
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC takes any key");
        mac.update(expires_at.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }
}

fn unauthorized() -> AppError {
    AppError::unauthorized("Unauthorized")
}

/// Verifies the Cf-Access-Jwt-Assertion header Cloudflare Access adds to every
/// request it lets through, so the app stays closed even if reached without it.
struct CfAccess {
    issuer: String,
    certs_url: String,
    keys: tokio::sync::Mutex<Keys>,
}

#[derive(Default)]
struct Keys {
    by_id: HashMap<String, PublicKey>,
    /// Also set when fetching failed, so an outage does not make every request wait.
    tried_at: Option<Instant>,
}

impl CfAccess {
    fn new(team_domain: &str) -> Self {
        let issuer = format!("https://{team_domain}");
        Self {
            certs_url: format!("{issuer}/cdn-cgi/access/certs"),
            issuer,
            keys: tokio::sync::Mutex::default(),
        }
    }

    async fn verify(&self, token: &str, audience: &str) -> Option<String> {
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, claims) = signed.split_once('.')?;
        let (header, claims) = (decode_json(header)?, decode_json(claims)?);
        if header["alg"] != "RS256" {
            return None;
        }
        let key = self.key(header["kid"].as_str()?).await?;
        let signature = Signature::try_from(&decode(signature)?[..]).ok()?;
        VerifyingKey::<Sha256>::new(key)
            .verify(signed.as_bytes(), &signature)
            .ok()?;

        let now = Utc::now().timestamp_millis() as f64 / 1000.0;
        let for_us = match &claims["aud"] {
            Value::Array(audiences) => audiences.iter().any(|value| value == audience),
            value => value == audience,
        };
        let not_yet = match &claims["nbf"] {
            Value::Null => false,
            value => value.as_f64().is_none_or(|from| from > now + 60.0),
        };
        if !for_us || not_yet || claims["iss"] != self.issuer || claims["exp"].as_f64()? <= now {
            return None;
        }
        ["email", "common_name", "sub"]
            .iter()
            .find_map(|key| claims[*key].as_str().filter(|name| !name.is_empty()))
            .map(str::to_owned)
    }

    async fn key(&self, id: &str) -> Option<PublicKey> {
        let mut keys = self.keys.lock().await;
        let age = keys.tried_at.map(|at| at.elapsed());
        let older_than = |seconds| age.is_none_or(|age| age > Duration::from_secs(seconds));
        // An unknown key may mean rotation, but anyone can name one: refetch at most once a minute.
        let pause = if keys.by_id.is_empty() { 5 } else { 60 };
        if older_than(3600) || (!keys.by_id.contains_key(id) && older_than(pause)) {
            // First, because a visitor who hangs up ends this function while it fetches.
            keys.tried_at = Some(Instant::now());
            match self.fetch_keys().await {
                Ok(by_id) if by_id.is_empty() => {
                    tracing::error!("Cloudflare Access sent no keys, the old ones stay in use");
                }
                Ok(by_id) => keys.by_id = by_id,
                Err(error) => tracing::error!("Could not fetch the Cloudflare Access keys: {error}"),
            }
        }
        keys.by_id.get(id).cloned()
    }

    async fn fetch_keys(&self) -> anyhow::Result<HashMap<String, PublicKey>> {
        let response = http::client(None)?
            .get(&self.certs_url)
            .timeout(Duration::from_secs(10))
            .send()
            .await?;
        let body: Value = http::check_status(response)?.json().await?;
        let keys = body["keys"].as_array().into_iter().flatten();
        Ok(keys
            .filter_map(|key| {
                let number = |name: &str| {
                    let bytes = decode(key[name].as_str()?)?;
                    Some(BoxedUint::from_be_slice_vartime(&bytes))
                };
                let public = PublicKey::new(number("n")?, number("e")?).ok()?;
                Some((key["kid"].as_str()?.to_owned(), public))
            })
            .collect())
    }
}

fn decode(part: &str) -> Option<Vec<u8>> {
    BASE64_URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok()
}

fn decode_json(part: &str) -> Option<Value> {
    serde_json::from_slice(&decode(part)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1v15::SigningKey;
    use rsa::signature::{SignatureEncoding, Signer};
    use rsa::traits::PublicKeyParts;
    use rsa::PrivateKey;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PASSWORD: &str = "correct-horse-battery";
    const TEAM: &str = "team.cloudflareaccess.com";

    fn auth(change: impl Fn(&mut Settings)) -> AdminAuth {
        let mut settings = Settings::for_embedding("config.yml".into());
        settings.admin_password = Some(PASSWORD.into());
        change(&mut settings);
        AdminAuth::new(Arc::new(settings), Arc::new(Db::in_memory().unwrap()))
    }
    fn headers(name: &'static str, value: &str) -> HeaderMap {
        HeaderMap::from_iter([(name.parse().unwrap(), value.parse().unwrap())])
    }
    fn session(auth: &AdminAuth) -> String {
        let cookie = auth.login(Some(PASSWORD), &HeaderMap::new()).unwrap();
        let value = cookie.strip_prefix("mypay_session=").unwrap();
        value.split(';').next().unwrap().to_owned()
    }
    async fn opens(auth: &AdminAuth, session: &str) -> bool {
        let cookie = headers("cookie", &format!("other=1; mypay_session={session}"));
        auth.authenticate(&cookie).await.is_ok()
    }

    #[tokio::test]
    async fn sessions_expire_and_cannot_be_forged() {
        let auth = auth(|_| {});
        let session = session(&auth);
        assert!(opens(&auth, &session).await);
        let past = Utc::now().timestamp_millis() - 1;
        assert!(!opens(&auth, &format!("{past}.{}", auth.sign(&past.to_string()))).await);

        let (expires_at, signature) = session.split_once('.').unwrap();
        let later = expires_at.parse::<i64>().unwrap() + 1;
        for forged in [
            "".into(),
            format!("{expires_at}."),
            format!("{later}.{signature}"),
            format!("NaN.{signature}"),
        ] {
            assert!(!opens(&auth, &forged).await, "{forged}");
        }
        let changed = self::auth(|settings| settings.admin_password = Some("a-new-password-here".into()));
        assert!(!opens(&changed, &session).await);

        // Signing out also ends a copy of the cookie.
        assert_eq!(auth.logout(&HeaderMap::new()), None);
        let cookie = headers("cookie", &format!("mypay_session={session}"));
        assert!(auth.logout(&cookie).unwrap().starts_with("mypay_session=0."));
        assert!(!opens(&auth, &session).await);
        // Sessions of the same millisecond share their end.
        std::thread::sleep(Duration::from_millis(2));
        assert!(opens(&auth, &self::session(&auth)).await);
    }

    #[tokio::test]
    async fn without_a_login_only_private_names_are_answered() {
        let strict_cases = [
            ("localhost:3001", true),
            ("app.localhost:3001", true),
            ("127.0.0.1:3001", true),
            ("[::1]:3001", true),
            ("Pay.example.com", true),
            ("192.168.1.5", true),
            ("my-pc:3001", false),
            ("my-pc.local:3001", false),
            ("nas.lan:3001", false),
            ("box.internal:3001", false),
            ("[fd00::1]:3001", true),
            (".localhost:3001", false),
            ("..localhost:3001", false),
            ("[evil.example]", false),
            ("evil.example:3001", false),
            ("evil.example", false),
            ("127.0.0.1.evil.example", false),
            ("localhost.evil.example:3001", false),
            ("", false),
        ];

        let loopback = auth(|settings| {
            settings.admin_auth_disabled = true;
            settings.host = Ipv4Addr::LOCALHOST;
            settings.service_domain = Some("Pay.Example.com".into());
        });
        for (host, opens) in strict_cases {
            let answer = loopback.authenticate(&headers("host", host)).await;
            assert_eq!(answer.is_ok(), opens, "loopback {host}");
        }
        let non_ascii = HeaderMap::from_iter([(
            header::HOST,
            axum::http::HeaderValue::from_bytes(b"\xff").unwrap(),
        )]);
        assert!(loopback.authenticate(&non_ascii).await.is_err());
        assert!(loopback.authenticate(&HeaderMap::new()).await.is_ok());

        // Docker binds to 0.0.0.0 inside the container: defaults stay strict.
        let docker_default = auth(|settings| {
            settings.admin_auth_disabled = true;
            settings.host = Ipv4Addr::UNSPECIFIED;
            settings.service_domain = Some("Pay.Example.com".into());
        });
        for (host, opens) in strict_cases {
            let answer = docker_default.authenticate(&headers("host", host)).await;
            assert_eq!(answer.is_ok(), opens, "0.0.0.0 default {host}");
        }

        // Opting in via ADMIN_ALLOWED_HOSTS enables LAN / mDNS / explicit hosts.
        let lan = auth(|settings| {
            settings.admin_auth_disabled = true;
            settings.host = Ipv4Addr::UNSPECIFIED;
            settings.service_domain = Some("Pay.Example.com".into());
            settings.admin_allowed_hosts = [".local", ".lan", "my-pc", "192.168.1.5", "fd00::1"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        });
        for (host, opens) in [
            ("localhost:3001", true),
            ("127.0.0.1:3001", true),
            ("[::1]:3001", true),
            ("Pay.example.com", true),
            ("my-pc.local:3001", true),
            ("MY-PC.LOCAL:3001", true),
            ("nas.lan:3001", true),
            ("my-pc:3001", true),
            ("192.168.1.5:3001", true),
            ("[fd00::1]:3001", true),
            ("[FD00::0001]:3001", true),
            (".local:3001", false),
            ("..local:3001", false),
            ("local:3001", false),
            ("my-pc.local.evil.example:3001", false),
            ("other-pc:3001", false),
            ("192.168.1.6:3001", true),
            ("[fd00::2]:3001", true),
            ("[evil.example]", false),
            ("evil.example:3001", false),
        ] {
            let answer = lan.authenticate(&headers("host", host)).await;
            assert_eq!(answer.is_ok(), opens, "lan {host}");
        }
    }

    #[test]
    fn strangers_cannot_block_a_long_password() {
        let long = "0123456789abcdef0123456789";
        let auth = auth(|settings| settings.admin_password = Some(long.into()));
        for _ in 0..5 {
            assert_eq!(auth.login(Some("x"), &HeaderMap::new()).unwrap_err().status, 401);
        }
        assert_eq!(auth.login(Some("x"), &HeaderMap::new()).unwrap_err().status, 429);
        assert!(auth.login(Some(long), &HeaderMap::new()).is_ok());
    }

    /// Made by the Node version, so an upgrade keeps everyone signed in.
    #[test]
    fn accepts_a_session_of_the_node_version() {
        let auth = auth(|settings| settings.gateway_api_token = "token".into());
        assert_eq!(auth.sign("1790000000000"), NODE_SIGNATURE);
    }
    const NODE_SIGNATURE: &str = "56daab3d3e196749dde7e39d608a468ee01cd7eaa7aa2bc404b4b35c599caef0";

    #[tokio::test(start_paused = true)]
    async fn blocks_guessing_for_a_minute_but_keeps_sessions() {
        let auth = auth(|_| {});
        let session = session(&auth);
        let bearer = headers("authorization", &format!("Bearer {PASSWORD}"));
        assert_eq!(auth.authenticate(&bearer).await.unwrap(), "admin");
        let wrong = headers("authorization", "Bearer token");
        for _ in 0..5 {
            assert_eq!(
                auth.authenticate(&wrong).await.unwrap_err().message,
                "Wrong password"
            );
        }
        let error = auth.login(Some(PASSWORD), &HeaderMap::new()).unwrap_err();
        assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(opens(&auth, &session).await);
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(auth.login(Some(PASSWORD), &HeaderMap::new()).is_ok());
    }

    #[tokio::test]
    async fn the_password_is_off_with_access_and_closed_is_the_default() {
        let session = session(&auth(|_| {}));
        let with_access = auth(|settings| {
            settings.cf_access_team_domain = Some(TEAM.into());
            settings.cf_access_aud = Some("aud".into());
        });
        assert!(with_access.login(Some(PASSWORD), &HeaderMap::new()).is_err());
        assert!(!opens(&with_access, &session).await);

        let nothing = auth(|settings| settings.admin_password = None);
        assert!(nothing.authenticate(&HeaderMap::new()).await.is_err());
        assert!(nothing.login(None, &HeaderMap::new()).is_err());
        let half = auth(|settings| {
            settings.admin_password = None;
            settings.cf_access_team_domain = Some(TEAM.into());
        });
        assert!(half
            .authenticate(&headers("cf-access-jwt-assertion", "a.b.c"))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn verifies_cloudflare_access_tokens() {
        let private = PrivateKey::new(&mut getrandom::rand_core::UnwrapErr(getrandom::SysRng), 2048).unwrap();
        let encode = |bytes: &[u8]| BASE64_URL_SAFE_NO_PAD.encode(bytes);
        let public = private.to_public_key();
        let jwks = json!({ "keys": [{
            "kid": "k1", "kty": "RSA",
            "n": encode(&public.n().to_be_bytes_trimmed_vartime()),
            "e": encode(&public.e().to_be_bytes_trimmed_vartime()),
        }]});
        let fetches = Arc::new(AtomicUsize::new(0));
        let count = fetches.clone();
        let server = axum::Router::new().fallback(move || {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            async move { axum::Json(if first { jwks } else { json!({ "keys": [] }) }) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server).await });

        let access = CfAccess {
            certs_url: format!("http://{address}/certs"),
            ..CfAccess::new(TEAM)
        };
        let signer = SigningKey::<Sha256>::new(private);
        let token = |kid: &str, alg: &str, change: Value| {
            let mut claims = json!({
                "iss": format!("https://{TEAM}"), "aud": ["aud-123"], "email": "me@example.com",
                "exp": Utc::now().timestamp() + 600,
            });
            claims
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            let head = json!({ "alg": alg, "kid": kid }).to_string();
            let signed = format!(
                "{}.{}",
                encode(head.as_bytes()),
                encode(claims.to_string().as_bytes())
            );
            let signature = signer.sign(signed.as_bytes()).to_bytes();
            format!("{signed}.{}", encode(&signature))
        };
        let good = token("k1", "RS256", json!({}));
        assert_eq!(
            access.verify(&good, "aud-123").await.as_deref(),
            Some("me@example.com")
        );
        let service = token(
            "k1",
            "RS256",
            json!({ "email": null, "common_name": "mcp", "aud": "aud-123" }),
        );
        assert_eq!(access.verify(&service, "aud-123").await.as_deref(), Some("mcp"));

        let parts: Vec<&str> = good.split('.').collect();
        let other_claims = encode(json!({ "email": "x" }).to_string().as_bytes());
        let now = Utc::now().timestamp();
        for (reason, bad) in [
            ("audience", token("k1", "RS256", json!({ "aud": ["other"] }))),
            (
                "issuer",
                token("k1", "RS256", json!({ "iss": "https://evil.example" })),
            ),
            ("expired", token("k1", "RS256", json!({ "exp": now - 1 }))),
            ("no expiry", token("k1", "RS256", json!({ "exp": null }))),
            ("not yet", token("k1", "RS256", json!({ "nbf": now + 600 }))),
            ("unknown key", token("k2", "RS256", json!({}))),
            ("algorithm", token("k1", "none", json!({}))),
            ("tampered", format!("{}.{other_claims}.{}", parts[0], parts[2])),
            ("unsigned", format!("{}.{}.", parts[0], parts[1])),
            ("garbage", "a.b.c".into()),
            ("empty", String::new()),
        ] {
            assert!(access.verify(&bad, "aud-123").await.is_none(), "{reason}");
        }
        // The unknown key came within a minute of the first fetch.
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        // An empty answer does not lock everyone out.
        access.keys.lock().await.tried_at = None;
        assert!(access.verify(&good, "aud-123").await.is_some());
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
    }
}
