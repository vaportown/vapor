// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One verified connection to a host, through the proxy that the environment
//! names. Codex's HTTPS requests apply the same rules to the environment, and
//! only these requests make it wait for the network. After a check that took
//! another way, Vapor could interrupt a turn that still has no connection.

use crate::tls::{Stream, secure};
use axum::http::Uri;
use axum::http::uri::Authority;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use percent_encoding::percent_decode_str;
use rustls::ClientConfig;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// The most a proxy may send before the tunnel opens.
const MAX_REPLY: usize = 8 * 1024;

enum Route {
    Direct,
    Proxy(Proxy),
    /// A SOCKS proxy. Without a connection through it, nothing is known.
    Unusable,
}

struct Proxy {
    host: String,
    port: u16,
    // The proxy itself expects TLS.
    tls: bool,
    // The user and password for Basic authorization. Never log them.
    login: Option<String>,
}

impl Route {
    /// An upper-case name wins over the lower-case one, even if it is empty.
    fn find(host: &str, var: impl Fn(&str) -> Option<String>) -> Self {
        let get = |name: &str| {
            var(name)
                .or_else(|| var(&name.to_ascii_lowercase()))
                .unwrap_or_default()
        };
        if exempt(&get("NO_PROXY"), host) {
            return Self::Direct;
        }
        parse(&get("HTTPS_PROXY"))
            .or_else(|| parse(&get("ALL_PROXY")))
            .unwrap_or(Self::Direct)
    }
}

// An entry covers a domain and everything below it. `*` covers every host.
fn exempt(list: &str, host: &str) -> bool {
    let host = format!(".{host}");
    list.split(',').map(str::trim).any(|entry| {
        let domain = entry.strip_prefix('.').unwrap_or(entry);
        entry == "*" || host.ends_with(&format!(".{}", domain.to_ascii_lowercase()))
    })
}

// Codex ignores a value that yields `None`, such as one with an unknown scheme.
fn parse(value: &str) -> Option<Route> {
    let uri = value.parse::<Uri>().ok()?;
    let authority = uri.authority()?.as_str();
    let (login, address) = match authority.split_once('@') {
        Some((login, address)) => (Some(login), address),
        None => (None, authority),
    };
    let address = address.parse::<Authority>().ok()?;
    let (tls, port) = match uri.scheme_str() {
        None | Some("http") => (false, 80),
        Some("https") => (true, 443),
        Some("socks4" | "socks4a" | "socks5" | "socks5h") => return Some(Route::Unusable),
        Some(_) => return None,
    };
    let login = login.map(|login| {
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        let decode = |part| percent_decode_str(part).decode_utf8_lossy();
        STANDARD.encode(format!("{}:{}", decode(user), decode(password)))
    });
    Some(Route::Proxy(Proxy {
        host: address.host().trim_matches(['[', ']']).to_owned(),
        port: address.port_u16().unwrap_or(port),
        tls,
        login,
    }))
}

/// Connect to `host` and verify its certificate, without sending it a request.
/// `var` looks up a variable of the environment. `connect` opens the socket. It
/// can run only once, so a failed proxy leaves no second way.
pub(super) async fn verify(
    host: &str,
    var: impl Fn(&str) -> Option<String>,
    trusted: Arc<ClientConfig>,
    connect: impl AsyncFnOnce(&str, u16) -> Option<Box<dyn Stream>>,
) -> Option<()> {
    let route = Route::find(host, var);
    let (address, port, proxy) = match &route {
        Route::Direct => (host, 443, None),
        Route::Proxy(proxy) => (proxy.host.as_str(), proxy.port, Some(proxy)),
        Route::Unusable => return None,
    };
    let mut socket = connect(address, port).await?;
    if let Some(proxy) = proxy {
        if proxy.tls {
            socket = secure(socket, &proxy.host, trusted.clone()).await.ok()?;
        }
        tunnel(&mut socket, host, proxy.login.as_deref()).await?;
    }
    secure(socket, host, trusted).await.ok().map(drop)
}

// Ask the proxy for the host. After its reply, the host is on the other end.
async fn tunnel(socket: &mut Box<dyn Stream>, host: &str, login: Option<&str>) -> Option<()> {
    let login = login
        .map(|login| format!("Proxy-Authorization: Basic {login}\r\n"))
        .unwrap_or_default();
    let request = format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n{login}\r\n");
    socket.write_all(request.as_bytes()).await.ok()?;
    socket.flush().await.ok()?;
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        if reply.len() == MAX_REPLY {
            return None;
        }
        reply.push(socket.read_u8().await.ok()?);
    }
    let rest = [b"HTTP/1.1 200", b"HTTP/1.0 200"]
        .into_iter()
        .find_map(|status| reply.strip_prefix(status))?;
    matches!(rest.first(), Some(b' ' | b'\r')).then_some(())
}

#[cfg(test)]
mod tests;
