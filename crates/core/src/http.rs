use std::time::Duration;

pub use reqwest::Client as HttpClient;

use crate::error::{CoreError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Builds a shared pure-Rust (`rustls`) HTTP client with optional proxy support.
pub fn build_http_client(proxy_url: Option<&str>) -> Result<reqwest::Client> {
    let user_agent = format!(
        "moeMusic/{} (https://github.com/7angel/moemusic)",
        env!("CARGO_PKG_VERSION")
    );

    let mut builder = reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT);

    if let Some(raw_proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = reqwest::Proxy::all(raw_proxy)
            .map_err(|err| CoreError::Network(format!("invalid proxy URL '{raw_proxy}': {err}")))?;
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|err| CoreError::Network(format!("failed to build HTTP client: {err}")))
}
