// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! HTTP/1.1 and WebSocket API for `vapord` over TCP or Unix domain sockets.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::http::header::AUTHORIZATION;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use vapor_core::RemoveAccountError;
pub use vapor_proto::HealthResponse;
use vapor_proto::{
    AccountId, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest, AttachTaskRequest,
    ClaimResetResponse, DismissTaskResponse, DispatchRequest, DispatchResponse, EmitEventRequest,
    FocusTaskResponse, HandoffReceipt, HostSummary, ImportAccountsResponse, Lease, LeaseToken,
    PluginInfo, PoolEvent, PoolSnapshot, ProjectInfo, RemoveAccountConflict, RemoveAccountResponse,
    TaskRecord, TaskState,
};
use vapor_providers::codex_rpc::ClaimRequester;

use crate::events_v2::HostRule;
pub use crate::state::RoutingStatus;
use crate::state::{DaemonState, DispatchError, FocusError, RemoveAccountStateError};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_HOLD_REASON: &str = "held by operator";

/// Share the typed slice decoder with the CLI. Keep duplicate fields for
/// Serde to reject and keep private payload fragments out of error replies.
pub(crate) struct PrivateJson<T>(pub T);

impl<T: serde::de::DeserializeOwned> axum::extract::FromRequest<DaemonState> for PrivateJson<T> {
    type Rejection = StatusCode;

    async fn from_request(req: Request, state: &DaemonState) -> Result<Self, StatusCode> {
        let Json(raw) = Json::<Box<serde_json::value::RawValue>>::from_request(req, state)
            .await
            .map_err(|err| err.status())?;
        serde_json::from_slice(raw.get().as_bytes())
            .map(Self)
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)
    }
}

/// Request payload for `POST /v1/leases/renew`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewLeaseRequest {
    pub token: LeaseToken,
    pub ttl_secs: u64,
}

/// Response payload for `POST /v1/leases/renew`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewLeaseResponse {
    pub renewed: bool,
}

/// Request payload for `POST /v1/leases/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseLeaseRequest {
    pub token: LeaseToken,
}

/// Response payload for `POST /v1/leases/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseLeaseResponse {
    pub released: bool,
}

/// Parses `force=true` / `force=1` from a raw URL query string.
fn parse_force_query(raw: Option<&str>) -> bool {
    let Some(query) = raw else {
        return false;
    };
    query.split('&').any(|pair| {
        let Some((key, value)) = pair.split_once('=') else {
            return false;
        };
        key == "force" && matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes")
    })
}

/// Requires the local person and refuses requests originating in a wrapped session.
pub(crate) fn local_person_refusal(
    state: &DaemonState,
    guard: &crate::events_v2::Guard,
    headers: &axum::http::HeaderMap,
    peer: Option<Peer>,
) -> Option<axum::response::Response> {
    use axum::response::IntoResponse;
    match guard.authenticated_writer(headers) {
        Ok(crate::tokens::Writer::Person) => {}
        Ok(_) => return Some(StatusCode::FORBIDDEN.into_response()),
        Err((status, _)) => return Some(status.into_response()),
    }
    crate::connections::not_from_a_session(state, peer)
        .err()
        .map(IntoResponse::into_response)
}

/// Builds the v1 HTTP and WebSocket router without a configured server bearer token.
pub fn router(state: DaemonState) -> Router {
    router_with_auth(state, None)
}

pub(crate) fn relay_router(state: DaemonState) -> Router {
    scoped_router(state, None, false, HostRule::Relay)
}

/// Builds the `axum::Router` exposing all `vapord` v1 HTTP and WebSocket endpoints,
/// optionally requiring `Authorization: Bearer <token>` on all `/v1/*` routes except
/// `/v1/health` and `/healthz`.
pub fn router_with_auth(state: DaemonState, auth_token: Option<String>) -> Router {
    scoped_router(state, auth_token, true, HostRule::Socket)
}

/// The `Host` rule for a TCP listener: a loopback listener's port, or none for a
/// listener on another interface, which always requires `--auth-token`.
fn tcp_rule(addr: std::net::SocketAddr) -> HostRule {
    if addr.ip().is_loopback() {
        HostRule::Loopback(addr.port())
    } else {
        HostRule::Remote
    }
}

fn scoped_router(
    state: DaemonState,
    auth_token: Option<String>,
    local: bool,
    rule: HostRule,
) -> Router {
    let public = Router::new()
        .route("/v1/health", get(health))
        .route("/healthz", get(health));

    let snapshot_route = if local {
        get(local_snapshot)
    } else {
        get(snapshot)
    };
    let forum_posts = if rule == HostRule::Remote {
        Router::new()
    } else {
        crate::workspace_http::person_dispatch_actions(state.clone(), rule, auth_token.clone())
            .merge(crate::events_v2::guarded_read(
                crate::workspace_http::forum_post_reader(),
                state.clone(),
                rule,
                auth_token.clone(),
            ))
    };
    let mut protected = Router::new()
        .route("/v1/snapshot", snapshot_route.clone())
        .route("/v1/pool/snapshot", snapshot_route)
        .route("/v1/pool/horizon", get(pool_horizon))
        .route("/v1/accounts", post(upsert_account))
        .route("/v1/accounts/new", post(add_harness))
        .route("/v1/accounts/health", get(account_health_report))
        .route("/v1/harnesses/health", get(account_health_report))
        .route("/v1/harnesses/resets", get(harness_quota_history))
        .route("/v1/accounts/import", post(import_accounts))
        .route("/v1/accounts/{id}", delete(remove_account))
        .route("/v1/accounts/{id}/health", post(record_account_health))
        .route("/v1/accounts/{id}/hold", post(hold_account))
        .route("/v1/accounts/{id}/unhold", post(unhold_account))
        .route("/v1/accounts/{id}/claim-reset", post(claim_reset))
        .route(
            "/v1/leases/acquire",
            post(acquire_lease).layer(axum::Extension(LeaseCaller(local))),
        )
        .route("/v1/leases/renew", post(renew_lease))
        .route("/v1/leases/release", post(release_lease))
        .route("/v1/handoffs", post(commit_handoff))
        .route(
            "/v1/probe",
            if local {
                post(local_probe_usage)
            } else {
                post(probe_usage)
            },
        )
        .route("/v1/plugins", get(list_plugins))
        .route("/v1/plugins/reload", post(reload_plugins))
        .route("/v1/plugins/{name}/test", post(test_plugin))
        .route("/v1/routing", get(routing_status))
        .route(
            "/v1/dispatch",
            post(dispatch_http)
                .layer::<_, std::convert::Infallible>(axum::Extension((
                    rule,
                    crate::events_v2::Guard::new(state.clone(), rule, auth_token.clone()),
                )))
                .layer(axum::extract::DefaultBodyLimit::max(
                    // Each decoded ASCII byte can be written as a six-byte JSON
                    // escape. Allow space for the other DispatchRequest fields.
                    6 * vapor_core::dispatch::MAX_WRITING_BYTES + 64 * 1024,
                )),
        )
        .merge(crate::routing_preview::routes())
        .merge(crate::missions::routes(local))
        .merge(crate::workspace_http::routes())
        .merge(forum_posts)
        .merge(crate::registry::routes())
        .route("/v1/tasks", get(list_tasks))
        .route("/v1/tasks/{id}", get(get_task).delete(dismiss_task))
        .route(
            "/v1/tasks/{id}/attach",
            post(attach_task).layer(axum::Extension(rule)),
        )
        .route("/v1/tasks/{id}/approvals", get(task_approvals))
        .route("/v1/sessions/adopt", post(adopt_session))
        .route("/v1/tasks/{id}/focus", post(focus_task))
        .route(
            "/v1/tasks/{id}/focus-confirmed",
            post(focus_confirmed).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/v1/tasks/{id}/close", post(close_task))
        .route("/v1/tasks/{id}/archive", post(archive_selected))
        .route("/v1/tasks/{id}/resume", post(resume_task))
        .route("/v1/tasks/{id}/stop", post(stop_task))
        .route("/v1/projects", get(list_projects))
        .route("/v1/hosts", get(list_hosts))
        .route("/v1/events/emit", post(emit_event))
        .route("/v1/events", get(events_ws))
        .nest(
            "/v2",
            crate::events_v2::routes(state.clone(), rule, auth_token.clone()),
        );

    if local {
        protected = protected
            .merge(crate::events_v2::guarded_read(
                crate::prompt_history::routes()
                    .merge(crate::routing_preview::review_routes())
                    .merge(crate::state::rex_panes::routes())
                    .merge(crate::panel::routes())
                    .merge(crate::forum_quotes::routes(state.clone()))
                    .merge(crate::forum_claims::routes(state.clone())),
                state.clone(),
                rule,
                auth_token.clone(),
            ))
            .route(
                "/v1/routing/launch/{id}",
                get(crate::routing_preview::launch_orders),
            )
            // Older hosts must reject a pane-only request, not treat it as
            // a request to select any surviving tab.
            .route("/v1/tasks/{id}/focus-pane", post(focus_pane))
            .route("/v1/tasks/{id}/launch-failed", post(task_launch_failed))
            .route("/v1/sessions/recover-rex", post(recover_rex))
            .route("/v1/accounts/{id}/renew-sign-in", post(renew_sign_in))
            .route("/v1/accounts/{id}/activate", post(activate_account_slot))
            .route("/v1/trail/advice", get(trail_advice))
            .route("/v1/trail/leases/{token}", get(trail_lease_binding))
            .route(
                "/v1/sessions/{id}/inbox",
                get(crate::inbox::claim).delete(crate::inbox::reset),
            )
            .route(
                "/v1/sessions/{id}/inbox/{message}",
                post(crate::inbox::settle),
            )
            // Native approval hooks, courteous session messaging, PR shepherding,
            // and landings sit behind the local page guard.
            .merge(crate::events_v2::guarded(
                crate::approvals::hook_routes(),
                state.clone(),
                rule,
                auth_token.clone(),
            ))
            .merge(crate::events_v2::guarded(
                crate::inbox::messaging_routes(),
                state.clone(),
                rule,
                auth_token.clone(),
            ))
            .merge(crate::events_v2::guarded(
                crate::shepherd::routes(),
                state.clone(),
                rule,
                auth_token.clone(),
            ))
            .merge(crate::events_v2::guarded(
                crate::landing::routes(),
                state.clone(),
                rule,
                auth_token.clone(),
            ));
    }
    // These two exact local routes authenticate a restricted view reader themselves.
    // Never put the broad configured host bearer onto a restricted client.
    let public = if matches!(rule, HostRule::Socket | HostRule::Loopback(_)) {
        public.merge(crate::session_views::readers(rule).with_state(state.clone()))
    } else {
        public
    };
    let mut protected = protected
        .with_state(state)
        .layer(middleware::from_fn(refuse_view_reader))
        .layer(middleware::from_fn_with_state(rule, refuse_pages));

    if let Some(token) = auth_token.filter(|t| !t.trim().is_empty()) {
        let expected = Arc::new(token);
        protected = protected.layer(middleware::from_fn_with_state(
            expected,
            require_bearer_auth,
        ));
    }

    public.merge(protected)
}

async fn list_hosts(State(state): State<DaemonState>) -> Json<Vec<HostSummary>> {
    let active_tasks =
        state.count_tasks(|task| !matches!(task.state, TaskState::Exited | TaskState::Idle));
    Json(vec![HostSummary {
        host_id: state.host_id().clone(),
        name: crate::state::local_hostname(),
        online: true,
        last_seen_secs: DaemonState::now_secs(),
        project_count: state.list_projects().await.len() as u32,
        active_tasks: active_tasks as u32,
    }])
}

/// Every route here answers programs, never a page in a browser, as `/v2` does. The port in
/// `Host` may differ from the listener's, because an SSH tunnel has its own.
async fn refuse_pages(State(rule): State<HostRule>, req: Request, next: Next) -> Response {
    let rule = match rule {
        HostRule::Loopback(_) => HostRule::Socket,
        rule => rule,
    };
    match crate::events_v2::check_transport_headers(rule, req.headers()) {
        Ok(()) => next.run(req).await,
        Err((status, error)) => {
            (status, Json(serde_json::json!({ "error": error }))).into_response()
        }
    }
}

/// A token issued for the Sessions view is accepted only on its exact query transports.
/// Other local clients retain the existing authentication policy of each legacy route.
async fn refuse_view_reader(req: Request, next: Next) -> Response {
    if req.headers().get_all(AUTHORIZATION).iter().any(|v| {
        v.to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .is_some_and(|v| {
                vapor_proto::session_views::reader_credential(v)
                    || vapor_proto::fuel_views::fuel_credential(v)
            })
    }) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

async fn require_bearer_auth(
    State(expected): State<Arc<String>>,
    req: Request,
    next: Next,
) -> Response {
    let authorized = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|presented| constant_time_eq(presented.as_bytes(), expected.as_bytes()));

    if authorized {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response()
    }
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(unix)]
mod listener;
#[cfg(unix)]
use listener::ApiListener;
#[cfg(not(unix))]
use tokio::net::TcpListener as ApiListener;

#[cfg(unix)]
use ApiListener::Tcp as tcp_listener;
#[cfg(not(unix))]
use std::convert::identity as tcp_listener;

/// What the daemon knows of the other end of a request's connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Peer {
    /// A TCP connection: the daemon's address and the client's.
    Tcp {
        server: std::net::SocketAddr,
        client: std::net::SocketAddr,
    },
    /// The process on the other end of a Unix socket.
    Process(u32),
    /// Not known.
    Unknown,
}

