// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Outbound Cloud Relay Agent (`UserPoolDO` WebSocket bridge) for `vapord`.
//!
//! Connects outbound over WSS to `<relay_ws_origin>/api/relay/agent/ws?hostId=...&hostName=...`
//! with `Authorization: Bearer <token>`, sends a `host_hello` snapshot on connect, streams
//! live `PoolEvent`s as `pool_event` frames, and executes incoming `rpc_request` frames
//! directly against `vapord`'s in-process Axum `Router`.

pub(crate) mod paired;
mod privacy;

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, header};
use futures_util::{Sink, SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;
use vapor_proto::{AccountRecord, Lease, PoolEvent, ProjectInfo, TaskRecord};

use crate::http::relay_router;
use crate::state::DaemonState;
use privacy::{Access, Refused};

/// Default Cloud Relay base URL when `--relay` is enabled without `--relay-url`.
pub const DEFAULT_RELAY_URL: &str = "https://vapor.town";

/// Pricing URL printed when the relay rejects a connection with `402 Payment Required`.
pub const PRICING_URL: &str = "https://vapor.town/pricing";

const VERSION: &str = env!("CARGO_PKG_VERSION");
const INITIAL_BACKOFF_SECS: u64 = 1;
const MAX_BACKOFF_SECS: u64 = 30;
const PAYMENT_REQUIRED_BACKOFF_SECS: u64 = 30;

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

/// Runtime configuration for the outbound Cloud Relay Agent.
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

impl RelayConfig {
    /// Advertise that this host can refresh its projection when the relay wakes.
    pub fn agent_ws_url(&self) -> Result<String, String> {
        self.agent_ws_url_for(Access {
            host: &self.host_id,
            leases: None,
            content: false,
        })
    }

    fn agent_ws_url_for(&self, access: Access<'_>) -> Result<String, String> {
        let ws_origin = http_to_ws_origin(&self.relay_url)?;
        Ok(format!(
            "{ws_origin}/api/relay/agent/ws?hostId={}&hostName={}&snapshotRefresh=1",
            percent_encode_query(&self.host_id),
            percent_encode_query(&access.host_name(self)),
        ))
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

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Debug, Serialize)]
struct HostHelloMessage<'a> {
    #[serde(rename = "sessionViewFeatures", skip_serializing_if = "Vec::is_empty")]
    session_view_features: Vec<&'static str>,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "hostId")]
    host_id: &'a str,
    #[serde(rename = "hostName")]
    host_name: &'a str,
    accounts: Vec<AccountRecord>,
    leases: Vec<Lease>,
    tasks: Vec<TaskRecord>,
    projects: Vec<ProjectInfo>,
    version: &'static str,
}

#[derive(Debug, Serialize)]
struct PoolEventMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "hostId")]
    host_id: &'a str,
    event: &'a PoolEvent,
}

#[derive(Debug, Deserialize)]
struct IncomingRelayMessage {
    #[serde(rename = "type")]
    kind: String,
    #[serde(alias = "requestId", default)]
    request_id: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    body: Option<Value>,
}

#[derive(Debug, Serialize)]
struct RpcResponseMessage<T> {
    #[serde(rename = "type")]
    kind: &'static str,
    request_id: String,
    status: u16,
    body: T,
}

/// Outcome of a single relay connection attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaySessionOutcome {
    Shutdown,
    PaymentRequired,
    /// vapor.town refused the device token (HTTP 401): the device was revoked or the
    /// account deleted. A 403 means a host mismatch or an edge refusal, not this.
    Rejected,
    Disconnected(String),
}

/// Runs the Cloud Relay Agent loop with capped exponential backoff (`1s..30s`) until
/// `shutdown_rx` signals shutdown.
pub async fn run_relay_agent(
    cfg: RelayConfig,
    state: DaemonState,
    shutdown_rx: watch::Receiver<bool>,
    cloud_json: Option<PathBuf>,
) {
    run_relay_agent_with(
        cfg,
        state,
        shutdown_rx,
        cloud_json,
        &crate::telemetry::device_rejected,
    )
    .await;
}

/// The sign-in `cloud_json` holds for the same relay and host as `cfg`.
fn saved_sign_in(cfg: &RelayConfig, cloud_json: &Path) -> Option<CloudConfig> {
    let raw = std::fs::read_to_string(cloud_json).ok()?;
    let mut saved = serde_json::from_str::<CloudConfig>(&raw).ok()?;
    saved.token = saved.token.trim().to_owned();
    // `vapor login` stores an ID of this shape. Anything else is not an identity.
    saved.user_id = saved
        .user_id
        .filter(|id| vapor_providers::host_identity::valid_user_id(id));
    let same_relay =
        http_to_ws_origin(&saved.relay_url).ok() == http_to_ws_origin(&cfg.relay_url).ok();
    let same_host = saved.host_id.as_deref().is_none_or(|h| h == cfg.host_id);
    (same_relay && same_host && !saved.token.is_empty()).then_some(saved)
}

/// The sign-in `cloud_json` holds when its token differs from the one `cfg`
/// holds: a `vapor login` since vapord started.
fn reloaded_token(cfg: &RelayConfig, cloud_json: &Path) -> Option<CloudConfig> {
    saved_sign_in(cfg, cloud_json).filter(|saved| saved.token != cfg.token)
}

