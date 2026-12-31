//! The dashboard, REST API and MCP endpoint.
mod admin;
mod auth;
mod mcp;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::jobs::JobKind;
use crate::types::{integer, js_string, vn_now, GateType, Payment};
use auth::AdminAuth;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use chrono::{Datelike, NaiveDate, TimeDelta};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BODY_LIMIT: usize = 100 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
const MANUAL_SCAN_COOLDOWN: Duration = Duration::from_secs(15);

const PAGE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";
const DEMO_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; img-src 'self' data:; connect-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'none'";

/// Theme and language of every page, with the Vietnamese texts in front.
const PREFS_JS: &str = concat!(
    "const VI = ",
    include_str!("../../public/vi.json"),
    ";\n",
    include_str!("../../public/prefs.js")
);
const ADMIN_HTML: &str = include_str!("../../admin-ui/admin.html");
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const SVG: &str = "image/svg+xml; charset=utf-8";

struct Web {
    app: Arc<App>,
    auth: AdminAuth,
    /// When each gateway was last scanned through `POST /gateways/scan`.
    manual_scans: Mutex<HashMap<String, Instant>>,
    /// Two edits of one bank must not overwrite each other.
    editing_banks: tokio::sync::Mutex<()>,
}

pub fn router(app: Arc<App>) -> Router {
    let web = Web {
        auth: AdminAuth::new(app.settings.clone(), app.db.clone()),
        app,
        manual_scans: Mutex::default(),
        editing_banks: tokio::sync::Mutex::default(),
    };
    Router::new().fallback(handle).with_state(Arc::new(web))
}

async fn handle(State(web): State<Arc<Web>>, request: Request) -> Response {
    let mut response = web.route(request).await.unwrap_or_else(AppError::into_response);
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // The server of the fonts need not know where the dashboard is.
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    // Windows PowerShell reads JSON without a charset as Latin-1.
    if headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind == "application/json")
    {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
    }
    response
}

impl Web {
    /// One place for every route, so the guards run before anything reads the request.
    /// Like Express did, it ignores case and one trailing slash.
    async fn route(&self, request: Request) -> Result<Response> {
        let (parts, body) = request.into_parts();
        let headers = &parts.headers;
        let path = parts.uri.path();
        let trimmed = path.strip_prefix('/').unwrap_or(path);
        let raw: Vec<&str> = match trimmed.strip_suffix('/').unwrap_or(trimmed) {
            "" => vec![],
            path => path.split('/').collect(),
        };
        let lower: Vec<String> = raw.iter().map(|part| part.to_ascii_lowercase()).collect();
        let lower: Vec<&str> = lower.iter().map(String::as_str).collect();
        let method = match parts.method {
            // These two change something, which HEAD must not do.
            Method::HEAD if !matches!(lower[..], ["logout"] | ["gateways", "stop-gate"]) => "GET",
            ref method => method.as_str(),
        };

        let mut user = String::new();
        match lower[..] {
            ["payments", ..] | ["gateways", ..] | ["api", "payment-requests", ..] => {
                self.auth.check_api_token(headers)?;
            }
            ["api", "admin", ..] | ["mcp", ..] | ["admin", "queues", ..] => {
                user = self.auth.authenticate(headers).await?;
                if method != "GET" {
                    check_same_site(headers)?;
                }
            }
            _ => {}
        }

        let param = |index: usize| {
            percent_encoding::percent_decode_str(raw[index])
                .decode_utf8()
                .map(String::from)
                .map_err(|_| AppError::bad_request("Invalid path"))
        };
        let query = |key: &str| {
            url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.into_owned())
        };
        let app = &self.app;

