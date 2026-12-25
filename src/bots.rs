use crate::error::{AppError, Result};
use crate::gates::config::text_or_number;
use crate::gates::manager::GateManager;
use crate::http;
use crate::jobs::{JobKind, NewJob};
use crate::payment_config::PaymentConfig;
use crate::settings::{random_hex, Settings};
use crate::types::{vn_zone, Payment};
use crate::webhooks::Conditions;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::time::sleep;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum Platform {
    Telegram,
    Discord,
}

#[derive(Deserialize)]
struct Id(#[serde(deserialize_with = "text_or_number")] String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BotConfig {
    name: String,
    #[serde(rename = "type")]
    platform: Platform,
    token: String,
    #[serde(deserialize_with = "text_or_number")]
    chat_chanel_id: String,
    discord_group_id: Option<String>,
    conditions: Option<Conditions>,
    #[serde(default)]
    admin_ids: Vec<Id>,
}

struct Bot {
    config: BotConfig,
    base_url: String,
    client: http::Client,
    secret: String,
}

/// Telegram and Discord bots from config.yml.
pub struct Bots {
    items: Vec<Arc<Bot>>,
    domain: Option<String>,
    gates: OnceLock<Weak<GateManager>>,
}

impl Bots {
    pub fn load(config: &PaymentConfig, settings: Arc<Settings>) -> Result<Self> {
        let mut items = Vec::new();
        let client = http::client(None)?;
        for entry in config.section("bots")? {
            if entry.get("token").and_then(|v| v.as_str()) == Some("--") {
                continue;
            }
            let name = entry
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_owned();
            let invalid = || {
                AppError::internal(format!("config.yml is invalid: bots.{name} needs type TELEGRAM or DISCORD, chat_chanel_id, token and valid conditions"))
            };
            if entry.get("conditions").is_some_and(|c| !c.is_mapping()) {
                return Err(invalid());
            }
            let config: BotConfig = serde_norway::from_value(entry).map_err(|_| invalid())?;
            if config.name.is_empty()
                || config.token.trim().is_empty()
                || config.chat_chanel_id.trim().is_empty()
                || config.discord_group_id.as_ref().is_some_and(String::is_empty)
                || config.admin_ids.iter().any(|id| id.0.is_empty())
            {
                return Err(invalid());
            }
            let base_url = match config.platform {
                Platform::Telegram => "https://api.telegram.org",
                Platform::Discord => "https://discord.com/api",
            };
            items.push(Arc::new(Bot {
                config,
                base_url: base_url.into(),
                client: client.clone(),
                secret: random_hex(16),
            }));
        }
        Ok(Self {
            items,
            domain: settings.service_domain.clone(),
            gates: OnceLock::new(),
        })
    }

    /// Starts Telegram: a webhook when SERVICE_DOMAIN is set, polling otherwise.
    pub fn start(self: &Arc<Self>, gates: Arc<GateManager>) {
        let gates = Arc::downgrade(&gates);
        if self.gates.set(gates.clone()).is_err() {
            return;
        }
        for bot in &self.items {
            if bot.config.platform != Platform::Telegram {
                continue;
            }
            let bot = bot.clone();
            let gates = gates.clone();
            let domain = self.domain.clone();
            tokio::spawn(async move {
                if let Some(domain) = domain {
                    let body = json!({"url": format!("https://{domain}/bot/{}",bot.config.token), "secret_token": bot.secret});
                    if let Err(e) = bot.telegram("setWebhook", body).await {
                        tracing::error!("Could not set the Telegram webhook: {e}");
                    }
                } else {
                    bot.poll(gates).await;
                }
            });
        }
    }

    pub fn jobs_for(&self, payment: &Payment) -> Vec<NewJob> {
        self.items
            .iter()
            .filter(|b| b.config.conditions.as_ref().is_none_or(|c| c.matches(payment)))
            .map(|b| NewJob {
                kind: JobKind::Bot,
                target: b.config.name.clone(),
                payment: payment.clone(),
            })
            .collect()
    }

