// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reads-only] One public HTTPS GET. Resolve once, connect to the
//! vetted address even through a proxy, and verify TLS against the configured host.
use super::*;
use axum::{body::Bytes, http::Uri};
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde_json::Value;
use std::net::IpAddr;
use tokio::net::lookup_host;

const UNAVAILABLE: &str = "HTTPS observation unavailable.";
const JSON: &str = "Expected a JSON value at this pointer.";
const MAX_BODY: usize = 64 * 1024;

pub(super) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            a != 0
                && a < 224
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (198, 18..=19, _) | (192, 0, 0) | (192, 88, 99)
                )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..0x4000).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

pub(super) fn observe(s: &Source) -> Reading {
    runtime()?.block_on(async {
        tokio::time::timeout(TIMEOUT, get(s))
            .await
            .map_err(|_| "HTTPS request timed out.")?
    })
}

pub(super) fn endpoint(s: &Source) -> Result<Uri, &'static str> {
    if s.kind != Kind::Http || s.check().is_err() {
        return Err(INVALID);
    }
    let uri = s.target.parse::<Uri>().map_err(|_| INVALID)?;
    let host = uri.host().ok_or(INVALID)?;
    if uri.scheme_str() != Some("https")
        || uri.authority().map(|a| a.as_str()) != Some(host)
        || host.parse::<IpAddr>().is_ok_and(|ip| !public(ip))
        || uri.query().is_some()
        || !uri.path().starts_with('/')
        || uri.path().starts_with("//")
    {
        return Err(INVALID);
    }
    Ok(uri)
}

async fn get(s: &Source) -> Reading {
    let uri = endpoint(s)?;
    let host = uri.host().ok_or(INVALID)?;
    let name = ServerName::try_from(host.to_owned()).map_err(|_| INVALID)?;
    let proxy = crate::https::route(host)?;
    let addr = lookup_host((host, 443))
        .await
        .map_err(|_| "HTTPS conditions need local DNS, including through a proxy.")?
        .find(|addr| public(addr.ip()))
        .ok_or("HTTPS requires a public address.")?;
    let tcp = crate::https::connect(Some(addr), proxy).await?;
    let config = vapor_tls::client_config().map_err(|_| UNAVAILABLE)?;
    let tls = tokio_rustls::TlsConnector::from(config)
        .connect(name, tcp)
        .await
        .map_err(|_| UNAVAILABLE)?;
    exchange(s, &uri, tls).await
}

pub(super) async fn exchange(
    s: &Source,
    uri: &Uri,
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + 'static,
) -> Reading {
    let host = uri.host().ok_or(INVALID)?;
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(16 * 1024)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| UNAVAILABLE)?;
    let request = hyper::Request::get(uri.path())
        .header("host", host)
        .header("connection", "close")
        .body(Empty::<Bytes>::new())
        .map_err(|_| INVALID)?;
    let response = async {
        let res = sender
            .send_request(request)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let code = res.status().as_u16();
        if s.pointer.is_empty() || !res.status().is_success() {
            return interpret(s, code, &[]);
        }
        let body = Limited::new(res.into_body(), MAX_BODY)
            .collect()
            .await
            .map_err(|_| "Cannot read a JSON response within 64 KiB.")?
            .to_bytes();
        interpret(s, code, &body)
    };
    // The deadline drops both the exchange and the socket. No detached
    // driver may keep reading after a timeout or a status-only observation.
    tokio::pin!(response);
    tokio::select! {
        result=&mut response=>result,
        _=connection=>response.await,
    }
}

pub(super) fn interpret(s: &Source, code: u16, body: &[u8]) -> Reading {
    let ok = (200..300).contains(&code);
    if s.pointer.is_empty() {
        return reading(s, &code.to_string(), ok);
    }
    if !ok {
        return Err("The endpoint returned a non-success status.");
    }
    let doc: Value = serde_json::from_slice(body).map_err(|_| JSON)?;
    match doc.pointer(&s.pointer).ok_or(JSON)? {
        Value::String(v) => scalar(s, v),
        Value::Number(v) => scalar(s, &v.to_string()),
        Value::Bool(v) => scalar(s, if *v { "true" } else { "false" }),
        _ => Err(JSON),
    }
}
