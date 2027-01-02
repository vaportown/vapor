// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Strictly bounded by the caller's deadline. The only name that may
//! be resolved by a proxy is the fixed Codex service. A mission has
//! already selected a public address locally. TLS still uses its name.

use axum::http::Uri;
use hyper_util::{
    client::{
        legacy::connect::proxy::{SocksV5, Tunnel},
        proxy::matcher::Matcher,
    },
    rt::TokioIo,
};
use std::{collections::BTreeMap, io, net::SocketAddr};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, lookup_host},
};
use tokio_rustls::TlsConnector;
use tower::{ServiceExt, service_fn};

pub(crate) const CODEX: &str = "chatgpt.com";
const SETTINGS: &str = "Check the HTTPS proxy settings and exclusions.";
const UNREACHABLE: &str =
    "Could not connect through the HTTPS proxy. Check the proxy and its rules.";
const DIRECT: &str = "Could not connect to the HTTPS service.";

pub(crate) trait Channel: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Channel for T {}
type Socket = Box<dyn Channel>;
type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn route(host: &str) -> Result<Option<Uri>> {
    select(host, &vapor_providers::proxy::observer()?)
}

fn select(host: &str, values: &BTreeMap<String, String>) -> Result<Option<Uri>> {
    let find = |names: &[&str]| {
        names
            .iter()
            .find_map(|key| values.get(*key))
            .map(String::as_str)
            .unwrap_or_default()
    };
    let proxy = find(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]);
    if proxy.is_empty() {
        return Ok(None);
    }
    let excluded = find(&["no_proxy", "NO_PROXY"]);
    // Only port 443 is in scope. Hyper matches domains on label
    // boundaries and supports IPv4, IPv6 and CIDR exclusions.
    let mut rules = Vec::new();
    for entry in excluded.split(',').map(str::trim) {
        if entry == "*" {
            return Ok(None);
        }
        let entry = if entry.parse::<std::net::Ipv6Addr>().is_ok() {
            entry
        } else {
            entry.strip_suffix(":443").unwrap_or(entry)
        };
        let entry = entry
            .strip_prefix('[')
            .and_then(|e| e.strip_suffix(']'))
            .unwrap_or(entry);
        let entry = entry.trim_end_matches('.');
        // A wildcard requires at least one label before the suffix.
        if let Some(suffix) = entry.strip_prefix("*.") {
            if !suffix.is_empty() && !host.trim_end_matches('.').eq_ignore_ascii_case(suffix) {
                rules.push(suffix);
            }
        } else {
            rules.push(entry);
        }
    }
    let dst: Uri = format!("https://{}/", host.trim_end_matches('.'))
        .parse()
        .map_err(|_| SETTINGS)?;
    // An unparseable route must not be mistaken for an exclusion.
    if Matcher::builder()
        .https(proxy)
        .build()
        .intercept(&dst)
        .is_none()
    {
        return Err(SETTINGS);
    }
    Ok(Matcher::builder()
        .https(proxy)
        .no(rules.join(","))
        .build()
        .intercept(&dst)
        .map(|route| route.uri().clone()))
}

async fn proxy_socket(proxy: Uri) -> io::Result<TokioIo<Socket>> {
    let host = proxy.host().ok_or(io::ErrorKind::InvalidInput)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let default = match proxy.scheme_str() {
        Some("http") => 80,
        Some("https") => 443,
        Some("socks5" | "socks5h") => 1080,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let tcp = TcpStream::connect((host, proxy.port_u16().unwrap_or(default))).await?;
    let socket: Socket = if proxy.scheme_str() == Some("https") {
        let name = host
            .to_owned()
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        let config = vapor_tls::client_config().map_err(io::Error::other)?;
        Box::new(TlsConnector::from(config).connect(name, tcp).await?)
    } else {
        Box::new(tcp)
    };
    Ok(TokioIo::new(socket))
}

// None selects the fixed subscription host. Public mission destinations
// can never pass a hostname for a second resolution on the other side.
pub(crate) async fn connect(pinned: Option<SocketAddr>, proxy: Option<Uri>) -> Result<Socket> {
    let Some(proxy) = proxy else {
        let stream = match pinned {
            Some(addr) => TcpStream::connect(addr).await,
            None => TcpStream::connect((CODEX, 443)).await,
        };
        return Ok(Box::new(stream.map_err(|_| DIRECT)?));
    };
    let dst = match pinned {
        Some(addr) => format!("https://{addr}/"),
        None if proxy.scheme_str() == Some("socks5") => {
            let addr = lookup_host((CODEX, 443))
                .await
                .map_err(|_| DIRECT)?
                .next()
                .ok_or(DIRECT)?;
            format!("https://{addr}/")
        }
        None => format!("https://{CODEX}:443/"),
    }
    .parse::<Uri>()
    .map_err(|_| SETTINGS)?;
    let service = service_fn(proxy_socket);
    let channel = match proxy.scheme_str() {
        Some("http" | "https") => Tunnel::new(proxy, service)
            .oneshot(dst)
            .await
            .map_err(|_| UNREACHABLE)?,
        Some("socks5" | "socks5h") => SocksV5::new(proxy, service)
            .oneshot(dst)
            .await
            .map_err(|_| UNREACHABLE)?,
        _ => return Err(SETTINGS),
    };
    Ok(channel.into_inner())
}

#[cfg(test)]
#[path = "https_tests.rs"]
mod tests;