    /// One delivery attempt of a payment message.
    pub async fn deliver(&self, name: &str, payment: &Payment) -> Result<()> {
        let bot = self
            .items
            .iter()
            .find(|b| b.config.name == name)
            .ok_or_else(|| AppError::not_found("Bot not found"))?;
        let amount = format_amount(payment.amount);
        let content = &payment.content;
        let account = &payment.account_receiver;
        let gate =
            serde_json::to_value(payment.gate).map_err(|_| AppError::internal("Invalid gateway type"))?;
        let gate = gate.as_str().unwrap_or_default();
        let date = payment
            .date
            .with_timezone(&vn_zone())
            .format("%H:%M %d/%m/%Y")
            .to_string();
        let footer = format!("🗃 Transaction id: {}", payment.transaction_id);
        let (a, c) = match bot.config.platform {
            Platform::Telegram => ("", ""),
            Platform::Discord => ("*", "**"),
        };
        let text = format!("🔊 +{amount} {content}\r\n💰 Amount: {a}{amount}{a}\r\n📇 Description: {c}{content}{c}\r\n💳 Account: {account} ({gate})\r\n📅 Time: {date}\r\n{footer}\r\n---");
        match bot.config.platform {
            Platform::Telegram => bot.send(&text).await,
            Platform::Discord => {
                bot.discord(json!({
                    "content": text, "tts": false,
                    "embeds": [{
                        "title": format!("💳 ({gate}) - {account}"), "description": "\n", "color": 2326507,
                        "fields": [
                            {"name":"📅 Time", "value": date},
                            {"name":"💰 Amount:", "value": amount, "inline": true},
                            {"name":"📇 Description: ", "value": format!("```{content}```")}
                        ],
                        "footer": {"text": footer}
                    }], "components": [], "actions": {}
                }))
                .await
            }
        }
    }

    /// Sends a text to every bot in the background.
    pub fn announce(&self, text: String) {
        for bot in &self.items {
            let (bot, text) = (bot.clone(), text.clone());
            tokio::spawn(async move {
                if let Err(e) = bot.send(&text).await {
                    tracing::error!("Could not send the notification: {e}");
                }
            });
        }
    }

    /// POST /bot/{token} from Telegram; ignored unless token and secret match.
    pub fn telegram_update(&self, token: &str, secret: Option<&str>, update: Value) {
        let (Some(_), Some(gates), Some(secret)) = (&self.domain, self.gates.get(), secret) else {
            return;
        };
        for bot in &self.items {
            if bot.config.platform == Platform::Telegram
                && bool::from(
                    bot.config.token.as_bytes().ct_eq(token.as_bytes())
                        & bot.secret.as_bytes().ct_eq(secret.as_bytes()),
                )
            {
                bot.command(gates, &update);
            }
        }
    }
}

impl Bot {
    async fn send(&self, text: &str) -> Result<()> {
        match self.config.platform {
            Platform::Telegram => self
                .telegram(
                    "sendMessage",
                    json!({"chat_id": self.config.chat_chanel_id, "text": text}),
                )
                .await
                .map(|_| ()),
            Platform::Discord => self.discord(json!({"content":text})).await,
        }
    }

    async fn discord(&self, body: Value) -> Result<()> {
        // A Discord webhook: chat_chanel_id is its ID. The URL holds the token, so it is never logged.
        let response = self
            .client
            .post(format!(
                "{}/webhooks/{}/{}",
                self.base_url, self.config.chat_chanel_id, self.config.token
            ))
            .header(http::header::ACCEPT, "application/json, text/plain, */*")
            .header(http::header::USER_AGENT, "axios/1.23.0")
            .json(&body)
            .send()
            .await
            .map_err(|_| AppError::internal("Could not reach Discord"))?;
        if !response.status().is_success() {
            return Err(AppError::internal(format!(
                "Discord HTTP {}",
                response.status().as_u16()
            )));
        }
        Ok(())
    }