        Ok(match (method, &lower[..]) {
            // Pages
            ("GET", []) => match self.auth.authenticate(headers).await {
                Ok(_) => page(headers, ADMIN_HTML),
                Err(_) if self.auth.uses_password() => redirect("/login"),
                Err(error) => return Err(error),
            },
            ("GET", ["login"]) if !self.auth.uses_password() => redirect("/"),
            ("GET", ["login"]) => page(headers, include_str!("../../admin-ui/login.html")),
            ("GET", ["logout"]) => {
                let mut response = redirect(if self.auth.uses_password() {
                    "/login"
                } else {
                    "/cdn-cgi/access/logout"
                });
                if let Some(cookie) = self.auth.logout(headers) {
                    set_cookie(&mut response, cookie);
                }
                response
            }
            ("POST", ["api", "login"]) => {
                // Or any website could use up the attempts of its visitor.
                check_same_site(headers)?;
                let body: Value = read(headers, body).await?;
                let cookie = self.auth.login(body["password"].as_str(), headers)?;
                let mut response = Json(json!({ "ok": true })).into_response();
                set_cookie(&mut response, cookie);
                response
            }
            ("GET", ["demo"]) => {
                let mut response = page(headers, &demo_html());
                let headers = response.headers_mut();
                headers.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(DEMO_CSP),
                );
                headers.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
                response
            }
            ("GET", ["admin", "queues"]) => page(headers, include_str!("../../admin-ui/queues.html")),
            ("GET", ["admin.css"] | ["demo", "admin.css"]) => {
                file(headers, CSS, include_str!("../../public/admin.css"))
            }
            ("GET", ["admin.js"] | ["demo", "admin.js"]) => {
                file(headers, JS, include_str!("../../public/admin.js"))
            }
            ("GET", ["prefs.js"] | ["demo", "prefs.js"]) => file(headers, JS, PREFS_JS),
            ("GET", ["logo.svg"] | ["demo", "logo.svg"]) => {
                file(headers, SVG, include_str!("../../public/logo.svg"))
            }
            ("GET", ["guide", "techcombank.svg"] | ["demo", "guide", "techcombank.svg"]) => {
                file(headers, SVG, include_str!("../../public/guide/techcombank.svg"))
            }
            ("GET", ["guide", "vietcombank.svg"] | ["demo", "guide", "vietcombank.svg"]) => {
                file(headers, SVG, include_str!("../../public/guide/vietcombank.svg"))
            }
            ("GET", ["login.js"]) => file(headers, JS, include_str!("../../public/login.js")),
            ("GET", ["queues.js"]) => file(headers, JS, include_str!("../../public/queues.js")),
            ("GET", ["demo", "kit.js"]) => file(headers, JS, include_str!("../../public/demo/kit.js")),
            ("GET", ["demo", "demo.js"]) => file(headers, JS, include_str!("../../public/demo/demo.js")),

            // API for the owner's apps
            ("GET", ["payments"]) => ok(app.payments.list()),
            ("GET", ["api", "payment-requests", "targets"]) => ok(app.checkout.targets()),
            ("POST", ["api", "payment-requests"]) => {
                let body: Value = read(headers, body).await?;
                let gateway = body["gatewayName"].as_str().unwrap_or_default();
                created(app.checkout.create(integer(&body["amount"]), gateway)?)
            }
            ("GET", ["api", "payment-requests", _]) => ok(app.checkout.get(&param(2)?)?),
            ("POST", ["api", "payment-requests", _, "verify"]) => {
                created(app.checkout.verify(&param(2)?).await?)
            }
            ("POST", ["gateways", "scan"]) => {
                let body: Value = read(headers, body).await?;
                let name = body["name"].as_str().unwrap_or_default().trim();
                ok(json!({ "payments": self.manual_scan(name).await? }))
            }
            ("GET", ["gateways", "stop-gate"]) => {
                // At most a year: a longer pause is a typing mistake.
                let seconds = query("time_in_sec")
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|seconds| seconds.is_finite())
                    .unwrap_or(0.0)
                    .clamp(0.0, 31_536_000.0);
                let pause = Duration::from_secs_f64(seconds);
                app.gates.stop_cron(&query("name").unwrap_or_default(), pause)?;
                ok(json!({
                    "message": "ok",
                    "next_run": (vn_now() + pause).format("%d-%m-%Y %H:%M:%S").to_string(),
                }))
            }