/// [`run_relay_agent`] with the action taken when vapor.town rejects the token
/// (`cloud_json` is where the token came from, when it came from `cloud.json`).
async fn run_relay_agent_with(
    mut cfg: RelayConfig,
    state: DaemonState,
    mut shutdown_rx: watch::Receiver<bool>,
    cloud_json: Option<PathBuf>,
    on_rejected: &(dyn Fn(&str) + Sync),
) {
    let mut backoff_secs = INITIAL_BACKOFF_SECS;
    let mut logged_payment_required = false;
    let mut logged_rejected = false;
    // The person whose token `cfg` holds, when cloud.json names one for it.
    let mut user_id = cloud_json
        .as_deref()
        .and_then(|path| saved_sign_in(&cfg, path))
        .filter(|saved| saved.token == cfg.token)
        .and_then(|saved| saved.user_id);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let connected_at = tokio::time::Instant::now();
        let outcome = run_relay_session(&cfg, &state, &mut shutdown_rx).await;

        match outcome {
            RelaySessionOutcome::Shutdown => break,
            RelaySessionOutcome::PaymentRequired => {
                if !logged_payment_required {
                    eprintln!(
                        "vapord relay: subscription required (HTTP 402 Payment Required). \
                         Activate Vapor Cloud at {PRICING_URL}"
                    );
                    logged_payment_required = true;
                }
                backoff_secs = PAYMENT_REQUIRED_BACKOFF_SECS;
            }
            RelaySessionOutcome::Rejected => {
                // A sign-in since vapord started left a new token in cloud.json: use it
                // rather than retry the one vapor.town just refused.
                if let Some(saved) = cloud_json.as_deref().and_then(|p| reloaded_token(&cfg, p)) {
                    eprintln!("vapord relay: using the device token from a newer sign-in");
                    // A different sign-in can belong to a different person, and
                    // a sign-in with no user ID cannot be told apart from one.
                    // Only an explicit new launch can enable content for them.
                    let same_person = user_id.is_some() && user_id == saved.user_id;
                    if !same_person && std::mem::take(&mut state.sync_activity().relay_content) {
                        eprintln!(
                            "vapord relay: live content sharing is off because the newer \
                             sign-in is not confirmed as the same person. Restart vapord \
                             with --relay-content to share content"
                        );
                    }
                    user_id = saved.user_id;
                    cfg.token = saved.token;
                    backoff_secs = INITIAL_BACKOFF_SECS;
                    continue;
                }
                if !logged_rejected {
                    eprintln!(
                        "vapord relay: vapor.town rejected this device (signed out or account \
                         removed). Run `vapor login` to link this host again"
                    );
                    logged_rejected = true;
                }
                on_rejected(&cfg.token);
                backoff_secs = MAX_BACKOFF_SECS;
            }
            RelaySessionOutcome::Disconnected(reason) => {
                logged_payment_required = false;
                logged_rejected = false;
                if connected_at.elapsed() >= Duration::from_secs(10) {
                    backoff_secs = INITIAL_BACKOFF_SECS;
                }
                eprintln!("vapord relay: disconnected ({reason}); reconnecting in {backoff_secs}s");
            }
        }

        let wait = Duration::from_secs(backoff_secs);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }

        backoff_secs = (backoff_secs.saturating_mul(2)).min(MAX_BACKOFF_SECS);
    }
}

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A byte stream to `origin`: plain TCP on loopback, else TLS through the helper.
pub(crate) async fn relay_transport(
    origin: &str,
) -> Result<(Box<dyn Stream>, Option<tokio::process::Child>), String> {
    let validated = http_to_ws_origin(origin)?;
    let uri: axum::http::Uri = validated.parse().map_err(|_| "invalid relay origin")?;
    let host = uri
        .host()
        .ok_or("missing relay host")?
        .trim_matches(['[', ']']);
    if uri.scheme_str() == Some("ws") {
        let socket = tokio::net::TcpStream::connect((host, uri.port_u16().unwrap_or(80)))
            .await
            .map_err(|e| e.to_string())?;
        return Ok((Box::new(socket), None));
    }
    let mut child = crate::plugin_host::helper_command()?
        .arg("--relay-stream")
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut tx = child.stdin.take().ok_or("missing TLS writer")?;
    let mut rx = child.stdout.take().ok_or("missing TLS reader")?;
    tx.write_all(format!("{validated}\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let ready = rx
        .read_u8()
        .await
        .map_err(|_| "relay TLS handshake failed")?;
    if ready != 1 {
        return Err("invalid relay TLS transport".into());
    }
    Ok((Box::new(tokio::io::join(rx, tx)), Some(child)))
}

const UNDECIDED: &str = "the host could not read its sharing decision. This connection shares status only. Restart vapord if this continues.";
const DECISION_CHECK: Duration = Duration::from_secs(5);
const DECIDED: &str = "The host read its sharing decision. Reconnecting with live content.";

/// The access a connection opens with, and whether a host that shares live
/// content opened as status only because its decision could not be read. A
/// database that moved while open stays unreadable until restart, so the
/// host keeps its presence and the choice stays set for the next attempt.
async fn opening_access<'a>(cfg: &'a RelayConfig, state: &'a DaemonState) -> (Access<'a>, bool) {
    let mut access = Access {
        host: &cfg.host_id,
        leases: Some(state.local_leases()),
        content: state.sync_activity().relay_content,
    };
    let refused = access.check(state).await.err();
    access.content &= refused.is_none();
    (access, refused == Some(Refused::Unavailable))
}

/// A decision that reads again ends the status-only stand-in: the host
/// reconnects to share content, or stays as it is when content ended.
async fn decided(
    cfg: &RelayConfig,
    state: &DaemonState,
    undecided: &mut bool,
) -> Option<RelaySessionOutcome> {
    let (access, waiting) = opening_access(cfg, state).await;
    *undecided = waiting;
    access
        .content
        .then(|| RelaySessionOutcome::Disconnected(DECIDED.into()))
}

/// Connects once to the Cloud Relay and pumps `host_hello`, `pool_event`, and `rpc_request`
/// frames until disconnected or shutdown.
pub async fn run_relay_session(
    cfg: &RelayConfig,
    state: &DaemonState,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> RelaySessionOutcome {
    let (access, mut undecided) = opening_access(cfg, state).await;
    // The connection opened on a check made a moment ago.
    let mut decision =
        tokio::time::interval_at(tokio::time::Instant::now() + DECISION_CHECK, DECISION_CHECK);
    decision.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    if undecided {
        eprintln!("vapord relay: {UNDECIDED}");
    }
    let ws_url = match cfg.agent_ws_url_for(access) {
        Ok(u) => u,
        Err(err) => return RelaySessionOutcome::Disconnected(err),
    };

    let mut request = match ws_url.into_client_request() {
        Ok(req) => req,
        Err(err) => {
            return RelaySessionOutcome::Disconnected(format!("invalid relay WS request: {err}"));
        }
    };

    let auth_value = match HeaderValue::from_str(&format!("Bearer {}", cfg.token)) {
        Ok(val) => val,
        Err(err) => {
            return RelaySessionOutcome::Disconnected(format!("invalid relay token header: {err}"));
        }
    };
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, auth_value);

    let connect = async {
        let (io, worker) = relay_transport(&cfg.relay_url)
            .await
            .map_err(|s| WsError::Io(std::io::Error::other(s)))?;
        access
            .check(state)
            .await
            .map_err(|refused| WsError::Io(std::io::Error::other(refused.reason())))?;
        let (ws, _) = client_async(request, io).await?;
        Ok((ws, worker))
    };
    let (ws_stream, _transport_worker) = tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(30),connect) => match res {
            Err(_)=>return RelaySessionOutcome::Disconnected("relay handshake timed out".into()),
            Ok(Ok(connected))=>connected,
            Ok(Err(WsError::Http(resp))) if resp.status().as_u16() == 402 => {
                return RelaySessionOutcome::PaymentRequired;
            }
            Ok(Err(WsError::Http(resp))) if resp.status().as_u16() == 401 => {
                return RelaySessionOutcome::Rejected;
            }
            Ok(Err(err))=>return RelaySessionOutcome::Disconnected(format!("connect failed: {err}")),
        },
        _ = shutdown_rx.changed() => {
            if *shutdown_rx.borrow() {
                return RelaySessionOutcome::Shutdown;
            }
            return RelaySessionOutcome::Disconnected("shutdown signaled".to_string());
        }
    };

    eprintln!("vapord relay: connected to {}", cfg.relay_url);
    crate::telemetry::device_accepted(&cfg.token);

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // Subscribe before taking the initial snapshot so no live PoolEvent is dropped.
    let mut event_rx = state.subscribe();
    let mut projection = HostRefresh::default();
    if let Err(err) =
        send_host_hello(&mut ws_tx, cfg, state, access, &mut projection, &event_rx).await
    {
        return RelaySessionOutcome::Disconnected(format!("failed to send host_hello: {err}"));
    }

    state.sync_wake().notify_one();
    // Internal in-process router for executing relay-dispatched RPCs without local HTTP auth.
    let rpc_router = relay_router(state.clone());
    // Drop the pending exchange with this connection. A slow Browser must
    // not delay heartbeats, shutdown, or a caller's other requests.
    let mut browser = futures_util::stream::FuturesUnordered::new();
    let refresh_period = Duration::from_secs(30);
    let mut refresh =
        tokio::time::interval_at(tokio::time::Instant::now() + refresh_period, refresh_period);
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            Some(reply) = browser.next(), if !browser.is_empty() => {
                if let Some(reply) = reply {
                    let send = ws_tx.send(Message::text(reply));
                    if !matches!(tokio::time::timeout(Duration::from_secs(2), send).await, Ok(Ok(()))) {
                        return RelaySessionOutcome::Disconnected("browser reply stalled".into());
                    }
                }
            }
            _ = decision.tick(), if undecided => {
                if let Some(outcome) = decided(cfg, state, &mut undecided).await {
                    return outcome;
                }
            }
            _ = refresh.tick() => {
                // Refresh discovery and keep the outbound connection alive while idle.
                if let Err(err) = send_host_hello(&mut ws_tx, cfg, state, access, &mut projection, &event_rx).await {
                    return RelaySessionOutcome::Disconnected(format!("send refreshed host state failed: {err}"));
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    return RelaySessionOutcome::Shutdown;
                }
            }
            ev = event_rx.recv() => {
                match ev {
                    Ok(event) => {
                        if let Err(err) = forward_event(&mut ws_tx, state, cfg, access, &mut projection, event).await {
                            return RelaySessionOutcome::Disconnected(format!("send pool_event failed: {err}"));
                        }
                        if projection.needs_snapshot()
                            && let Err(err) = send_host_hello(&mut ws_tx, cfg, state, access, &mut projection, &event_rx).await
                        {
                            return RelaySessionOutcome::Disconnected(format!("send resync snapshot failed: {err}"));
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        projection.invalidate();
                        if let Err(err) = send_host_hello(&mut ws_tx, cfg, state, access, &mut projection, &event_rx).await {
                            return RelaySessionOutcome::Disconnected(format!("send resync snapshot failed: {err}"));
                        }
                    }
                    Err(RecvError::Closed) => {
                        return RelaySessionOutcome::Shutdown;
                    }
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        #[derive(Deserialize)]
                        struct MessageType { #[serde(rename="type")] kind: String }
                        let kind = serde_json::from_str::<MessageType>(&text).ok().map(|m| m.kind);
                        if kind.as_deref() == Some("request_host_hello") {
                            // Rebuild from the same redacted source as initial
                            // discovery. The relay never supplies a target or filter.
                            projection.invalidate();
                            if let Err(err) = send_host_hello(&mut ws_tx, cfg, state, access, &mut projection, &event_rx).await {
                                return RelaySessionOutcome::Disconnected(format!("host refresh failed: {err}"));
                            }
                            refresh.reset();
                            continue;
                        }
                        if kind.as_deref() == Some("sync_delta") {
                            state.sync_wake().notify_one();
                            continue;
                        }
                        if kind.as_deref() == Some(paired::browser::KIND) {
                            if browser.is_empty()
                                && let Some(request) = paired::browser::Request::decode(&text, &cfg.host_id)
                            {
                                browser.push(request.answer(state, cfg));
                            }
                            continue;
                        }
                        // Wait for the socket before reading an authorized page for delivery.
                        if let Some(request) = paired::Request::decode(kind.as_deref(), &text) {
                            let deadline = Duration::from_secs(2);
                            let ready = std::future::poll_fn(|cx| {
                                std::pin::Pin::new(&mut ws_tx).poll_ready(cx)
                            });
                            if !matches!(tokio::time::timeout(deadline, ready).await, Ok(Ok(()))) {
                                return RelaySessionOutcome::Disconnected("paired reader stalled".into());
                            }
                            if let Some(reply) = request.answer(state, cfg).await {
                                let sending = ws_tx.send(Message::Text(reply.into()));
                                if !matches!(tokio::time::timeout(deadline, sending).await, Ok(Ok(()))) {
                                    return RelaySessionOutcome::Disconnected("paired reader unavailable".into());
                                }
                            }
                            continue;
                        }
                        if kind.as_deref() == Some("rpc_request")
                            && let Err(err) = live_rpc(&mut ws_tx, state, access, &rpc_router, &text).await
                        {
                            return RelaySessionOutcome::Disconnected(format!("send rpc_response failed: {err}"));
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if let Err(err) = ws_tx.send(Message::Pong(payload)).await {
                            return RelaySessionOutcome::Disconnected(format!("send pong failed: {err}"));
                        }
                    }
                    Some(Ok(Message::Close(_))) => {
                        return RelaySessionOutcome::Disconnected("server closed connection".to_string());
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        return RelaySessionOutcome::Disconnected(format!("read error: {err}"));
                    }
                    None => {
                        return RelaySessionOutcome::Disconnected("stream ended".to_string());
                    }
                }
            }
        }
    }
}

/// Every v1 frame uses the connection's current authority, including repairs
/// and RPC results. A paired read has its own grant and delivery checks.
async fn send_live<S>(
    socket: &mut S,
    state: &DaemonState,
    access: Access<'_>,
    text: String,
) -> Result<(), String>
where
    S: Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    use std::pin::Pin;
    let send = async {
        std::future::poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))
            .await
            .map_err(|err| err.to_string())?;
        // No socket wait between the final access check and queue admission.
        access.check(state).await?;
        Pin::new(&mut *socket)
            .start_send(Message::Text(text.into()))
            .map_err(|err| err.to_string())?;
        socket.flush().await.map_err(|err| err.to_string())
    };
    tokio::time::timeout(Duration::from_secs(30), send)
        .await
        .map_err(|_| "Live relay reader stalled")?
}

/// Send one host event as the connection may carry it, or nothing.
async fn forward_event<S>(
    socket: &mut S,
    state: &DaemonState,
    cfg: &RelayConfig,
    access: Access<'_>,
    projection: &mut HostRefresh,
    event: PoolEvent,
) -> Result<(), String>
where
    S: Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    if projection.covered > 0 {
        projection.covered -= 1;
        // The snapshot and its notifications supersede these session events.
        // Preserve every other kind, including events no snapshot can replay.
        if matches!(
            event,
            PoolEvent::TaskUpdated(_) | PoolEvent::TaskRemoved { .. }
        ) {
            return Ok(());
        }
    }
    let mut event = event;
    // A hello presents a pending Browser request as a session that asks for
    // a person. An event must read the same, or each one would look new.
    if !access.content && matches!(event, PoolEvent::TaskUpdated(_)) {
        state.populate_event_facets(&mut event).await;
    }
    let Some(mut event) = access.event(event) else {
        return Ok(());
    };
    // A status-only projection drops the prompt, headline, title, and edit
    // time. A frame that repeats what the reader holds would tell it only
    // when the person was active, so it stays on the host.
    if !access.content && projection.repeats(&event) {
        return Ok(());
    }
    // A relayed event can change the remote view even if
    // local state returns to the previous snapshot.
    projection.invalidate();
    if access.content {
        state.populate_event_facets(&mut event).await;
    }
    let msg = PoolEventMessage {
        kind: "pool_event",
        host_id: &cfg.host_id,
        event: &event,
    };
    match serialize_remote_message(&msg) {
        Ok(payload) => send_live(socket, state, access, payload).await,
        Err(err) => {
            eprintln!("vapord relay: failed to serialize pool_event: {err}");
            Ok(())
        }
    }
}

async fn live_rpc<S>(
    socket: &mut S,
    state: &DaemonState,
    access: Access<'_>,
    router: &Router,
    text: &str,
) -> Result<(), String>
where
    S: Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    access.check(state).await?;
    if let Some(reply) = handle_incoming_text(router, text, access).await {
        send_live(socket, state, access, reply).await?;
    }
    Ok(())
}

/// Per connection. Keep only a digest of the already redacted wire image.
#[derive(Default)]
struct HostRefresh {
    last: Option<([u8; 32], tokio::time::Instant)>,
    skipped: u8,
    /// Status-only session records, including events since the last hello.
    tasks: std::collections::HashMap<String, [u8; 32]>,
    /// A release has no host. Only forward one that matches a lease we showed.
    leases: std::collections::BTreeMap<vapor_proto::LeaseToken, vapor_proto::SessionId>,
    /// None until the first successful snapshot on this connection.
    listed: Option<usize>,
    /// Unread events already in the queue before this status snapshot.
    covered: usize,
}

/// Sessions first reported by an event whose status-only record is
/// remembered until the next hello. A hello's own sessions are all kept.
const REMEMBERED_TASKS: usize = 4096;

