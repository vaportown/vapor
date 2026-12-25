// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only the fixed OpenRouter TLS origin accepts a credential. Do not follow
//! redirects, interpolate a model into a URL, log responses, or pass through
//! any of the caller's HTTP headers.

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, StatusCode, header};
use serde_json::Value;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};
use vapor_os::secrets::openrouter::Login;
use vapor_providers::opencode::{
    routing::Catalog,
    usage::{Balance, Usage, valid_generation},
};
use zeroize::Zeroizing;

pub(super) const UNAVAILABLE: &str =
    "Could not reach OpenRouter. Check your connection and try again.";
pub(super) const INVALID: &str =
    "OpenRouter returned an unexpected response. Review vapor opencode usage.";
pub(super) const DENIED: &str =
    "OpenRouter refused this connection. Check access or run vapor opencode login.";
const HOST: &str = "openrouter.ai";
const TIME: Duration = Duration::from_secs(30);
/// Large-context prompts (100K–1M tokens) can prefill for well over 30s
/// before OpenRouter sends the initial SSE response headers.
const CHAT_TIME: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
pub(super) enum Router {
    OpenRouter,
    #[cfg(test)]
    Fixture(std::net::SocketAddr),
}

async fn send(
    stream: impl crate::http1::Stream + 'static,
    request: Request<Full<Bytes>>,
) -> Result<Response<Incoming>, &'static str> {
    let mut tx = crate::http1::sender(Box::new(stream))
        .await
        .map_err(|_| UNAVAILABLE)?;
    let request = request.map(|body| body.map_err(|never| match never {}).boxed_unsync());
    tx.send_request(request).await.map_err(|_| UNAVAILABLE)
}

pub(super) async fn bounded(body: Incoming, limit: usize) -> Result<Bytes, &'static str> {
    timeout(TIME, Limited::new(body, limit).collect())
        .await
        .map_err(|_| UNAVAILABLE)?
        .map(|b| b.to_bytes())
        .map_err(|_| INVALID)
}

pub(super) fn problem(status: StatusCode) -> &'static str {
    match status.as_u16() {
        401 | 403 => DENIED,
        402 => {
            "OpenRouter declined the charge. Run vapor opencode credits or check your spending limit."
        }
        404 => {
            "OpenRouter could not find this model or a host within the quoted price. Refresh the model list."
        }
        429 => "OpenRouter is rate limiting this connection. Try again later.",
        400 | 413 | 422 => {
            "OpenRouter rejected this request. Try a shorter prompt or a different model."
        }
        _ => UNAVAILABLE,
    }
}