// Where the API listener is a plain TCP listener, the accepted stream gives both
// addresses. A caller is then attributed to the process that owns the client end.
impl
    axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::TcpListener>>
    for Peer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        match stream.io().local_addr() {
            Ok(server) => Self::Tcp {
                server,
                client: *stream.remote_addr(),
            },
            Err(_) => Self::Unknown,
        }
    }
}

// One HTTP/1 and WebSocket server serves both transports. The signal is boxed only
// at startup, so the TCP and Unix callers also share the graceful-shutdown machinery.
// When the signal fires, open `/v2` page waits and streams end too, so graceful
// shutdown never waits on a reader.
async fn serve_listener(
    listener: ApiListener,
    router: Router,
    state: DaemonState,
    shutdown: Pin<Box<dyn Future<Output = ()> + Send>>,
) -> io::Result<()> {
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<Peer>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        state.event_log().close();
    })
    .await
}

/// Serves `vapord` over a bound TCP listener.
pub async fn serve_tcp(listener: tokio::net::TcpListener, state: DaemonState) -> io::Result<()> {
    let addr = listener.local_addr()?;
    let local = addr.ip().is_loopback();
    axum::serve(
        tcp_listener(listener),
        scoped_router(state, None, local, tcp_rule(addr))
            .into_make_service_with_connect_info::<Peer>(),
    )
    .await
}

/// Serves `vapord` over a bound TCP listener with graceful shutdown.
pub async fn serve_tcp_with_shutdown<F>(
    listener: tokio::net::TcpListener,
    state: DaemonState,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_tcp_with_auth_and_shutdown(listener, state, None, shutdown).await
}

/// Serves `vapord` over a bound TCP listener with optional Bearer auth and graceful shutdown.
pub async fn serve_tcp_with_auth_and_shutdown<F>(
    listener: tokio::net::TcpListener,
    state: DaemonState,
    auth_token: Option<String>,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let addr = listener.local_addr()?;
    let local = addr.ip().is_loopback();
    serve_listener(
        tcp_listener(listener),
        scoped_router(state.clone(), auth_token, local, tcp_rule(addr)),
        state,
        Box::pin(shutdown),
    )
    .await
}

/// Serves `vapord` over a bound Unix domain socket listener.
#[cfg(unix)]
pub async fn serve_unix(listener: tokio::net::UnixListener, state: DaemonState) -> io::Result<()> {
    axum::serve(
        ApiListener::Unix(listener),
        router(state).into_make_service_with_connect_info::<Peer>(),
    )
    .await
}

/// Serves `vapord` over a bound Unix domain socket listener with graceful shutdown.
#[cfg(unix)]
pub async fn serve_unix_with_shutdown<F>(
    listener: tokio::net::UnixListener,
    state: DaemonState,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_unix_with_auth_and_shutdown(listener, state, None, shutdown).await
}

/// Serves `vapord` over a bound Unix domain socket listener with optional Bearer auth and graceful shutdown.
#[cfg(unix)]
pub async fn serve_unix_with_auth_and_shutdown<F>(
    listener: tokio::net::UnixListener,
    state: DaemonState,
    auth_token: Option<String>,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_listener(
        ApiListener::Unix(listener),
        router_with_auth(state.clone(), auth_token),
        state,
        Box::pin(shutdown),
    )
    .await
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: VERSION.to_string(),
    })
}

/// Also anchors the lease to its first verified payer. Only a current, verified binding
/// for a live local lease can be anchored, and the relay does not serve this route.
async fn trail_lease_binding(
    State(state): State<DaemonState>,
    Path(token): Path<u64>,
) -> Result<Json<vapor_proto::TrailLeaseBinding>, StatusCode> {
    state
        .trail_lease_binding(LeaseToken(token))
        .await
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
struct TrailQuestion {
    model: Option<String>,
    provider: vapor_proto::ProviderKind,
    fuel: f64,
}

async fn trail_advice(
    State(state): State<DaemonState>,
    axum::extract::Query(q): axum::extract::Query<TrailQuestion>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if !q.fuel.is_finite()
        || q.fuel <= 0.0
        || q.model
            .as_ref()
            .is_some_and(|m| !vapor_providers::trail::model_id(m))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(
        state
            .trail_advice(q.provider, q.fuel, q.model.as_deref())
            .await,
    ))
}

async fn snapshot(State(state): State<DaemonState>) -> Json<PoolSnapshot> {
    Json(state.snapshot().await)
}

async fn local_snapshot(State(state): State<DaemonState>) -> Json<PoolSnapshot> {
    Json(state.local_snapshot().await)
}

async fn upsert_account(
    State(state): State<DaemonState>,
    Json(account): Json<AccountRecord>,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    state
        .upsert_account(account)
        .await
        .map(Json)
        .map_err(internal_error)
}

// Older hosts must reject this operation rather than update the original ID.
async fn add_harness(
    State(state): State<DaemonState>,
    PrivateJson(account): PrivateJson<AccountRecord>,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    state
        .save_account(account, true)
        .await
        .map(Json)
        .map_err(internal_error)
}

async fn import_accounts(
    State(state): State<DaemonState>,
) -> Result<Json<ImportAccountsResponse>, (StatusCode, String)> {
    state
        .import_local_accounts()
        .await
        .map(Json)
        .map_err(internal_error)
}

/// Direct clients and relays may name the installation in the query or
/// the body. Validate both before allowing a harness mutation.
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountCommand {
    #[serde(default, alias = "hostId", deserialize_with = "provided")]
    host_id: Option<String>,
    #[serde(default, deserialize_with = "provided")]
    reason: Option<Option<String>>,
    #[serde(default, deserialize_with = "provided")]
    until_secs: Option<Option<u64>>,
}

