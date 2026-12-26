use super::login::{ChallengeKind, Owner, LOGIN_REQUIRED};
use super::{refused, session_ended, Bank, GateContext, LoginRefused};
use crate::{
    browser::{line_with, wait, Tab, ACB_UA},
    http,
    types::{parse_vn, readable, vn_now, GateType, Payment},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use async_trait::async_trait;
use chrono::Days;
use scraper::{Html, Selector};
use serde_json::json;
use std::{
    io::{self, IsTerminal, Write},
    sync::Arc,
    time::Duration,
};
use tokio::time::sleep;
use url::Url;
use wreq::cookie::Jar;

const SESSION_ERROR: &str = "ACB session is not initialized";
const DEVICE_ERROR:&str = "ACB requires new-device verification. Restart once with ACB_MANUAL_LOGIN=true or ACB_SAFEKEY_CONSOLE=true";
const CAPTCHA: &str = "/Captcha.jpg";
const WAIT: Duration = Duration::from_secs(30);

struct Session {
    jar: Arc<Jar>,
    id: String,
    processor: String,
}
pub struct Acb {
    base: String,
    session: Option<Session>,
    outage: bool,
}

#[cfg(unix)]
struct Echo(String);
#[cfg(unix)]
impl Echo {
    fn off() -> Result<Self> {
        use std::process::{Command, Stdio};
        let saved = Command::new("stty").arg("-g").stdin(Stdio::inherit()).output()?;
        ensure!(saved.status.success(), "Could not read the terminal settings");
        let guard = Self(String::from_utf8(saved.stdout)?.trim().to_string());
        ensure!(
            Command::new("stty").arg("-echo").status()?.success(),
            "Could not hide the ACB SafeKey input"
        );
        Ok(guard)
    }
}
#[cfg(unix)]
impl Drop for Echo {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty").arg(&self.0).status();
    }
}

fn valid_code(line: &str) -> bool {
    line.len() == 6 && line.bytes().all(|b| b.is_ascii_digit())
}

async fn safekey() -> Result<String> {
    static TERMINAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _lock = TERMINAL.lock().await;
    ensure!(io::stdin().is_terminal() && io::stdout().is_terminal(),"ACB Safekey requires an interactive terminal. Run the service attached to a terminal or use browser verification.");
    #[cfg(unix)]
    let _echo = Echo::off()?;
    #[cfg(windows)]
    eprintln!("Warning: the ACB SafeKey digits will be visible on screen.");
    loop {
        print!("Enter the 6-digit ACB SafeKey, then press Enter: ");
        io::stdout().flush()?;
        #[cfg(unix)]
        let line = {
            // A cancellable reader avoids leaving a blocking stdin task consuming the next OTP.
            let output = tokio::process::Command::new("head")
                .args(["-n", "1"])
                .stdin(std::process::Stdio::inherit())
                .kill_on_drop(true)
                .output()
                .await?;
            println!();
            ensure!(
                output.status.success() && !output.stdout.is_empty(),
                "Could not read the ACB SafeKey"
            );
            String::from_utf8(output.stdout).map_err(|_| anyhow!("Invalid ACB SafeKey"))?
        };
        #[cfg(not(unix))]
        let line = {
            use tokio::io::{AsyncBufReadExt, BufReader, Stdin};
            // Kept for good: a prompt that timed out leaves a read behind, which takes the next line.
            static INPUT: std::sync::LazyLock<tokio::sync::Mutex<BufReader<Stdin>>> =
                std::sync::LazyLock::new(|| tokio::sync::Mutex::new(BufReader::new(tokio::io::stdin())));
            let mut line = String::new();
            ensure!(
                INPUT.lock().await.read_line(&mut line).await? > 0,
                "Could not read the ACB SafeKey"
            );
            line
        };
        let code = line.trim_end_matches(['\r', '\n']);
        if valid_code(code) {
            return Ok(code.into());
        }
    }
}

