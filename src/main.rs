use anyhow::{bail, Context};
use mypay::{app::App, db::Db, embed, payments::Payments, settings, settings::Settings, types::Payment, web};
use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::sync::Arc;

const HELP: &str = "Mypay - self-hosted VietQR payment gateway

  mypay                  run the server (settings are in config/)
  mypay import-payments  load the old version's JSON transactions from stdin,
                         so webhooks do not report them twice
  mypay healthcheck      exit 0 if the server is running
  mypay embed            used by the npm package";

fn main() -> ExitCode {
    let command = std::env::args().nth(1);
    let result = match command.as_deref() {
        None => serve(),
        Some("import-payments") => import_payments(),
        Some("healthcheck") => healthcheck(),
        Some("embed") => {
            log_to_stderr();
            block_on(embed::run())
        }
        Some("--version" | "-V") => {
            println!("mypay {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => Err(anyhow::anyhow!("Unknown command \"{other}\"\n\n{HELP}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("\nMypay could not start: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn load_settings() -> anyhow::Result<Settings> {
    // vars() would panic on any variable that is not valid Unicode.
    let mut vars = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    settings::prepare_env(&std::env::current_dir()?, &mut vars)?;
    Settings::from_vars(&vars)
        .context("Check the .env file (sample: .env.example) and config/mypay.env, then try again")
}

fn log_to_stderr() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,chromiumoxide=off,tract=warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
}

fn block_on(future: impl std::future::Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(future);
    // A blocking read of stdin would otherwise keep the process alive.
    runtime.shutdown_timeout(std::time::Duration::from_secs(5));
    result
}

fn serve() -> anyhow::Result<()> {
    let settings = load_settings()?;
    log_to_stderr();
    block_on(async {
        let port = settings.port;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
            .await
            .with_context(|| format!("Could not open port {port}, another program may be using it"))?;
        if settings.simulator {
            tracing::warn!(
                "SIMULATOR=true: anyone who can open the dashboard can create fake transactions. Turn it off before selling for real."
            );
        }
        let app = App::start(settings)?;
        tracing::info!("Mypay is running: http://localhost:{port}");
        axum::serve(listener, web::router(app.clone()))
            .with_graceful_shutdown(async move {
                stop_signal().await;
                app.gates.close();
            })
            .await?;
        Ok(())
    })
}

async fn stop_signal() {
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut signal) => drop(signal.recv().await),
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
}

fn import_payments() -> anyhow::Result<()> {
    let settings = load_settings()?;
    let text = std::io::read_to_string(std::io::stdin().lock())?;
    // redis-cli prints an empty line for a missing key; no output at all means it failed.
    let rows: Vec<serde_json::Value> = match text.trim_start_matches('\u{feff}').trim() {
        "" if !text.is_empty() => vec![],
        "" => bail!("received no data, the export from Redis failed"),
        json => serde_json::from_str(json)
            .context("stdin must be the JSON list of transactions from the payments key in Redis")?,
    };
    let total = rows.len();
    let payments: Vec<Payment> = rows
        .into_iter()
        .filter_map(|row| serde_json::from_value(row).ok())
        .collect();
    if payments.is_empty() && total > 0 {
        bail!("none of the {total} rows could be read");
    }
    if payments.len() < total {
        eprintln!("Skipped {} incomplete transactions", total - payments.len());
    }
    let path = settings.database_path();
    let is_new = !path.exists();
    let result = Db::open(&path)
        .and_then(|db| Payments::open(Arc::new(db)))
        .and_then(|store| store.add(&payments, |_| vec![]));
    if is_new && result.is_err() {
        // The installers import only while this file is missing, so let them try again.
        let _ = std::fs::remove_file(&path);
    }
    let added = result?.len();
    println!(
        "Imported {added} transactions, skipped {} already stored",
        payments.len() - added
    );
    Ok(())
}

/// For Docker, whose image has no curl.
fn healthcheck() -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let port = load_settings()?.port;
    let mut stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.write_all(b"GET /login HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut status = [0; 12];
    stream.read_exact(&mut status)?;
    // /login answers 200, or redirects to / when Cloudflare Access is used.
    if !matches!(&status[9..10], b"2" | b"3") {
        bail!("The server gave a wrong answer");
    }
    Ok(())
}
