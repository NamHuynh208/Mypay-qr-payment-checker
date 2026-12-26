//! The HTTP client for banks and webhooks. It speaks TLS and HTTP/2 like Chrome,
//! because some banks reject anything else, and adds no headers of its own.
use crate::proxy::ProxyConfig;
use anyhow::Result;
use std::time::Duration;
pub use wreq::{header, Client, ClientBuilder, Response, StatusCode};
use wreq_util::{Emulation, Platform, Profile};

/// Not in the unit tests: their paused clock jumps to the next timer while a connection is still on its way.
fn with_timeouts(builder: ClientBuilder) -> ClientBuilder {
    if cfg!(test) {
        return builder;
    }
    builder
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
}

pub fn builder(proxy: Option<&ProxyConfig>) -> Result<ClientBuilder> {
    let builder = with_timeouts(Client::builder())
        .emulation(
            Emulation::builder()
                .profile(Profile::Chrome147)
                .platform(Platform::Windows)
                .headers(false)
                .build(),
        )
        .redirect(wreq::redirect::Policy::limited(5));
    Ok(match proxy {
        Some(proxy) => {
            let mut route = wreq::Proxy::all(proxy.server())?;
            if let Some((username, password)) = proxy.credentials() {
                route = route.basic_auth(&username, &password);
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
    Ok(with_timeouts(Client::builder()).no_proxy().build()?)
}

/// An answer other than 2xx, with the message axios used.
#[derive(Debug)]
struct BadStatus(u16);

impl std::fmt::Display for BadStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Request failed with status code {}", self.0)
    }
}
impl std::error::Error for BadStatus {}

pub fn check_status(response: Response) -> Result<Response> {
    match response.status() {
        status if status.is_success() => Ok(response),
        status => Err(BadStatus(status.as_u16()).into()),
    }
}

/// Whether the server is down or out of reach, which says nothing about a login there.
pub fn is_outage(error: &anyhow::Error) -> bool {
    let status = match (
        error.downcast_ref::<BadStatus>(),
        error.downcast_ref::<wreq::Error>(),
    ) {
        (Some(BadStatus(status)), _) => *status,
        (_, Some(error)) => match error.status() {
            Some(status) => status.as_u16(),
            None => return !error.is_decode(),
        },
        _ => return false,
    };
    status >= 500 || status == 429
}
