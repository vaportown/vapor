// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The cloud relay is gone. An installed service still starts with `--relay`, so
//! the names its launch uses stay until the command line drops them.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::state::DaemonState;

/// Default Cloud Relay base URL when `--relay` is enabled without `--relay-url`.
pub const DEFAULT_RELAY_URL: &str = "https://vapor.town";

/// On-disk cloud credentials persisted by `vapor login` at `~/.config/vapor/cloud.json`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudConfig {
    pub relay_url: String,
    pub token: String,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    /// The opaque vapor.town user ID. A file from before `vapor login` stored it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

/// Returns `<home>/.config/vapor/cloud.json`.
pub fn cloud_config_path(home: &Path) -> PathBuf {
    home.join(".config").join("vapor").join("cloud.json")
}

/// Loads `~/.config/vapor/cloud.json` if present and valid.
pub fn load_cloud_config(home: &Path) -> Option<CloudConfig> {
    let path = cloud_config_path(home);
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<CloudConfig>(&raw).ok()
}

pub use vapor_providers::host_identity::load_or_create_host_id;

/// What a `--relay` launch names. Nothing connects to it.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub token: String,
    pub host_id: String,
    pub relay_url: String,
    pub host_name: String,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("relay_url", &self.relay_url)
            .field("token", &"[redacted]")
            .field("host_id", &self.host_id)
            .field("host_name", &self.host_name)
            .finish()
    }
}

/// Converts an `http://`, `https://`, `ws://`, or `wss://` base URL into a WebSocket origin
/// without trailing slashes.
pub fn http_to_ws_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let uri: axum::http::Uri = trimmed
        .parse()
        .map_err(|_| "invalid relay origin".to_string())?;
    let scheme = uri
        .scheme_str()
        .ok_or_else(|| "relay URL needs a scheme".to_string())?;
    let host = uri
        .host()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "relay URL needs a host".to_string())?;
    let authority = uri
        .authority()
        .ok_or_else(|| "relay URL needs a host".to_string())?;
    if authority.as_str().contains('@') || uri.query().is_some() || !matches!(uri.path(), "" | "/")
    {
        return Err(
            "relay URL must be an origin without user information, path, or query".to_string(),
        );
    }
    let secure = matches!(scheme, "https" | "wss");
    if !secure && !matches!(scheme, "http" | "ws") {
        return Err("unsupported relay URL scheme".to_string());
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !secure && !loopback {
        return Err("relay requires TLS outside loopback development".to_string());
    }
    Ok(format!(
        "{}://{authority}",
        if secure { "wss" } else { "ws" }
    ))
}

// Install Vapor's hybrid post-quantum TLS 1.3 provider (`X25519MLKEM768` over `ring`)
// without adding a C/C++ toolchain dependency.
pub fn install_tls_provider() {
    vapor_tls::install_default_provider();
}

pub async fn run_relay_agent(
    _cfg: RelayConfig,
    _state: DaemonState,
    _shutdown_rx: watch::Receiver<bool>,
    _cloud_json: Option<PathBuf>,
) {
}

pub(crate) mod paired {
    pub(crate) mod input {
        /// No device can be verified.
        pub(crate) enum Verified {}
    }
}

/// Nothing is reachable through a relay.
pub async fn execute_rpc(
    _router: &axum::Router,
    _method: &str,
    _path: &str,
    _body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    (
        403,
        serde_json::json!({"error": "Cloud Relay is no longer part of Vapor."}),
    )
}