            // Public: merchants use their webhook token and only see payments of that webhook.
            ("POST", ["api", "public", "check"]) => {
                let webhook = bearer(headers)
                    .and_then(|token| app.webhooks.find_by_token(token.trim()))
                    .ok_or_else(|| AppError::unauthorized("Invalid token"))?;
                let body: Value = read(headers, body).await?;
                let payment = app
                    .checkout
                    .find_transfer(
                        &js_string(&body["content"]),
                        integer(&body["amount"]),
                        webhook.conditions.as_ref(),
                    )
                    .await?;
                ok(json!({ "paid": payment.is_some(), "payment": payment }))
            }
            // Telegram: the bots check the secret themselves.
            ("POST", ["bot", _]) => {
                let secret = headers
                    .get("x-telegram-bot-api-secret-token")
                    .and_then(|secret| secret.to_str().ok());
                app.bots.telegram_update(secret, &read(headers, body).await?);
                created(json!({ "status": "ok" }))
            }

            // Dashboard
            ("GET", ["api", "admin", "me"]) => ok(json!({
                "user": user,
                "passwordLogin": self.auth.uses_password(),
                "loginDisabled": app.settings.admin_auth_disabled,
                "simulator": app.gates.is_simulator_on(),
                "mcpWrite": app.mcp_write.load(Relaxed),
                "captchaService": !app.gates.needs_owner(GateType::Mbbank),
            })),
            ("GET", ["api", "admin", "settings"]) => ok(self.settings()),
            ("PUT", ["api", "admin", "settings", "scan"]) => {
                ok(self.save_scan_settings(read(headers, body).await?).await?)
            }
            ("PUT", ["api", "admin", "settings", "simulator"]) => {
                let body: Value = read(headers, body).await?;
                ok(self.save_simulator(&body).await?)
            }
            ("PUT", ["api", "admin", "settings", "mcp-write"]) => {
                let body: Value = read(headers, body).await?;
                ok(self.save_mcp_write(&body).await?)
            }
            ("POST", ["api", "admin", "device-id"]) => {
                let body: Value = read(headers, body).await?;
                created(self.find_device(&body)?)
            }
            ("GET", ["api", "admin", "device-id"]) => ok(app.devices.state()),
            ("DELETE", ["api", "admin", "device-id"]) => {
                ok(json!({ "closed": app.devices.close(&query("id").unwrap_or_default()) }))
            }
            ("GET", ["api", "admin", "overview"]) => ok(self.overview()?),
            ("GET", ["api", "admin", "stats"]) => {
                let today = vn_now().date_naive();
                let (first, last) =
                    days(query("from"), query("to"))?.unwrap_or((today - TimeDelta::days(29), today));
                ok(app.payments.totals(first, last)?)
            }
            ("GET", ["api", "admin", "banks"]) => ok(self.banks()?),
            ("POST", ["api", "admin", "banks"]) => {
                created(self.create_bank(read(headers, body).await?).await?)
            }
            ("PATCH", ["api", "admin", "banks", _]) => {
                ok(self.update_bank(&param(3)?, read(headers, body).await?).await?)
            }
            ("PATCH", ["api", "admin", "banks", _, "toggle"]) => {
                let body: Value = read(headers, body).await?;
                ok(self.toggle_bank(&param(3)?, enabled(&body)?).await?)
            }
            ("POST", ["api", "admin", "banks", _, "login"]) => created(app.gates.start_login(&param(3)?)?),
            ("GET", ["api", "admin", "banks", _, "login"]) => ok(app.gates.login_state(&param(3)?)?),
            ("POST", ["api", "admin", "banks", _, "login", "answer"]) => {
                let body: Value = read(headers, body).await?;
                created(self.answer_login(&param(3)?, &body)?)
            }
            ("GET", ["api", "admin", "transactions"]) => {
                let limit = query("limit").and_then(|text| text.trim().parse().ok());
                let days = days(query("from"), query("to"))?;
                ok(self.transactions(query("query").as_deref(), query("gate").as_deref(), limit, days)?)
            }
            ("POST", ["api", "admin", "simulate"]) => {
                let body: Value = read(headers, body).await?;
                let content = js_string(&body["content"]);
                created(app.gates.simulate_payment(integer(&body["amount"]), &content)?)
            }
            ("GET", ["api", "admin", "webhooks"]) => ok(app.webhooks.list()),
            ("POST", ["api", "admin", "webhooks"]) => {
                created(app.webhooks.save(read(headers, body).await?, None).await?)
            }
            ("PATCH", ["api", "admin", "webhooks", _]) => ok(app
                .webhooks
                .save(read(headers, body).await?, Some(&param(3)?))
                .await?),
            ("DELETE", ["api", "admin", "webhooks", _]) => {
                let name = param(3)?;
                app.webhooks.remove(&name).await?;
                if let Err(error) = app.jobs.cancel_target(JobKind::Webhook, &name) {
                    tracing::error!("Could not cancel old jobs for webhook {name}: {error}");
                }
                ok(json!({ "deleted": true }))
            }
            ("POST", ["api", "admin", "webhooks", _, "test"]) => {
                created(app.webhooks.test(&param(3)?).await?)
            }
            ("GET", ["api", "admin", "bots"]) => ok(app.bots.list()),
            ("POST", ["api", "admin", "bots"]) => {
                created(app.bots.save(read(headers, body).await?, None).await?)
            }
            ("PATCH", ["api", "admin", "bots", _]) => ok(app
                .bots
                .save(read(headers, body).await?, Some(&param(3)?))
                .await?),
            ("DELETE", ["api", "admin", "bots", _]) => {
                let name = param(3)?;
                app.bots.remove(&name).await?;
                if let Err(error) = app.jobs.cancel_target(JobKind::Bot, &name) {
                    tracing::error!("Could not cancel old jobs for bot {name}: {error}");
                }
                ok(json!({ "deleted": true }))
            }
            ("POST", ["api", "admin", "bots", _, "test"]) => created(app.bots.test(&param(3)?).await?),
            ("POST", ["api", "admin", "telegram-link"]) => {
                created(app.bots.start_link(read(headers, body).await?).await?)
            }
            ("GET", ["api", "admin", "telegram-link", _]) => ok(app.bots.link_state(&param(3)?)?),
            ("GET", ["api", "admin", "jobs"]) => ok(app
                .jobs
                .list(200, query("state").filter(|state| !state.is_empty()).as_deref())?),
            ("POST", ["api", "admin", "jobs", kind @ ("webhook" | "bot"), _, "retry"]) => {
                let kind = match *kind {
                    "bot" => JobKind::Bot,
                    _ => JobKind::Webhook,
                };
                app.jobs.retry(kind, &param(4)?)?;
                created(json!({ "ok": true }))
            }