    async fn telegram(&self, method: &str, body: Value) -> Result<Value> {
        // Neither the request URL nor Telegram's error description is safe to log.
        let response = self
            .client
            .post(format!("{}/bot{}/{method}", self.base_url, self.config.token))
            .json(&body)
            .send()
            .await
            .map_err(|_| AppError::internal("Could not reach Telegram"))?;
        if !response.status().is_success() {
            return Err(AppError::internal(format!(
                "Telegram HTTP {}",
                response.status().as_u16()
            )));
        }
        let mut data: Value = response
            .json()
            .await
            .map_err(|_| AppError::internal("Invalid response from Telegram"))?;
        if data.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(AppError::internal("Telegram refused the request"));
        }
        Ok(data.get_mut("result").map(Value::take).unwrap_or_default())
    }

    async fn poll(self: Arc<Self>, gates: Weak<GateManager>) {
        let mut ready = false;
        let mut offset = 0;
        let mut delay = 1;
        while gates.strong_count() > 0 {
            let result = if !ready {
                self.telegram("deleteWebhook", json!({}))
                    .await
                    .map(|_| ready = true)
            } else {
                self.telegram("getUpdates", json!({"timeout":30,"offset":offset}))
                    .await
                    .and_then(|data| {
                        let updates = data
                            .as_array()
                            .ok_or_else(|| AppError::internal("Invalid response from Telegram"))?;
                        for update in updates {
                            if let Some(id) = update.get("update_id").and_then(Value::as_i64) {
                                offset = offset.max(id.saturating_add(1));
                                self.command(&gates, update);
                            }
                        }
                        Ok(())
                    })
            };
            if let Err(e) = result {
                tracing::warn!("Telegram polling: {e}");
                sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(60);
            } else {
                delay = 1;
            }
        }
    }

    fn command(self: &Arc<Self>, gates: &Weak<GateManager>, update: &Value) {
        let Some(message) = update.get("message") else {
            return;
        };
        let (Some(chat), Some(user), Some(text)) = (
            message.pointer("/chat/id"),
            message.pointer("/from/id"),
            message.get("text").and_then(Value::as_str),
        ) else {
            return;
        };
        let id = |v: &Value| match v {
            Value::Number(n) => Some(n.to_string()),
            Value::String(s) => Some(s.clone()),
            _ => None,
        };
        let (Some(chat_id), Some(user_id)) = (id(chat), id(user)) else {
            return;
        };
        let admin = self.config.admin_ids.iter().any(|id| id.0 == user_id);
        let reply = match text {
            "/chatid" => format!("Your chat id: {chat_id}"),
            "/userid" => format!("Your user id: {user_id}"),
            _ if admin && text.starts_with("/stopCron") => {
                let minutes = text.split(' ').nth(1).and_then(parse_minutes).unwrap_or(5);
                if let Some(gates) = gates.upgrade() {
                    gates.stop_all_cron(minutes);
                }
                format!("Stop cron job in {minutes}m")
            }
            _ if admin && text.starts_with("/startCron") => {
                if let Some(gates) = gates.upgrade() {
                    gates.start_all_cron();
                }
                "Start cron".into()
            }
            _ => return,
        };
        let bot = self.clone();
        let body = json!({"chat_id":chat, "text":reply});
        tokio::spawn(async move {
            if let Err(e) = bot.telegram("sendMessage", body).await {
                tracing::error!("Could not reply on Telegram: {e}");
            }
        });
    }
}

fn parse_minutes(s: &str) -> Option<u64> {
    let s = s.trim_start().trim_start_matches('+');
    let (digits, base) = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .map_or((s, 10), |hex| (hex, 16));
    let digits = digits.split(|c: char| !c.is_digit(base)).next()?;
    u64::from_str_radix(digits, base)
        .ok()
        .filter(|n| (1..=60).contains(n))
}