// The outer Option tracks key presence. A hold accepts null for its optional
// fields. Other commands must omit them. A host, if supplied, must be a string.
fn provided<'de, T: serde::Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl axum::extract::FromRequest<DaemonState> for AccountCommand {
    type Rejection = StatusCode;

    async fn from_request(req: Request, state: &DaemonState) -> Result<Self, StatusCode> {
        let remove = req.method() == axum::http::Method::DELETE;
        let claim = !remove && req.uri().path().ends_with("/claim-reset");
        let hold = !remove && req.uri().path().ends_with("/hold");
        // A vector preserves repeated keys, including percent-encoded aliases.
        let pairs = axum::extract::Query::<Vec<(String, String)>>::try_from_uri(req.uri())
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let bytes = axum::body::to_bytes(req.into_body(), 8192)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        let mut command: Self = match bytes.trim_ascii().first() {
            None => Self::default(),
            Some(b'{') => serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?,
            _ => return Err(StatusCode::BAD_REQUEST),
        };
        if !hold && (command.reason.is_some() || command.until_secs.is_some()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mut saw_force = false;
        for (key, value) in pairs.0 {
            match key.as_str() {
                "host_id" | "hostId" if command.host_id.is_none() => command.host_id = Some(value),
                // Keep force parsing and requester identity in their respective handlers.
                "force" if remove && !saw_force => saw_force = true,
                "by" | "session" if claim => {}
                _ => return Err(StatusCode::BAD_REQUEST),
            }
        }
        if let Some(host) = &command.host_id {
            if !vapor_providers::host_identity::valid_id(host) {
                return Err(StatusCode::BAD_REQUEST);
            }
            if *host != state.host_id().0 {
                return Err(StatusCode::PRECONDITION_FAILED);
            }
        }
        Ok(command)
    }
}

async fn hold_account(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    command: AccountCommand,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    let reason = command
        .reason
        .flatten()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| DEFAULT_HOLD_REASON.to_string());
    let until = command.until_secs.flatten();

    match state
        .hold_account_until(&AccountId(id.clone()), reason, until)
        .await
        .map_err(internal_error)?
    {
        Some(acc) => Ok(Json(acc)),
        None => Err((StatusCode::NOT_FOUND, format!("harness '{id}' not found"))),
    }
}

async fn unhold_account(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    _command: AccountCommand,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    match state
        .unhold_account(&AccountId(id.clone()))
        .await
        .map_err(internal_error)?
    {
        Some(acc) => Ok(Json(acc)),
        None => Err((StatusCode::NOT_FOUND, format!("harness '{id}' not found"))),
    }
}

async fn remove_account(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    RawQuery(raw_query): RawQuery,
    _command: AccountCommand,
) -> Response {
    let force = parse_force_query(raw_query.as_deref());
    match state.remove_account(&AccountId(id.clone()), force).await {
        Ok(revoked_leases) => (
            StatusCode::OK,
            Json(RemoveAccountResponse {
                removed: true,
                revoked_leases,
            }),
        )
            .into_response(),
        Err(RemoveAccountStateError::Ledger(RemoveAccountError::NotFound)) => {
            (StatusCode::NOT_FOUND, format!("harness '{id}' not found")).into_response()
        }
        Err(RemoveAccountStateError::Ledger(RemoveAccountError::ActiveSessions(n))) => (
            StatusCode::CONFLICT,
            Json(RemoveAccountConflict {
                error: "account has active sessions".to_string(),
                active_sessions: n,
            }),
        )
            .into_response(),
        Err(RemoveAccountStateError::Io(err)) => internal_error(err).into_response(),
    }
}

#[derive(Clone, Copy)]
struct LeaseCaller(bool);

async fn acquire_lease(
    State(state): State<DaemonState>,
    axum::Extension(LeaseCaller(local)): axum::Extension<LeaseCaller>,
    Json(req): Json<AcquireLeaseRequest>,
) -> Result<Json<Option<Lease>>, (StatusCode, String)> {
    state
        .acquire_from(req, local)
        .await
        .map(Json)
        .map_err(internal_error)
}

async fn renew_lease(
    State(state): State<DaemonState>,
    Json(req): Json<RenewLeaseRequest>,
) -> Result<Json<RenewLeaseResponse>, (StatusCode, String)> {
    let renewed = state
        .renew_lease(req.token, req.ttl_secs)
        .await
        .map_err(internal_error)?;
    Ok(Json(RenewLeaseResponse { renewed }))
}

async fn release_lease(
    State(state): State<DaemonState>,
    Json(req): Json<ReleaseLeaseRequest>,
) -> Result<Json<ReleaseLeaseResponse>, (StatusCode, String)> {
    let released = state
        .release_lease(req.token)
        .await
        .map_err(internal_error)?;
    Ok(Json(ReleaseLeaseResponse { released }))
}

async fn commit_handoff(
    State(state): State<DaemonState>,
    Json(receipt): Json<HandoffReceipt>,
) -> Json<HandoffReceipt> {
    state.commit_handoff(receipt.clone());
    Json(receipt)
}

async fn probe_usage(
    State(state): State<DaemonState>,
) -> Result<Json<PoolSnapshot>, (StatusCode, String)> {
    crate::probe::invalidate_negative_claude_reset_caches();
    state
        .probe_local_usage_shared(crate::state::PROBE_REPLY_WAIT)
        .await
        .map_err(internal_error)?;
    Ok(Json(state.snapshot().await))
}

async fn local_probe_usage(
    State(state): State<DaemonState>,
) -> Result<Json<PoolSnapshot>, (StatusCode, String)> {
    crate::probe::invalidate_negative_claude_reset_caches();
    state
        .probe_local_usage_shared(crate::state::PROBE_REPLY_WAIT)
        .await
        .map_err(internal_error)?;
    Ok(Json(state.local_snapshot().await))
}

/// Who asked for a claim. A person's own command says so (`?by=person`); any other
/// request, an older client's included, is unattended, which redeems at most one credit
/// per limit window.
#[derive(Debug, Default, serde::Deserialize)]
struct ClaimResetQuery {
    by: Option<String>,
    /// The session a claim was asked from, if any.
    session: Option<String>,
}

/// Who a claim is from, read the stricter way: a person's only when the request says
/// `by=person` and nothing in it names a session (a `session` in the query, or a wrapper
/// or session token this daemon issued). Anything else is unattended.
///
/// This guards against a faulty or repeated automatic claim. It does not authenticate a
/// person: any program running as the user can ask for a claim, as it always could.
fn claim_requester(by: Option<&str>, names_a_session: bool) -> ClaimRequester {
    if by == Some("person") && !names_a_session {
        ClaimRequester::Person
    } else {
        ClaimRequester::Unattended
    }
}

/// Whether a request names a session: a `session` in its query, or a wrapper or session
/// token this daemon issued.
fn names_a_session(
    state: &DaemonState,
    query: &ClaimResetQuery,
    headers: &axum::http::HeaderMap,
) -> bool {
    query.session.is_some()
        || headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .and_then(|token| state.tokens().resolve(token.trim()))
            .is_some_and(|writer| writer != crate::tokens::Writer::Person)
}

async fn claim_reset(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<ClaimResetQuery>,
    headers: axum::http::HeaderMap,
    _command: AccountCommand,
) -> Result<Json<ClaimResetResponse>, (StatusCode, String)> {
    let requester = claim_requester(
        query.by.as_deref(),
        names_a_session(&state, &query, &headers),
    );
    let response = state
        .claim_reset(&AccountId(id), requester)
        .await
        .map_err(internal_error)?;
    if requester == ClaimRequester::Person {
        crate::events_v2::record_reset_claimed_by_person(&state, &response);
    }
    Ok(Json(response))
}

