// Banks are only made by create_bank.
#![allow(clippy::new_without_default)]

pub mod config;
#[cfg(test)]
pub mod golden;
pub mod login;
pub mod manager;
pub mod simulator;

pub mod acb;
pub mod bidv;
pub mod exchange;
pub mod mbbank;
pub mod ocb;
pub mod techcombank;
pub mod timo;
pub mod tpbank;
pub mod usdt_bep20;
pub mod usdt_tron;
pub mod vcb;
pub mod vcb_captcha;
pub mod vcb_crypto;
pub mod vietinbank;
pub mod vpbank;

use crate::captcha::CaptchaSolver;
use crate::proxy::ProxyConfig;
use crate::settings::Settings;
use crate::types::{GateType, Payment};
use async_trait::async_trait;
use config::GateConfig;
use login::Owner;
use std::sync::Arc;

/// What a bank gets for one operation.
#[derive(Clone)]
pub struct GateContext {
    pub config: GateConfig,
    pub settings: Arc<Settings>,
    pub captcha: Arc<dyn CaptchaSolver>,
    /// Resolved again before every operation, because its IP can rotate.
    pub proxy: Option<ProxyConfig>,
}

/// One bank account or wallet. `&mut self` is safe to use for session state:
/// the manager never runs two operations of the same gateway at once.
#[async_trait]
pub trait Bank: Send {
    /// Logs in when there is no session yet, without reading history.
    async fn prepare(&mut self, _cx: &GateContext) -> anyhow::Result<()> {
        Ok(())
    }

    /// Recent incoming transfers. Logs in first when needed.
    async fn history(&mut self, cx: &GateContext) -> anyhow::Result<Vec<Payment>>;

    /// Interactive banks only (`GateType::is_interactive`): false until the
    /// owner has logged in, and again once the bank drops the session.
    fn has_session(&self) -> bool {
        true
    }

    /// Interactive banks only: logs in with the owner's help. The manager
    /// calls it only after the owner presses "Connect".
    async fn login(&mut self, _cx: &GateContext, _owner: &Owner) -> anyhow::Result<()> {
        anyhow::bail!("This bank does not use step-by-step login")
    }
}

/// None for the simulator, which the manager handles itself.
pub fn create_bank(config: &GateConfig) -> Option<Box<dyn Bank>> {
    Some(match config.gate_type {
        GateType::Mbbank => Box::new(mbbank::MbBank::new()),
        GateType::Acbbank => Box::new(acb::Acb::new()),
        GateType::Tpbank => Box::new(tpbank::TpBank::new()),
        GateType::Vcbbank => Box::new(vcb::Vcb::new()),
        GateType::Techcombank => Box::new(techcombank::Techcombank::new()),
        GateType::Vpbank => Box::new(vpbank::VpBank::new()),
        GateType::Vietinbank => Box::new(vietinbank::VietinBank::new()),
        GateType::Bidv => Box::new(bidv::Bidv::new()),
        GateType::Ocb => Box::new(ocb::Ocb::new()),
        GateType::Timo => Box::new(timo::Timo::new(config)),
        GateType::TronUsdtBlockchain => Box::new(usdt_tron::TronUsdt::new()),
        GateType::Bep20UsdtBlockchain => Box::new(usdt_bep20::Bep20Usdt::new()),
        GateType::Test => return None,
    })
}
