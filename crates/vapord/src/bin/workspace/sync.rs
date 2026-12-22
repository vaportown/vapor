// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Account sync is gone. The package registry still uses this HTTP transport.
use axum::body::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub(super) struct Transport {
    uri: hyper::Uri,
    tls: Arc<rustls::ClientConfig>,
    token: String,
}
impl Transport {
    pub(super) fn new(origin: &str, token: &str) -> Result<Self, String> {
        let uri: hyper::Uri = origin
            .trim_end_matches('/')
            .parse()
            .map_err(|_| "invalid relay origin")?;
        let host = uri.host().ok_or("missing relay host")?;
        if uri.path() != "/" && !uri.path().is_empty()
            || uri.query().is_some()
            || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        {
            return Err("expected a relay origin".into());
        }
        if uri.scheme_str() != Some("https")
            && !(uri.scheme_str() == Some("http")
                && host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
        {
            return Err("sync requires HTTPS or loopback HTTP".into());
        }
        vapord::relay::install_tls_provider();
        let tls = vapor_tls::client_config().map_err(|e| e.to_string())?;
        Ok(Self {
            uri,
            tls,
            token: token.into(),
        })
    }
    pub(super) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Bytes,
        mime: &str,
    ) -> Result<Bytes, String> {
        tokio::time::timeout(Duration::from_secs(20), async {
            let host = self
                .uri
                .host()
                .ok_or("missing host")?
                .trim_matches(['[', ']']);
            let secure = self.uri.scheme_str() == Some("https");
            let stream = tokio::net::TcpStream::connect((
                host,
                self.uri.port_u16().unwrap_or(if secure { 443 } else { 80 }),
            ))
            .await
            .map_err(|e| e.to_string())?;
            let stream: Box<dyn Stream> = if secure {
                let name = rustls::pki_types::ServerName::try_from(host.to_owned())
                    .map_err(|e| e.to_string())?;
                Box::new(
                    tokio_rustls::TlsConnector::from(self.tls.clone())
                        .connect(name, stream)
                        .await
                        .map_err(|e| e.to_string())?,
                )
            } else {
                Box::new(stream)
            };
            let (mut send, conn) = http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| e.to_string())?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let mut builder = hyper::Request::builder().method(method).uri(path).header(
                "host",
                self.uri
                    .authority()
                    .ok_or("missing relay authority")?
                    .as_str(),
            );
            if !self.token.is_empty() {
                builder = builder.header("authorization", format!("Bearer {}", self.token));
            }
            let req = builder
                .header("connection", "close")
                .header("content-type", mime)
                .body(Full::new(body))
                .map_err(|_| "invalid sync request")?;
            let resp = send.send_request(req).await.map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let delay = resp
                    .headers()
                    .get(hyper::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|_| matches!(status, 429 | 503));
                let body = if matches!(status, 400 | 409 | 413 | 422) {
                    Limited::new(resp.into_body(), 4096)
                        .collect()
                        .await
                        .map(|b| b.to_bytes())
                        .unwrap_or_default()
                } else {
                    Bytes::new()
                };
                let mut failure = vapor_proto::sync_http_error(status, &body);
                if let Some(seconds) = delay {
                    failure.push_str(&format!(" retryAfter={}", seconds.clamp(1, 3600)));
                }
                return Err(failure);
            }
            Limited::new(resp.into_body(), 8 * 1024 * 1024)
                .collect()
                .await
                .map(|c| c.to_bytes())
                .map_err(|_| "sync response exceeded limit".into())
        })
        .await
        .map_err(|_| "relay sync timeout")?
    }
}

pub(super) fn execute(_input: &[u8]) -> Result<(), String> {
    Err("Cloud sync is no longer part of Vapor.".into())
}
