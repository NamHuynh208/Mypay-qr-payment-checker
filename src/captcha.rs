use anyhow::{bail, Context, Result};
use async_trait::async_trait;

/// Reads captcha images of MB Bank and ACB. VCB uses its built-in model.
#[async_trait]
pub trait CaptchaSolver: Send + Sync {
    async fn solve(&self, base64_image: &str) -> Result<String>;
}

/// POST {base_url}/resolver with form field `body`; the answer is `OK|text`.
pub struct HttpCaptchaSolver {
    pub base_url: Option<String>,
}

#[async_trait]
impl CaptchaSolver for HttpCaptchaSolver {
    async fn solve(&self, base64_image: &str) -> Result<String> {
        let base_url = self
            .base_url
            .as_deref()
            .context("This bank needs a captcha service: set CAPTCHA_API_BASE_URL")?;
        let answer = crate::http::client(None)?
            .post(format!("{base_url}/resolver"))
            .form(&[("body", base64_image)])
            .send()
            .await?
            .text()
            .await?;
        match answer.split_once('|') {
            Some((status, text)) if status.contains("OK") => {
                Ok(text.split('|').next().unwrap_or_default().to_string())
            }
            _ => bail!("Captcha error {answer}"),
        }
    }
}