            ("POST", ["mcp"]) => self.mcp(headers, read_bytes(body).await?).await,
            (_, ["mcp"]) => (
                StatusCode::METHOD_NOT_ALLOWED,
                Json(json!({ "error": "Method not allowed" })),
            )
                .into_response(),
            _ => return Err(AppError::not_found(format!("Cannot {} {path}", parts.method))),
        })
    }

    async fn manual_scan(&self, name: &str) -> Result<Vec<Payment>> {
        if name.is_empty() {
            return Err(AppError::bad_request("Missing gateway name"));
        }
        {
            let mut scans = self.manual_scans.lock().unwrap();
            let waited = scans.get(name).map_or(MANUAL_SCAN_COOLDOWN, Instant::elapsed);
            if waited < MANUAL_SCAN_COOLDOWN {
                return Err(AppError {
                    extra: Some(json!({
                        "retryAfterSeconds": (MANUAL_SCAN_COOLDOWN - waited).as_secs_f64().ceil() as u64,
                    })),
                    ..AppError::new(
                        StatusCode::TOO_MANY_REQUESTS,
                        "This gateway was just checked, please wait a moment",
                    )
                });
            }
            scans.insert(name.to_owned(), Instant::now());
        }
        let result = self.app.gates.scan(name).await;
        // A bank that fails must rest too; only names that do not exist are not worth keeping.
        if result.as_ref().is_err_and(AppError::is_not_found) {
            self.manual_scans.lock().unwrap().remove(name);
        }
        // With the ids that the webhooks told.
        let stored = &self.app.payments;
        Ok(result?.iter().map(|payment| stored.stored(payment)).collect())
    }
}

fn enabled(body: &Value) -> Result<bool> {
    let enabled = body["enabled"].as_bool();
    enabled.ok_or_else(|| AppError::bad_request("enabled must be true or false"))
}

