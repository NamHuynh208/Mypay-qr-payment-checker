//! The HTTP client for banks and webhooks. It speaks TLS and HTTP/2 like Chrome,
//! because some banks reject anything else, and adds no headers of its own.
use crate::proxy::ProxyConfig;
use anyhow::Result;
use std::time::Duration;
pub use wreq::{header, Client, ClientBuilder, Response, StatusCode};
use wreq_util::{Emulation, Platform, Profile};

pub fn builder(proxy: Option<&ProxyConfig>) -> Result<ClientBuilder> {
    let builder = Client::builder()
        .emulation(
            Emulation::builder()
                .profile(Profile::Chrome147)
                .platform(Platform::Windows)
                .headers(false)
                .build(),
        )
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
        .redirect(wreq::redirect::Policy::limited(5));
    Ok(match proxy {
        Some(proxy) => {
            let mut route = wreq::Proxy::all(proxy.server())?;
            if !proxy.username.is_empty() {
                // Written percent-encoded in config.yml when they hold special characters.
                let plain = |text| percent_encoding::percent_decode_str(text).decode_utf8_lossy();
                route = route.basic_auth(&plain(&proxy.username), &plain(&proxy.password));
            }
            builder.proxy(route)
        }
        None => builder.no_proxy(),
    })
}

pub fn client(proxy: Option<&ProxyConfig>) -> Result<Client> {
    Ok(builder(proxy)?.build()?)
}

/// Without imitating Chrome: Discord answers 403 (code 40333) to programs that do.
pub fn plain_client() -> Result<Client> {
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
        .no_proxy()
        .build()?)
}

/// Fails on anything but 2xx, with the message axios used.
pub fn check_status(response: Response) -> Result<Response> {
    anyhow::ensure!(
        response.status().is_success(),
        "Request failed with status code {}",
        response.status().as_u16()
    );
    Ok(response)
}