fn format_amount(amount: i64) -> String {
    let mut text = amount.to_string();
    let mut pos = text.len();
    while pos > 3 + usize::from(amount < 0) {
        pos -= 3;
        text.insert(pos, ',');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gates::manager::Events;
    use crate::proxy::Proxies;
    use crate::types::{parse_vn, GateType};
    use axum::{
        extract::OriginalUri,
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    struct Fake;
    impl Events for Fake {
        fn transfers_seen(&self, _: &[Payment]) -> bool {
            true
        }
    }
    #[async_trait::async_trait]
    impl crate::captcha::CaptchaSolver for Fake {
        async fn solve(&self, _: &str) -> anyhow::Result<String> {
            anyhow::bail!("no captcha")
        }
    }

    fn gates() -> Arc<GateManager> {
        GateManager::new(
            Arc::new(Settings::for_embedding("config.yml".into())),
            Arc::new(Fake),
            Proxies::default(),
            Arc::new(Fake),
        )
    }

    fn load(yaml: &str, domain: bool) -> Result<Bots> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        std::fs::write(&path, yaml).unwrap();
        let mut settings = Settings::for_embedding(path.clone());
        settings.service_domain = domain.then(|| "example.test".into());
        Bots::load(&PaymentConfig::new(path), Arc::new(settings))
    }

    #[test]
    fn invalid_bots_are_identified_without_secrets_and_samples_are_ignored() {
        assert!(load("bots:\n  sample: {token: '--'}", false)
            .unwrap()
            .items
            .is_empty());
        for entry in [
            "type: OTHER, chat_chanel_id: 123",
            "type: TELEGRAM",
            "type: DISCORD, chat_chanel_id: 123, admin_ids: [true]",
            "type: TELEGRAM, chat_chanel_id: 123, conditions: {}",
        ] {
            let error = load(&format!("bots:\n  broken: {{token: secret, {entry}}}"), false)
                .err()
                .unwrap();
            assert!(error.message.contains("broken") && !error.message.contains("secret"));
        }
        assert_eq!(format_amount(i64::MIN), "-9,223,372,036,854,775,808");
        assert_eq!(format_amount(0), "0");
    }

    struct Call {
        path: String,
        headers: HeaderMap,
        body: Value,
    }

    async fn setup(domain: bool) -> (Arc<Bots>, UnboundedReceiver<Call>) {
        let (tx, rx) = unbounded_channel();
        let app = Router::new().route("/{*path}",post(move |OriginalUri(uri):OriginalUri,headers:HeaderMap,Json(body):Json<Value>| {
            let tx = tx.clone();
            async move {
                let path = uri.path().to_owned();
                tx.send(Call {path:path.clone(),headers,body:body.clone()}).unwrap();
                if path.ends_with("getUpdates") {
                    if body["offset"] == 0 {return (StatusCode::OK,Json(json!({"ok":true,"result":[{"update_id":12,"message":{"from":{"id":123},"chat":{"id":42},"text":"/userid"}}]})));}
                    return (StatusCode::BAD_GATEWAY,Json(json!({"description":"secret"})));
                }
                if body["text"] == "fail" { return (StatusCode::OK, Json(json!({"ok":false,"description":"secret"}))); }
                (StatusCode::OK,Json(json!({"ok":true,"result":true})))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut bots = load("bots:\n  tele: {type: TELEGRAM, token: secret, chat_chanel_id: -123, admin_ids: [123, '789'], conditions: {content_regex: '^Pay', account_regex: '.*'}}\n  disc: {type: DISCORD, token: private, chat_chanel_id: '456'}",domain).unwrap();
        for bot in &mut bots.items {
            Arc::get_mut(bot).unwrap().base_url = base.clone();
        }
        (Arc::new(bots), rx)
    }

    #[tokio::test(start_paused = true)]
    async fn telegram_and_discord_payments_and_announcements() {
        let (bots, mut rx) = setup(true).await;
        let mut p = Payment {
            transaction_id: "FT1".into(),
            content: "PAY123".into(),
            amount: 1234567,
            date: parse_vn("01/05/2026 12:34:00", "%d/%m/%Y %H:%M:%S").unwrap(),
            gate: GateType::Mbbank,
            account_receiver: "0123".into(),
        };
        assert_eq!(bots.jobs_for(&p).len(), 2);
        bots.deliver("tele", &p).await.unwrap();
        let call = rx.recv().await.unwrap();
        assert_eq!(call.path, "/botsecret/sendMessage");
        assert_eq!(
            call.body,
            json!({"chat_id":"-123","text":"🔊 +1,234,567 PAY123\r\n💰 Amount: 1,234,567\r\n📇 Description: PAY123\r\n💳 Account: 0123 (MBBANK)\r\n📅 Time: 12:34 01/05/2026\r\n🗃 Transaction id: FT1\r\n---"})
        );
        bots.deliver("disc", &p).await.unwrap();
        let call = rx.recv().await.unwrap();
        assert_eq!(call.path, "/webhooks/456/private");
        assert!(!call.headers.contains_key("authorization"));
        assert!(call.body["content"]
            .as_str()
            .unwrap()
            .contains("*1,234,567*\r\n📇 Description: **PAY123**"));
        assert_eq!(call.body["embeds"][0]["fields"][2]["value"], "```PAY123```");
        p.content = "unrelated".into();
        assert_eq!(bots.jobs_for(&p).len(), 1);
        bots.announce("Gateway gate_1 has recovered".into());
        for _ in 0..2 {
            let body = rx.recv().await.unwrap().body;
            assert_eq!(
                body.get("text").or(body.get("content")).unwrap(),
                "Gateway gate_1 has recovered"
            );
        }
        let error = bots.items[0].send("fail").await.unwrap_err();
        assert!(!error.message.contains("secret"));
    }

    #[tokio::test(start_paused = true)]
    async fn webhook_authentication_and_admin_commands() {
        let (bots, mut rx) = setup(true).await;
        let gates = gates();
        bots.start(gates.clone());
        let call = rx.recv().await.unwrap();
        assert_eq!(call.path, "/botsecret/setWebhook");
        assert_eq!(call.body["url"], "https://example.test/bot/secret");
        let secret = call.body["secret_token"].as_str();
        assert!(secret.is_some());
        let message =
            |user: i64, text: &str| json!({"message":{"chat":{"id":42},"from":{"id":user},"text":text}});
        bots.telegram_update("secret", None, message(123, "/userid"));
        bots.telegram_update("other", secret, message(123, "/userid"));
        bots.telegram_update("secret", secret, message(999, "/stopCron"));
        for (user, cmd, reply) in [
            (999, "/chatid", "Your chat id: 42"),
            (999, "/userid", "Your user id: 999"),
            (123, "/stopCron 8m", "Stop cron job in 8m"),
            (789, "/stopCron 61", "Stop cron job in 5m"),
            (789, "/startCron", "Start cron"),
        ] {
            bots.telegram_update("secret", secret, message(user, cmd));
            let call = rx.recv().await.unwrap();
            assert_eq!(call.body, json!({"chat_id":42,"text":reply}));
        }
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn polling_deletes_webhook_advances_offset_and_backs_off() {
        let (bots, mut rx) = setup(false).await;
        let gates = gates();
        bots.start(gates.clone());
        assert_eq!(rx.recv().await.unwrap().path, "/botsecret/deleteWebhook");
        let poll = rx.recv().await.unwrap();
        assert_eq!(poll.path, "/botsecret/getUpdates");
        assert_eq!(poll.body, json!({"offset":0,"timeout":30}));
        for _ in 0..2 {
            let call = rx.recv().await.unwrap();
            if call.path.ends_with("sendMessage") {
                assert_eq!(call.body["text"], "Your user id: 123");
            } else {
                assert_eq!(call.body["offset"], 13);
            }
        }
        for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
            let now = tokio::time::Instant::now();
            assert_eq!(rx.recv().await.unwrap().body["offset"], 13);
            assert!(now.elapsed() >= Duration::from_secs(seconds));
            assert!(now.elapsed() < Duration::from_secs(seconds + 1));
        }
    }
}