/// Both days are included; None when neither is given.
fn days(from: Option<String>, to: Option<String>) -> Result<Option<(NaiveDate, NaiveDate)>> {
    let given = |day: &Option<String>| day.as_ref().is_some_and(|day| !day.is_empty());
    if !given(&from) && !given(&to) {
        return Ok(None);
    }
    let day = |text: Option<String>| {
        let day = text.unwrap_or_default().parse::<NaiveDate>().ok()?;
        // Far beyond any transfer; the first and last days that exist cannot be calculated with.
        (2000..3000).contains(&day.year()).then_some(day)
    };
    match (day(from), day(to)) {
        (Some(from), Some(to)) if from <= to && to - from <= TimeDelta::days(366) => Ok(Some((from, to))),
        _ => Err(AppError::bad_request(
            "Choose a start date and an end date, at most a year apart",
        )),
    }
}

fn ok(value: impl Serialize) -> Response {
    // Payments and settings have no place in the cache of a browser or proxy.
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn created(value: impl Serialize) -> Response {
    (StatusCode::CREATED, ok(value)).into_response()
}

fn redirect(to: &'static str) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

fn set_cookie(response: &mut Response, cookie: String) {
    if let Ok(cookie) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
}

fn page(headers: &HeaderMap, html: &str) -> Response {
    let mut response = file(headers, HTML, html);
    let headers = response.headers_mut();
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PAGE_CSP),
    );
    response
}

fn file(headers: &HeaderMap, kind: &'static str, text: &str) -> Response {
    let tag = format!("\"{}\"", &hex::encode(Sha256::digest(text))[..20]);
    let known = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|tags| tags.to_str().ok())
        .is_some_and(|tags| tags.contains(&tag));
    let caching = [
        (header::CACHE_CONTROL, "no-cache".to_owned()),
        (header::ETAG, tag),
    ];
    if known {
        return (StatusCode::NOT_MODIFIED, caching).into_response();
    }
    ([(header::CONTENT_TYPE, kind)], caching, text.to_owned()).into_response()
}

/// The dashboard with made-up data: its scripts are swapped and it cannot call the API.
fn demo_html() -> String {
    ADMIN_HTML
        .replace("href=\"/logo.svg", "href=\"/demo/logo.svg")
        .replace("href=\"/admin.css", "href=\"/demo/admin.css")
        .replace("src=\"/prefs.js", "src=\"/demo/prefs.js")
        .replace("<script src=\"/admin.js", "<script src=\"/demo/kit.js\" defer></script>\n    <script src=\"/demo/demo.js\" defer></script>\n    <script src=\"/demo/admin.js")
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Cloudflare Access may let its cookie travel with requests that other sites make, so a
/// change must come from the dashboard. Browsers say so themselves; other clients send nothing.
fn check_same_site(headers: &HeaderMap) -> Result<()> {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let is_ours = match (text("sec-fetch-site"), text("origin")) {
        (Some(site), _) => site == "same-origin" || site == "none",
        // Browsers leave the first one out where the address is not https:// or localhost.
        (None, Some(origin)) => {
            let from = origin.split_once("://").map(|(_, host)| host);
            from.is_some() && (from == text("host") || from == text("x-forwarded-host"))
        }
        (None, None) => true,
    };
    if is_ours {
        return Ok(());
    }
    Err(AppError::new(
        StatusCode::FORBIDDEN,
        "The request came from another website",
    ))
}

async fn read_bytes(body: Body) -> Result<Bytes> {
    match tokio::time::timeout(BODY_TIMEOUT, axum::body::to_bytes(body, BODY_LIMIT)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(AppError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The request body is too large",
        )),
        Err(_) => Err(AppError::new(
            StatusCode::REQUEST_TIMEOUT,
            "The request body was sent too slowly",
        )),
    }
}

fn is_type(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case(expected))
}

