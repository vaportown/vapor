// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only the fixed OpenRouter TLS origin accepts a credential. Do not follow
//! redirects, interpolate a model into a URL, log responses, or pass through
//! any of the caller's HTTP headers.

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, StatusCode, header};
use serde_json::Value;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};
use vapor_os::secrets::openrouter::Login;
use vapor_providers::opencode::{
    routing::{Catalog, ZdrDirectory},
    search::{Benchmarks, SearchSignals, parse_programming_ranks},
    usage::{Balance, Usage, valid_generation},
};
use zeroize::Zeroizing;

pub(super) const UNAVAILABLE: &str =
    "Could not reach OpenRouter. Check your connection and try again.";
pub(super) const INVALID: &str =
    "OpenRouter returned an unexpected response. Review vapor opencode usage.";
pub(super) const DENIED: &str =
    "OpenRouter refused this connection. Check access or run vapor opencode login.";
pub(super) const RATE_LIMITED: &str =
    "OpenRouter is rate limiting this connection. Try again later.";
pub(super) const OLLAMA_UNAVAILABLE: &str =
    "Cannot reach Ollama on 127.0.0.1:11434. Start Ollama and try again.";
const HOST: &str = "openrouter.ai";
const AICHARTS_HOST: &str = "aicharts.io";
const TIME: Duration = Duration::from_secs(30);
const SIGNAL_TIME: Duration = Duration::from_secs(4);
/// Large-context prompts (100K–1M tokens) can prefill for well over 30s
/// before OpenRouter sends the initial SSE response headers.
const CHAT_TIME: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
pub(super) enum Router {
    OpenRouter,
    #[cfg(test)]
    Fixture(std::net::SocketAddr),
}