impl HostRefresh {
    fn invalidate(&mut self) {
        self.last = None;
        self.skipped = 0;
    }

    /// A status-only record holds nothing a private edit changes.
    fn task_digest(task: &TaskRecord) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let wire = serialize_remote_message(task).ok()?;
        Some(Sha256::digest(wire.as_bytes()).into())
    }

    /// The relay notifies from events alone. An opening snapshot establishes
    /// a baseline. A later snapshot reports each change it saw before the
    /// event stream, without waiting for an unrelated private edit to arrive.
    fn settle(&mut self, tasks: Vec<TaskRecord>) -> Vec<TaskRecord> {
        let mut kept = std::collections::HashMap::with_capacity(tasks.len());
        let mut changes = Vec::new();
        for task in tasks {
            let Some(digest) = Self::task_digest(&task) else {
                continue;
            };
            let changed = self.listed.is_some() && self.tasks.get(&task.id) != Some(&digest);
            kept.insert(task.id.clone(), digest);
            if changed {
                changes.push(task);
            }
        }
        self.listed = Some(kept.len());
        self.tasks = kept;
        changes
    }

    fn listed_leases(&mut self, leases: &[Lease]) {
        self.leases = leases
            .iter()
            .map(|row| (row.token, row.session_id.clone()))
            .collect();
    }

    fn repeats(&mut self, event: &PoolEvent) -> bool {
        match event {
            PoolEvent::Snapshot(snapshot) => {
                self.listed_leases(&snapshot.leases);
                false
            }
            PoolEvent::LeaseAcquired(row) => {
                self.leases.insert(row.token, row.session_id.clone());
                false
            }
            PoolEvent::LeaseReleased { token, session_id } => {
                if self.leases.get(token) != Some(session_id) {
                    return true;
                }
                self.leases.remove(token);
                false
            }
            PoolEvent::LimitHit { session_id, .. } => {
                !self.leases.values().any(|id| id == session_id)
            }
            PoolEvent::HandoffCommitted(receipt) => {
                !self.leases.values().any(|id| id == &receipt.session_id)
            }
            PoolEvent::TaskUpdated(task) => {
                let Some(digest) = Self::task_digest(task) else {
                    return false;
                };
                if self.tasks.get(&task.id) == Some(&digest) {
                    return true;
                }
                self.tasks.insert(task.id.clone(), digest);
                false
            }
            PoolEvent::TaskRemoved { task_id } => {
                self.tasks.remove(task_id);
                false
            }
            _ => false,
        }
    }

    fn needs_snapshot(&self) -> bool {
        self.tasks.len() >= self.listed.unwrap_or(0) + REMEMBERED_TASKS
    }

    fn frame(
        &mut self,
        payload: String,
        accounts: &[AccountRecord],
        now: tokio::time::Instant,
    ) -> String {
        use sha2::{Digest, Sha256};
        // The Mac falls back to snapshot time when no account in a host
        // has a positive usage timestamp. Keep its original cadence then.
        if !accounts.is_empty()
            && !accounts
                .iter()
                .any(|a| a.usage.as_ref().is_some_and(|u| u.observed_at_secs > 0))
        {
            self.invalidate();
            return payload;
        }
        let hash: [u8; 32] = Sha256::digest(payload.as_bytes()).into();
        // Count normal ticks and cover one delayed past the repair window.
        if self.skipped < 9
            && let Some((previous, sent)) = self.last
            && previous == hash
            && now.duration_since(sent) < Duration::from_secs(300)
        {
            self.skipped += 1;
            return r#"{"type":"ping"}"#.to_owned();
        }
        self.last = Some((hash, now));
        self.skipped = 0;
        payload
    }
}

async fn send_host_hello<S>(
    socket: &mut S,
    cfg: &RelayConfig,
    state: &DaemonState,
    access: Access<'_>,
    projection: &mut HostRefresh,
    events: &tokio::sync::broadcast::Receiver<PoolEvent>,
) -> Result<(), String>
where
    S: Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    // Read the initial session baseline directly after subscribing. Changes
    // during the async reads or socket write stay in the event stream.
    if !access.content {
        projection.covered = events.len();
    }
    let tasks = access.tasks(state.presented_tasks());
    let snapshot = access.pool(state.snapshot().await);
    let host_name = access.host_name(cfg);
    let hello = HostHelloMessage {
        session_view_features: paired::features(state, cfg).await,
        kind: "host_hello",
        host_id: &cfg.host_id,
        host_name: &host_name,
        accounts: snapshot.accounts,
        leases: snapshot.leases,
        tasks,
        projects: if access.content {
            state.list_projects().await
        } else {
            Vec::new()
        },
        version: VERSION,
    };
    let payload = serialize_remote_message(&hello).map_err(|e| e.to_string())?;
    let frame = projection.frame(payload, &hello.accounts, tokio::time::Instant::now());
    send_live(socket, state, access, frame).await?;
    if !access.content && projection.skipped == 0 {
        projection.listed_leases(&hello.leases);
        for task in projection.settle(hello.tasks) {
            // These records already passed through the status-only projection.
            let event = PoolEvent::TaskUpdated(task);
            let message = PoolEventMessage {
                kind: "pool_event",
                host_id: &cfg.host_id,
                event: &event,
            };
            let frame = serialize_remote_message(&message).map_err(|e| e.to_string())?;
            send_live(socket, state, access, frame).await?;
        }
    }
    Ok(())
}

async fn handle_incoming_text(
    rpc_router: &Router,
    text: &str,
    access: Access<'_>,
) -> Option<String> {
    let msg: IncomingRelayMessage = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(_) => return None,
    };

    if msg.kind != "rpc_request" {
        return None;
    }

    let request_id = msg
        .request_id
        .filter(|id| !id.is_empty() && id.len() <= 128)?;
    let method = msg.method.as_deref().unwrap_or("GET");
    let path = msg.path.as_deref().unwrap_or("/");

    let (status, body) = access.rpc(rpc_router, method, path, msg.body).await;
    let mut resp = RpcResponseMessage {
        kind: "rpc_response",
        request_id,
        status,
        body,
    };
    if status == 200 && path.starts_with("/v1/fuel-pools/") {
        // The pool's public schema contains a map of Mission IDs. A Mission can
        // be named config_dir or transcript_path without containing a private path.
        match serde_json::from_value::<vapor_proto::missions::MissionFuelPool>(resp.body.take()) {
            Ok(pool) => {
                return serde_json::to_string(&RpcResponseMessage {
                    kind: resp.kind,
                    request_id: resp.request_id,
                    status,
                    body: pool,
                })
                .ok();
            }
            Err(_) => {
                resp.status = 502;
                resp.body = serde_json::json!({"error":"Invalid fuel pool response"});
            }
        }
    }
    serialize_remote_message(&resp).ok()
}

// Install Vapor's hybrid post-quantum TLS 1.3 provider (`X25519MLKEM768` over `ring`)
// without adding a C/C++ toolchain dependency.
pub fn install_tls_provider() {
    vapor_tls::install_default_provider();
}

/// Redact private host paths from events, snapshots and general RPC payloads.
/// Fuel pool responses use their explicit public schema.
fn serialize_remote_message(value: &impl Serialize) -> Result<String, serde_json::Error> {
    fn redact(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.remove("config_dir");
                fields.remove("transcript_path");
                for field in fields.values_mut() {
                    redact(field);
                }
            }
            Value::Array(items) => {
                for item in items {
                    redact(item);
                }
            }
            _ => {}
        }
    }
    let mut value = serde_json::to_value(value)?;
    redact(&mut value);
    serde_json::to_string(&value)
}

/// `event` as the cloud relay may carry it: `None` for an event that stays on this host,
/// and an approval without its text, which can hold commands, paths and secrets.
fn relayed(event: PoolEvent) -> Option<PoolEvent> {
    if event.is_host_local() {
        return None;
    }
    Some(match event {
        PoolEvent::ApprovalUpdated(record) => PoolEvent::ApprovalUpdated(record.without_text()),
        other => other,
    })
}