/// The renewal belongs to the daemon: it finishes, and cleans up its tab and login,
/// even when the client stops waiting.
async fn renew_sign_in(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<vapor_proto::RenewSignInResponse>, (StatusCode, String)> {
    crate::spawn_background(async move { state.renew_claude_sign_in(&AccountId(id)).await })
        .await
        .map_err(|e| internal_error(io::Error::other(e)))?
        .map(Json)
        .map_err(internal_error)
}

#[derive(Debug, Default, Deserialize)]
struct ProviderFilterQuery {
    provider: Option<vapor_proto::ProviderKind>,
}

async fn account_health_report(
    State(state): State<DaemonState>,
    axum::extract::Query(query): axum::extract::Query<ProviderFilterQuery>,
) -> Json<vapor_proto::HealthComparisonReport> {
    Json(state.health_comparison_report(query.provider).await)
}

#[derive(Debug, Default, Deserialize)]
struct QuotaHistoryQuery {
    harness: Option<String>,
    since_secs: Option<u64>,
}

/// The quota history of every harness, or of `harness`, from `since_secs` on (30
/// days back by default).
async fn harness_quota_history(
    State(state): State<DaemonState>,
    axum::extract::Query(query): axum::extract::Query<QuotaHistoryQuery>,
) -> Result<Json<vapor_proto::HarnessQuotaHistory>, (StatusCode, String)> {
    let since = query
        .since_secs
        .unwrap_or_else(|| DaemonState::now_secs().saturating_sub(30 * 24 * 60 * 60));
    let harness = query.harness.map(AccountId);
    crate::blocking::run(move || state.quota_history(harness.as_ref(), since))
        .await
        .map_err(|e| internal_error(io::Error::other(e)))?
        .map(Json)
        .map_err(internal_error)
}

async fn pool_horizon(
    State(state): State<DaemonState>,
    axum::extract::Query(query): axum::extract::Query<ProviderFilterQuery>,
) -> Json<vapor_proto::PoolFuelHorizon> {
    Json(state.pool_fuel_horizon(query.provider).await)
}

async fn record_account_health(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Json(req): Json<vapor_proto::RecordHealthSignalRequest>,
) -> Result<Json<vapor_proto::HarnessHealthSummary>, (StatusCode, String)> {
    match state
        .record_harness_health_signal(&AccountId(id), req)
        .await
        .map_err(internal_error)?
    {
        Some(summary) => Ok(Json(summary)),
        None => Err((StatusCode::NOT_FOUND, "harness not found".into())),
    }
}

async fn activate_account_slot(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<vapor_proto::SwitchSlotResponse>, (StatusCode, String)> {
    crate::spawn_background(async move { state.switch_exclusive_slot(&AccountId(id), true).await })
        .await
        .map_err(|e| internal_error(io::Error::other(e)))?
        .map(Json)
        .map_err(internal_error)
}

async fn list_plugins(State(state): State<DaemonState>) -> Json<Vec<PluginInfo>> {
    Json(state.list_plugins())
}

async fn reload_plugins(State(state): State<DaemonState>) -> Json<Vec<PluginInfo>> {
    let plugins = crate::blocking::run(move || state.reload_plugins())
        .await
        .unwrap_or_default();
    Json(plugins)
}

async fn routing_status(State(state): State<DaemonState>) -> Json<RoutingStatus> {
    Json(state.routing_status())
}

async fn test_plugin(
    State(state): State<DaemonState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .test_plugin(&name)
        .await
        .map(|output| Json(serde_json::json!({ "output": output })))
        .map_err(|err| {
            let status = if err.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, err)
        })
}

async fn emit_event(
    State(state): State<DaemonState>,
    Json(req): Json<EmitEventRequest>,
) -> StatusCode {
    // Any local program can call this released route, so the log marks what arrives
    // here as legacy, and the session record change it causes directly keeps that mark.
    // spec[impl event.trust.legacy]
    state.emit_event_as(
        req.event,
        vapor_events::Origin {
            trust: vapor_events::Trust::Legacy,
            cause: None,
            depth: 0,
        },
    );
    StatusCode::NO_CONTENT
}

async fn dispatch_http(
    state: State<DaemonState>,
    axum::Extension((rule, guard)): axum::Extension<(HostRule, Arc<crate::events_v2::Guard>)>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<Peer>>>,
    headers: axum::http::HeaderMap,
    query: RawQuery,
    PrivateJson(req): PrivateJson<DispatchRequest>,
) -> Result<Json<DispatchResponse>, (StatusCode, String)> {
    // Legacy dispatch is also used by automation. A marker alone is never authority.
    let mut person = false;
    if crate::writing_links::attributed(
        &state.0,
        req.host_id.as_ref(),
        query.0.as_deref(),
        &headers,
    ) && crate::events_v2::check_page_headers(rule, &axum::http::Method::POST, &headers).is_ok()
    {
        person = match rule {
            HostRule::Relay => true,
            HostRule::Socket | HostRule::Loopback(_) => {
                let caller = state.0.clone();
                matches!(
                    crate::blocking::run(move || local_person_refusal(
                        &caller,
                        &guard,
                        &headers,
                        peer.map(|p| p.0.0)
                    )
                    .is_none())
                    .await,
                    Ok(true)
                )
            }
            HostRule::Remote => false,
        }
    }
    dispatch_task(state, query, req, person).await
}

async fn dispatch_task(
    State(state): State<DaemonState>,
    RawQuery(query): RawQuery,
    req: DispatchRequest,
    person: bool,
) -> Result<Json<DispatchResponse>, (StatusCode, String)> {
    if req.prompt.len() > vapor_core::dispatch::MAX_WRITING_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "The prompt exceeds 1 MiB.".into(),
        ));
    }
    vapor_core::dispatch::check_direct_prompt(&req.prompt)
        .map_err(|msg| (StatusCode::UNPROCESSABLE_ENTITY, msg))?;
    // The launch belongs to the daemon, not the request. Run inside the request, it ends
    // where it stands when a client stops waiting part way (the apps give a dispatch 60
    // seconds): after the session record was written and before its pane opened, or the
    // other way round.
    crate::spawn_background(async move {
        let writing = crate::writing_links::prompt(&state, &req.prompt, person).await;
        let result = if let Some(panel) = query.as_deref().and_then(|q| q.strip_prefix("beside=")) {
            let panel = panel.strip_suffix("&prompt_author=person").unwrap_or(panel);
            if !vapor_core::dispatch::panel::valid_block(panel) {
                return Err(DispatchError::BadRequest("Invalid Rex pane ID.".into()));
            }
            state.dispatch_beside(req, panel).await
        } else {
            state.dispatch_task(req).await
        };
        let response = result?;
        if let Some(writing) = writing {
            writing.confirm(&state, &response.task).await;
        }
        Ok(state.presented_dispatch(response))
    })
    .await
    .map_err(|err| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the dispatch stopped before it finished: {err}"),
        )
    })?
    .map(Json)
    .map_err(|err| match err {
        DispatchError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
        DispatchError::Failed(msg) => (StatusCode::BAD_GATEWAY, msg),
    })
}

async fn list_tasks(State(state): State<DaemonState>) -> Json<Vec<TaskRecord>> {
    Json(state.presented_tasks())
}

async fn get_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    task_reply(&state, &id, state.get_task(&id))
}

// Clients apply a control reply like a task event. A command such as Stop
// can leave the task and its Browser request unchanged, with no later event.
fn task_reply(
    state: &DaemonState,
    id: &str,
    task: Option<TaskRecord>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let mut task =
        task.ok_or_else(|| (StatusCode::NOT_FOUND, format!("session '{id}' not found")))?;
    state.present_browser(&mut task);
    Ok(Json(task))
}

/// The approval requests of a session, by its record id or its wrapper's session id.
async fn task_approvals(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    match state.session_approvals(&id) {
        Some(approvals) => Ok(Json(serde_json::json!({ "approvals": approvals }))),
        None => Err((StatusCode::NOT_FOUND, format!("session '{id}' not found"))),
    }
}

fn registration_error(err: io::Error) -> (StatusCode, String) {
    if err.kind() == io::ErrorKind::WouldBlock {
        (StatusCode::CONFLICT, err.to_string())
    } else {
        internal_error(err)
    }
}

async fn attach_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    axum::Extension(rule): axum::Extension<HostRule>,
    peer: crate::prompt_history::Origin,
    PrivateJson(req): PrivateJson<AttachTaskRequest>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    if matches!(rule, HostRule::Remote | HostRule::Relay)
        && req.host_id.as_ref() == Some(state.host_id())
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Register the wrapper on its own host.".into(),
        ));
    }
    let task = state
        .attach_task(&id, req)
        .await
        .map_err(registration_error)?;
    if let Some(task) = &task {
        crate::prompt_history::registration(&state, task, peer).await;
    }
    task_reply(&state, &id, task)
}