#[derive(Debug)]
pub(super) enum ChatError {
    Unsent(&'static str),
    Uncertain,
}

fn outgoing(request: Request<Full<Bytes>>) -> Request<crate::http1::Body> {
    request.map(|body| body.map_err(|never| match never {}).boxed_unsync())
}

async fn send(
    stream: impl crate::http1::Stream + 'static,
    request: Request<Full<Bytes>>,
) -> Result<Response<Incoming>, &'static str> {
    let mut tx = crate::http1::sender(Box::new(stream))
        .await
        .map_err(|_| UNAVAILABLE)?;
    tx.send_request(outgoing(request))
        .await
        .map_err(|_| UNAVAILABLE)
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
        429 => RATE_LIMITED,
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
        self.dispatch(path, login, body, limit)
            .await
            .map_err(|error| match error {
                ChatError::Unsent(reason) => reason,
                ChatError::Uncertain => UNAVAILABLE,
            })
    }

    async fn dispatch(
        self,
        path: &str,
        login: Option<&Login>,
        body: Option<Bytes>,
        limit: Duration,
    ) -> Result<Response<Incoming>, ChatError> {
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
            let mut auth =
                header::HeaderValue::from_bytes(&auth).map_err(|_| ChatError::Unsent(DENIED))?;
            auth.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, auth);
        }
        let request = request
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|_| ChatError::Unsent(INVALID))?;
        let deadline = Instant::now() + limit;
        let connect = async {
            let stream: Box<dyn crate::http1::Stream> = match self {
                Self::OpenRouter => {
                    let tls =
                        TlsConnector::from(vapor_tls::client_config().map_err(|_| UNAVAILABLE)?);
                    let name = ServerName::try_from(HOST).map_err(|_| UNAVAILABLE)?;
                    let socket = TcpStream::connect((HOST, 443))
                        .await
                        .map_err(|_| UNAVAILABLE)?;
                    Box::new(tls.connect(name, socket).await.map_err(|_| UNAVAILABLE)?)
                }
                #[cfg(test)]
                Self::Fixture(addr) => {
                    assert!(addr.ip().is_loopback());
                    Box::new(TcpStream::connect(addr).await.map_err(|_| UNAVAILABLE)?)
                }
            };
            crate::http1::sender(stream).await.map_err(|_| UNAVAILABLE)
        };
        let mut tx = timeout_at(deadline, connect)
            .await
            .map_err(|_| ChatError::Unsent(UNAVAILABLE))?
            .map_err(ChatError::Unsent)?;
        // Once Hyper has the request, a lost reply can hide a charge.
        timeout_at(deadline, tx.send_request(outgoing(request)))
            .await
            .map_err(|_| ChatError::Uncertain)?
            .map_err(|_| ChatError::Uncertain)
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

    /// Fetch OpenRouter's user catalog and apply Zero Data Retention policy.
    /// Returns `(active_catalog, raw_catalog)` so the caller can distinguish a
    /// model that does not exist from one that lacks a ZDR endpoint.
    pub(super) async fn catalog_with_raw(
        self,
        login: &Login,
        require_zdr: bool,
    ) -> Result<(Catalog, Catalog), &'static str> {
        let (models, zdr) = tokio::join!(
            self.data("/api/v1/models/user", login, 16 * 1024 * 1024),
            self.zdr(login),
        );
        let raw = Catalog::parse(&models?).ok_or(INVALID)?;
        let zdr_dir = if require_zdr {
            ZdrDirectory::parse(&zdr?).ok_or(INVALID)?
        } else {
            zdr.ok()
                .and_then(|value| ZdrDirectory::parse(&value))
                .unwrap_or_default()
        };
        let active = raw.apply_zdr(&zdr_dir, require_zdr);
        Ok((active, raw))
    }

    pub(super) async fn catalog(
        self,
        login: &Login,
        require_zdr: bool,
    ) -> Result<Catalog, &'static str> {
        let (active, _) = self.catalog_with_raw(login, require_zdr).await?;
        Ok(active)
    }

    pub(super) async fn zdr(self, login: &Login) -> Result<Value, &'static str> {
        self.data("/api/v1/endpoints/zdr", login, 16 * 1024 * 1024)
            .await
    }

    /// Best-effort fetch of OpenRouter programming traffic ranks and aicharts.io
    /// coding benchmarks for search ranking and default filters. Failures degrade
    /// gracefully to empty signals so search never blocks offline.
    pub(super) async fn search_signals(self, login: &Login) -> SearchSignals {
        let (prog, bench) = tokio::join!(self.programming_ranks(login), self.benchmarks());
        SearchSignals {
            programming: prog,
            benchmarks: bench,
        }
    }

    async fn programming_ranks(self, login: &Login) -> std::collections::BTreeMap<String, u16> {
        let fetched = timeout(SIGNAL_TIME, async {
            let response = self
                .request_with_timeout(
                    "/api/v1/models?category=programming",
                    Some(login),
                    None,
                    SIGNAL_TIME,
                )
                .await
                .ok()?;
            if response.status() != StatusCode::OK {
                return None;
            }
            let bytes = bounded(response.into_body(), 4 * 1024 * 1024).await.ok()?;
            serde_json::from_slice::<Value>(&bytes).ok()
        })
        .await;
        match fetched {
            Ok(Some(v)) => parse_programming_ranks(&v),
            _ => Default::default(),
        }
    }

    async fn benchmarks(self) -> Benchmarks {
        #[cfg(test)]
        if matches!(self, Self::Fixture(_)) {
            return Benchmarks::default();
        }
        let Ok(request) = Request::builder()
            .method("GET")
            .uri("/api/releases")
            .header(header::HOST, AICHARTS_HOST)
            .header(header::ACCEPT, "application/json")
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::new()))
        else {
            return Benchmarks::default();
        };
        let fetched = timeout(SIGNAL_TIME, async {
            let tls = TlsConnector::from(vapor_tls::client_config().ok()?);
            let name = ServerName::try_from(AICHARTS_HOST).ok()?;
            let socket = TcpStream::connect((AICHARTS_HOST, 443)).await.ok()?;
            let stream = tls.connect(name, socket).await.ok()?;
            let response = send(stream, request).await.ok()?;
            if response.status() != StatusCode::OK {
                return None;
            }
            let bytes = bounded(response.into_body(), 2 * 1024 * 1024).await.ok()?;
            serde_json::from_slice::<Value>(&bytes).ok()
        })
        .await;
        match fetched {
            Ok(Some(value)) => Benchmarks::parse(&value),
            _ => Benchmarks::default(),
        }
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
    ) -> Result<Response<Incoming>, ChatError> {
        self.dispatch(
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
    let req = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .header(header::HOST, "127.0.0.1:11434")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONNECTION, "close")
        .body(Full::new(body.unwrap_or_default()))
        .map_err(|_| OLLAMA_UNAVAILABLE)?;
    timeout(Duration::from_secs(120), async {
        let socket = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, 11434))
            .await
            .map_err(|_| OLLAMA_UNAVAILABLE)?;
        send(socket, req).await.map_err(|_| OLLAMA_UNAVAILABLE)
    })
    .await
    .map_err(|_| OLLAMA_UNAVAILABLE)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::{TcpListener, TcpSocket};

    fn login() -> Login {
        Login::new(
            "0123456789abcdef0123456789abcdef",
            b"synthetic-upstream-credential",
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_refused_connection_leaves_the_chat_unsent() {
        // Reserve the port without listening so another test cannot claim it.
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
        let router = Router::Fixture(socket.local_addr().unwrap());
        assert!(matches!(
            router.chat_interactive(&login(), Bytes::new()).await,
            Err(ChatError::Unsent(UNAVAILABLE))
        ));
    }

    #[tokio::test]
    async fn losing_a_reply_or_waiting_out_the_header_deadline_keeps_the_hold() {
        for stall in [false, true] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let router = Router::Fixture(listener.local_addr().unwrap());
            let login = login();
            let chat = router.chat_interactive(&login, Bytes::from_static(b"{}"));
            tokio::pin!(chat);
            let peer = tokio::select! {
                _ = &mut chat => panic!("chat ended before the POST"),
                peer = async {
                    let (mut peer, _) = timeout(Duration::from_secs(10), listener.accept()).await.unwrap().unwrap();
                    let mut method = [0; 4];
                    peer.read_exact(&mut method).await.unwrap();
                    assert_eq!(&method, b"POST");
                    peer
                } => peer,
            };
            let result = if stall {
                tokio::time::pause();
                tokio::time::advance(CHAT_TIME).await;
                timeout(Duration::from_secs(1), chat).await.unwrap()
            } else {
                drop(peer);
                chat.await
            };
            assert!(matches!(result, Err(ChatError::Uncertain)));
        }
    }
}
