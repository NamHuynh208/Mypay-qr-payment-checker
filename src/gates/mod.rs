// Banks are only made by create_bank.
#![allow(clippy::new_without_default)]

pub mod config;
pub mod device;
#[cfg(test)]
pub mod golden;
pub mod login;
pub mod manager;
pub mod simulator;

pub mod acb;
pub mod bidv;
pub mod mbbank;
pub mod ocb;
pub mod techcombank;
pub mod timo;
pub mod tpbank;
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

/// The bank answered a login, and the answer was no. The manager then stops logging in,
/// because banks lock an account after a few wrong passwords.
#[derive(Debug)]
pub struct LoginRefused {
    pub message: String,
    /// The login details are wrong or the account is locked, so only the owner can help.
    pub for_good: bool,
}

impl std::fmt::Display for LoginRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for LoginRefused {}

/// The error for a refused login. A captcha that was read wrong is not a refusal.
pub fn refused(message: String) -> anyhow::Error {
    let text = message.to_lowercase();
    let mentions = |words: &[&str]| words.iter().any(|word| text.contains(word));
    if mentions(&[
        "captcha",
        "mã kiểm tra",
        "mã xác thực",
        "mã xác nhận",
        "mã bảo mật",
    ]) {
        return anyhow::anyhow!(message);
    }
    let for_good = mentions(&[
        "mật khẩu",
        "password",
        "tên đăng nhập",
        "tên truy cập",
        "username",
        "không đúng",
        "không chính xác",
        "incorrect",
        "khóa",
        "khoá",
        "locked",
    ]);
    LoginRefused { message, for_good }.into()
}

/// One bank account. `&mut self` is safe to use for session state:
/// the manager never runs two operations of the same gateway at once.
#[async_trait]
pub trait Bank: Send {
    /// Logs in when there is no session yet, without reading history.
    async fn prepare(&mut self, _cx: &GateContext) -> anyhow::Result<()> {
        Ok(())
    }

    /// Recent incoming transfers. Logs in first when needed.
    async fn history(&mut self, cx: &GateContext) -> anyhow::Result<Vec<Payment>>;

    /// Banks that need their owner (`GateManager::needs_owner`): false until the
    /// owner has logged in, and again once the bank drops the session.
    fn has_session(&self) -> bool {
        true
    }

    /// The same banks: logs in with the owner's help. The manager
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
        GateType::Test => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_wrong_details_from_a_wrong_captcha_and_from_a_bank_that_is_down() {
        let kind = |text: &str| {
            let error = refused(text.into());
            assert_eq!(error.to_string(), text);
            error
                .downcast_ref::<LoginRefused>()
                .map(|refused| refused.for_good)
        };
        assert_eq!(
            kind("VCB login failed (1): Quý khách nhập sai Mật khẩu"),
            Some(true)
        );
        assert_eq!(kind("ACB login failed: Tài khoản đã bị khoá"), Some(true));
        assert_eq!(kind("VCB login failed (99): Hệ thống đang bảo trì"), Some(false));
        assert_eq!(
            kind("MBBank login failed (GW283): Mã kiểm tra không chính xác"),
            None
        );
    }
}