async fn verify(tab: &Tab, cx: &GateContext, owner: Option<&Owner>) -> Result<()> {
    let by_code = cx.settings.acb_safekey_console || owner.is_some();
    if !by_code && !cx.settings.acb_manual_login {
        return Err(refused(DEVICE_ERROR.into()));
    }
    tab.until_visible("#safekey").await?;
    if tab.eval("document.querySelector('#safekey').checked").await? != true {
        tab.click("#safekey").await?;
    }
    tab.click("#button").await?;
    if by_code {
        tab.until_visible("#digit-1").await?;
        let code = match owner {
            Some(owner) => {
                let message = "Enter the 6-digit ACB SafeKey";
                owner.ask(ChallengeKind::Otp, message, None).await?
            }
            None => wait(Duration::from_secs(300), "the ACB SafeKey", safekey()).await?,
        };
        submit_code(tab, &code).await?;
    } else {
        tracing::info!("Complete ACB Safekey verification in the opened browser window");
    }
    let approved = wait(
        if by_code { WAIT } else { Duration::from_secs(300) },
        "ACB Safekey verification",
        async {
            while !tab.text().await.unwrap_or_default().contains(&cx.config.account) {
                sleep(Duration::from_millis(150)).await;
            }
            Ok(())
        },
    )
    .await;
    if approved.is_err() {
        let words = [
            "không đúng",
            "không hợp lệ",
            "hết hiệu lực",
            "hết hạn",
            "quá thời gian",
        ];
        let text = tab.text().await.unwrap_or_default();
        let reason = line_with(&text, &words).map_or_else(String::new, |line| format!(": {line}"));
        bail!("ACB Safekey verification failed{reason}");
    }
    Ok(())
}

async fn submit_code(tab: &Tab, code: &str) -> Result<()> {
    ensure!(valid_code(code), "Invalid ACB SafeKey");
    for (i, digit) in code.chars().enumerate() {
        tab.fill(&format!("#digit-{}", i + 1), &digit.to_string()).await?;
    }
    // The legacy form posts a hidden field in addition to the six visible inputs.
    tab.eval(&format!("(()=>{{const field=document.querySelector('#EdtOtp'); if(field) field.setAttribute('value',{});return true}})()",json!(code))).await?;
    tab.click("#button").await
}

impl Acb {
    pub fn new() -> Self {
        Self {
            base: "https://online.acb.com.vn/acbib/".into(),
            session: None,
            outage: false,
        }
    }