impl Router {
    async fn request(
        self,
        path: &str,
        login: Option<&Login>,
        body: Option<Bytes>,
    ) -> Result<Response<Incoming>, &'static str> {
        self.request_with_timeout(path, login, body, TIME).await
    }

    async fn request_with_timeout(
        self,
        path: &str,
        login: Option<&Login>,
        body: Option<Bytes>,
        limit: Duration,
    ) -> Result<Response<Incoming>, &'static str> {
        let mut request = Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONNECTION, "close");
        if let Some(login) = login {
            let mut auth = Zeroizing::new(Vec::with_capacity(7 + login.bearer().len()));
            auth.extend_from_slice(b"Bearer ");
            auth.extend_from_slice(login.bearer());
            let mut auth = header::HeaderValue::from_bytes(&auth).map_err(|_| DENIED)?;
            auth.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, auth);
        }
        let request = request
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|_| INVALID)?;
        timeout(limit, async {
            match self {
                Self::OpenRouter => {
                    let tls =
                        TlsConnector::from(vapor_tls::client_config().map_err(|_| UNAVAILABLE)?);
                    let name = ServerName::try_from(HOST).map_err(|_| UNAVAILABLE)?;
                    let socket = TcpStream::connect((HOST, 443))
                        .await
                        .map_err(|_| UNAVAILABLE)?;
                    let stream = tls.connect(name, socket).await.map_err(|_| UNAVAILABLE)?;
                    send(stream, request).await
                }
                #[cfg(test)]
                Self::Fixture(addr) => {
                    assert!(addr.ip().is_loopback());
                    send(
                        TcpStream::connect(addr).await.map_err(|_| UNAVAILABLE)?,
                        request,
                    )
                    .await
                }
            }
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    pub(super) async fn exchange(
        self,
        body: Zeroizing<Vec<u8>>,
        id: &str,
    ) -> Result<Login, &'static str> {
        #[derive(serde::Deserialize)]
        struct Grant {
            key: String,
        }
        let response = self
            .request("/api/v1/auth/keys", None, Some(Bytes::from_owner(body)))
            .await?;
        if response.status() != StatusCode::OK {
            return Err("OpenRouter did not complete sign-in. Run vapor opencode login again.");
        }
        let bytes = bounded(response.into_body(), 16 * 1024).await?;
        let mut bytes = bytes
            .try_into_mut()
            .unwrap_or_else(|shared| shared.as_ref().into());
        let result = serde_json::from_slice::<Grant>(&bytes);
        bytes.fill(0);
        let key = Zeroizing::new(result.map_err(|_| INVALID)?.key);
        Login::new(id, key.as_bytes()).map_err(|_| INVALID)
    }

    async fn data(self, path: &str, login: &Login, limit: usize) -> Result<Value, &'static str> {
        let response = self.request(path, Some(login), None).await?;
        if response.status() != StatusCode::OK {
            return Err(problem(response.status()));
        }
        serde_json::from_slice(&bounded(response.into_body(), limit).await?).map_err(|_| INVALID)
    }

    pub(super) async fn usage(self, login: &Login) -> Result<Usage, &'static str> {
        Usage::parse(&self.data("/api/v1/key", login, 128 * 1024).await?).ok_or(DENIED)
    }

    pub(super) async fn balance(self, login: &Login) -> Result<Option<Balance>, &'static str> {
        let response = self.request("/api/v1/credits", Some(login), None).await?;
        // A workspace can permit inference without permitting account totals.
        if response.status() == StatusCode::FORBIDDEN {
            return Ok(None);
        }
        if response.status() != StatusCode::OK {
            return Err(problem(response.status()));
        }
        let data = serde_json::from_slice(&bounded(response.into_body(), 64 * 1024).await?)
            .map_err(|_| INVALID)?;
        Balance::parse(&data).map(Some).ok_or(INVALID)
    }

    pub(super) async fn catalog(self, login: &Login) -> Result<Catalog, &'static str> {
        let data = self
            .data("/api/v1/models/user", login, 16 * 1024 * 1024)
            .await?;
        Catalog::parse(&data).ok_or(INVALID)
    }

    pub(super) async fn zdr(self, login: &Login) -> Result<Value, &'static str> {
        self.data("/api/v1/endpoints/zdr", login, 16 * 1024 * 1024)
            .await
    }

    pub(super) async fn generation(self, login: &Login, id: &str) -> Result<Value, &'static str> {
        if !valid_generation(id) {
            return Err(INVALID);
        }
        self.data(&format!("/api/v1/generation?id={id}"), login, 128 * 1024)
            .await
    }

    pub(super) async fn chat(
        self,
        login: &Login,
        body: Bytes,
    ) -> Result<Response<Incoming>, &'static str> {
        self.request("/api/v1/chat/completions", Some(login), Some(body))
            .await
    }

    pub(super) async fn chat_interactive(
        self,
        login: &Login,
        body: Bytes,
    ) -> Result<Response<Incoming>, &'static str> {
        self.request_with_timeout(
            "/api/v1/chat/completions",
            Some(login),
            Some(body),
            CHAT_TIME,
        )
        .await
    }
}

pub(super) async fn ollama(
    path: &'static str,
    body: Option<Bytes>,
) -> Result<Response<Incoming>, &'static str> {
    const LOCAL: &str = "Cannot reach Ollama on 127.0.0.1:11434. Start Ollama and try again.";
    let req = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .header(header::HOST, "127.0.0.1:11434")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONNECTION, "close")
        .body(Full::new(body.unwrap_or_default()))
        .map_err(|_| LOCAL)?;
    timeout(Duration::from_secs(120), async {
        let socket = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, 11434))
            .await
            .map_err(|_| LOCAL)?;
        send(socket, req).await.map_err(|_| LOCAL)
    })
    .await
    .map_err(|_| LOCAL)?
}
