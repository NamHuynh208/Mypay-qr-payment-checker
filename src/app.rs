use crate::bots::Bots;
use crate::captcha::HttpCaptchaSolver;
use crate::checkout::Checkout;
use crate::db::Db;
use crate::gates::config::GateConfig;
use crate::gates::manager::{Events, GateManager};
use crate::jobs::Jobs;
use crate::payment_config::PaymentConfig;
use crate::payments::Payments;
use crate::proxy::Proxies;
use crate::settings::{ScanSettings, Settings};
use crate::types::Payment;
use crate::webhooks::Webhooks;
use std::sync::Arc;

/// Everything the HTTP server needs.
pub struct App {
    pub settings: Arc<Settings>,
    pub config: PaymentConfig,
    pub payments: Arc<Payments>,
    pub jobs: Arc<Jobs>,
    pub webhooks: Arc<Webhooks>,
    pub bots: Arc<Bots>,
    pub gates: Arc<GateManager>,
    pub checkout: Arc<Checkout>,
}

impl App {
    /// Reads config.yml, opens the database and starts the background work.
    pub fn start(settings: Settings) -> anyhow::Result<Arc<Self>> {
        let settings = Arc::new(settings);
        let config = PaymentConfig::new(&settings.config_path);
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
        let jobs = Arc::new(Jobs::new(db));
        let hub = Arc::new(Hub {
            payments: payments.clone(),
            webhooks: webhooks.clone(),
            bots: bots.clone(),
            jobs: jobs.clone(),
        });

        let captcha = Arc::new(HttpCaptchaSolver {
            base_url: settings.captcha_api_base_url.clone(),
        });
        let gates = GateManager::new(settings.clone(), captcha, proxies, hub.clone());
        if let Some(scan) = config.typed_section::<ScanSettings>("settings")?.pop() {
            scan.check()
                .map_err(|reason| anyhow::anyhow!("config.yml is invalid: {reason} on settings.scan"))?;
            gates.set_scan_settings(scan);
        }
        let checkout = Checkout::new(settings.clone(), gates.clone(), hub);

        jobs.start(webhooks.clone(), bots.clone());
        bots.start(gates.clone());
        gates.start(gate_configs);

        Ok(Arc::new(Self {
            settings,
            config,
            payments,
            jobs,
            webhooks,
            bots,
            gates,
            checkout,
        }))
    }
}

/// Turns transfers seen by the gateways into stored payments and notifications.
struct Hub {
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

    fn gate_failing(&self, name: &str, error: &str) {
        self.bots
            .announce(format!("Gateway {name} has error streak, error: {error}"));
    }

    fn gate_recovered(&self, name: &str) {
        self.bots.announce(format!("Gateway {name} has recovered"));
    }
}