/// Execute one supported request against a host router. This returns the
/// host's result. The live connection must use `Access::rpc` to authorize
/// the request and project its response before sending any bytes.
pub async fn execute_rpc(
    rpc_router: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let parsed_method = match Method::from_bytes(method.trim().as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            return (
                400,
                serde_json::json!({ "error": format!("invalid HTTP method: {method}") }),
            );
        }
    };

    let endpoint = path.split('?').next().unwrap_or(path);
    let segments: Vec<&str> = endpoint.split('/').collect();
    let allowed = match (parsed_method.as_str(), segments.as_slice()) {
        (
            "GET",
            ["", "v1", "health" | "snapshot" | "tasks" | "projects"]
            | ["", "v1", "history", "tasks"],
        ) => true,
        ("GET", ["", "v1", "fuel-pools", id]) => {
            id.len() <= 128
                && !id.is_empty()
                && *id != "commands"
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        }
        ("POST", ["", "v1", "fuel-pools", "commands"]) => true,
        ("GET", ["", "v1", "routing", "preferences"])
        | ("POST", ["", "v1", "routing", "preview"]) => true,
        ("GET", ["", "v1", "forum", "questions", id]) => {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }
        ("GET", ["", "v1", "forum", "posts", id])
        | ("POST", ["", "v1", "forum", "posts", id, "dispatch"]) => {
            vapor_proto::valid_forum_post_id(id)
        }
        ("GET", ["", "v1", "missions"]) | ("POST", ["", "v1", "missions", "commands"]) => true,
        ("GET", ["", "v1", "missions", id] | ["", "v1", "missions", id, "passes"]) => {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }
        ("GET", ["", "v1", "forum"] | ["", "v1", "forum", "snapshot" | "threads"]) => true,
        ("GET", ["", "v1", "ui", "pages"]) => true,
        ("GET", ["", "v1", "ui", "pages", id]) => vapor_proto::valid_workspace_page_id(id),
        ("POST", ["", "v1", "ui", "session-visuals" | "session-slots"]) => true,
        ("POST", ["", "v1", "forum", "posts"]) => true,
        ("GET", ["", "v1", "registry", "blobs", file]) => file
            .strip_suffix(".vpkg")
            .is_some_and(crate::registry::valid_digest),
        ("GET", ["", "v1", "registry"])
        | ("POST", ["", "v1", "registry", "preview" | "install"]) => true,
        ("POST", ["", "v1", "forum", "questions", id, "answer"]) => {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }
        ("GET", ["", "v1", "blobs", sha]) => {
            sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit())
        }
        ("POST", ["", "v1", "dispatch" | "probe"]) => true,
        ("POST", ["", "v1", "tasks", id, "archive" | "focus-confirmed"]) => {
            !id.is_empty()
                && body
                    .as_ref()
                    .and_then(|value| value["host_id"].as_str())
                    .is_some_and(|host| !host.trim().is_empty())
        }
        // What this host serves. The event log itself is not readable through the relay.
        ("GET", ["", "v2", "meta"]) | ("POST", ["", "v2", "dispatch"]) => true,
        ("POST", ["", "v1", "accounts", id, "hold" | "unhold" | "claim-reset"])
        | ("DELETE", ["", "v1", "accounts", id])
        | ("POST", ["", "v1", "tasks", id, "focus" | "close" | "stop"])
        | ("DELETE", ["", "v1", "tasks", id]) => !id.is_empty(),
        _ => false,
    };
    if !allowed {
        return (
            403,
            serde_json::json!({ "error": "endpoint is unavailable through Cloud Relay" }),
        );
    }

    if !path.starts_with('/') {
        return (
            400,
            serde_json::json!({ "error": format!("invalid RPC path: {path}") }),
        );
    }

    let mut builder = Request::builder().method(parsed_method).uri(path);
    let req_body = match body {
        Some(val) if !val.is_null() => {
            let bytes = match serde_json::to_vec(&val) {
                Ok(b) => b,
                Err(err) => {
                    return (
                        400,
                        serde_json::json!({ "error": format!("invalid JSON body: {err}") }),
                    );
                }
            };
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(bytes)
        }
        _ => Body::empty(),
    };

    let request = match builder.body(req_body) {
        Ok(r) => r,
        Err(err) => {
            return (
                400,
                serde_json::json!({ "error": format!("failed to build RPC request: {err}") }),
            );
        }
    };

    let response = match rpc_router.clone().oneshot(request).await {
        Ok(resp) => resp,
        Err(err) => {
            return (
                500,
                serde_json::json!({ "error": format!("router error: {err}") }),
            );
        }
    };

    let status = response.status().as_u16();
    let collected = match response.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(err) => {
            return (
                500,
                serde_json::json!({ "error": format!("failed to read RPC response body: {err}") }),
            );
        }
    };

    if matches!(segments.get(2), Some(&"missions" | &"fuel-pools")) && collected.len() > 800 * 1024
    {
        return (
            413,
            serde_json::json!({"error":"Use a smaller Mission page or read the record on its host"}),
        );
    }

    if status == 200 && matches!(segments.as_slice(), ["", "v1", "blobs", _]) {
        use base64::Engine;
        if collected.len() > 128 * 1024 {
            return (
                413,
                serde_json::json!({"error":"Icon exceeds host relay limit"}),
            );
        }
        return (
            status,
            serde_json::json!({"png_base64":base64::engine::general_purpose::STANDARD.encode(&collected)}),
        );
    }
    let body_json = if collected.is_empty() {
        Value::Null
    } else if let Ok(v) = serde_json::from_slice::<Value>(&collected) {
        v
    } else {
        Value::String(String::from_utf8_lossy(&collected).into_owned())
    };

    (status, body_json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::ws::{Message as AxumWsMessage, WebSocketUpgrade};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{AccountId, AccountReadiness, HostId, ProviderKind};

    const STATUS_ONLY: Access<'_> = Access {
        host: "studio",
        leases: None,
        content: false,
    };

    #[tokio::test]
    async fn content_requires_opt_in_before_rpc_execution_and_errors_stay_local() {
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = called.clone();
        let router = Router::new()
            .route(
                "/v1/dispatch",
                axum::routing::post(move || async move {
                    seen.store(true, std::sync::atomic::Ordering::SeqCst);
                    (StatusCode::OK, "private reply")
                }),
            )
            .route(
                "/v1/tasks",
                get(|| async { (StatusCode::CONFLICT, "private error") }),
            )
            .route(
                "/v1/snapshot",
                get(|| async { "private malformed payload" }),
            );
        for (method, path, expected) in [
            ("POST", "/v1/dispatch", 403),
            ("POST", "/v1/tasks/chat/focus-confirmed", 403),
            ("GET", "/v1/tasks?host_id=studio", 409),
            ("GET", "/v1/snapshot", 502),
        ] {
            let request = serde_json::json!({"type":"rpc_request","request_id":"wire",
                "method":method,"path":path,"body":null});
            let wire = handle_incoming_text(&router, &request.to_string(), STATUS_ONLY)
                .await
                .unwrap();
            assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
            assert!(!wire.contains("private"));
            assert_eq!(
                serde_json::from_str::<Value>(&wire).unwrap()["status"],
                expected
            );
        }
    }

    #[tokio::test]
    async fn relay_reads_back_every_mission_share_from_the_host() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_host_id(HostId("studio".into()));
        let weights =
            serde_json::json!({"config_dir": 2, "transcript_path": 3, "authorization": 1});
        let db = state.vapor_store().unwrap();
        for id in weights.as_object().unwrap().keys() {
            let create = serde_json::from_value(serde_json::json!({
                "request_id":id, "host":"studio", "mission_id":id, "expected_revision":0,
                "action":{"kind":"create","brief":{"title":id,"project":"docs","cwd":"/docs",
                    "instructions":"Maintain the guide","work_class":"routine","daily_microfuel":10,
                    "capacity_microfuel":20,"estimate_microfuel":2,"wake":{"kind":"manual"}}}
            }))
            .unwrap();
            db.mission_command("studio", &create, 1).unwrap();
        }
        let router = relay_router(state);
        let command = serde_json::json!({"request_id":"set-shares","host":"studio","pool_id":"guides",
            "expected_revision":0,"daily_microfuel":60,"weights":weights});
        for (method, path, body) in [
            ("POST", "/v1/fuel-pools/commands", command),
            ("GET", "/v1/fuel-pools/guides", Value::Null),
        ] {
            let request = serde_json::json!({"type":"rpc_request","request_id":"wire",
                "method":method,"path":path,"body":body});
            let wire = handle_incoming_text(&router, &request.to_string(), STATUS_ONLY)
                .await
                .unwrap();
            let response: Value = serde_json::from_str(&wire).unwrap();
            assert_eq!(response["status"], 200, "{response}");
            assert_eq!(response["body"]["weights"], weights, "{method} {path}");
        }
    }

    #[tokio::test]
    async fn relay_rejects_private_paths_in_fuel_pool_weights() {
        let router = Router::new().route(
            "/v1/fuel-pools/guides",
            get(|| async {
                axum::Json(serde_json::json!({
                    "id":"guides","host":"studio","revision":1,"daily_microfuel":60,
                    "weights":{"config_dir":"/private/provider"}
                }))
            }),
        );
        let request = r#"{"type":"rpc_request","request_id":"read","method":"GET","path":"/v1/fuel-pools/guides"}"#;
        let wire = handle_incoming_text(&router, request, STATUS_ONLY)
            .await
            .unwrap();
        let response: Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(response["status"], 502);
        assert!(!wire.contains("/private/provider"));
    }

    #[test]
    fn relay_golden_fixture_matches_rust_types_and_redaction_boundary() {
        let v1: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let fixture: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/relay-v1.json")).unwrap();
        let snapshot: vapor_proto::PoolSnapshot =
            serde_json::from_value(v1["pool_snapshot"].clone()).unwrap();
        let mut task: TaskRecord = serde_json::from_value(v1["task_record"].clone()).unwrap();
        task.host_id = Some(HostId("mac-studio".to_string()));
        let mut project: ProjectInfo = serde_json::from_value(v1["project_info"].clone()).unwrap();
        project.host_id = Some(HostId("mac-studio".to_string()));
        let hello = HostHelloMessage {
            session_view_features: Vec::new(),
            kind: "host_hello",
            host_id: "mac-studio",
            host_name: "Mac Studio",
            accounts: snapshot.accounts,
            leases: snapshot.leases,
            tasks: vec![task],
            projects: vec![project],
            // Release versions are data, independent from the v1 wire schema.
            version: "0.1.0",
        };
        let encoded: Value =
            serde_json::from_str(&serialize_remote_message(&hello).unwrap()).unwrap();
        assert_eq!(encoded, fixture["host_hello"]);
        for (name, raw) in v1["pool_events"].as_object().unwrap() {
            let event: PoolEvent = serde_json::from_value(raw.clone()).unwrap();
            let Some(event) = relayed(event) else {
                assert!(
                    fixture["pool_events"].get(name).is_none(),
                    "host-local event `{name}` must never be part of the relay contract"
                );
                continue;
            };
            let envelope = PoolEventMessage {
                kind: "pool_event",
                host_id: "mac-studio",
                event: &event,
            };
            let encoded: Value =
                serde_json::from_str(&serialize_remote_message(&envelope).unwrap()).unwrap();
            assert_eq!(encoded, fixture["pool_events"][name]);
        }
        let request: IncomingRelayMessage =
            serde_json::from_value(fixture["rpc_request"].clone()).unwrap();
        assert_eq!(request.request_id.as_deref(), Some("rpc-fixture-1"));
        let response = RpcResponseMessage {
            kind: "rpc_response",
            request_id: request.request_id.unwrap(),
            status: 200,
            body: serde_json::json!({"ok":true}),
        };
        let encoded: Value =
            serde_json::from_str(&serialize_remote_message(&response).unwrap()).unwrap();
        assert_eq!(encoded, fixture["rpc_response"]);
    }

    #[test]
    fn builds_agent_ws_url_for_https_and_http() {
        let cfg = RelayConfig {
            relay_url: "https://vapor.town/".to_string(),
            token: "tok-123".to_string(),
            host_id: "mac book".to_string(),
            host_name: "MacBook Pro".to_string(),
        };
        assert!(!cfg.agent_ws_url().unwrap().contains("MacBook"));
        assert_eq!(
            cfg.agent_ws_url_for(Access {
                host: &cfg.host_id,
                leases: None,
                content: true
            })
            .unwrap(),
            "wss://vapor.town/api/relay/agent/ws?hostId=mac%20book&hostName=MacBook%20Pro&snapshotRefresh=1"
        );

        let local_cfg = RelayConfig {
            relay_url: "http://127.0.0.1:8787".to_string(),
            token: "tok".to_string(),
            host_id: "dev".to_string(),
            host_name: "dev".to_string(),
        };
        assert_eq!(
            local_cfg
                .agent_ws_url_for(Access {
                    host: &local_cfg.host_id,
                    leases: None,
                    content: true
                })
                .unwrap(),
            "ws://127.0.0.1:8787/api/relay/agent/ws?hostId=dev&hostName=dev&snapshotRefresh=1"
        );
    }

    #[test]
    fn cloud_origins_require_tls_and_never_accept_embedded_credentials() {
        for url in [
            "http://example.com",
            "ws://example.com",
            "https://u:pass@example.com",
            "https://example.com/api",
            "https://example.com?token=secret",
        ] {
            assert!(http_to_ws_origin(url).is_err(), "accepted {url}");
        }
        assert_eq!(
            http_to_ws_origin("https://example.com").unwrap(),
            "wss://example.com"
        );
        assert_eq!(
            http_to_ws_origin("http://[::1]:8787").unwrap(),
            "ws://[::1]:8787"
        );
    }

    #[tokio::test]
    async fn relay_rpc_does_not_serve_local_subscription_evidence() {
        let app = relay_router(DaemonState::new(Default::default(), None, None));
        for path in [
            "/v1/trail/advice?provider=codex&fuel=1",
            "/v1/trail/leases/1",
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 404, "{path}");
        }
    }

    #[tokio::test]
    async fn relay_rpc_serves_the_feature_list_but_not_the_event_log() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state.emit_event(PoolEvent::TaskRemoved {
            task_id: "t1".into(),
        });
        let app = relay_router(state);
        let (status, meta) = execute_rpc(&app, "GET", "/v2/meta", None).await;
        assert_eq!(status, 200, "{meta}");
        assert_eq!(meta["features"][0]["name"], "events");
        for path in ["/v2/events?after=0", "/v2/events/stream"] {
            assert_eq!(execute_rpc(&app, "GET", path, None).await.0, 403, "{path}");
        }
    }

    #[tokio::test]
    async fn relay_rpc_cannot_reach_local_only_configuration_or_plugins() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let app = relay_router(state);
        for (method, path) in [
            ("POST", "/v1/accounts"),
            ("POST", "/v1/accounts/import"),
            ("POST", "/v1/events/emit"),
            ("POST", "/v1/plugins/arbitrary/test"),
            ("POST", "/v1/plugins/reload"),
            ("POST", "/v1/leases/acquire"),
            ("POST", "/v1/tasks/id/attach"),
            ("POST", "/v1/tasks/id/rename"),
            ("GET", "/v1/tasks/id/approvals"),
            ("POST", "/v1/missions/checkpoint"),
            ("POST", "/v1/missions/runs/run/checkpoint"),
            ("GET", "/v1/sessions/id/inbox"),
            ("DELETE", "/v1/sessions/id/inbox"),
            ("POST", "/v1/sessions/id/inbox/message"),
            ("GET", "/v1/landings"),
            ("POST", "/v1/landings"),
            ("POST", "/v1/landings/wait"),
            ("DELETE", "/v1/landings/id"),
            ("POST", "/v1/landings/l-0123456789abcdef/wait"),
        ] {
            assert_eq!(
                execute_rpc(&app, method, path, Some(serde_json::json!({})))
                    .await
                    .0,
                403
            );
        }
    }

    #[test]
    fn an_identical_hello_can_wait_for_repair_only_within_the_refresh_window() {
        let mut refresh = HostRefresh::default();
        let now = tokio::time::Instant::now();
        let hello = r#"{"type":"host_hello"}"#;
        let ping = r#"{"type":"ping"}"#;
        let at = |s| now + Duration::from_secs(s);
        assert_eq!(refresh.frame(hello.into(), &[], now), hello);
        for i in 1..10 {
            assert_eq!(refresh.frame(hello.into(), &[], at(i * 30)), ping);
        }
        assert_eq!(refresh.frame(hello.into(), &[], at(300)), hello);
        // A delayed tick can span a full window without nine callbacks.
        assert_eq!(refresh.frame(hello.into(), &[], at(601)), hello);
        assert_eq!(refresh.frame(hello.into(), &[], at(631)), ping);
        assert_eq!(refresh.frame("changed".into(), &[], at(661)), "changed");
        refresh.invalidate();
        assert_eq!(refresh.frame("changed".into(), &[], at(691)), "changed");
    }

    #[test]
    fn preserve_the_snapshot_clock_for_hosts_without_usage_observations() {
        let mut refresh = HostRefresh::default();
        let v1: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let mut pool: vapor_proto::PoolSnapshot =
            serde_json::from_value(v1["pool_snapshot"].clone()).unwrap();
        let now = tokio::time::Instant::now();
        let hello = "payload";
        assert_eq!(refresh.frame(hello.into(), &pool.accounts, now), hello);
        assert_eq!(
            refresh.frame(hello.into(), &pool.accounts, now),
            r#"{"type":"ping"}"#
        );
        for account in &mut pool.accounts {
            if let Some(usage) = &mut account.usage {
                usage.observed_at_secs = 0;
            }
        }
        assert_eq!(refresh.frame(hello.into(), &pool.accounts, now), hello);
        for account in &mut pool.accounts {
            account.usage = None;
        }
        assert_eq!(refresh.frame(hello.into(), &pool.accounts, now), hello);
        assert_eq!(refresh.frame(hello.into(), &pool.accounts, now), hello);
    }

    #[tokio::test]
    async fn relay_sends_host_hello_forwards_pool_events_and_handles_rpc_requests() {
        relay_exchange(Launch::Content).await;
    }

    #[tokio::test]
    async fn relay_keeps_local_text_out_of_discovery_events_and_rpc_by_default() {
        relay_exchange(Launch::Status).await;
    }

    // spec[verify sync.sealed.companion-cutover]
    #[tokio::test]
    async fn a_signed_cutover_overrides_a_new_content_launch_before_the_handshake() {
        relay_exchange(Launch::AfterCutover).await;
    }

    enum Launch {
        Status,
        Content,
        AfterCutover,
    }

    async fn relay_exchange(launch: Launch) {
        let content = matches!(launch, Launch::Content);
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("src/private-project/.git")).unwrap();
        let state_path =
            (!matches!(launch, Launch::Status)).then(|| home.path().join("state.json"));
        let state = DaemonState::new(RoutingPolicy::default(), state_path, None)
            .with_home_dir(home.path().to_owned())
            .with_rex_client(std::sync::Arc::new(crate::CliRexClient::with_binary(
                home.path().join("not-installed-rex"),
            )))
            .with_host_id(HostId("mac-relay-test".to_string()));
        if !matches!(launch, Launch::Status) {
            state.sync_activity().relay_content = true;
        }
        if matches!(launch, Launch::AfterCutover) {
            cutover(&state);
        }
        let fixture: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let mut task: TaskRecord = serde_json::from_value(fixture["task_record"].clone()).unwrap();
        task.host_id = Some(state.host_id().clone());
        task.prompt = "private session prompt".into();
        task.attention = Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Question,
            message: "private session question".into(),
            since_secs: 42,
        });
        task.facets.insert(
            "example".into(),
            serde_json::json!({"value": "private facet"}),
        );
        state.hold_tasks().upsert(task.clone());
        state
            .upsert_account(AccountRecord {
                facets: Default::default(),
                id: AccountId("claude:work".to_string()),
                label: "work@example.com".to_string(),
                provider: ProviderKind::Claude,
                host_id: None,
                pinned_host: None,
                config_dir: Some("/private/provider-credentials".to_string()),
                readiness: AccountReadiness::Ready,
                usage: Some(
                    serde_json::from_value(
                        fixture["pool_snapshot"]["accounts"][0]["usage"].clone(),
                    )
                    .unwrap(),
                ),
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            })
            .await
            .unwrap();

        state.browser_fixture(true).await;
        let own = |frame: &Value| {
            let rows = frame["tasks"].as_array().unwrap();
            rows.iter()
                .find(|row| row["id"] == "task-01")
                .cloned()
                .unwrap()
        };
        let (observed_tx, mut observed_rx) = mpsc::unbounded_channel::<Value>();
        let (server_cmd_tx, server_cmd_rx) = mpsc::unbounded_channel::<String>();
        let server_cmd_rx = std::sync::Arc::new(tokio::sync::Mutex::new(Some(server_cmd_rx)));
        let (auth_tx, mut auth_rx) = mpsc::unbounded_channel::<(String, String)>();

        let mock_relay = Router::new().route(
            "/api/relay/agent/ws",
            get({
                let observed_tx = observed_tx.clone();
                let server_cmd_rx = std::sync::Arc::clone(&server_cmd_rx);
                let auth_tx = auth_tx.clone();
                move |headers: HeaderMap,
                      axum::extract::RawQuery(query): axum::extract::RawQuery,
                      ws: WebSocketUpgrade| {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let _ = auth_tx.send((auth, query.unwrap_or_default()));
                    let observed_tx = observed_tx.clone();
                    let server_cmd_rx = std::sync::Arc::clone(&server_cmd_rx);
                    async move {
                        ws.on_upgrade(move |mut socket| async move {
                            let mut cmd_rx = server_cmd_rx.lock().await.take().unwrap();
                            loop {
                                tokio::select! {
                                    incoming = socket.recv() => {
                                        match incoming {
                                            Some(Ok(AxumWsMessage::Text(txt))) => {
                                                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                                                    let _ = observed_tx.send(v);
                                                }
                                            }
                                            Some(Ok(AxumWsMessage::Close(_))) | None => break,
                                            _ => {}
                                        }
                                    }
                                    cmd = cmd_rx.recv() => {
                                        match cmd {
                                            Some(text) => {
                                                if socket.send(AxumWsMessage::Text(text.into())).await.is_err() {
                                                    break;
                                                }
                                            }
                                            None => break,
                                        }
                                    }
                                }
                            }
                        })
                    }
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_relay).await;
        });

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let cfg = RelayConfig {
            relay_url: format!("http://{addr}"),
            token: "secret-relay-token".to_string(),
            host_id: "mac-relay-test".to_string(),
            host_name: "MacBook-Test".to_string(),
        };

        let relay_state = state.clone();
        let relay_handle =
            tokio::spawn(
                async move { run_relay_session(&cfg, &relay_state, &mut shutdown_rx).await },
            );

        // 1. Verify Authorization header and query string.
        let (auth_hdr, query) = tokio::time::timeout(Duration::from_secs(2), auth_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(auth_hdr, "Bearer secret-relay-token");
        assert!(query.contains("hostId=mac-relay-test"));
        assert_eq!(query.contains("hostName=MacBook-Test"), content);
        assert!(query.contains("snapshotRefresh=1"));

        // 2. Verify host_hello frame contains enrolled account and hostId.
        let hello = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hello["type"], "host_hello");
        assert_eq!(hello["hostId"], "mac-relay-test");
        assert_eq!(hello["hostName"] == "MacBook-Test", content);
        assert!(query.contains(&format!(
            "hostName={}",
            percent_encode_query(hello["hostName"].as_str().unwrap())
        )));
        if content {
            assert_eq!(hello["projects"][0]["name"], "private-project");
        } else {
            assert_eq!(hello["projects"], serde_json::json!([]));
        }
        assert_eq!(hello["version"], VERSION);
        assert_eq!(hello["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(hello["accounts"][0]["id"], "claude:work");
        assert!(hello["accounts"][0]["config_dir"].is_null());
        assert_eq!(hello["accounts"][0]["label"] == "work@example.com", content);
        let sent: TaskRecord = serde_json::from_value(own(&hello)).unwrap();
        if content {
            assert_eq!(sent, task);
        } else {
            assert!(!hello.to_string().contains("private"));
            assert_eq!(sent.id, task.id);
            assert_eq!(sent.state, task.state);
            assert_eq!(sent.title, vapor_store::scrub::UNKNOWN_HOST_TITLE);
            assert_eq!(sent.prompt, "");
            assert_eq!(sent.cwd, "");
            assert_eq!(sent.attention.unwrap().message, "");
            assert!(sent.facets.is_empty());
        }
        // A Browser request reaches a reader that has content. A status-only
        // reader learns that the session asks for a person, and nothing else.
        let wrapper = hello["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "session-wrapper")
            .unwrap();
        let browser = &wrapper["facets"]["vapor.browser"];
        if content {
            assert_eq!(browser["request_id"], "a".repeat(64));
            assert_eq!(browser["shared"], true);
            assert_eq!(browser["primary"], true);
        } else {
            assert!(browser.is_null());
            assert!(!hello.to_string().contains(&"a".repeat(64)));
            assert_eq!(wrapper["attention"]["kind"], "question");
            assert_eq!(wrapper["attention"]["message"], "");
        }

        if !content {
            // Even the first private edit on a fresh connection is silent.
            // A removal after it marks the end of the input without a timer.
            let mut edited = task.clone();
            edited.title = "private immediately after reconnect".into();
            edited.updated_at_secs += 1;
            state
                .event_tx()
                .send(PoolEvent::TaskUpdated(edited))
                .unwrap();
            state
                .event_tx()
                .send(PoolEvent::TaskRemoved {
                    task_id: "ready".into(),
                })
                .unwrap();
            let first = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(first["event"]["task_id"], "ready", "{first}");
        }

        // The relay can discard its copy while idle. Refresh uses the same
        // projection and reveals no additional local fields.
        server_cmd_tx
            .send(r#"{"type":"request_host_hello"}"#.into())
            .unwrap();
        let resumed = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed["type"], "host_hello");
        assert_eq!(resumed["accounts"], hello["accounts"]);
        assert_eq!(resumed["hostId"], hello["hostId"]);
        assert_eq!(resumed["tasks"], hello["tasks"]);
        assert_eq!(resumed["projects"], hello["projects"]);

        // A change to text alone must not alter what the timer publishes
        // to a status-only reader, even through the frame type.
        let mut changed = task.clone();
        changed.prompt.push_str(" revised");
        state.hold_tasks().upsert(changed.clone());
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        let periodic = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if content {
            assert_eq!(periodic["type"], "host_hello");
            assert_eq!(own(&periodic)["prompt"], changed.prompt);
        } else {
            assert_eq!(periodic, serde_json::json!({"type":"ping"}));
        }
        state.hold_tasks().upsert(task.clone());

        let mut expected = own(&hello);
        expected["type"] = "task_updated".into();
        if content {
            state.emit_event(PoolEvent::TaskUpdated(task.clone()));
        } else {
            // The status-only reader holds this record from the hello, so a
            // repeat stays on the host. The next frame is the public change.
            state.emit_event(PoolEvent::TaskUpdated(task.clone()));
            let mut waiting = task.clone();
            waiting.state = vapor_proto::TaskState::Waiting;
            assert_ne!(waiting.state, task.state);
            state.hold_tasks().upsert(waiting.clone());
            state.emit_event(PoolEvent::TaskUpdated(waiting));
            expected["state"] = "waiting".into();
        }
        let live = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live["event"]["type"], "task_updated");
        assert_eq!(live["event"], expected);
        state.hold_tasks().upsert(task.clone());
        let request = serde_json::json!({
            "type": "rpc_request", "request_id": "list", "method": "GET", "path": "/v1/tasks"
        });
        server_cmd_tx.send(request.to_string()).unwrap();
        let tasks = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tasks["request_id"], "list");
        assert_eq!(tasks["status"], 200);
        assert_eq!(tasks["body"], hello["tasks"]);
        assert_eq!(state.get_task(&task.id).unwrap(), task);

        // Repair a relayed event even when the current public snapshot
        // is identical to the previous one.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        let repair = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repair, hello);

        if matches!(launch, Launch::Status) {
            // The timer discovered the change back from waiting. A reader
            // that notifies only on events needs the matching event once.
            let next = async |rx: &mut mpsc::UnboundedReceiver<Value>| {
                tokio::time::timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .unwrap()
                    .unwrap()
            };
            let repaired = next(&mut observed_rx).await;
            assert_eq!(repaired["event"]["state"], own(&repair)["state"]);

            for path in ["request", "timer", "lag"] {
                let mut new = task.clone();
                new.state = if path == "timer" {
                    task.state
                } else {
                    vapor_proto::TaskState::Waiting
                };
                new.prompt = "private while refreshing".into();
                state.hold_tasks().upsert(new.clone());
                match path {
                    "request" => server_cmd_tx
                        .send(r#"{"type":"request_host_hello"}"#.into())
                        .unwrap(),
                    "timer" => {
                        tokio::time::pause();
                        tokio::time::advance(Duration::from_secs(30)).await;
                        tokio::time::resume();
                    }
                    _ => {
                        // Fill the broadcast buffer without yielding to the receiver.
                        for _ in 0..=256 {
                            state
                                .event_tx()
                                .send(PoolEvent::TaskUpdated(task.clone()))
                                .unwrap();
                        }
                        // The current record supersedes both a removal and earlier
                        // updates in the retained tail. Do not replay stale states.
                        state
                            .event_tx()
                            .send(PoolEvent::TaskRemoved {
                                task_id: task.id.clone(),
                            })
                            .unwrap();
                        state
                            .event_tx()
                            .send(PoolEvent::TaskUpdated(new.clone()))
                            .unwrap();
                    }
                }
                let snapshot = next(&mut observed_rx).await;
                assert_eq!(snapshot["type"], "host_hello", "{path}");
                let change = next(&mut observed_rx).await;
                assert_eq!(change["event"]["type"], "task_updated", "{path}");
                assert_eq!(change["event"]["state"], own(&snapshot)["state"], "{path}");
                assert!(!change.to_string().contains("private"));
                new.updated_at_secs += 1;
                state.event_tx().send(PoolEvent::TaskUpdated(new)).unwrap();
                state
                    .event_tx()
                    .send(PoolEvent::TaskRemoved {
                        task_id: path.into(),
                    })
                    .unwrap();
                let fence = next(&mut observed_rx).await;
                assert_eq!(fence["event"]["task_id"], path, "{fence}");
            }
        } else if !content {
            let change = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(change["event"]["state"], own(&repair)["state"]);
        }

        // An edit to the session with the pending request reads as the hello
        // did, so a status-only reader gets no frame for it. The next frame
        // is the request clearing.
        let mut edited = state.get_task("session-wrapper").unwrap();
        edited.prompt.push_str(" private follow-up");
        state.hold_tasks().upsert(edited.clone());
        state.emit_event(PoolEvent::TaskUpdated(edited));
        if content {
            let follow = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(follow["event"]["id"], "session-wrapper");
            assert!(follow["event"]["facets"]["vapor.browser"].is_object());
        }
        state.emit_event(PoolEvent::TaskRemoved {
            task_id: "after-the-edit".into(),
        });
        let next = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next["event"]["task_id"], "after-the-edit");
        state.browser_fixture(false).await;
        let cleared = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleared["event"]["type"], "task_updated");
        assert_eq!(cleared["event"]["id"], "session-wrapper");
        assert!(cleared["event"]["attention"].is_null());
        assert!(cleared["event"]["facets"]["vapor.browser"].is_null());
        assert!(!cleared.to_string().contains("private follow-up") || content);

        // 3. Emit a PoolEvent and verify pool_event forwarding.
        state.emit_event(PoolEvent::TaskRemoved {
            task_id: "task-99".to_string(),
        });
        let ev_msg = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev_msg["type"], "pool_event");
        assert_eq!(ev_msg["hostId"], "mac-relay-test");
        assert_eq!(ev_msg["event"]["type"], "task_removed");
        assert_eq!(ev_msg["event"]["task_id"], "task-99");

        // spec[verify view.remote.stills-sealed] A signed-out host must not
        // contact a local browser, pass through an RPC, or echo the request.
        let fixture: Value = serde_json::from_str(include_str!(
            "../../vapor-proto/fixtures/browser-view-v1.json"
        ))
        .unwrap();
        let mut view = fixture["request"].clone();
        view["authority"]["host_id"] = hello["hostId"].clone();
        server_cmd_tx.send(view.to_string()).unwrap();
        let unavailable = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            unavailable,
            serde_json::json!({
                "type":"browser_view_reply", "request_id":view["request_id"], "envelope":null
            })
        );

        // spec[ref ui.relay.typed] A signed-out host owes the paired Fuel reader a
        // typed unavailable reply. Use the next RPC as a fence for dropped frames.
        let fuel = serde_json::json!({
            "type": "fuel_view_read",
            "request_id": "fuel-read",
            "authority": {
                "issuer": vapor_proto::session_views::PAIRED_ISSUER,
                "audience": vapor_proto::fuel_views::PAIRED_FUEL_AUDIENCE,
                "account_id": "owner", "host_id": "mac-relay-test",
                "host_device_id": "desktop", "device_id": "phone"
            },
            "request": {
                "query": "fuel.window", "host_id": "mac-relay-test",
                "grant_id": format!("f-{}", "a".repeat(32))
            }
        });
        let mut oversized = fuel.clone();
        oversized["request_id"] = serde_json::json!("oversized");
        server_cmd_tx
            .send(format!("{oversized}{}", " ".repeat(8192)))
            .unwrap();
        server_cmd_tx.send(fuel.to_string()).unwrap();

        // 4. Send rpc_request -> GET /v1/snapshot and verify rpc_response.
        let rpc_get = serde_json::json!({
            "type": "rpc_request",
            "request_id": "req-1",
            "method": "GET",
            "path": "/v1/snapshot",
            "body": null
        });
        server_cmd_tx.send(rpc_get.to_string()).unwrap();

        let fuel_reply = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fuel_reply,
            serde_json::json!({
                "type": "fuel_view_result", "request_id": "fuel-read", "series": null
            })
        );

        let rpc_resp = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rpc_resp["type"], "rpc_response");
        assert_eq!(rpc_resp["request_id"], "req-1");
        assert_eq!(rpc_resp["status"], 200);
        assert_eq!(rpc_resp["body"]["accounts"].as_array().unwrap().len(), 1);
        assert!(rpc_resp["body"]["accounts"][0]["config_dir"].is_null());
        assert_eq!(rpc_resp["body"]["accounts"], hello["accounts"]);

        // 5. Send rpc_request -> POST /v1/accounts/claude:work/hold with JSON body.
        let rpc_post = serde_json::json!({
            "type": "rpc_request",
            "request_id": "req-2",
            "method": "POST",
            "path": "/v1/accounts/claude:work/hold",
            "body": { "reason": "relay hold test" }
        });
        server_cmd_tx.send(rpc_post.to_string()).unwrap();

        // Drain messages until we see rpc_response for req-2 (an AccountUpdated pool_event may arrive first).
        let mut saw_rpc_2 = false;
        let mut saw_account_updated = false;
        for _ in 0..4 {
            let msg = tokio::time::timeout(Duration::from_secs(2), observed_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if msg["type"] == "rpc_response" && msg["request_id"] == "req-2" {
                assert_eq!(msg["status"], 200);
                assert_eq!(
                    msg["body"]["readiness"]["held"]["reason"],
                    if content { "relay hold test" } else { "" }
                );
                saw_rpc_2 = true;
            } else if msg["type"] == "pool_event" && msg["event"]["type"] == "account_updated" {
                assert!(msg["event"]["config_dir"].is_null());
                assert_eq!(
                    msg["event"]["readiness"]["held"]["reason"] == "relay hold test",
                    content
                );
                assert_eq!(msg["event"]["label"], hello["accounts"][0]["label"]);
                saw_account_updated = true;
            }
            if saw_rpc_2 && saw_account_updated {
                break;
            }
        }
        assert!(saw_rpc_2, "expected rpc_response for req-2");
        assert!(saw_account_updated, "expected account_updated pool_event");

        if content {
            // A second connection to the same store commits a signed cutover
            // while this socket is open. The next event stays on the host.
            cutover(&state);
            state.emit_event(PoolEvent::TaskUpdated(task));
        } else {
            let _ = shutdown_tx.send(true);
        }
        let outcome = tokio::time::timeout(Duration::from_secs(2), relay_handle)
            .await
            .unwrap()
            .unwrap();
        if content {
            assert!(matches!(outcome, RelaySessionOutcome::Disconnected(_)));
            assert!(observed_rx.try_recv().is_err());
        } else {
            assert_eq!(outcome, RelaySessionOutcome::Shutdown);
        }
        assert!(!state.sync_activity().relay_content);
        server_handle.abort();

        // The relay selects a host before forwarding the path and force flag.
        let (status, body) = execute_rpc(
            &relay_router(state.clone()),
            "DELETE",
            "/v1/accounts/claude%3Awork?force=true",
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["removed"], true);
        assert!(state.snapshot().await.accounts.is_empty());
    }

    // Exercise the local decision committed by the sealed journal. Signature
    // validation and the atomic write of this marker are store tests.
    fn cutover(state: &DaemonState) {
        let store = state.vapor_store().unwrap();
        assert!(store.legacy_content_allowed().unwrap());
        vapor_store::sqlite_ffi::SqliteConn::open_file(&state.database_path().unwrap())
            .unwrap()
            .execute(
                "INSERT INTO _vapor_meta(key,value) VALUES ('sync_legacy_off','1')",
                &[],
            )
            .unwrap();
        assert!(!store.legacy_content_allowed().unwrap());
    }

    // spec[verify sync.sealed.companion-cutover]
    // The worker can finish while the relay is descheduled. A second
    // connection commits a cutoff before the relay's next poll.
    #[test]
    fn cutover_during_a_worker_handoff_fences_frames_and_dispatch() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap()
            .block_on(worker_handoff());
    }

    async fn worker_handoff() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        struct Ready(tokio::sync::Notify);
        impl std::task::Wake for Ready {
            fn wake(self: Arc<Self>) {
                self.0.notify_one();
            }
        }
        for request in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let state = DaemonState::new(
                RoutingPolicy::default(),
                Some(home.path().join("state.json")),
                None,
            );
            assert!(
                state
                    .vapor_store()
                    .unwrap()
                    .legacy_content_allowed()
                    .unwrap()
            );
            state.sync_activity().relay_content = true;
            let access = Access {
                content: true,
                ..STATUS_ONLY
            };
            let mut socket = Sent::default();
            let called = Arc::new(AtomicBool::new(false));
            let handler = called.clone();
            let router = Router::new().route(
                "/v1/dispatch",
                axum::routing::post(move || {
                    handler.store(true, Ordering::SeqCst);
                    async { "ok" }
                }),
            );
            {
                // Force the first poll to park even on a fast worker.
                let (go, hold) = std::sync::mpsc::channel();
                let held = crate::blocking::run(move || hold.recv());
                let ready = Arc::new(Ready(tokio::sync::Notify::new()));
                let wake = std::task::Waker::from(ready.clone());
                let mut pending = std::pin::pin!(async {
                    if request {
                        let start = r#"{"type":"rpc_request","request_id":"start","method":"POST","path":"/v1/dispatch"}"#;
                        live_rpc(&mut socket, &state, access, &router, start).await
                    } else {
                        send_live(&mut socket, &state, access, "private".into()).await
                    }
                });
                assert!(
                    pending
                        .as_mut()
                        .poll(&mut std::task::Context::from_waker(&wake))
                        .is_pending()
                );
                go.send(()).unwrap();
                held.await.unwrap().unwrap();
                ready.0.notified().await;
                cutover(&state);
                assert!(pending.await.is_err());
            }
            assert!(socket.is_empty());
            assert!(!called.load(Ordering::SeqCst));
            assert!(!state.sync_activity().relay_content);
        }
    }

    // spec[verify sync.sealed.companion-cutover]
    /// Collects the frames a live connection would send.
    #[derive(Default)]
    struct Sent(std::collections::VecDeque<Message>);

    impl Sent {
        fn is_empty(&self) -> bool {
            self.0.is_empty()
        }

        fn pop_front(&mut self) -> Option<Message> {
            self.0.pop_front()
        }
    }

    impl Sink<Message> for Sent {
        type Error = std::convert::Infallible;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn start_send(
            mut self: std::pin::Pin<&mut Self>,
            item: Message,
        ) -> Result<(), Self::Error> {
            self.0.push_back(item);
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_signed_cutover_cancels_a_pending_content_reply_and_the_next_request() {
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(home.path().join("state.json")),
            None,
        );
        state.sync_activity().relay_content = true;
        let access = Access {
            content: true,
            ..STATUS_ONLY
        };
        let handler = state.clone();
        let router = Router::new().route(
            "/v1/projects",
            get(move || {
                let handler = handler.clone();
                async move {
                    // The cutover commits while the request is in flight.
                    // A second call would fail its precondition.
                    cutover(&handler);
                    axum::Json(serde_json::json!([{"name":"private"}]))
                }
            }),
        );
        let mut socket = Sent::default();
        let request =
            r#"{"type":"rpc_request","request_id":"get","method":"GET","path":"/v1/projects"}"#;
        for _ in 0..2 {
            assert!(
                live_rpc(&mut socket, &state, access, &router, request)
                    .await
                    .is_err()
            );
            assert!(!state.sync_activity().relay_content);
            assert!(socket.is_empty());
        }
        assert!(
            !state
                .vapor_store()
                .unwrap()
                .legacy_content_allowed()
                .unwrap()
        );
        // A new status-only connection can continue to serve discovery.
        live_rpc(&mut socket, &state, STATUS_ONLY, &router, request)
            .await
            .unwrap();
        let denied = socket.pop_front().unwrap();
        let reply: Value = serde_json::from_str(denied.to_text().unwrap()).unwrap();
        assert_eq!(reply["status"], 403);
        assert!(!reply.to_string().contains("private"));
    }

    #[tokio::test]
    async fn relay_returns_payment_required_on_http_402() {
        let mock_402 = Router::new().route(
            "/api/relay/agent/ws",
            get(|| async {
                (StatusCode::PAYMENT_REQUIRED, "subscription required").into_response()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_402).await;
        });

        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let (_tx, mut rx) = watch::channel(false);
        let cfg = RelayConfig {
            relay_url: format!("http://{addr}"),
            token: "tok".to_string(),
            host_id: "h1".to_string(),
            host_name: "h1".to_string(),
        };

        let outcome = run_relay_session(&cfg, &state, &mut rx).await;
        assert_eq!(outcome, RelaySessionOutcome::PaymentRequired);
        server_handle.abort();
    }

    async fn serve(router: Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (addr, handle)
    }

    fn test_cfg(addr: std::net::SocketAddr, token: &str) -> RelayConfig {
        RelayConfig {
            relay_url: format!("http://{addr}"),
            token: token.to_string(),
            host_id: "h1".to_string(),
            host_name: "h1".to_string(),
        }
    }

    #[tokio::test]
    async fn relay_reports_a_rejected_device_on_401_only() {
        for (status, rejected) in [
            (StatusCode::UNAUTHORIZED, true),
            (StatusCode::FORBIDDEN, false),
        ] {
            let mock = Router::new().route(
                "/api/relay/agent/ws",
                get(move || async move { (status, "refused").into_response() }),
            );
            let (addr, server_handle) = serve(mock).await;
            let state = DaemonState::new(RoutingPolicy::default(), None, None);
            let (_tx, mut rx) = watch::channel(false);
            let outcome = run_relay_session(&test_cfg(addr, "tok"), &state, &mut rx).await;
            assert_eq!(
                outcome == RelaySessionOutcome::Rejected,
                rejected,
                "{status}"
            );
            server_handle.abort();
        }
    }

    #[tokio::test]
    async fn the_agent_reports_a_rejected_token() {
        let mock = Router::new().route(
            "/api/relay/agent/ws",
            get(|| async { (StatusCode::UNAUTHORIZED, "revoked").into_response() }),
        );
        let (addr, server_handle) = serve(mock).await;
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let (tx, rx) = watch::channel(false);
        let seen = std::sync::Mutex::new(Vec::new());
        let on_rejected = |token: &str| {
            seen.lock().unwrap().push(token.to_owned());
            let _ = tx.send(true);
        };
        tokio::time::timeout(
            Duration::from_secs(10),
            run_relay_agent_with(test_cfg(addr, "tok-old"), state, rx, None, &on_rejected),
        )
        .await
        .expect("the agent stops");
        assert_eq!(*seen.lock().unwrap(), ["tok-old"]);
        server_handle.abort();
    }

    // A newer sign-in keeps live content only when cloud.json names the same
    // person before and after. Any other answer withdraws it for this launch.
    #[tokio::test]
    async fn the_agent_switches_to_the_token_of_a_newer_sign_in() {
        for (before, after, keeps_content) in [
            (Some("usr_1"), Some("usr_1"), true),
            (Some("usr_1"), Some("usr_2"), false),
            (Some("usr_1"), None, false),
            (None, Some("usr_1"), false),
            (None, None, false),
            (Some(""), Some(""), false),
            (Some("usr 1"), Some("usr 1"), false),
        ] {
            let (tx, rx) = watch::channel(false);
            let tx = std::sync::Arc::new(tx);
            let presented = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let dir = tempfile::tempdir().unwrap();
            let cloud_json = dir.path().join("cloud.json");
            let sign_in = |addr: std::net::SocketAddr, token: &str, user: Option<&str>| {
                let mut saved = serde_json::json!({
                    "relay_url": format!("http://{addr}"), "token": token, "host_id": "h1",
                });
                if let Some(user) = user {
                    saved["user_id"] = user.into();
                }
                saved.to_string()
            };
            let mock = {
                let tx = tx.clone();
                let presented = presented.clone();
                let cloud_json = cloud_json.clone();
                Router::new().route(
                    "/api/relay/agent/ws",
                    get(move |headers: axum::http::HeaderMap| {
                        let tx = tx.clone();
                        let presented = presented.clone();
                        let cloud_json = cloud_json.clone();
                        async move {
                            let auth = headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_owned();
                            presented.lock().unwrap().push(auth.clone());
                            if auth == "Bearer tok-new" {
                                let _ = tx.send(true);
                                return (StatusCode::PAYMENT_REQUIRED, "stop").into_response();
                            }
                            // The person signs in again after vapord started.
                            let addr = headers[header::HOST].to_str().unwrap().parse().unwrap();
                            std::fs::write(&cloud_json, sign_in(addr, "tok-new", after)).unwrap();
                            (StatusCode::UNAUTHORIZED, "revoked").into_response()
                        }
                    }),
                )
            };
            let (addr, server_handle) = serve(mock).await;
            std::fs::write(&cloud_json, sign_in(addr, "tok-old", before)).unwrap();
            let state = DaemonState::new(RoutingPolicy::default(), None, None);
            state.sync_activity().relay_content = true;
            let rejected = std::sync::Mutex::new(0);
            let on_rejected = |_: &str| *rejected.lock().unwrap() += 1;
            tokio::time::timeout(
                Duration::from_secs(10),
                run_relay_agent_with(
                    test_cfg(addr, "tok-old"),
                    state.clone(),
                    rx,
                    Some(cloud_json),
                    &on_rejected,
                ),
            )
            .await
            .expect("the agent stops");
            assert_eq!(*rejected.lock().unwrap(), 0);
            assert_eq!(
                state.sync_activity().relay_content,
                keeps_content,
                "{before:?} then {after:?}"
            );
            assert_eq!(
                *presented.lock().unwrap(),
                ["Bearer tok-old", "Bearer tok-new"]
            );
            server_handle.abort();
        }
    }

    #[tokio::test]
    async fn a_status_only_connection_retries_an_unreadable_decision_while_idle() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("unavailable");
        std::fs::write(&folder, b"").unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(folder.join("state.json")),
            None,
        );
        state.sync_activity().relay_content = true;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = test_cfg(listener.local_addr().unwrap(), "fixture");
        cfg.host_name = "private-name".into();
        let (_tx, mut rx) = watch::channel(false);
        let agent = tokio::spawn(async move { run_relay_session(&cfg, &state, &mut rx).await });
        let _socket = tokio::time::timeout(Duration::from_secs(2), async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let hello = ws.next().await.unwrap().unwrap();
            let text = hello.to_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(text).unwrap()["type"],
                "host_hello"
            );
            assert!(!text.contains("private-name"));
            ws
        })
        .await
        .unwrap();
        std::fs::remove_file(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        tokio::time::pause();
        tokio::time::advance(DECISION_CHECK).await;
        tokio::time::resume();
        let outcome = tokio::time::timeout(Duration::from_secs(2), agent)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(outcome, RelaySessionOutcome::Disconnected(ref reason) if reason == DECIDED)
        );
    }

    // A store that cannot answer is not a cutover. Nothing with content is
    // sent while it fails, and the launch choice is intact when it recovers.
    #[tokio::test]
    async fn an_unreadable_sharing_decision_refuses_content_without_ending_it() {
        let home = tempfile::tempdir().unwrap();
        // A file where the database folder belongs makes the open fail.
        let folder = home.path().join("private-folder");
        std::fs::write(&folder, b"").unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(folder.join("state.json")),
            None,
        );
        state.sync_activity().relay_content = true;
        let access = Access {
            content: true,
            ..STATUS_ONLY
        };
        let mut socket = Sent::default();
        for _ in 0..2 {
            assert_eq!(access.check(&state).await, Err(Refused::Unavailable));
            assert!(
                send_live(&mut socket, &state, access, "content".into())
                    .await
                    .is_err()
            );
            assert!(socket.is_empty());
            assert!(state.sync_activity().relay_content);
        }
        // A connection opens as status only and leaves the choice set, so
        // the host keeps its presence when the database moved while open.
        let cfg_for_access = RelayConfig {
            relay_url: "http://127.0.0.1:1".into(),
            token: "tok".into(),
            host_id: "studio".into(),
            host_name: "studio".into(),
        };
        let (opened, undecided) = opening_access(&cfg_for_access, &state).await;
        assert!(!opened.content && undecided);
        assert!(state.sync_activity().relay_content);
        state.sync_activity().relay_content = false;
        let (opened, undecided) = opening_access(&cfg_for_access, &state).await;
        assert!(!opened.content && !undecided);
        state.sync_activity().relay_content = true;
        // While the decision stays unread, the stand-in connection stays.
        let mut waiting = true;
        assert!(
            decided(&cfg_for_access, &state, &mut waiting)
                .await
                .is_none()
        );
        assert!(waiting);
        let (_tx, mut rx) = watch::channel(false);
        let cfg = RelayConfig {
            relay_url: "http://127.0.0.1:1".into(),
            token: "tok".into(),
            host_id: "studio".into(),
            host_name: "studio".into(),
        };
        let outcome = run_relay_session(&cfg, &state, &mut rx).await;
        let RelaySessionOutcome::Disconnected(reason) = outcome else {
            panic!("the attempt must end");
        };
        assert_ne!(reason, Refused::Unavailable.reason());
        assert!(!reason.contains("private-folder"));
        assert!(state.sync_activity().relay_content);

        std::fs::remove_file(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(access.check(&state).await, Ok(()));
        send_live(&mut socket, &state, access, "content".into())
            .await
            .unwrap();
        assert_eq!(socket.pop_front().unwrap().to_text().unwrap(), "content");
        assert!(state.sync_activity().relay_content);
        // The decision reads again, so the stand-in ends to share content.
        let mut waiting = true;
        let outcome = decided(&cfg, &state, &mut waiting).await;
        assert!(
            matches!(outcome, Some(RelaySessionOutcome::Disconnected(reason)) if reason == DECIDED)
        );
        assert!(!waiting);
        // A host that shares status only has nothing to reconnect for.
        state.sync_activity().relay_content = false;
        let mut waiting = true;
        assert!(decided(&cfg, &state, &mut waiting).await.is_none());
        assert!(!waiting);
        state.sync_activity().relay_content = true;
        // A decision that was read ends content, as before.
        cutover(&state);
        assert_eq!(access.check(&state).await, Err(Refused::Cutover));
        assert!(!state.sync_activity().relay_content);
    }

    #[test]
    fn status_only_withholds_releases_for_leases_this_reader_never_saw() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let lease: Lease =
            serde_json::from_value(fixture["pool_snapshot"]["leases"][0].clone()).unwrap();
        let release = PoolEvent::LeaseReleased {
            token: lease.token,
            session_id: lease.session_id.clone(),
        };
        let mut projection = HostRefresh::default();
        assert!(projection.repeats(&release));
        assert!(!projection.repeats(&PoolEvent::LeaseAcquired(lease.clone())));
        assert!(projection.repeats(&PoolEvent::LeaseReleased {
            token: lease.token,
            session_id: vapor_proto::SessionId("other".into()),
        }));
        assert!(!projection.repeats(&release));
        assert!(projection.repeats(&release));
    }

    // The status-only record of a session omits its prompt and headline. A
    // frame for each private edit would show when the person worked.
    #[tokio::test]
    async fn a_private_edit_sends_no_status_only_frame() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_host_id(HostId("studio".into()));
        let cfg = RelayConfig {
            relay_url: "http://127.0.0.1:1".into(),
            token: "tok".into(),
            host_id: "studio".into(),
            host_name: "studio".into(),
        };
        let fixture: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let mut task: TaskRecord = serde_json::from_value(fixture["task_record"].clone()).unwrap();
        task.host_id = Some(state.host_id().clone());
        task.state = vapor_proto::TaskState::Working;
        let mut socket = Sent::default();
        let mut projection = HostRefresh::default();
        let mut frames = async |projection: &mut HostRefresh, event: PoolEvent| {
            forward_event(&mut socket, &state, &cfg, STATUS_ONLY, projection, event)
                .await
                .unwrap();
            let mut sent = Vec::new();
            while let Some(frame) = socket.pop_front() {
                sent.push(frame.to_text().unwrap().to_owned());
            }
            sent
        };
        let updated = |task: &TaskRecord| PoolEvent::TaskUpdated(task.clone());

        // The reader holds both sessions from the hello. The second is the
        // one a private edit will move to the front of the host's own list.
        let mut other = task.clone();
        other.id = "task-02".into();
        state.hold_tasks().upsert(task.clone());
        state.hold_tasks().upsert(other.clone());
        let listed = || serde_json::to_value(STATUS_ONLY.tasks(state.list_tasks())).unwrap();
        let mut snapshots = Sent::default();
        let events = state.subscribe();
        let refresh = async |snapshot: &mut Sent, projection: &mut HostRefresh| {
            send_host_hello(snapshot, &cfg, &state, STATUS_ONLY, projection, &events)
                .await
                .unwrap();
            let frame = snapshot.pop_front().unwrap();
            serde_json::from_str::<Value>(frame.to_text().unwrap()).unwrap()
        };
        let hello = refresh(&mut snapshots, &mut projection).await;
        assert!(snapshots.is_empty());
        assert_eq!(hello["tasks"], listed());
        assert_eq!(hello["tasks"][0]["id"], "task-01");
        assert_eq!(hello["tasks"][1]["id"], "task-02");
        let shown = listed();
        // The published time is when the session started, never an edit.
        assert_eq!(shown[1]["updated_at_secs"], other.created_at_secs);
        assert_ne!(other.updated_at_secs, other.created_at_secs);

        // The first private edit is silent at any time after a hello.
        other.prompt = "first private prompt".into();
        assert!(frames(&mut projection, updated(&other)).await.is_empty());

        for (prompt, headline) in [("second private prompt", "private headline"), ("third", "")] {
            other.prompt = prompt.into();
            other.headline = headline.into();
            other.title = prompt.into();
            // Every private edit moves the edit time.
            other.updated_at_secs += 7;
            state.hold_tasks().upsert(other.clone());
            assert_eq!(state.list_tasks()[0].id, "task-02");
            assert_eq!(
                frames(&mut projection, updated(&other)).await,
                [""; 0],
                "{prompt}"
            );
            // The next refresh is a ping, and a list request answers as before:
            // neither the order nor a time moved.
            assert_eq!(
                refresh(&mut snapshots, &mut projection).await,
                serde_json::json!({"type":"ping"})
            );
            assert!(snapshots.is_empty());
            assert_eq!(listed(), shown);
        }

        task.state = vapor_proto::TaskState::Waiting;
        task.updated_at_secs += 7;
        let sent = frames(&mut projection, updated(&task)).await;
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("waiting") && !sent[0].contains("private"));
        assert!(!sent[0].contains(&task.updated_at_secs.to_string()));
        assert!(frames(&mut projection, updated(&task)).await.is_empty());

        // A hello that carries a public change first must not swallow the
        // event queued behind it. The reader notifies from events alone.
        task.state = vapor_proto::TaskState::Working;
        state.hold_tasks().upsert(task.clone());
        let hello = refresh(&mut snapshots, &mut projection).await;
        assert_eq!(hello["type"], "host_hello");
        let changed = snapshots.pop_front().unwrap();
        let event: Value = serde_json::from_str(changed.to_text().unwrap()).unwrap();
        assert_eq!(event["event"]["state"], "working");
        assert!(snapshots.is_empty());
        // Delivery does not depend on when the original event catches up.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::time::resume();
        task.updated_at_secs += 1;
        assert!(frames(&mut projection, updated(&task)).await.is_empty());
        // An edit after that hello is private again.
        task.prompt = "fourth private prompt".into();
        task.updated_at_secs += 7;
        assert!(frames(&mut projection, updated(&task)).await.is_empty());

        // A session that ended is forgotten, so its ID can be reported again.
        let removed = PoolEvent::TaskRemoved {
            task_id: task.id.clone(),
        };
        assert_eq!(frames(&mut projection, removed).await.len(), 1);
        assert!(!projection.tasks.contains_key(&task.id));
        assert_eq!(frames(&mut projection, updated(&task)).await.len(), 1);

        // A connection that shares content carries each edit.
        let content = Access {
            content: true,
            ..STATUS_ONLY
        };
        state.sync_activity().relay_content = true;
        let mut projection = HostRefresh::default();
        for prompt in ["one", "two"] {
            task.prompt = prompt.into();
            forward_event(
                &mut socket,
                &state,
                &cfg,
                content,
                &mut projection,
                updated(&task),
            )
            .await
            .unwrap();
            assert!(socket.pop_front().is_some(), "{prompt}");
        }

        // A hello's sessions are all remembered, however many there are.
        state.sync_activity().relay_content = false;
        for n in 0..REMEMBERED_TASKS + 2 {
            task.id = format!("many-{n}");
            state.hold_tasks().upsert(task.clone());
        }
        let mut projection = HostRefresh::default();
        refresh(&mut snapshots, &mut projection).await;
        assert!(snapshots.is_empty());
        for n in 0..REMEMBERED_TASKS + 2 {
            task.id = format!("many-{n}");
            task.prompt = "private".into();
            forward_event(
                &mut socket,
                &state,
                &cfg,
                STATUS_ONLY,
                &mut projection,
                updated(&task),
            )
            .await
            .unwrap();
            assert!(socket.pop_front().is_none(), "{n}");
        }

        // Refresh at the bound without evicting the opening baseline.
        let mut projection = HostRefresh::default();
        for n in 0..REMEMBERED_TASKS {
            task.id = format!("task-{n}");
            assert!(!projection.needs_snapshot());
            assert!(!projection.repeats(&updated(&task)));
        }
        assert!(projection.needs_snapshot());
        assert!(projection.repeats(&updated(&task)));
        refresh(&mut snapshots, &mut projection).await;
        assert!(!projection.needs_snapshot());
    }
}