    /// The owner types the captcha and the SafeKey when there is no captcha service.
    async fn sign_in(&self, cx: &GateContext, owner: Option<&Owner>) -> Result<Session> {
        let tab = Tab::open(cx).await?;
        let mut captcha = tab.response(CAPTCHA, 30).await?;
        tab.goto(&format!("{}Request", self.base), 30).await?;
        for attempt in 1..=3 {
            let image = captcha.await.map_err(|e| {
                if attempt > 1 {
                    anyhow!("ACB login failed: captcha was not refreshed")
                } else {
                    e
                }
            })?;
            let answer = match owner {
                Some(owner) => owner.ask_captcha(&image).await?,
                None => cx.captcha.solve(&image).await?,
            };
            tab.fill("#user-name", cx.config.login_id()).await?;
            tab.fill("#password", cx.config.password()).await?;
            tab.fill("#security-code", &answer).await?;
            captcha = tab.response(CAPTCHA, 30).await?;
            tab.eval("window.__acbForm = true").await?;
            tab.press("Enter").await?;
            let answered = wait(WAIT, "the ACB login result", async {
                loop {
                    // Asked before reading the text, or it could still be the old page's.
                    let loaded = tab
                        .eval("!window.__acbForm && document.readyState !== 'loading'")
                        .await
                        .is_ok_and(|loaded| loaded == true);
                    if let Ok(text) = tab.text().await {
                        if !text.is_empty()
                            && (loaded
                                || text.contains(&cx.config.account)
                                || text.contains("thiết bị hoặc trình duyệt mới"))
                        {
                            return Ok(text);
                        }
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
            // The page may refuse without loading a new one; it still says why.
            let text = match answered {
                Ok(text) => text,
                Err(_) => tab.text().await?,
            };
            if text.contains(&cx.config.account) {
                break;
            }
            if text.contains("thiết bị hoặc trình duyệt mới") {
                verify(&tab, cx, owner).await.map_err(|error| match owner {
                    // Every scan would send the password and ask for another SafeKey.
                    None if !error.is::<LoginRefused>() => LoginRefused {
                        message: error.to_string(),
                        for_good: false,
                    }
                    .into(),
                    _ => error,
                })?;
                break;
            }
            if text.contains("Sai mã xác thực") {
                ensure!(attempt < 3, "ACB login failed: captcha is invalid");
                continue;
            }
            let reason = line_with(&text, &["không đúng", "không hợp lệ", "bị khóa"])
                .unwrap_or_else(|| "Unknown login error".into());
            return Err(refused(format!("ACB login failed: {reason}")));
        }
        let link = tab.eval(&format!("[...document.querySelectorAll('a[href]')].find(e=>e.innerText.includes({}))?.getAttribute('href') || ''",json!(cx.config.account))).await?;
        // Not a plain error, or the next scan would log in again at once.
        let href = link
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| refused("ACB account link was not found after login".into()))?;
        let base = Url::parse(&self.base)?;
        let dashboard = base
            .join(href)
            .map_err(|_| anyhow!("ACB account link is invalid"))?;
        ensure!(base.origin() == dashboard.origin(), "ACB account link is invalid");
        let jar = Arc::new(Jar::default());
        for cookie in tab.cookies().await? {
            jar.add(format!("{}={}; Path=/", cookie.name, cookie.value), base.as_str());
        }
        drop(tab);
        let body = client(cx, &jar)?
            .get(dashboard.as_str())
            .send()
            .await
            .map_err(wreq::Error::without_uri)?
            .error_for_status()
            .map_err(wreq::Error::without_uri)?
            .text()
            .await
            .map_err(wreq::Error::without_uri)?;
        let html = Html::parse_document(&body);
        let hidden = |name: &str| {
            let selector = Selector::parse(&format!("input[type=hidden][name={name}]")).ok()?;
            let value = html.select(&selector).next()?.attr("value")?;
            Some(value.to_owned()).filter(|value| !value.is_empty())
        };
        match (hidden("dse_sessionId"), hidden("dse_processorId")) {
            (Some(id), Some(processor)) => Ok(Session { jar, id, processor }),
            // Takes a pause: a page that ACB has changed will not be any better in a second.
            _ => Err(refused(SESSION_ERROR.into())),
        }
    }

    async fn fetch(&self, cx: &GateContext) -> Result<Vec<Payment>> {
        let session = self.session.as_ref().context(SESSION_ERROR)?;
        let now = vn_now();
        let from = (now - Days::new(cx.config.get_transaction_day_limit.into()))
            .format("%d/%m/%Y")
            .to_string();
        let to = (now + Days::new(1)).format("%d/%m/%Y").to_string();
        let form = [
            ("dse_sessionId", session.id.as_str()),
            ("dse_applicationId", "-1"),
            ("dse_operationName", "ibkacctDetailProc"),
            ("dse_pageId", "4"),
            ("dse_processorState", "acctDetailPage"),
            ("dse_processorId", session.processor.as_str()),
            ("dse_errorPage", "/ibk/acctinquiry/trans.jsp"),
            ("AccountNbr", cx.config.account.as_str()),
            ("virtualAccount", ""),
            ("storeName", ""),
            ("CheckRef", "false"),
            ("EdtRef", ""),
            ("activeDatetimeYN", "N"),
            ("dse_nextEventName", "byDate"),
            ("FromDate", &from),
            ("ToDate", &to),
        ];
        let body = client(cx, &session.jar)?
            .post(format!("{}Request", self.base))
            .form(&form)
            .send()
            .await
            .map_err(wreq::Error::without_uri)?
            .error_for_status()
            .map_err(wreq::Error::without_uri)?
            .text()
            .await
            .map_err(wreq::Error::without_uri)?;
        parse_history(&body, &cx.config.account)
    }
}

fn client(cx: &GateContext, jar: &Arc<Jar>) -> Result<http::Client> {
    Ok(http::builder(cx.proxy.as_ref())?
        .cookie_provider(jar.clone())
        .user_agent(ACB_UA)
        .redirect(wreq::redirect::Policy::limited(10))
        .build()?)
}

fn parse_history(body: &str, account: &str) -> Result<Vec<Payment>> {
    let html = Html::parse_document(body);
    let table = html
        .select(&Selector::parse("#table1").unwrap())
        .next()
        .context("ACB transaction history table was not found; the session may have expired")?;
    let tr = Selector::parse("tr").unwrap();
    let td = Selector::parse("td").unwrap();
    let content = Selector::parse("td[colspan='4']").unwrap();
    let mut rows = table.select(&tr).skip(1);
    let mut payments = Vec::new();
    while let (Some(row), Some(details)) = (rows.next(), rows.next()) {
        let cells: Vec<_> = row
            .select(&td)
            .map(|c| c.text().collect::<String>().trim().to_string())
            .collect();
        let [_, raw, id, debit, credit, _] = cells.as_slice() else {
            continue;
        };
        if !debit.is_empty() {
            continue;
        }
        let format = "%d/%m/%Y %H:%M:%S";
        let date = parse_vn(raw, format).or_else(|| parse_vn(&format!("{raw} 00:00:00"), format));
        let Some(date) = readable(date) else {
            continue;
        };
        let digits = credit.replace('.', "");
        let number = digits.trim_start_matches(['+', '-']);
        let prefix = number
            .split_once(|c: char| !c.is_ascii_digit())
            .map_or(number, |(n, _)| n);
        let Ok(amount) = prefix.parse::<i64>() else {
            continue;
        };
        payments.push(Payment {
            transaction_id: format!("acbbank-{id}"),
            date,
            amount: if digits.starts_with('-') { -amount } else { amount },
            content: details
                .select(&content)
                .next()
                .map(|c| c.text().collect::<String>().trim().to_string())
                .unwrap_or_default(),
            gate: GateType::Acbbank,
            account_receiver: account.into(),
        });
    }
    Ok(payments)
}

#[async_trait]
impl Bank for Acb {
    async fn prepare(&mut self, cx: &GateContext) -> Result<()> {
        if self.session.is_none() {
            ensure!(cx.captcha.available(), LOGIN_REQUIRED);
            self.session = Some(self.sign_in(cx, None).await?);
        }
        Ok(())
    }
    fn has_session(&self) -> bool {
        self.session.is_some()
    }
    async fn login(&mut self, cx: &GateContext, owner: &Owner) -> Result<()> {
        self.session = Some(self.sign_in(cx, Some(owner)).await?);
        sleep(Duration::from_secs(1)).await;
        Ok(())
    }
    async fn history(&mut self, cx: &GateContext) -> Result<Vec<Payment>> {
        let is_new = self.session.is_none();
        if is_new {
            self.prepare(cx).await?;
            sleep(Duration::from_secs(1)).await;
        }
        let result = self.fetch(cx).await;
        let ended = session_ended(result.as_ref().err(), &mut self.outage);
        let Err(error) = &result else { return result };
        if !cx.captcha.available() {
            // Only the owner can log in again, so not for a bank that is down or an answer that
            // broke off.
            let broke_off = error.downcast_ref().is_some_and(wreq::Error::is_decode);
            if !http::is_outage(error) && !broke_off {
                self.session = None;
            }
            return result;
        }
        if !ended {
            return result;
        }
        self.session = None;
        if is_new {
            // Another login a moment later would not help either.
            return result;
        }
        tracing::warn!("ACBBankService history request failed, refreshing session");
        self.prepare(cx).await?;
        sleep(Duration::from_secs(1)).await;
        let result = self.fetch(cx).await;
        if result.is_err() {
            self.session = None;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::tests::{answer, context, serve, NoCaptchaService};
    use axum::{
        http::HeaderMap,
        response::{Html, Redirect},
        routing::{get, post},
        Form, Router,
    };
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
    };
    const ROW:&str = "<tr><td>02/11/2024</td><td>01/11/2024 23:37:01</td><td>2832</td><td>&nbsp;</td><td>20.000</td><td>100.000</td></tr><tr><td></td><td colspan=4>NGUYEN VAN A CHUYEN TIEN GD 000001-110124 23:37:00</td><td></td></tr>";
    const EMPTY: &str = "<table id=table1><tr><th>Header</th></tr></table>";
    #[test]
    fn paired_rows() {
        let mut config = super::super::config::GateConfig::for_test(GateType::Acbbank);
        config.account = "test-account".into();
        assert!(Acb::new().session.is_none());
        assert!(parse_history(EMPTY, &config.account).unwrap().is_empty());
        assert_eq!(
            parse_history("<html>Login</html>", &config.account)
                .unwrap_err()
                .to_string(),
            "ACB transaction history table was not found; the session may have expired"
        );
        let invalid = ROW.replace("20.000", "abc");
        let debit = ROW.replace("&nbsp;", "50.000");
        let bad_date = ROW.replace("01/11/2024", "31/02/2024");
        let html = format!("<table id=table1><tr><th>Header</th></tr>{invalid}{bad_date}{debit}{ROW}<tr><td>partial</td></tr></table>");
        assert_eq!(
            parse_history(&html, &config.account).unwrap(),
            vec![Payment {
                date: "2024-11-01T16:37:01Z".parse().unwrap(),
                transaction_id: "acbbank-2832".into(),
                amount: 20000,
                content: "NGUYEN VAN A CHUYEN TIEN GD 000001-110124 23:37:00".into(),
                gate: GateType::Acbbank,
                account_receiver: "test-account".into()
            }]
        );
    }

    const LOGIN: &str = r#"<meta charset=utf-8><form method=post action=/login>
        <input id=user-name name=user><input id=password type=password name=pass>
        <img src=/Captcha.jpg><input id=security-code name=code><button>Đăng nhập</button></form>"#;
    fn router() -> Router {
        Router::new().route("/Request",get(||async{Html(LOGIN)})).route("/Captcha.jpg",get(||async {
            use base64::{Engine,engine::general_purpose::STANDARD};
            ([("content-type","image/png"),("cache-control","no-store")],STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=").unwrap())
        }))
    }
    #[tokio::test]
    async fn expired_session_captcha_cookie_and_post_redirect() -> Result<()> {
        let (cx, dir) = context(GateType::Acbbank);
        let calls = Arc::new(AtomicUsize::new(0));
        let submits = calls.clone();
        let scans = Arc::new(AtomicUsize::new(0));
        let history = scans.clone();
        let mut bank = Acb::new();
        bank.base = serve(router().route("/login",post(move |headers:HeaderMap,Form(body):Form<HashMap<String,String>>|async move {
            assert_eq!(headers["sec-ch-ua-platform"],"\"Windows\"");
            assert_eq!(headers["user-agent"],ACB_UA);
            assert_eq!((&body["user"][..],&body["pass"][..],&body["code"][..]),("user","pass","1234"));
            let page = if submits.fetch_add(1,SeqCst)==0 {format!("{LOGIN}Sai mã xác thực")} else {"<a href='detail'>123456789</a>".into()};
            ([("set-cookie","auth=test; HttpOnly; Path=/")],Html(page))
        })).route("/detail",get(|headers:HeaderMap|async move {
            assert_eq!(headers["cookie"],"auth=test");
            assert_eq!(headers["user-agent"],ACB_UA);
            ([("set-cookie","next=yes; Path=/")],Html("<input name=dse_sessionId value=new type=hidden><input type=hidden name=dse_processorId value=proc>"))
        })).route("/Request",post(move |headers:HeaderMap,Form(body):Form<HashMap<String,String>>|async move {
            let n=history.fetch_add(1,SeqCst);
            if n==0 {assert_eq!(body["dse_sessionId"],"expired"); return Redirect::to("/expired");}
            assert_eq!(body["dse_sessionId"],"new");
            assert_eq!(body["dse_processorId"],"proc");
            assert_eq!(body["AccountNbr"],"123456789");
            assert_eq!(body.len(),16);
            assert!(headers["cookie"].to_str().unwrap().contains("next=yes"));
            Redirect::to(if n==1 {"/history"} else {"/expired"})
        })).route("/expired",get(||async{Html(LOGIN)})).route("/history",get(||async{Html(EMPTY)}))).await+"/";
        bank.session = Some(Session {
            jar: Arc::default(),
            id: "expired".into(),
            processor: "old".into(),
        });
        assert!(bank.history(&cx).await?.is_empty());
        assert_eq!(scans.load(SeqCst), 2);
        assert_eq!(calls.load(SeqCst), 2);
        assert!(dir.path().join("acb-gate_1").is_dir());
        assert!(bank
            .history(&cx)
            .await
            .unwrap_err()
            .to_string()
            .contains("history table"));
        assert_eq!(scans.load(SeqCst), 4);
        assert_eq!(calls.load(SeqCst), 3);
        assert!(bank.session.is_none());
        Ok(())
    }
    #[tokio::test]
    async fn the_owner_types_the_captcha_and_safekey() -> Result<()> {
        const NEW_DEVICE: &str = r#"thiết bị hoặc trình duyệt mới<input type=checkbox id=safekey>
            <div id=digits hidden><input id=digit-1><input id=digit-2><input id=digit-3><input id=digit-4><input id=digit-5><input id=digit-6></div>
            <button id=button onclick="if(digits.hidden) digits.hidden=!safekey.checked;
                else if([...digits.children].map(e=>e.value).join('')==='012345') document.body.innerHTML='<a href=detail>123456789</a>'">Tiếp tục</button>"#;
        let (mut cx, _dir) = context(GateType::Acbbank);
        cx.captcha = Arc::new(NoCaptchaService);
        let mut bank = Acb::new();
        bank.base = serve(
            router()
                .route(
                    "/login",
                    post(|Form(body): Form<HashMap<String, String>>| async move {
                        assert_eq!(body["code"], "ab12");
                        Html(NEW_DEVICE)
                    }),
                )
                .route(
                    "/detail",
                    get(|| async {
                        Html("<input name=dse_sessionId value=new type=hidden><input type=hidden name=dse_processorId value=proc>")
                    }),
                )
                .route("/Request", post(|| async { Html(LOGIN) })),
        )
        .await
            + "/";
        // A scan never logs in.
        assert_eq!(bank.history(&cx).await.unwrap_err().to_string(), LOGIN_REQUIRED);
        let owner = Owner::default();
        let (login, _) = tokio::join!(bank.login(&cx, &owner), async {
            let captcha = answer(&owner, ChallengeKind::Captcha, "ab12").await;
            assert!(captcha.image.unwrap().starts_with("data:image/png;base64,iVBOR"));
            answer(&owner, ChallengeKind::Otp, "012345").await;
        });
        login?;
        assert!(bank.has_session());
        // The bank ended the session: back to the owner, without another login.
        assert!(bank.history(&cx).await.is_err());
        assert!(!bank.has_session());
        Ok(())
    }
    #[tokio::test]
    async fn a_changed_page_takes_a_pause_and_an_outage_no_login() {
        let (cx, _dir) = context(GateType::Acbbank);
        let mut bank = Acb::new();
        let changed = router()
            .route(
                "/login",
                post(|| async { Html("<a href='detail'>123456789</a>") }),
            )
            .route(
                "/detail",
                get(|| async { Html("<input type=hidden name=dse_sessionId value=new>") }),
            );
        bank.base = serve(changed).await + "/";
        let error = bank.prepare(&cx).await.unwrap_err();
        assert!(error.is::<crate::gates::LoginRefused>(), "{error}");
        assert!(!bank.has_session());

        let logins = Arc::new(AtomicUsize::new(0));
        let count = logins.clone();
        let down = Router::new().fallback(move || async move {
            count.fetch_add(1, SeqCst);
            axum::http::StatusCode::BAD_GATEWAY
        });
        bank.base = serve(down).await + "/";
        bank.session = Some(Session {
            jar: Arc::default(),
            id: "id".into(),
            processor: "proc".into(),
        });
        assert!(bank.history(&cx).await.is_err());
        assert!(bank.has_session());
        assert_eq!(logins.load(SeqCst), 1);
    }
    #[tokio::test]
    async fn new_device_and_safekey() -> Result<()> {
        let (cx, _dir) = context(GateType::Acbbank);
        let mut bank = Acb::new();
        bank.base=serve(router().route("/login",post(||async{Html("thiết bị hoặc trình duyệt mới")})).route("/verify",get(||async{Html(r#"<input type=hidden id=EdtOtp><input id=digit-1><input id=digit-2><input id=digit-3><input id=digit-4><input id=digit-5><input id=digit-6><button id=button onclick="if([...document.querySelectorAll('input:not([type])')].map(e=>e.value).join('')===EdtOtp.value) document.body.innerHTML='<b id=ok>approved</b>'">submit</button>"#)}))).await+"/";
        assert_eq!(bank.prepare(&cx).await.unwrap_err().to_string(), DEVICE_ERROR);
        let tab = Tab::open(&cx).await?;
        tab.goto(&format!("{}verify", bank.base), 5).await?;
        assert!(submit_code(&tab, "12a456").await.is_err());
        assert!(submit_code(&tab, "12345").await.is_err());
        submit_code(&tab, "012345").await?;
        assert!(tab.visible("#ok").await);
        Ok(())
    }
}
