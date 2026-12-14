// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The Apps worker is the only caller. Never accept a host, credential, or
//! acting identity from an app, post address, daemon, or paired device.
use super::*;
use crate::cloud::{DEFAULT_CLOUD_URL, load_cloud_config};
use vapor_tui::SpaceRequest;

const PATH: &str = "/api/native/spaces";
const LOGIN: &str = "Run vapor login on this device to use Spaces.";
const OFFLINE: &str = "Could not reach Spaces. Check your connection.";

// spec[impl shared-space.access]
pub(crate) fn exchange(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
    require_person_context("Spaces")?;
    if [AUTH_TOKEN_ENV, CLOUD_TOKEN_ENV, "VAPOR_HOST_ID"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
        || std::env::var(DAEMON_URL_ENV)
            .is_ok_and(|url| url.trim_end_matches('/') != DEFAULT_DAEMON_URL)
    {
        return Err(LOGIN.into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or(LOGIN)?;
    let login = load_cloud_config(Path::new(&home)).ok_or(LOGIN)?;
    if login.relay_url.trim_end_matches('/') != DEFAULT_CLOUD_URL {
        return Err("Spaces requires a vapor.town login.".into());
    }
    let endpoint = DaemonEndpoint::parse(DEFAULT_CLOUD_URL)?;
    let raw = prepare(&endpoint, request, &login.token)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| OFFLINE)?;
    let response = runtime
        .block_on(send_prepared_http(
            &endpoint,
            raw,
            CONNECT_TIMEOUT,
            IO_TIMEOUT,
        ))
        .map_err(|_| OFFLINE)?;
    Ok((response.status, response.body))
}

fn prepare(
    endpoint: &DaemonEndpoint,
    request: SpaceRequest<'_>,
    token: &str,
) -> Result<Vec<u8>, String> {
    let (method, body) = match request {
        SpaceRequest::Post(bytes) => ("POST", Some(bytes)),
        _ => ("GET", None),
    };
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(LOGIN.into());
    }
    validate_http_request(method, PATH, Some(token)).map_err(|_| LOGIN)?;
    let mut raw = build_http_request(endpoint, method, PATH, body, Some(token), None);
    if let SpaceRequest::Detail { space, reader } = request {
        if !request.valid_headers() {
            return Err("Invalid space address.".into());
        }
        // No body on GET. Replace its final blank line with the two headers.
        raw.truncate(raw.len() - 2);
        raw.extend_from_slice(
            format!("X-Vapor-Space: {space}\r\nX-Vapor-Space-Reader: {reader}\r\n\r\n").as_bytes(),
        );
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_binds_identity_in_headers_and_never_takes_a_url() {
        let endpoint = DaemonEndpoint::parse(DEFAULT_CLOUD_URL).unwrap();
        let space = "a4e7c780-c948-4e10-aa55-60d0499a9895";
        let reader = "vps_0123456789abcdef0123456789abcdef";
        let detail = SpaceRequest::Detail { space, reader };
        let bytes = prepare(&endpoint, detail, "fixture").unwrap();
        let request = String::from_utf8(bytes).unwrap();
        assert!(request.starts_with("GET /api/native/spaces HTTP/1.1\r\nHost: vapor.town"));
        assert!(request.ends_with(&format!(
            "X-Vapor-Space: {space}\r\nX-Vapor-Space-Reader: {reader}\r\n\r\n"
        )));
        assert!(!request.contains("Acting-Session"));
        for bad in ["x\r\nA: b", "https://example.org", "", reader] {
            assert!(
                prepare(
                    &endpoint,
                    SpaceRequest::Detail { space: bad, reader },
                    "fixture"
                )
                .is_err()
            );
        }
        assert!(prepare(&endpoint, detail, "bad\nkey").is_err());
        assert!(
            prepare(
                &endpoint,
                SpaceRequest::Detail {
                    space,
                    reader: "x\r\nA: b"
                },
                "fixture"
            )
            .is_err()
        );
        assert!(
            prepare(&endpoint, SpaceRequest::Post(b"{}"), "fixture")
                .unwrap()
                .ends_with(b"Content-Length: 2\r\n\r\n{}")
        );
    }
}