async fn task_launch_failed(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    state.task_launch_failed(id).await.map_err(internal_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn recover_rex(
    State(state): State<DaemonState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<Peer>,
    PrivateJson(request): PrivateJson<vapor_providers::rex_recovery::Claim>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let owns = match peer {
        Peer::Process(pid) => pid == request.pid,
        Peer::Tcp { client, server } => {
            vapor_os::peer::owns_loopback_connection(request.pid, client, server)
        }
        Peer::Unknown => false,
    };
    if !owns {
        return Err((
            StatusCode::FORBIDDEN,
            "Only the local wrapper can restore this session.".into(),
        ));
    }
    state
        .claim_rex_restore(request)
        .await
        .map(Json)
        .map_err(registration_error)
}

async fn adopt_session(
    State(state): State<DaemonState>,
    peer: crate::prompt_history::Origin,
    PrivateJson(req): PrivateJson<AdoptSessionRequest>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let mut task = state.adopt_session(req).await.map_err(registration_error)?;
    crate::prompt_history::registration(&state, &task, peer).await;
    state.present_browser(&mut task);
    Ok(Json(task))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FocusTarget {
    block: String,
    wrapper: Option<String>,
}

async fn focus_pane(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    axum::extract::Query(target): axum::extract::Query<FocusTarget>,
) -> Result<Json<FocusTaskResponse>, (StatusCode, String)> {
    focus_selected(state, id, Some((&target.block, target.wrapper.as_deref()))).await
}

async fn focus_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<FocusTaskResponse>, (StatusCode, String)> {
    focus_selected(state, id, None).await
}

// A distinct path makes older hosts fail closed. The ordinary focus
// action intentionally allows selecting a tab when a pane is gone.
async fn focus_confirmed(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Json(receipt): Json<crate::state::ConfirmedFocus>,
) -> Result<Json<FocusTaskResponse>, (StatusCode, &'static str)> {
    match state.focus_confirmed(&id, receipt).await {
        Ok(response) => Ok(Json(response)),
        Err(FocusError::Superseded) => {
            Err((StatusCode::CONFLICT, "A later focus request took priority."))
        }
        Err(FocusError::Changed) => Err((
            StatusCode::PRECONDITION_FAILED,
            "The selected chat changed.",
        )),
        Err(FocusError::Failed(_)) => {
            Err((StatusCode::BAD_GATEWAY, "Could not show this chat in Rex."))
        }
    }
}

async fn focus_selected(
    state: DaemonState,
    id: String,
    expected: Option<(&str, Option<&str>)>,
) -> Result<Json<FocusTaskResponse>, (StatusCode, String)> {
    match state.focus_selected(&id, expected).await {
        Ok(Some(resp)) => Ok(Json(resp)),
        Ok(None) => Err((StatusCode::NOT_FOUND, format!("session '{id}' not found"))),
        // Nothing failed: Rex shows the session a later request asked for.
        Err(err @ (FocusError::Superseded | FocusError::Changed)) => {
            Err((StatusCode::CONFLICT, err.to_string()))
        }
        Err(FocusError::Failed(msg)) => Err((StatusCode::BAD_GATEWAY, msg)),
    }
}

async fn resume_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<vapor_proto::ResumeTaskResponse>, (StatusCode, String)> {
    // The daemon owns a launch once it starts. Closing the request must not
    // discard the files the wrapper needs while Rex is opening the pane.
    let task_id = id.clone();
    let owner = state.clone();
    match crate::spawn_background(async move { owner.resume_task(&task_id).await })
        .await
        .map_err(|err| internal_error(io::Error::other(err)))?
    {
        Ok(Some(mut task)) => {
            state.present_browser(&mut task);
            Ok(Json(vapor_proto::ResumeTaskResponse { task }))
        }
        Ok(None) if vapor_proto::is_conversation_id(&id) => Err((
            StatusCode::NOT_FOUND,
            format!(
                "no session or Claude conversation '{id}' was found: Vapor looked in the \
                 profile of every Claude harness and in ~/.claude"
            ),
        )),
        Ok(None) => Err((StatusCode::NOT_FOUND, format!("session '{id}' not found"))),
        Err(DispatchError::BadRequest(msg)) => Err((StatusCode::CONFLICT, msg)),
        Err(DispatchError::Failed(msg)) => Err((StatusCode::BAD_GATEWAY, msg)),
    }
}

fn task_control_error(err: crate::state::TaskControlError) -> (StatusCode, String) {
    use crate::state::TaskControlError;
    match err {
        TaskControlError::Conflict(msg) => (StatusCode::CONFLICT, msg),
        TaskControlError::Rex(msg) => (StatusCode::BAD_GATEWAY, msg),
        TaskControlError::Store(err) => internal_error(err),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
struct CloseTaskQuery {
    /// When the task last changed as the client saw it; a changed task is refused.
    #[serde(default)]
    updated_at: Option<u64>,
}

async fn close_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<CloseTaskQuery>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let task = state
        .close_task(&id, query.updated_at)
        .await
        .map_err(task_control_error)?;
    task_reply(&state, &id, task)
}

async fn archive_selected(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Json(selected): Json<crate::state::archive::Selection>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    match state
        .archive_selected(&id, selected)
        .await
        .map_err(task_control_error)?
    {
        Some(outcome) => Ok(Json(serde_json::json!({"outcome":outcome}))),
        None => Err((StatusCode::NOT_FOUND, format!("session '{id}' not found"))),
    }
}

async fn stop_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let task = state.stop_task(&id).await.map_err(task_control_error)?;
    task_reply(&state, &id, task)
}

async fn dismiss_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<DismissTaskResponse>, (StatusCode, String)> {
    let dismissed = state.dismiss_task(&id).await.map_err(internal_error)?;
    if dismissed {
        Ok(Json(DismissTaskResponse { dismissed: true }))
    } else {
        Err((StatusCode::NOT_FOUND, format!("session '{id}' not found")))
    }
}

async fn list_projects(State(state): State<DaemonState>) -> Json<Vec<ProjectInfo>> {
    Json(state.list_projects().await)
}

async fn events_ws(ws: WebSocketUpgrade, State(state): State<DaemonState>) -> Response {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
        .into_response()
}

async fn handle_ws(mut socket: WebSocket, state: DaemonState) {
    // Subscribe before taking the snapshot so no event between snapshot and stream is dropped.
    let mut rx = state.subscribe();

    let initial = PoolEvent::Snapshot(state.snapshot().await);
    if send_event(&mut socket, &initial).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(mut event) => {
                        state.populate_event_facets(&mut event).await;
                        if send_event(&mut socket, &event).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        let resync = PoolEvent::Snapshot(state.snapshot().await);
                        if send_event(&mut socket, &resync).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn send_event(socket: &mut WebSocket, event: &PoolEvent) -> Result<(), ()> {
    let payload = serde_json::to_string(event).map_err(|_| ())?;
    socket
        .send(Message::Text(payload.into()))
        .await
        .map_err(|_| ())
}

fn internal_error(err: io::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Regression: only the newer routes turned pages away.
    #[tokio::test]
    async fn no_route_answers_a_page() {
        use axum::body::Body;
        use tower::ServiceExt;

        async fn status(rule: HostRule, line: &str, headers: &[(&str, &str)]) -> StatusCode {
            let state = DaemonState::new(Default::default(), None, None);
            let (method, path) = line.split_once(' ').unwrap();
            let mut request = Request::builder().method(method).uri(path);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let request = request.body(Body::empty()).unwrap();
            let app = scoped_router(state, None, rule != HostRule::Relay, rule);
            app.oneshot(request).await.unwrap().status()
        }

        let here = HostRule::Loopback(7845);
        let page: [&[(&str, &str)]; 6] = [
            &[
                ("host", "127.0.0.1:7845"),
                ("origin", "https://page.example"),
            ],
            &[("host", "127.0.0.1:7845"), ("origin", "null")],
            &[("host", "127.0.0.1:7845"), ("sec-fetch-site", "cross-site")],
            &[("host", "page.example:7845")],
            &[("host", "127.0.0.1.page.example:7845")],
            &[
                ("host", "page.example:7845"),
                ("origin", "http://page.example:7845"),
            ],
        ];
        for line in [
            "GET /v1/snapshot",
            "GET /v1/events",
            "GET /v1/tasks",
            "POST /v1/tasks/none/stop",
            "POST /v1/tasks/none/close",
            "POST /v1/accounts/none/hold",
            "DELETE /v1/accounts/none",
            "POST /v1/dispatch",
        ] {
            for headers in page {
                let got = status(here, line, headers).await;
                assert_eq!(got, StatusCode::FORBIDDEN, "{line} {headers:?}");
            }
        }

        // Programs still get an answer: directly, through a tunnel, over the socket, and
        // from the relay agent in this process.
        for host in [
            "127.0.0.1:7845",
            "localhost:7845",
            "[::1]:7845",
            "127.0.0.2:7845",
            "127.0.0.1:17845",
        ] {
            let got = status(here, "GET /v1/snapshot", &[("host", host)]).await;
            assert_eq!(got, StatusCode::OK, "{host}");
        }
        for rule in [HostRule::Socket, HostRule::Relay] {
            assert_eq!(status(rule, "GET /v1/snapshot", &[]).await, StatusCode::OK);
        }
    }

    // spec[verify harness.identity.not-fungible]
    #[tokio::test]
    async fn concurrent_adds_with_the_same_slug_preserve_both_harnesses() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let app = router(state.clone());
        let add = |label: &str| {
            let body = serde_json::json!({
                "id":"codex:dev-example", "label":label, "provider":"codex", "readiness":"ready",
                "active_sessions":0, "active_frontier_sessions":0, "supports_images":true
            });
            app.clone().oneshot(
                Request::post("/v1/accounts/new")
                    .header("authorization", "Bearer person")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
        };
        let (a, b) = tokio::join!(add("dev@example.org"), add("dev@example.net"));
        assert_eq!(a.unwrap().status(), StatusCode::OK);
        assert_eq!(b.unwrap().status(), StatusCode::OK);
        let mut rows = state.snapshot().await.accounts;
        rows.sort_by_key(|row| row.id.clone());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id.0, "codex:dev-example");
        assert_eq!(rows[1].id.0, "codex:dev-example-2");
        assert_ne!(rows[0].label, rows[1].label);
    }

    #[tokio::test]
    async fn remote_listener_does_not_offer_forum_post_reads_or_starts() {
        use tower::ServiceExt;
        let app = scoped_router(
            DaemonState::new(Default::default(), None, None),
            Some("fixture".into()),
            false,
            HostRule::Remote,
        );
        for (method, path) in [
            ("GET", "/v1/forum/posts/old"),
            ("POST", "/v1/forum/posts/old/dispatch"),
            ("POST", "/v1/panel/forum"),
        ] {
            let req = axum::http::Request::builder()
                .uri(path)
                .method(method)
                .header("authorization", "Bearer fixture")
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap();
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[test]
    fn only_a_claim_that_says_a_person_asked_and_names_no_session_is_a_persons() {
        // An older client sends no `by`: its claims count as unattended.
        assert_eq!(claim_requester(None, false), ClaimRequester::Unattended);
        assert_eq!(claim_requester(Some(""), false), ClaimRequester::Unattended);
        assert_eq!(
            claim_requester(Some("session"), false),
            ClaimRequester::Unattended
        );
        assert_eq!(
            claim_requester(Some("Person"), false),
            ClaimRequester::Unattended
        );
        assert_eq!(
            claim_requester(Some("person"), false),
            ClaimRequester::Person
        );
        // Anything that names a session wins over the mark.
        assert_eq!(
            claim_requester(Some("person"), true),
            ClaimRequester::Unattended
        );
    }
    use crate::rex_client::{RexClient, RexSpawnResult};
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;
    use vapor_core::{RexSessionInfo, RoutingPolicy, SplitDirection};
    use vapor_proto::ProviderKind;

    /// A Rex that lists its sessions only once the test lets it, and says what it opened.
    struct GatedRex {
        listing: Mutex<Sender<()>>,
        answer: Mutex<Receiver<()>>,
        opened: Mutex<Sender<String>>,
        block: Result<Option<&'static str>, &'static str>,
        list_error: Option<&'static str>,
    }

    impl RexClient for GatedRex {
        fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
            let _ = self.listing.lock().unwrap().send(());
            let _ = self.answer.lock().unwrap().recv();
            match self.list_error {
                Some(e) => Err(e.to_owned()),
                None => Ok(Vec::new()),
            }
        }
        fn create_session(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            task_id: &str,
            _: ProviderKind,
        ) -> Result<RexSpawnResult, String> {
            let _ = self.opened.lock().unwrap().send(task_id.to_string());
            Ok(RexSpawnResult {
                session_id: "session:1".into(),
                window_id: Some("window:1".into()),
                block_id: self.block?.map(String::from),
            })
        }
        fn create_window(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: ProviderKind,
        ) -> Result<RexSpawnResult, String> {
            Err("this test opens one session".into())
        }
        fn split_block(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: SplitDirection,
            _: &str,
            _: &str,
            _: &str,
            _: ProviderKind,
        ) -> Result<RexSpawnResult, String> {
            Err("this test opens one session".into())
        }
        fn focus_block(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<FocusTaskResponse, String> {
            Err("this test focuses nothing".into())
        }

        fn send_key(&self, _: &str, block: &str, key: &str) -> Result<(), String> {
            assert_eq!((block, key), ("block:1", "escape"));
            Ok(())
        }
    }

    // spec[verify notification.count.same-everywhere+3]
    #[tokio::test]
    async fn stopping_a_turn_preserves_the_browser_request_on_the_open_session() {
        let state =
            DaemonState::new(Default::default(), None, None).with_rex_client(Arc::new(GatedRex {
                listing: Mutex::new(channel().0),
                answer: Mutex::new(channel().1),
                opened: Mutex::new(channel().0),
                block: Ok(Some("block:1")),
                list_error: None,
            }));
        state.browser_fixture(true).await;
        let id = "session-wrapper";
        let mut task = state.get_task(id).unwrap();
        task.rex_block = Some("block:1".into());
        task.state = TaskState::Working;
        state.hold_tasks().upsert(task.clone());

        let app = relay_router(state.clone());
        let (status, list) = crate::relay::execute_rpc(&app, "GET", "/v1/tasks", None).await;
        assert_eq!(status, 200);
        assert_eq!(list[0]["facets"]["vapor.browser"]["kind"], "handoff");
        // Stop sends Escape. The page is waiting on the same person, so the
        // next poll has no change to publish to a client applying this reply.
        let (status, reply) =
            crate::relay::execute_rpc(&app, "POST", &format!("/v1/tasks/{id}/stop"), None).await;
        assert_eq!(status, 200);
        assert_eq!(reply, list[0]);
        assert_eq!(state.get_task(id), Some(task));
        assert_eq!(state.vapor_store().unwrap().needs_you_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn rejected_session_and_mission_bodies_keep_their_text_private() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let app = router(state.clone()).layer(axum::Extension(axum::extract::ConnectInfo(
            Peer::Process(std::process::id()),
        )));
        for path in [
            "/v1/dispatch",
            "/v1/tasks/a/attach",
            "/v1/sessions/adopt",
            "/v1/sessions/recover-rex",
            "/v1/history/session-summaries",
            "/v1/history/plan",
            "/v1/history/apply",
            "/v1/history/forget",
            "/v1/history/summary-grants",
            "/v1/history/auto-summaries",
            "/v1/history/auto-summaries/selection",
            "/v1/routing/review",
            "/v1/missions/commands",
            "/v1/missions/runs/a/checkpoint",
            "/v1/missions/runs/a/context",
            "/v1/missions/runs/a/question",
            "/v1/missions/runs/a/capacity",
            "/v1/missions/runs/a/forum-claim",
            "/v1/missions/runs/a/forum-claim-show",
            "/v1/forum/claims",
            "/v1/forum/claims/read",
            "/v1/fuel-pools/commands",
            "/v2/missions",
            "/v2/missions/a/commands",
        ] {
            let request = Request::post(path)
                .header("authorization", "Bearer person")
                .header("content-type", "application/json")
                .body(Body::from(r#""private text""#))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path}"
            );
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains("private text"),
                "{path}"
            );
        }
        assert!(state.list_tasks().is_empty());
    }

    #[tokio::test]
    async fn dispatch_reads_the_encoded_envelope_but_refuses_an_unlaunchable_prompt_before_recording()
     {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(dir.path().join("state.json")),
            None,
        );
        let app = router(state.clone());
        // A valid 1 MiB plain-text prompt encoded as Unicode escapes is over Axum's
        // normal 2 MiB JSON limit. The endpoint must diagnose its actual decoded size.
        for (len, status, part) in [
            (1 << 20, 422, "direct launch"),
            ((1 << 20) + 1, 413, "1 MiB"),
        ] {
            let body = format!(r#"{{"prompt":"{}"}}"#, r"\u005c".repeat(len));
            let response = app
                .clone()
                .oneshot(
                    Request::post("/v1/dispatch")
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert!(std::str::from_utf8(&body).unwrap().contains(part));
            assert!(state.list_tasks().is_empty());
        }
    }

    async fn send_routed(
        app: Router,
        body: &serde_json::Value,
        token: &str,
    ) -> (u16, serde_json::Value) {
        send_dispatch(app, "/v2/dispatch", body, token).await
    }

    async fn send_dispatch(
        app: Router,
        path: &str,
        body: &serde_json::Value,
        token: &str,
    ) -> (u16, serde_json::Value) {
        use axum::body::{Body, to_bytes};
        use tower::ServiceExt;
        let response = app
            .oneshot(
                axum::http::Request::post(path)
                    .header("content-type", "application/json")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = to_bytes(response.into_body(), 32_768).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    proptest::proptest! {
        #[test]
        fn a_named_launch_never_decodes_as_an_unpinned_request(
            name in proptest::prop_oneof![".{0,64}", "claude|codex|antigravity|agy|Codex"],
            host in proptest::prop_oneof![".{0,32}", "[ \t]{0,4}"],
            keyed: bool,
            automatic: bool,
            ultra: bool,
        ) {
            use vapor_proto::dispatch::RoutedDispatchRequest;
            let mut body = serde_json::json!({
                "prompt":"test", "provider":name, "host_id":host,
                "route":{"choice":if automatic { "auto" } else { "astra" }, "ultra":ultra}
            });
            if keyed {
                body["receipt"] = serde_json::json!({"id":"0123456789abcdef0123456789abcdef","action":"check"});
            }
            let parsed = serde_json::from_value::<RoutedDispatchRequest>(body);
            let valid = matches!(name.as_str(), "claude" | "codex" | "antigravity")
                && keyed && !host.trim().is_empty() && automatic && !ultra;
            proptest::prop_assert_eq!(parsed.is_ok(), valid);
            if let Ok(request) = parsed {
                proptest::prop_assert_eq!(request.provider.unwrap().as_str(), name);
                let encoded = serde_json::to_vec(&request).unwrap();
                proptest::prop_assert_eq!(serde_json::from_slice::<RoutedDispatchRequest>(&encoded).unwrap(),request);
            }
        }

        #[test]
        fn local_dispatch_keys_round_trip_exactly_or_fail(
            text in proptest::prop_oneof![".{0,70}", "[0-9a-f]{32}", "[0-9A-Fa-f]{30,34}"],
            raw in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512)
        ) {
            use vapor_proto::dispatch::{DispatchRequestId, DispatchReceipt};
            let key = DispatchRequestId::try_from(text.clone());
            let canonical = text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
            proptest::prop_assert_eq!(key.is_ok(), canonical);
            if let Ok(key) = key {
                let encoded = serde_json::to_vec(&key).unwrap();
                proptest::prop_assert_eq!(serde_json::from_slice::<DispatchRequestId>(&encoded).unwrap(),key);
            }
            if let Ok(receipt) = serde_json::from_slice::<DispatchReceipt>(&raw) {
                let encoded = serde_json::to_vec(&receipt).unwrap();
                proptest::prop_assert_eq!(serde_json::from_slice::<DispatchReceipt>(&encoded).unwrap(),receipt);
            }
        }
    }

    mod writing;

    async fn observe_legacy_dispatch(
        block: Result<Option<&'static str>, &'static str>,
    ) -> (
        tempfile::TempDir,
        DaemonState,
        vapor_store::local_health::Development,
        String,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (listing, _) = channel();
        let (_, answer) = channel();
        let (opened, openings) = channel();
        let state = DaemonState::new(
            Default::default(),
            Some(dir.path().join("state.json")),
            None,
        )
        .with_home_dir(dir.path().to_owned())
        .with_rex_client(Arc::new(GatedRex {
            listing: Mutex::new(listing),
            answer: Mutex::new(answer),
            opened: Mutex::new(opened),
            block,
            list_error: None,
        }));
        state.skip_auto_name_for_test();
        let local = vapor_store::local_health::Development::in_state(dir.path());
        local.configure(true).unwrap();
        state.local_health(Some(local.clone()));
        let (status, _) = send_dispatch(
            router_with_auth(state.clone(), Some("fixture".into())),
            "/v1/dispatch",
            &serde_json::json!({"prompt":"test launch","provider":"codex"}),
            "fixture",
        )
        .await;
        assert_eq!(status, if block.is_err() { 502 } else { 200 });
        let id = openings.try_recv().unwrap();
        assert!(openings.try_recv().is_err());
        (dir, state, local, id)
    }

    fn local_wrapper(state: &DaemonState) -> vapor_proto::AttachTaskRequest {
        vapor_proto::AttachTaskRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: vapor_proto::SessionId("local-wrapper".into()),
            account_id: vapor_proto::AccountId("codex:fixture".into()),
            rex_block: Some("block:1".into()),
        }
    }

    // spec[verify notification.count.same-everywhere+3]
    #[tokio::test]
    async fn registering_the_same_wrapper_and_repeating_dispatch_leave_the_browser_request_visible()
    {
        let state = DaemonState::new(Default::default(), None, None);
        state.browser_fixture(true).await;
        let id = "session-wrapper";
        let mut wrapper = local_wrapper(&state);
        wrapper.session_id = vapor_proto::SessionId("wrapper".into());
        let Json(attached) = attach_task(
            State(state.clone()),
            Path(id.into()),
            axum::Extension(HostRule::Socket),
            None,
            PrivateJson(wrapper.clone()),
        )
        .await
        .unwrap();
        let Json(adopted) = adopt_session(
            State(state.clone()),
            None,
            PrivateJson(AdoptSessionRequest {
                pid: wrapper.pid,
                host_id: wrapper.host_id,
                session_id: wrapper.session_id,
                account_id: wrapper.account_id,
                provider: ProviderKind::Codex,
                cwd: "/w".into(),
                rex_block: wrapper.rex_block,
                rex_session: None,
                native_session_id: None,
            }),
        )
        .await
        .unwrap();
        let task = state.get_task(id).unwrap();
        assert!(!task.facets.contains_key("vapor.browser"));
        let repeated = state.presented_dispatch(DispatchResponse { task });
        for reply in [attached, adopted, repeated.task] {
            assert_eq!(reply.facets["vapor.browser"]["kind"], "handoff");
            assert!(reply.attention.is_some());
        }
        assert_eq!(state.vapor_store().unwrap().needs_you_count().unwrap(), 1);
    }

    // spec[verify health.delivery.outcomes]
    #[tokio::test]
    async fn legacy_dispatch_health_needs_a_local_wrapper_for_attachment() {
        let (_dir, state, local, id) = observe_legacy_dispatch(Ok(Some("block:1"))).await;
        let attach = local_wrapper(&state);
        for (host, pid, session) in [
            (
                Some(vapor_proto::HostId("other".into())),
                attach.pid,
                "peer",
            ),
            (None, attach.pid, "unknown"),
            (attach.host_id.clone(), 0, "missing-pid"),
            (attach.host_id.clone(), attach.pid, ""),
        ] {
            let mut unverified = attach.clone();
            unverified.host_id = host;
            unverified.pid = pid;
            unverified.session_id = vapor_proto::SessionId(session.into());
            // Legacy registration remains available. It cannot prove local delivery.
            state.attach_task(&id, unverified).await.unwrap().unwrap();
            let d = local.report(Default::default()).unwrap().current.dispatches;
            assert_eq!((d.unconfirmed, d.attached), (1, 0), "{session:?}");
        }
        state.attach_task(&id, attach).await.unwrap().unwrap();
        let d = local.report(Default::default()).unwrap().current.dispatches;
        assert_eq!((d.unconfirmed, d.attached, d.pane_ms.count), (0, 1, 1));
    }

    // spec[verify health.delivery.outcomes]
    #[tokio::test]
    async fn legacy_dispatch_health_distinguishes_missing_ack_from_launch_failure() {
        let (_dir, state, local, id) =
            observe_legacy_dispatch(Err("Rex did not answer in time")).await;
        let d = local.report(Default::default()).unwrap().current.dispatches;
        assert_eq!((d.unconfirmed, d.failed), (1, 0));
        state
            .attach_task(&id, local_wrapper(&state))
            .await
            .unwrap()
            .unwrap();
        let d = local.report(Default::default()).unwrap().current.dispatches;
        assert_eq!((d.unconfirmed, d.failed, d.attached), (0, 0, 1));
        let (_dir, _, local, _) = observe_legacy_dispatch(Err("failed to run rex")).await;
        let d = local.report(Default::default()).unwrap().current.dispatches;
        assert_eq!((d.unconfirmed, d.failed), (0, 1));
    }

    // spec[verify health.sample.evidence]
    #[tokio::test]
    async fn legacy_dispatch_health_omits_pane_time_without_a_confirmed_block() {
        let (_dir, state, local, id) = observe_legacy_dispatch(Ok(None)).await;
        state
            .attach_task(&id, local_wrapper(&state))
            .await
            .unwrap()
            .unwrap();
        let d = local.report(Default::default()).unwrap().current.dispatches;
        assert_eq!((d.attached, d.pane_ms.count), (1, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_dispatch_receipts_never_repeat_a_rex_launch() {
        use serde_json::json;
        for (lose_ack, list_error, provider) in [
            (false, None, Some("antigravity")),
            (true, None, Some("codex")),
            (false, None, Some("claude")),
            (false, None, None),
            (true, None, None),
            (false, Some("no Rex server is running"), None),
            (false, Some("Rex did not answer in time"), None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (listing, listings) = channel();
            let (_, answer) = channel();
            let (opened, openings) = channel();
            let state = DaemonState::new(
                Default::default(),
                Some(dir.path().join("state.json")),
                None,
            )
            .with_home_dir(dir.path().to_owned())
            .with_rex_client(Arc::new(GatedRex {
                listing: Mutex::new(listing),
                answer: Mutex::new(answer),
                opened: Mutex::new(opened),
                block: if lose_ack {
                    Err("Rex did not return a receipt")
                } else {
                    Ok(Some("block:1"))
                },
                list_error,
            }));
            state.skip_auto_name_for_test();
            let app = router_with_auth(state.clone(), Some("fixture".into()));
            let mut body = json!({
                "prompt":"a private test prompt",
                "host_id":state.host_id(),
                "route":{"choice":"auto","ultra":false},
                "receipt":{"id":"0123456789abcdef0123456789abcdef","action":"start"}
            });
            if let Some(provider) = provider {
                body["provider"] = json!(provider);
                let mut unkeyed = body.clone();
                unkeyed.as_object_mut().unwrap().remove("receipt");
                assert_eq!(send_routed(app.clone(), &unkeyed, "fixture").await.0, 422);
                let positional = json!([
                    body["prompt"],
                    null,
                    null,
                    body["host_id"],
                    body["route"],
                    body["receipt"],
                    provider
                ]);
                assert_eq!(
                    send_routed(app.clone(), &positional, "fixture").await.0,
                    422
                );
                for (field, value) in [
                    ("provider", json!(null)),
                    ("provider", json!({"codex":null})),
                    ("receipt", json!([body["receipt"]["id"], "start"])),
                    (
                        "receipt",
                        json!({"id":body["receipt"]["id"],"action":{"start":null}}),
                    ),
                    ("route", json!(["auto", false])),
                    ("route", json!({"choice":{"auto":null},"ultra":false})),
                    ("provider", json!("other")),
                    ("route", json!({"choice":"astra","ultra":false})),
                    ("route", json!({"choice":"auto","ultra":true})),
                ] {
                    let mut bad = body.clone();
                    bad[field] = value;
                    assert_eq!(send_routed(app.clone(), &bad, "fixture").await.0, 422);
                }
            }
            let mut check = body.clone();
            check["receipt"]["action"] = json!("check");
            assert_eq!(send_routed(app.clone(), &body, "wrong").await.0, 401);
            let mut untargeted = body.clone();
            untargeted.as_object_mut().unwrap().remove("host_id");
            assert_eq!(
                send_routed(app.clone(), &untargeted, "fixture").await.0,
                422
            );
            // A receipt check aimed at the old route must not become a new
            // unkeyed launch. Reject even a partial or null envelope before Rex.
            for legacy in [
                check.clone(),
                body.clone(),
                json!({"prompt":"Review the guide", "receipt":check["receipt"]}),
                json!({"prompt":"Review the guide", "receipt":null}),
                json!({"prompt":"Review the guide", "route":body["route"]}),
                json!({"prompt":"Review the guide", "capture":{"kind":"text","data":"YWJj"}}),
            ] {
                let (status, _) =
                    send_dispatch(app.clone(), "/v1/dispatch", &legacy, "fixture").await;
                assert!(
                    listings.try_recv().is_err(),
                    "listed Rex for a routed request ({status})"
                );
                assert!(openings.try_recv().is_err());
                assert!(state.list_tasks().is_empty());
                assert_eq!(status, 422);
            }
            let relay = relay_router(state.clone());
            for message in [&body, &check] {
                assert_eq!(send_routed(relay.clone(), message, "fixture").await.0, 422);
                // A receipt cannot silently become a fresh paired dispatch.
                // Even with no upload slots, reject it before file import.
                let slots = state.file_upload_slots();
                let _all = slots
                    .try_acquire_many(slots.available_permits() as u32)
                    .unwrap();
                let mut mixed = message.clone();
                mixed["capture"] = json!({"kind":"text","data":"YWJj"});
                for route in [&app, &relay] {
                    assert_eq!(send_routed(route.clone(), &mixed, "fixture").await.0, 422);
                }
            }
            assert!(state.list_tasks().is_empty());
            assert!(listings.try_recv().is_err());
            assert_eq!(send_routed(app.clone(), &check, "fixture").await.0, 502);
            assert!(openings.try_recv().is_err());
            if list_error == Some("Rex did not answer in time") {
                assert_eq!(send_routed(app.clone(), &body, "fixture").await.0, 422);
                assert!(openings.try_recv().is_err());
                assert!(state.list_tasks().is_empty());
                continue;
            }
            // spec[verify health.sample.evidence]
            let local = vapor_store::local_health::Development::in_state(dir.path());
            if lose_ack {
                local.configure(true).unwrap();
                state.local_health(Some(local.clone()));
            }
            let (first, second) = tokio::join!(
                send_routed(app.clone(), &body, "fixture"),
                send_routed(app.clone(), &body, "fixture"),
            );
            if lose_ack {
                let window = local.report(Default::default()).unwrap().current;
                assert_eq!(
                    window.dispatches.unconfirmed,
                    1,
                    "provider={provider:?} statuses=({},{}) observations={} failed={} attached={} rejected={}",
                    first.0,
                    second.0,
                    window.observations,
                    window.dispatches.failed,
                    window.dispatches.attached,
                    window.dispatches.rejected,
                );
                assert_eq!(window.observations, 1, "replay counted as a new attempt");
            }
            let id = openings.try_recv().expect("Rex opened one pane");
            if let Some(provider) = provider {
                let tasks = state.list_tasks();
                assert_eq!(tasks.len(), 1);
                assert_eq!(tasks[0].provider.as_str(), provider);
                assert_eq!(tasks[0].facets["vapor.initial_provider"], true);
            }
            // spec[ref writing.send.once-per-request]
            for original in [&body, &check] {
                let mut different = original.clone();
                if provider.is_some() {
                    different.as_object_mut().unwrap().remove("provider");
                } else {
                    different["provider"] = json!("codex");
                }
                assert_eq!(send_routed(app.clone(), &different, "fixture").await.0, 422);
            }
            for (request, reply) in [
                (&body, first),
                (&body, second),
                (&check, send_routed(app.clone(), &check, "fixture").await),
            ] {
                if lose_ack {
                    assert_eq!(reply.0, 502);
                    assert!(!reply.1.to_string().contains("private test"));
                } else {
                    assert_eq!(reply.0, 200, "{reply:?}");
                    assert_eq!(reply.1["receipt"], request["receipt"]);
                    assert_eq!(reply.1["task"]["id"], id);
                    assert_eq!(reply.1["task"]["rex_block"], "block:1");
                }
            }
            for (field, changed) in [
                ("host_id", json!("other")),
                ("prompt", json!("another")),
                ("project", json!("other")),
                ("cwd", json!("/")),
                ("route", json!({"choice":"terra","ultra":false})),
            ] {
                let mut altered = body.clone();
                altered[field] = changed;
                let reply = send_routed(app.clone(), &altered, "fixture").await;
                assert_eq!(reply.0, 422, "{field}: {reply:?}");
                assert!(!reply.1.to_string().contains("private test"));
            }
            if lose_ack {
                let attach = vapor_proto::AttachTaskRequest {
                    native_session_id: None,
                    pid: std::process::id(),
                    host_id: Some(state.host_id().clone()),
                    session_id: vapor_proto::SessionId("late".into()),
                    account_id: vapor_proto::AccountId("codex:fixture".into()),
                    rex_block: Some("block:late".into()),
                };
                for (host_id, pid) in [
                    (Some(vapor_proto::HostId("other".into())), attach.pid),
                    (None, attach.pid),
                    (attach.host_id.clone(), 0),
                ] {
                    let mut foreign = attach.clone();
                    foreign.host_id = host_id;
                    foreign.pid = pid;
                    assert!(state.attach_task(&id, foreign).await.unwrap().is_none());
                    assert_eq!(send_routed(app.clone(), &check, "fixture").await.0, 502);
                }
                let remote = scoped_router(state.clone(), None, false, HostRule::Remote);
                let (status, _) = send_dispatch(
                    remote,
                    &format!("/v1/tasks/{id}/attach"),
                    &serde_json::to_value(&attach).unwrap(),
                    "fixture",
                )
                .await;
                assert_eq!(status, 403);
                assert_eq!(send_routed(app.clone(), &check, "fixture").await.0, 502);
                state.attach_task(&id, attach).await.unwrap().unwrap();
                let (status, reply) = send_routed(app.clone(), &check, "fixture").await;
                assert_eq!(status, 200);
                assert_eq!(reply["task"]["id"], id);
                assert_eq!(reply["receipt"], check["receipt"]);
                assert_eq!(reply["task"]["rex_block"], "block:late");
            }
            assert_eq!(send_routed(app, &check, "wrong").await.0, 401);
            assert_eq!(listings.try_iter().count(), 1);
            assert!(openings.try_recv().is_err());
            assert_eq!(state.list_tasks().len(), 1);
        }
    }

    /// The apps give a dispatch 60 seconds. On a busy machine Rex can take longer to
    /// answer, the client hangs up, and the server drops the request's future where it
    /// stands. A launch run inside the request stops there. It belongs to the daemon and
    /// goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dispatch_finishes_after_its_client_stops_waiting() {
        let home = std::env::temp_dir().join(format!(
            "vapord-http-test-dispatch-detached-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let (listing, listing_started) = channel();
        let (let_rex_answer, answer) = channel();
        let (opened, opened_task) = channel();
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home.clone())
            .with_rex_client(Arc::new(GatedRex {
                listing: Mutex::new(listing),
                answer: Mutex::new(answer),
                opened: Mutex::new(opened),
                block: Ok(Some("block:1")),
                list_error: None,
            }));
        let mut events = state.subscribe();

        let request = DispatchRequest {
            prompt: "fix the flaky upload test".into(),
            project: None,
            cwd: None,
            provider: Some(ProviderKind::Claude),
            host_id: None,
        };
        let mut waiting = Box::pin(dispatch_task(
            State(state.clone()),
            RawQuery(None),
            request,
            false,
        ));
        let listing_started = tokio::task::spawn_blocking(move || {
            listing_started.recv_timeout(Duration::from_secs(10))
        });
        tokio::select! {
            _ = &mut waiting => panic!("the dispatch answered before Rex did"),
            started = listing_started => started.unwrap().expect("the dispatch asks Rex for its sessions"),
        }

        // The client hangs up before Rex has answered. Then Rex answers.
        drop(waiting);
        let_rex_answer.send(()).unwrap();
        drop(let_rex_answer);

        let task_id =
            tokio::task::spawn_blocking(move || opened_task.recv_timeout(Duration::from_secs(5)))
                .await
                .unwrap()
                .expect("the launch goes on without its client");
        let recorded = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await {
                    Ok(PoolEvent::TaskUpdated(task)) if task.rex_block.is_some() => break task,
                    Ok(_) => {}
                    Err(err) => panic!("event stream ended: {err}"),
                }
            }
        })
        .await
        .expect("the session record gets its pane");
        assert_eq!(recorded.id, task_id);
        assert_eq!(recorded.rex_session, "session:1");
        assert_eq!(recorded.rex_block.as_deref(), Some("block:1"));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The apps ask for the project list and the host summary often, and both at once.
    /// A listing per read is a `rex` process per session, per request. Reads within a
    /// moment of each other share one listing.
    #[tokio::test(start_paused = true)]
    async fn project_and_host_reads_share_one_rex_listing() {
        let home = std::env::temp_dir().join(format!(
            "vapord-http-test-shared-listing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let (listing, listings) = channel();
        // With the sender gone, a listing answers at once.
        let (_, answer) = channel();
        let (opened, _opened) = channel();
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home.clone())
            .with_rex_client(Arc::new(GatedRex {
                listing: Mutex::new(listing),
                answer: Mutex::new(answer),
                opened: Mutex::new(opened),
                block: Ok(Some("block:1")),
                list_error: None,
            }));

        let (projects, hosts, again) = tokio::join!(
            list_projects(State(state.clone())),
            list_hosts(State(state.clone())),
            list_projects(State(state.clone())),
        );
        assert_eq!(hosts.0.len(), 1);
        assert_eq!(projects.0, again.0);
        assert_eq!(listings.try_iter().count(), 1);

        // Once the listing is a second old, the next read asks Rex again.
        tokio::time::advance(crate::state::REX_SESSIONS_FRESH).await;
        let _ = list_hosts(State(state.clone())).await;
        assert_eq!(listings.try_iter().count(), 1);

        // So does the next read after vapord opened a pane, however recent the listing.
        state.forget_recent_rex_sessions();
        let _ = list_hosts(State(state.clone())).await;
        assert_eq!(listings.try_iter().count(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A launch marks the listing old between opening its pane and recording it. It must
    /// not wait for a listing in flight, which on a busy machine takes seconds, and that
    /// listing must not be served afterwards as recent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_launch_does_not_wait_for_a_listing_in_flight() {
        let home = std::env::temp_dir().join(format!(
            "vapord-http-test-listing-in-flight-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let (listing, listings) = channel();
        let (let_rex_answer, answer) = channel();
        let (opened, _opened) = channel();
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home.clone())
            .with_rex_client(Arc::new(GatedRex {
                listing: Mutex::new(listing),
                answer: Mutex::new(answer),
                opened: Mutex::new(opened),
                block: Ok(Some("block:1")),
                list_error: None,
            }));

        let reading = tokio::spawn(list_projects(State(state.clone())));
        let listings = tokio::task::spawn_blocking(move || {
            listings
                .recv_timeout(Duration::from_secs(10))
                .expect("the read asks Rex for its sessions");
            listings
        })
        .await
        .unwrap();

        // Rex has not answered. A plain call returns at once; it has no lock to wait on.
        state.forget_recent_rex_sessions();
        let_rex_answer.send(()).unwrap();
        drop(let_rex_answer);
        let _ = reading.await.unwrap();

        let _ = list_projects(State(state.clone())).await;
        assert_eq!(listings.try_iter().count(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A Rex whose `rex` never answers a listing in time, and says what it opened.
    struct SilentRex {
        opened: Mutex<Sender<String>>,
    }

    impl RexClient for SilentRex {
        fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
            Err(r#"rex "session" did not answer in time"#.into())
        }
        fn create_session(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            task_id: &str,
            _: ProviderKind,
        ) -> Result<RexSpawnResult, String> {
            let _ = self.opened.lock().unwrap().send(task_id.to_string());
            Err("this test opens nothing".into())
        }
        fn create_window(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: ProviderKind,
        ) -> Result<RexSpawnResult, String> {
            Err("this test opens nothing".into())
        }
        fn split_block(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: SplitDirection,
            _: &str,
            _: &str,
            _: &str,
            _: ProviderKind,
        ) -> Result<RexSpawnResult, String> {
            Err("this test opens nothing".into())
        }
        fn focus_block(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<FocusTaskResponse, String> {
            Err("this test focuses nothing".into())
        }
    }

    /// When `rex` runs out of time listing its sessions, vapord cannot tell whether the
    /// project has one. Taking the silence for "none" would open a second session for
    /// it, so the dispatch fails with nothing opened and nothing recorded.
    #[tokio::test]
    async fn a_dispatch_opens_nothing_when_rex_does_not_list_its_sessions() {
        let home = std::env::temp_dir().join(format!(
            "vapord-http-test-dispatch-no-listing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let (opened, opened_task) = channel();
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home.clone())
            .with_rex_client(Arc::new(SilentRex {
                opened: Mutex::new(opened),
            }));

        let request = DispatchRequest {
            prompt: "fix the flaky upload test".into(),
            project: None,
            cwd: None,
            provider: Some(ProviderKind::Claude),
            host_id: None,
        };
        let (status, why) = dispatch_task(State(state.clone()), RawQuery(None), request, false)
            .await
            .expect_err("the dispatch fails");
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(why.contains("nothing was opened"), "{why}");
        assert!(opened_task.try_recv().is_err());
        assert!(state.list_tasks().is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}
