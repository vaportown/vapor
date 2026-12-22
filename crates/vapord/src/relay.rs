// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The cloud relay is gone. The TLS helper that the client still starts checks
//! its origin here.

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
