use crate::bots::Bots;
use crate::captcha::HttpCaptchaSolver;
use crate::checkout::Checkout;
use crate::db::Db;
use crate::gates::config::GateConfig;
use crate::gates::device::DeviceFinder;
use crate::gates::manager::{Events, GateManager};
use crate::jobs::Jobs;
use crate::payment_config::PaymentConfig;
use crate::payments::Payments;
use crate::proxy::Proxies;
use crate::settings::{ScanSettings, Settings};
use crate::types::Payment;
use crate::webhooks::Webhooks;
use serde::Deserialize;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Everything the HTTP server needs.
pub struct App {
    pub settings: Arc<Settings>,
    pub config: PaymentConfig,
    pub db: Arc<Db>,
    pub payments: Arc<Payments>,
    pub jobs: Arc<Jobs>,
    pub webhooks: Arc<Webhooks>,
    pub bots: Arc<Bots>,
    pub gates: Arc<GateManager>,
    pub checkout: Arc<Checkout>,
    pub devices: DeviceFinder,
    /// Whether MCP may change webhooks and banks. Off by default, because strangers write the
    /// transfer descriptions that an AI reads.
    pub mcp_write: AtomicBool,
}

/// `settings.simulator` (which wins over the environment) and `settings.mcp_write` in config.yml.
#[derive(Deserialize)]
struct Switch {
    enabled: bool,
}

impl App {
    /// Reads config.yml, opens the database and starts the background work.
    pub fn start(mut settings: Settings) -> anyhow::Result<Arc<Self>> {
        let config = PaymentConfig::new(&settings.config_path).with_key(settings.config_key.clone());
        if let Some(simulator) = config.setting::<Switch>("simulator")? {
            settings.simulator = simulator.enabled;
        }
        let mcp_write = config.setting::<Switch>("mcp_write")?;
        let settings = Arc::new(settings);
        let gate_configs = config
            .section("gateways")?
            .into_iter()
            .map(GateConfig::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let proxies = Proxies::load(&config)?;

        let db = Arc::new(Db::open(&settings.database_path())?);
        let payments = Arc::new(Payments::open(db.clone())?);
        let webhooks = Arc::new(Webhooks::load(config.clone())?);
        let bots = Arc::new(Bots::load(&config, settings.clone())?);
        let jobs = Arc::new(Jobs::new(db.clone()));
        let hub = Arc::new(Hub {
            db: db.clone(),
            payments: payments.clone(),
            webhooks: webhooks.clone(),
            bots: bots.clone(),
            jobs: jobs.clone(),
        });

        let captcha = Arc::new(HttpCaptchaSolver {
            base_url: settings.captcha_api_base_url.clone(),
        });
        let gates = GateManager::new(settings.clone(), captcha, proxies, hub.clone());
        if let Some(scan) = config.setting::<ScanSettings>("scan")? {
            scan.check()
                .map_err(|reason| anyhow::anyhow!("config.yml is invalid: {reason} on settings.scan"))?;
            gates.set_scan_settings(scan);
        }
        let checkout = Checkout::new(settings.clone(), gates.clone(), hub, db.clone());

        jobs.start(webhooks.clone(), bots.clone());
        bots.start(&gates, payments.clone());
        gates.start(gate_configs);

        Ok(Arc::new(Self {
            settings,
            config,
            db,
            payments,
            jobs,
            webhooks,
            bots,
            gates,
            checkout,
            devices: DeviceFinder::default(),
            mcp_write: AtomicBool::new(mcp_write.is_some_and(|switch| switch.enabled)),
        }))
    }
}

/// Turns transfers seen by the gateways into stored payments and notifications.
struct Hub {
    db: Arc<Db>,
    payments: Arc<Payments>,
    webhooks: Arc<Webhooks>,
    bots: Arc<Bots>,
    jobs: Arc<Jobs>,
}

impl Events for Hub {
    fn transfers_seen(&self, payments: &[Payment]) -> bool {
        let result = self.payments.add(payments, |payment| {
            let mut jobs = self.webhooks.jobs_for(payment);
            jobs.extend(self.bots.jobs_for(payment));
            jobs
        });
        match &result {
            Ok(created) if created.is_empty() => {}
            Ok(_) => self.jobs.wake(),
            Err(error) => tracing::error!("Could not store transactions: {error}"),
        }
        result.is_ok()
    }

    fn stored(&self, payment: &Payment) -> Payment {
        self.payments.stored(payment)
    }

    fn login_refused(&self, name: &str, refusal: Option<(&str, &str)>) {
        if let Err(error) = self.db.set_refusal(name, refusal) {
            tracing::error!("Could not remember that {name} refused the login: {error}");
        }
    }

    fn refused_before(&self, name: &str, details: &str) -> Option<String> {
        self.db.refusal(name, details).unwrap_or_default()
    }

    fn gate_failing(&self, name: &str, error: &str) {
        self.bots.alert("⚠️ Gateway {} has a problem: {}", name, error);
    }

    fn gate_recovered(&self, name: &str) {
        self.bots.alert("✅ Gateway {} works again", name, "");
    }
}