/// A JSON object or a form; anything else counts as an empty object, like in Express.
async fn read<T: DeserializeOwned>(headers: &HeaderMap, body: Body) -> Result<T> {
    let bytes = read_bytes(body).await?;
    let value = if is_type(headers, "application/x-www-form-urlencoded") {
        url::form_urlencoded::parse(&bytes)
            .map(|(key, value)| (key.into_owned(), Value::String(value.into_owned())))
            .collect()
    } else if is_type(headers, "application/json") && !bytes.is_empty() {
        serde_json::from_slice(&bytes).map_err(|_| AppError::bad_request("Invalid JSON"))?
    } else {
        json!({})
    };
    let value = if value.is_object() { value } else { json!({}) };
    serde_json::from_value(value)
        .map_err(|_| AppError::bad_request("A field in the request has the wrong type"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_body_that_never_ends_is_given_up() {
        let start = tokio::time::Instant::now();
        let stalled = futures::stream::pending::<std::io::Result<Bytes>>();
        let error = read_bytes(Body::from_stream(stalled)).await.unwrap_err();
        assert_eq!(error.status, StatusCode::REQUEST_TIMEOUT);
        assert_eq!(start.elapsed(), BODY_TIMEOUT);
    }

    #[tokio::test]
    async fn updates_keep_pending_jobs_and_deletes_cancel_them() {
        use crate::jobs::{JobState, NewJob};
        use crate::settings::Settings;
        use axum::routing::post;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tower::ServiceExt;

        async fn serve(router: Router) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            base
        }

        let old_base =
            serve(Router::new().route("/hook", post(|| async { StatusCode::INTERNAL_SERVER_ERROR }))).await;
        let new_hits = Arc::new(AtomicUsize::new(0));
        let nh = new_hits.clone();
        let new_base = serve(Router::new().route(
            "/hook",
            post(move || {
                let nh = nh.clone();
                async move {
                    nh.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        ))
        .await;

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yml");
        std::fs::write(&config, "gateways: {}\n").unwrap();
        let password = "admin-test-password";
        let vars: HashMap<String, String> = [
            ("GATEWAY_API_TOKEN", "api-token-api-token-api-token-123456"),
            ("ADMIN_PASSWORD", password),
            ("GATEWAY_PRELOGIN", "false"),
            ("SIMULATOR", "true"),
            ("PAYMENT_CONFIG_PATH", config.to_str().unwrap()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let app = App::start(Settings::from_vars(&vars).unwrap()).unwrap();
        app.mcp_write.store(true, Relaxed);
        let router = super::router(app.clone());

        let send = |method: &'static str, path: String, body: Value| {
            let router = router.clone();
            async move {
                let req = axum::http::Request::builder()
                    .method(method)
                    .uri(&path)
                    .header(header::AUTHORIZATION, format!("Bearer {password}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let res = router.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
                let text = String::from_utf8(bytes.to_vec()).unwrap();
                (status, text)
            }
        };
        let tool = |name: &'static str, arguments: Value| {
            let body = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            });
            async move {
                let (status, text) = send("POST", "/mcp".into(), body).await;
                assert_eq!(status, StatusCode::OK, "{text}");
                let val: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(val["result"]["isError"], true, "{text}");
            }
        };
        let wait_job = |kind: JobKind, tx_id: &str, check: fn(JobState, u32) -> bool| {
            let app = app.clone();
            let tx_id = tx_id.to_string();
            async move {
                for _ in 0..200 {
                    if let Some(job) = app
                        .jobs
                        .list(50, None)
                        .unwrap()
                        .into_iter()
                        .find(|j| j.kind == kind && j.payment.transaction_id == tx_id)
                    {
                        if check(job.state, job.attempts) {
                            return job;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                panic!(
                    "job {tx_id} did not reach expected state: {:?}",
                    app.jobs.list(50, None).unwrap()
                );
            }
        };
        let enqueue = |kind: JobKind, target: &str, tx_id: &str| {
            let payment = Payment {
                transaction_id: tx_id.into(),
                content: "PAY 100".into(),
                amount: 10_000,
                date: chrono::Utc::now(),
                gate: GateType::Test,
                account_receiver: "123456".into(),
            };
            let target = target.to_string();
            app.payments
                .add(&[payment], |p| {
                    vec![NewJob {
                        kind,
                        target: target.clone(),
                        payment: p.clone(),
                    }]
                })
                .unwrap();
            app.jobs.wake();
        };

        // 1. REST PATCH webhook to another server keeps FT1 and delivers it to new_server.
        let (status, text) = send(
            "POST",
            "/api/admin/webhooks".into(),
            json!({
                "name": "shop",
                "url": format!("{old_base}/hook"),
                "token": "old-secret-token-1234"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        enqueue(JobKind::Webhook, "shop", "FT1");
        let ft1 = wait_job(JobKind::Webhook, "FT1", |s, a| s == JobState::Waiting && a >= 1).await;

        let (status, text) = send(
            "PATCH",
            "/api/admin/webhooks/shop".into(),
            json!({
                "url": format!("{new_base}/hook"),
                "token": "new-secret-token-5678"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(app
            .jobs
            .list(50, None)
            .unwrap()
            .iter()
            .any(|j| j.id == ft1.id && j.state == JobState::Waiting));
        app.jobs.retry(JobKind::Webhook, &ft1.id).unwrap();
        wait_job(JobKind::Webhook, "FT1", |s, _| s == JobState::Done).await;
        assert_eq!(new_hits.load(Ordering::SeqCst), 1);

        // 2. MCP update_webhook to another server keeps FT2 waiting.
        tool(
            "update_webhook",
            json!({
                "name": "shop",
                "url": format!("{old_base}/hook"),
                "token": "old-secret-token-9999"
            }),
        )
        .await;
        enqueue(JobKind::Webhook, "shop", "FT2");
        let ft2 = wait_job(JobKind::Webhook, "FT2", |s, a| s == JobState::Waiting && a >= 1).await;
        tool(
            "update_webhook",
            json!({
                "name": "shop",
                "url": format!("{new_base}/hook"),
                "token": "new-secret-token-8888"
            }),
        )
        .await;
        assert!(app
            .jobs
            .list(50, None)
            .unwrap()
            .iter()
            .any(|j| j.id == ft2.id && j.state == JobState::Waiting));

        // 3. REST DELETE webhook cancels waiting FT2 while keeping done FT1.
        let (status, text) = send("DELETE", "/api/admin/webhooks/shop".into(), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let remaining = app.jobs.list(50, None).unwrap();
        assert!(!remaining.iter().any(|j| j.id == ft2.id));
        assert!(remaining
            .iter()
            .any(|j| j.id == ft1.id && j.state == JobState::Done));

        // 4. MCP delete_webhook cancels waiting FT3.
        let (status, text) = send(
            "POST",
            "/api/admin/webhooks".into(),
            json!({
                "name": "mcp_shop",
                "url": format!("{old_base}/hook"),
                "token": "mcp-secret-token-1234"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        enqueue(JobKind::Webhook, "mcp_shop", "FT3");
        let ft3 = wait_job(JobKind::Webhook, "FT3", |s, a| s == JobState::Waiting && a >= 1).await;
        tool("delete_webhook", json!({ "name": "mcp_shop" })).await;
        assert!(!app.jobs.list(50, None).unwrap().iter().any(|j| j.id == ft3.id));

        // 5. Bot PATCH destination keeps FT4 waiting; DELETE bot cancels FT4.
        let (status, text) = send(
            "POST",
            "/api/admin/bots".into(),
            json!({
                "type": "DISCORD",
                "discordUrl": "https://discord.com/api/webhooks/123/token-old-123456",
                "enabled": false,
                "payments": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        enqueue(JobKind::Bot, "discord_1", "FT4");
        let ft4 = wait_job(JobKind::Bot, "FT4", |s, a| s == JobState::Waiting && a >= 1).await;
        let (status, text) = send(
            "PATCH",
            "/api/admin/bots/discord_1".into(),
            json!({
                "discordUrl": "https://discord.com/api/webhooks/456/token-new-654321"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(app
            .jobs
            .list(50, None)
            .unwrap()
            .iter()
            .any(|j| j.id == ft4.id && j.state == JobState::Waiting));
        let (status, text) = send("DELETE", "/api/admin/bots/discord_1".into(), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(!app.jobs.list(50, None).unwrap().iter().any(|j| j.id == ft4.id));
    }
}
