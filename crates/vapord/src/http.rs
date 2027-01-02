// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! HTTP/1.1 and WebSocket API for `vapord` over TCP or Unix domain sockets.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Path, RawQuery, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use vapor_core::{RemoveAccountError, Renewal};
pub use vapor_proto::HealthResponse;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest,
    ClaimResetResponse, DispatchRequest, DispatchResponse, EmitEventRequest, FocusTaskResponse,
    HandoffReceipt, HostSummary, ImportAccountsResponse, Lease, LeaseToken, PoolEvent,
    PoolSnapshot, ProjectInfo, RemoveAccountConflict, RemoveAccountResponse, TaskRecord, TaskState,
    dispatch::Attachment,
};
use vapor_providers::codex_rpc::ClaimRequester;
use vapor_providers::session_options::WithOptions;

use crate::events_v2::{Guard, HostRule, record_harness_changed};
use crate::logins::{By, ByThePerson, read_new};
use crate::state::{DaemonState, DispatchError, FocusError, LoginEdit, RemoveAccountStateError};
use crate::tokens::Writer;

const VERSION: &str = env!("CARGO_PKG_VERSION");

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

/// [missions.reserve] An extra worker cannot send a plain request on
/// first launch. Older daemons reject the envelope as a missing lease.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LeaseBody {
    Extra {
        spare_task: String,
        request: AcquireLease,
    },
    Ordinary(AcquireLease),
}

/// Request payload for `POST /v1/leases/acquire`.
#[derive(Debug, Deserialize)]
struct AcquireLease {
    #[serde(flatten)]
    lease: AcquireLeaseRequest,
    /// A wrapper that knows to isolate a private Antigravity login at launch.
    #[serde(default)]
    agy_profiles: bool,
    /// The person lets this session use what is left for mission managers.
    #[serde(default)]
    use_reserve: bool,
    /// The session opens again while no login has room.
    #[serde(default)]
    at_limit: bool,
    /// The session moves to the one login with room that it leaves in, and saw so many at work
    /// there. Another computer doesn't hear how many there are.
    #[serde(default)]
    at_work: Option<u32>,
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
    /// Only a mission manager's reserve is left. The session finishes its turn, then waits.
    #[serde(default)]
    pub leave: bool,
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
    guard: &Guard,
    headers: &HeaderMap,
    peer: Option<Peer>,
) -> Option<Response> {
    match guard.authenticated_writer(headers, peer) {
        Ok(Writer::Person) => {}
        Ok(_) => return Some(StatusCode::FORBIDDEN.into_response()),
        Err((status, _)) => return Some(status.into_response()),
    }
    let peer = peer.map(|peer| peer.named_by(headers));
    crate::connections::not_from_a_session(state, peer)
        .err()
        .map(IntoResponse::into_response)
}

/// Builds the v1 HTTP and WebSocket router without a configured server bearer token.
pub fn router(state: DaemonState) -> Router {
    router_with_auth(state, None)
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
    let person_actions = if rule == HostRule::Remote {
        Router::new()
    } else {
        crate::model_dispatch::routes(state.clone(), rule, auth_token.clone())
    };
    let mut login_changes = Router::new()
        .route(
            "/v1/accounts",
            post(upsert_account).patch(update_login_details),
        )
        .route("/v1/accounts/new", post(add_harness))
        .route("/v1/accounts/add", post(add_from_command))
        .route(vapor_proto::ClaudeAdd::ROUTE, post(add_from_command))
        .route("/v1/accounts/import", post(import_accounts))
        .route("/v1/accounts/{id}", delete(remove_account))
        .route("/v1/accounts/{id}/unhold", post(unhold_account));
    if local {
        login_changes = login_changes
            .route(vapor_proto::RefreshedLogin::ROUTE, post(refresh_usage))
            .route(vapor_proto::AgySignIn::CHECK, post(agy_profiles))
            .route(vapor_proto::AgySignIn::ROUTE, post(sign_in_agy))
            .route("/v1/accounts/{id}/renew-sign-in", post(renew_sign_in))
            .route("/v1/accounts/{id}/activate", post(activate_account_slot));
    }
    let guard = Guard::new(state.clone(), rule, auth_token.clone());
    let callers = Extension(guard.clone());
    let mut protected = Router::new()
        .merge(crate::events_v2::guarded(
            login_changes,
            state.clone(),
            rule,
            auth_token.clone(),
        ))
        .route("/v1/snapshot", snapshot_route.clone())
        .route("/v1/pool/snapshot", snapshot_route)
        .route("/v1/accounts/health", get(account_health_report))
        .route("/v1/harnesses/health", get(account_health_report))
        .route("/v1/harnesses/resets", get(harness_quota_history))
        .route(
            "/v1/accounts/{id}/claim-reset",
            post(claim_reset).layer(Extension(guard)),
        )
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
        .route(
            "/v1/dispatch",
            post(dispatch_task).layer(axum::extract::DefaultBodyLimit::max(
                // Each decoded ASCII byte can be written as a six-byte JSON
                // escape. Allow space for the other DispatchRequest fields.
                6 * vapor_core::dispatch::MAX_WRITING_BYTES + 64 * 1024,
            )),
        )
        .merge(person_actions)
        .route("/v1/tasks", get(list_tasks).layer(callers.clone()))
        .route("/v1/tasks/{id}", get(get_task).layer(callers.clone()))
        .route(
            "/v1/tasks/{id}/attach",
            post(attach_task).layer(axum::Extension(rule)),
        )
        .route("/v1/tasks/{id}/approvals", get(task_approvals))
        .route(
            "/v1/sessions/adopt",
            post(adopt_session).layer(axum::Extension(rule)),
        )
        .route("/v1/tasks/{id}/resume", post(resume_task))
        .route("/v1/projects", get(list_projects))
        .route("/v1/hosts", get(list_hosts))
        .route("/v1/events/emit", post(emit_event))
        .route("/v1/events", get(events_ws).layer(callers))
        .nest(
            "/v2",
            crate::events_v2::routes(state.clone(), rule, auth_token.clone()),
        );

    if local {
        protected = protected
            .merge(crate::events_v2::guarded_read(
                crate::prompt_history::routes()
                    .route(
                        vapor_proto::work::COMPLETE,
                        post(crate::home::finish::propose)
                            .layer(axum::extract::DefaultBodyLimit::max(1024)),
                    )
                    .route(
                        vapor_proto::work::FOLLOWUPS,
                        post(crate::work::followups)
                            .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
                    )
                    .route(
                        vapor_proto::work::ROUTE,
                        post(crate::work::handle)
                            .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
                    )
                    .route(
                        vapor_proto::guidance::ROUTE,
                        post(crate::guidance::handle)
                            .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
                    )
                    .route(
                        vapor_proto::field::ROUTE,
                        post(crate::field::handle)
                            // [field.project] Allow JSON escaping on 32 paths.
                            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
                    )
                    .route(
                        vapor_proto::verification::ROUTE,
                        post(crate::field::checks)
                            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
                    )
                    .merge(crate::home::routes())
                    .merge(crate::home::missions::routes())
                    .merge(crate::shepherd_sweep::routes())
                    .route("/v1/tasks/{id}/archive", post(archive_selected)),
                state.clone(),
                rule,
                auth_token.clone(),
            ))
            // Older hosts must reject a pane-only request, not treat it as
            // a request to select any surviving tab.
            .route("/v1/tasks/{id}/focus-pane", post(focus_pane))
            .route("/v1/tasks/{id}/launch-failed", post(task_launch_failed))
            .route("/v1/sessions/recover-rex", post(recover_rex))
            // Remove this route once no mission pass started by 0.7.85 can still be running.
            .route("/v1/missions/runs/{id}/capacity", post(old_pass_capacity))
            .route("/v1/search", get(crate::prompt_history::search))
            .route("/v1/trail/advice", get(trail_advice))
            .route("/v1/trail/leases/{token}", get(trail_lease_binding))
            .merge(crate::inbox::routes(
                state.clone(),
                Guard::new(state.clone(), rule, auth_token.clone()),
            ))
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
            ))
            .merge(crate::events_v2::guarded_read(
                crate::monitors::routes(),
                state.clone(),
                rule,
                auth_token.clone(),
            ));
    }
    let mut protected = protected
        .with_state(state)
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
    /// The process on the other end of a Unix socket, or one that a request named and that
    /// holds its connection.
    Process(u32),
    /// Not known.
    Unknown,
}

impl Peer {
    /// Looks first at the process that a request names. Without a name, the daemon has to
    /// search every process for the one behind a TCP connection, which takes long on a busy
    /// computer. Anyone can write a name, so it counts only for the holder of this connection.
    pub(crate) fn named_by(self, headers: &HeaderMap) -> Self {
        headers
            .get(vapor_proto::home::PROCESS)
            .and_then(|id| id.to_str().ok()?.parse().ok())
            .filter(|id| self.is(*id))
            .map_or(self, Self::Process)
    }

    /// Whether the process `id` holds this connection.
    pub(crate) fn is(self, id: u32) -> bool {
        match self {
            Self::Tcp { server, client } => {
                vapor_os::peer::owns_loopback_connection(id, client, server)
            }
            Self::Process(peer) => peer == id,
            Self::Unknown => false,
        }
    }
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
    let mut snapshot = state.local_snapshot().await;
    let trouble = state.usage_trouble().all();
    vapor_core::health::mark_failed_usage(&mut snapshot, |row| {
        trouble.contains_key(&row.id) && crate::trail::local_enrollment(row, state.host_id())
    });
    Json(snapshot)
}

async fn upsert_account(
    state: State<DaemonState>,
    by: By,
    PrivateJson(account): PrivateJson<AccountRecord>,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    save_login(state, by, account, false, true, None)
        .await
        .map(|(_, row)| row)
}

// [usage.actions] A sign-in can update a name or recover a folder after
// Resume. It cannot recreate the login, its pause, or its previous reading.
async fn update_login_details(
    State(state): State<DaemonState>,
    _: By,
    PrivateJson(account): PrivateJson<AccountRecord>,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    state
        .save_login(account, LoginEdit::Details)
        .await
        .map(|(row, _)| Json(row))
        .map_err(registration_error)
}

#[derive(Deserialize)]
struct AddOptions {
    allocate: bool,
    relabel: bool,
}

async fn add_from_command(
    state: State<DaemonState>,
    by: By,
    axum::extract::Query(options): axum::extract::Query<AddOptions>,
    PrivateJson(login): PrivateJson<vapor_proto::AddLogin>,
) -> Result<(StatusCode, Json<AccountRecord>), (StatusCode, String)> {
    save_login(
        state,
        by,
        login.account,
        options.allocate,
        options.relabel,
        login.claude,
    )
    .await
}

async fn save_login(
    State(state): State<DaemonState>,
    By(by): By,
    account: AccountRecord,
    allocate: bool,
    relabel: bool,
    claude: Option<vapor_proto::ClaudeAdd>,
) -> Result<(StatusCode, Json<AccountRecord>), (StatusCode, String)> {
    // [usage.actions] An older client can't create a pause by saving a whole login.
    // The ledger preserves one already on disk across a fresh sign-in.
    if vapor_core::ranking::operator_hold(&account.readiness) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Vapor handles usage limits automatically. Omit the login hold.".into(),
        ));
    }
    let before = if allocate {
        None
    } else {
        state.account(&account.id).await.map(|row| row.readiness)
    };
    let (saved, added) = state
        .save_login(
            account,
            LoginEdit::Save {
                allocate,
                relabel,
                claude,
            },
        )
        .await
        .map_err(registration_error)?;
    let signed_out = |readiness: &AccountReadiness| {
        let codex = vapor_providers::onboarding::signed_out_of_codex();
        *readiness == AccountReadiness::SignedOut || *readiness == codex
    };
    let change = match before {
        _ if added => Some("harness.added"),
        Some(before) if signed_out(&before) && !signed_out(&saved.readiness) => {
            Some("harness.signed_in")
        }
        _ => None,
    };
    if let Some(change) = change {
        record_harness_changed(&state, change, &saved.id, &by);
        read_new(&state, &saved).await;
    }
    Ok((
        if added {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(saved),
    ))
}

// Older hosts must reject this operation rather than update the original ID.
async fn add_harness(
    state: State<DaemonState>,
    by: By,
    PrivateJson(account): PrivateJson<AccountRecord>,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    save_login(state, by, account, true, false, None)
        .await
        .map(|(_, row)| row)
}

async fn import_accounts(
    State(state): State<DaemonState>,
    By(by): By,
) -> Result<Json<ImportAccountsResponse>, (StatusCode, String)> {
    let found = state.import_local_accounts().await;
    let found = found.map_err(registration_error)?;
    for added in &found.imported {
        record_harness_changed(&state, "harness.added", &added.id, &by);
    }
    Ok(Json(found))
}

/// Direct clients and relays may name the installation in the query or
/// the body. Validate both before allowing a harness mutation.
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountCommand {
    #[serde(default, alias = "hostId", deserialize_with = "provided")]
    host_id: Option<String>,
}

// A supplied host must be a string, even when the field is optional.
fn provided<'de, T: serde::Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl axum::extract::FromRequest<DaemonState> for AccountCommand {
    type Rejection = StatusCode;

    async fn from_request(req: Request, state: &DaemonState) -> Result<Self, StatusCode> {
        let remove = req.method() == axum::http::Method::DELETE;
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
        let mut saw_force = false;
        for (key, value) in pairs.0 {
            match key.as_str() {
                "host_id" | "hostId" if command.host_id.is_none() => command.host_id = Some(value),
                // Its handler reads the value.
                "force" if remove && !saw_force => saw_force = true,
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

/// Test the local service and the caller before opening the client's sign-in.
async fn agy_profiles(
    State(state): State<DaemonState>,
    _: ByThePerson,
) -> Result<Json<bool>, (StatusCode, String)> {
    state.subscription_access().map_err(registration_error)?;
    Ok(Json(true))
}

async fn sign_in_agy(
    State(state): State<DaemonState>,
    _: ByThePerson,
    PrivateJson(ask): PrivateJson<vapor_proto::AgySignIn>,
) -> Result<Json<AccountRecord>, (StatusCode, String)> {
    let signing_in = ask.folder.is_some();
    let saved = state.sign_in_agy(ask).await.map_err(registration_error)?;
    if signing_in {
        record_harness_changed(&state, "harness.signed_in", &saved.id, &Writer::Person);
        read_new(&state, &saved).await;
    }
    Ok(Json(saved))
}

async fn unhold_account(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    _: ByThePerson,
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
    _: ByThePerson,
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
    Json(body): Json<LeaseBody>,
) -> Result<Json<Option<Lease>>, (StatusCode, String)> {
    use crate::state::LeaseSource;
    let ask = match body {
        LeaseBody::Extra {
            spare_task,
            request,
        } => {
            if !local || request.at_limit || request.use_reserve || !request.agy_profiles {
                return Ok(Json(None));
            }
            return state
                .acquire_by(
                    request.lease,
                    LeaseSource::Extra(&spare_task),
                    false,
                    false,
                    request.at_work,
                    true,
                )
                .await
                .map(Json)
                .map_err(registration_error);
        }
        LeaseBody::Ordinary(ask) => ask,
    };
    let lease = if !ask.agy_profiles {
        state
            .acquire_by(
                ask.lease,
                LeaseSource::Ordinary { local },
                !ask.at_limit && ask.use_reserve,
                ask.at_limit,
                ask.at_work.filter(|_| local && !ask.at_limit),
                false,
            )
            .await
    } else if ask.at_limit {
        state.acquire_at_limit(ask.lease, local).await
    } else {
        let at_work = ask.at_work.filter(|_| local);
        state
            .acquire_next(ask.lease, local, ask.use_reserve, at_work)
            .await
    };
    lease.map(Json).map_err(registration_error)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldPassCheck {
    capability: String,
    lease: LeaseToken,
    model: String,
}

async fn old_pass_capacity(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    PrivateJson(check): PrivateJson<OldPassCheck>,
) -> Json<bool> {
    if state.allow_subscriptions().is_err()
        || check.model.is_empty()
        || !id
            .strip_prefix("mission-")
            .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Json(false);
    }
    let root = state
        .effective_home_dir()
        .join(".local/state/vapor/mission-runs");
    let relative = std::path::Path::new(&id).join("capability");
    let authorized = crate::blocking::run(move || -> io::Result<bool> {
        use std::io::Read;
        use vapor_os::private_file;
        let mut file = private_file::open_regular_below(&root, &relative)?;
        let mut saved = [0; 64];
        if !private_file::owned_private_regular(&file)? || file.metadata()?.len() != 64 {
            return Ok(false);
        }
        file.read_exact(&mut saved)?;
        Ok(constant_time_eq(&saved, check.capability.as_bytes()))
    })
    .await;
    if !matches!(authorized, Ok(Ok(true))) {
        return Json(false);
    }
    let pool = state.ledger().read().await;
    let now = DaemonState::now_secs();
    let Some(lease) = pool.get_lease(check.lease) else {
        return Json(false);
    };
    if lease.session_id.0 != id
        || lease.expires_at_secs <= now
        || !state.local_leases().includes(lease)
    {
        return Json(false);
    }
    let reserve = crate::home::usage::reserve(&state, pool.accounts(), now);
    Json(pool.get_account(&lease.account_id).is_some_and(|login| {
        login.provider == lease.provider
            && crate::trail::local_ready(login, state.host_id(), now)
            && reserve
                .as_ref()
                .is_none_or(|holders| vapor_core::ranking::leaves_reserve(login, holders, now))
    }))
}

async fn renew_lease(
    State(state): State<DaemonState>,
    Json(req): Json<RenewLeaseRequest>,
) -> Result<Json<RenewLeaseResponse>, (StatusCode, String)> {
    let renewal = state
        .renew_lease(req.token, req.ttl_secs)
        .await
        .map_err(internal_error)?;
    Ok(Json(RenewLeaseResponse {
        renewed: renewal != Renewal::Lost,
        leave: renewal == Renewal::Leave,
    }))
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

// A client can ask to read its allowance without the person's authority
// to spend a reset. Keep this behind the local session guard. [usage.actions]
async fn refresh_usage(
    State(state): State<DaemonState>,
    PrivateJson(provider): PrivateJson<vapor_proto::ProviderKind>,
) -> Result<Json<Vec<vapor_proto::RefreshedLogin>>, (StatusCode, String)> {
    state
        .refresh_usage(provider, crate::probe::Programs::installed())
        .await
        .map(Json)
        .map_err(registration_error)
}

async fn probe_usage(
    State(state): State<DaemonState>,
) -> Result<Json<PoolSnapshot>, (StatusCode, String)> {
    state.resets().look_again();
    state
        .probe_local_usage_shared(crate::state::PROBE_REPLY_WAIT)
        .await
        .map_err(registration_error)?;
    Ok(Json(state.snapshot().await))
}

async fn local_probe_usage(
    State(state): State<DaemonState>,
) -> Result<Json<PoolSnapshot>, (StatusCode, String)> {
    state.resets().look_again();
    state
        .probe_local_usage_shared(crate::state::PROBE_REPLY_WAIT)
        .await
        .map_err(registration_error)?;
    Ok(Json(state.local_snapshot().await))
}

async fn claim_reset(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Extension(guard): Extension<Arc<Guard>>,
    headers: HeaderMap,
    peer: crate::prompt_history::Origin,
    _command: AccountCommand,
) -> Result<Json<ClaimResetResponse>, (StatusCode, String)> {
    let peer = peer.map(|peer| peer.0.0);
    let requester = crate::logins::claimer(&state, guard, headers, peer).await?;
    let response = state
        .claim_reset(&AccountId(id), requester)
        .await
        .map_err(registration_error)?;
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
    By(by): By,
) -> Result<Json<vapor_proto::RenewSignInResponse>, (StatusCode, String)> {
    let renewal = crate::spawn_background(async move {
        let renewal = state.renew_claude_sign_in(&AccountId(id)).await?;
        if renewal.renewed {
            record_harness_changed(&state, "harness.signed_in", &renewal.account_id, &by);
        }
        Ok::<_, io::Error>(renewal)
    });
    renewal
        .await
        .map_err(|e| internal_error(io::Error::other(e)))?
        .map(Json)
        .map_err(registration_error)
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

async fn activate_account_slot(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    _: ByThePerson,
) -> Result<Json<vapor_proto::SwitchSlotResponse>, (StatusCode, String)> {
    crate::spawn_background(async move { state.switch_exclusive_slot(&AccountId(id), true).await })
        .await
        .map_err(|e| internal_error(io::Error::other(e)))?
        .map(Json)
        .map_err(registration_error)
}

async fn emit_event(
    State(state): State<DaemonState>,
    Json(req): Json<EmitEventRequest>,
) -> StatusCode {
    // The daemon keeps the list of sessions. A session reports what happens in it, and the
    // daemon announces what changed in the list.
    if matches!(
        req.event,
        PoolEvent::TaskUpdated(_) | PoolEvent::TaskRemoved { .. }
    ) {
        return StatusCode::FORBIDDEN;
    }
    // Any local program can call this released route, so the log marks what arrives
    // here as legacy, and the session record change it causes directly keeps that mark.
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

async fn dispatch_task(
    State(state): State<DaemonState>,
    PrivateJson(req): PrivateJson<DispatchRequest>,
) -> Result<Json<DispatchResponse>, (StatusCode, String)> {
    if req.prompt.len() > vapor_core::dispatch::MAX_WRITING_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "The prompt exceeds 1 MiB.".into(),
        ));
    }
    vapor_core::dispatch::check_direct_prompt(&req.prompt)
        .map_err(|msg| (StatusCode::UNPROCESSABLE_ENTITY, msg))?;
    let started = state.dispatch_task(req).await;
    let response = started.map_err(|err| match err {
        DispatchError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
        DispatchError::Failed(msg) => (StatusCode::BAD_GATEWAY, msg),
    })?;
    Ok(Json(state.presented_dispatch(response)))
}

/// Who sent the person's token, or a session's from inside that session. What the person asked
/// for and what a client asks the person can hold a password. Only the person and the session
/// itself read them in its record. Other programs read the record without them.
struct Known(Option<Writer>);

impl FromRequestParts<DaemonState> for Known {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _: &DaemonState,
    ) -> Result<Self, Self::Rejection> {
        let guard = parts.extensions.get::<Arc<Guard>>().cloned();
        let peer = parts
            .extensions
            .get::<ConnectInfo<Peer>>()
            .map(|peer| peer.0);
        let headers = parts.headers.clone();
        // Finding the program behind a session's token can take long on a busy computer.
        let known = crate::blocking::run(move || {
            let peer = peer.map(|peer| peer.named_by(&headers));
            guard?.authenticated_writer(&headers, peer).ok()
        });
        Ok(Self(known.await.ok().flatten()))
    }
}

impl Known {
    /// Takes out of `task` what this caller doesn't read.
    fn limit(&self, task: &mut TaskRecord) {
        let session = task.session_id.as_ref();
        match &self.0 {
            Some(Writer::Person) => return,
            Some(Writer::Session { session: by } | Writer::Wrapper { session: by })
                if session.is_some_and(|session| session.0 == *by) =>
            {
                return;
            }
            _ => {}
        }
        task.prompt.clear();
        if let Some(asks) = &mut task.attention {
            asks.message.clear();
        }
        // A saved headline can repeat the question even after the person answered.
        task.headline = vapor_core::activity::shorten_message(&task.headline);
        let resume = task.facets.get_mut(vapor_proto::RESUME_FACET);
        if let Some(resume) = resume.and_then(serde_json::Value::as_object_mut) {
            resume.remove("prompt");
        }
    }
}

async fn list_tasks(State(state): State<DaemonState>, caller: Known) -> Json<Vec<TaskRecord>> {
    let mut tasks = state.list_tasks();
    for task in &mut tasks {
        caller.limit(task);
        state.present_browser(task);
    }
    Json(tasks)
}

async fn get_task(
    State(state): State<DaemonState>,
    caller: Known,
    Path(id): Path<String>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let mut task = state.get_task(&id);
    // A new pane's wrapper has no token yet. It reads here what to send to its client.
    if let Some(task) = task.as_mut().filter(|task| task.session_id.is_some()) {
        caller.limit(task);
    }
    task_reply(&state, &id, task)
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
    match err.kind() {
        io::ErrorKind::WouldBlock => (StatusCode::CONFLICT, err.to_string()),
        io::ErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, err.to_string()),
        _ => internal_error(err),
    }
}

async fn attach_task(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    axum::Extension(rule): axum::Extension<HostRule>,
    peer: crate::prompt_history::Origin,
    PrivateJson(WithOptions {
        request: Attachment {
            mut request,
            launch,
        },
        choices,
    }): PrivateJson<WithOptions<Attachment>>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let sender = peer.as_ref().map(|peer| peer.0.0);
    let wrapper = (&request.session_id, request.pid);
    request.host_id =
        crate::connections::registering_host(&state, rule, sender, wrapper, request.host_id)?;
    let task = state
        .attach_launch(&id, request, launch, choices)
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
    axum::Extension(rule): axum::Extension<HostRule>,
    peer: crate::prompt_history::Origin,
    PrivateJson(WithOptions {
        request: mut req,
        choices,
    }): PrivateJson<WithOptions<AdoptSessionRequest>>,
) -> Result<Json<TaskRecord>, (StatusCode, String)> {
    let sender = peer.as_ref().map(|peer| peer.0.0);
    let wrapper = (&req.session_id, req.pid);
    req.host_id = crate::connections::registering_host(&state, rule, sender, wrapper, req.host_id)?;
    let mut task = state
        .adopt_with_options(req, choices)
        .await
        .map_err(registration_error)?;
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
    let expected = (&*target.block, target.wrapper.as_deref());
    match state.focus_selected(&id, Some(expected)).await {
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

async fn archive_selected(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: crate::prompt_history::Origin,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(selected): Json<crate::state::archive::Selection>,
) -> Response {
    let peer = peer.map(|peer| peer.0.0);
    if let Some(refused) = local_person_refusal(&state, &guard, &headers, peer) {
        return refused;
    }
    match state.archive_selected(&id, selected).await {
        Ok(Some(outcome)) => Json(serde_json::json!({"outcome":outcome})).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, format!("session '{id}' not found")).into_response(),
        Err(err) => task_control_error(err).into_response(),
    }
}

async fn list_projects(State(state): State<DaemonState>) -> Json<Vec<ProjectInfo>> {
    Json(state.list_projects().await)
}

async fn events_ws(
    ws: WebSocketUpgrade,
    State(state): State<DaemonState>,
    caller: Known,
) -> Response {
    ws.on_upgrade(move |socket| handle_ws(socket, state, caller))
        .into_response()
}

async fn handle_ws(mut socket: WebSocket, state: DaemonState, caller: Known) {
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
                        if let PoolEvent::TaskUpdated(task) = &mut event {
                            caller.limit(task);
                        }
                        state.present_event(&mut event);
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
    use vapor_proto::ProviderKind;

    // [missions.reserve] Preserve ordinary lease requests, including old
    // wrappers, and keep the optional start distinct on both versions.
    #[test]
    fn a_pending_mission_lease_requires_the_new_service() {
        use vapor_proto::{HostId, ModelTier, SessionId};
        let request = AcquireLeaseRequest {
            session_id: SessionId("s-local".into()),
            host_id: HostId("h-local".into()),
            provider: ProviderKind::Claude,
            tier: ModelTier::Frontier,
            exclude_accounts: vec![],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let old = serde_json::to_value(&request).unwrap();
        let LeaseBody::Ordinary(ordinary) = serde_json::from_value(old.clone()).unwrap() else {
            panic!("ordinary lease")
        };
        assert_eq!(ordinary.lease, request);
        assert!(!ordinary.agy_profiles);
        let mut body = serde_json::json!({"spare_task":"one","request":old});
        body["request"]["agy_profiles"] = true.into();
        assert!(serde_json::from_value::<AcquireLease>(body.clone()).is_err());
        let LeaseBody::Extra {
            spare_task,
            request: extra,
        } = serde_json::from_value(body.clone()).unwrap()
        else {
            panic!("pinned lease")
        };
        assert_eq!(spare_task, "one");
        assert!(extra.agy_profiles);
        assert_eq!(extra.lease, request);
        body["request"]["provider"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<LeaseBody>(body).is_err());
    }

    // [usage.actions]
    #[tokio::test]
    async fn only_the_local_snapshot_reports_a_failed_refresh_until_recovery() {
        use axum::body::{Body, to_bytes};
        use tower::ServiceExt;
        use vapor_core::health::usage_failed;
        async fn read(state: &DaemonState, local: bool) -> PoolSnapshot {
            let request = Request::builder()
                .uri("/v1/snapshot")
                .body(Body::empty())
                .unwrap();
            let app = scoped_router(state.clone(), None, local, HostRule::Socket);
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("private diagnostic"));
            serde_json::from_slice(&bytes).unwrap()
        }
        let state = DaemonState::new(Default::default(), None, None);
        let id = AccountId("claude:one".into());
        let client = ProviderKind::Claude;
        state
            .upsert_account(AccountRecord {
                id: id.clone(),
                provider: client,
                readiness: AccountReadiness::Ready,
                label: "Test".into(),
                config_dir: None,
                host_id: None,
                pinned_host: None,
                facets: Default::default(),
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            })
            .await
            .unwrap();
        assert!(!usage_failed(&read(&state, true).await, client));
        state
            .usage_trouble()
            .note([(id, "private diagnostic".into())].into(), None);
        assert!(usage_failed(&read(&state, true).await, client));
        assert!(!usage_failed(&read(&state, false).await, client));
        state.usage_trouble().note(Default::default(), None);
        assert!(!usage_failed(&read(&state, true).await, client));
    }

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
            let app = scoped_router(state, None, true, rule);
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
            "GET /v1/accounts",
            "POST /v1/accounts/none/unhold",
            "DELETE /v1/accounts/none",
            "POST /v1/tasks/none/resume",
            "POST /v1/leases/release",
        ] {
            for headers in page {
                let got = status(here, line, headers).await;
                assert_eq!(got, StatusCode::FORBIDDEN, "{line} {headers:?}");
            }
        }

        // Programs still get an answer: directly, through a tunnel, and over the socket.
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
        let got = status(HostRule::Socket, "GET /v1/snapshot", &[]).await;
        assert_eq!(got, StatusCode::OK);
    }

    // [usage.actions] A session may refresh one local client. A read
    // without a login returns an empty list and runs no other client.
    #[tokio::test]
    async fn a_session_can_refresh_one_client_on_its_host() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let (_, session) = state.tokens().issue("fixture", "test").unwrap().unwrap();
        let app = router(state.clone());
        let send = |app: Router, auth: &str, client: &'static str| {
            app.oneshot(
                Request::post(vapor_proto::RefreshedLogin::ROUTE)
                    .header("authorization", format!("Bearer {auth}"))
                    .header("content-type", "application/json")
                    .body(Body::from(client))
                    .unwrap(),
            )
        };
        let grok = r#""grok""#;
        assert_eq!(
            send(app.clone(), "unknown", grok).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(app.clone(), &session, r#""unknown""#)
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        for auth in ["person", &session] {
            let response = send(app.clone(), auth, grok).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(to_bytes(response.into_body(), 100).await.unwrap(), "[]");
        }
        let remote = scoped_router(
            state.clone(),
            Some("remote".into()),
            false,
            HostRule::Remote,
        );
        assert_eq!(
            send(remote, "remote", grok).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(!state.has_read_logins());
        assert!(state.list_tasks().is_empty());
    }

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
    async fn harness_add_renames_the_saved_login_without_lifting_its_hold() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let app = router(state.clone());
        let mut login = nearly_full_login();
        login.config_dir = Some("synthetic-profile".into());
        let original = state.upsert_account(login.clone()).await.unwrap();
        let mut held = state
            .hold_account(&original.id, "Review".into())
            .await
            .unwrap()
            .unwrap();
        login.id = AccountId("codex:other".into());
        login.label = "Work".into();
        let request = Request::post("/v1/accounts/add?allocate=true&relabel=true")
            .header("authorization", "Bearer person")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&login).unwrap()))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        held.label = "Work".into();
        assert_eq!(state.snapshot().await.accounts, [held]);
    }

    // [usage.actions] All login edits must reject bad input without echoing private fields.
    #[tokio::test]
    async fn login_edits_keep_malformed_account_details_private() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let app = router(state.clone());
        for request in [
            Request::post("/v1/accounts"),
            Request::patch("/v1/accounts"),
            Request::post("/v1/accounts/new"),
            Request::post("/v1/accounts/add?allocate=true&relabel=true"),
            Request::post("/v1/accounts/add/claude?allocate=true&relabel=true"),
        ] {
            let request = request
                .header("authorization", "Bearer person")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"provider":"private@example.org"}"#))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            assert!(!String::from_utf8_lossy(&body).contains("private@example.org"));
        }
        assert!(state.accounts().await.is_empty());
    }

    #[tokio::test]
    async fn a_claude_rename_rechecks_the_address_after_daemon_startup() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let folder = home.join(".claude");
        std::fs::create_dir(&folder).unwrap();
        let state = DaemonState::new(Default::default(), None, None).with_home_dir(home.to_owned());
        state.set_local_token("person".into());
        let mut old = nearly_full_login();
        old.id = AccountId("claude:old".into());
        old.provider = vapor_proto::ProviderKind::Claude;
        old.label = "dev@example.org (local)".into();
        let mut expected = state.upsert_account(old).await.unwrap();
        assert!(!state.find_claude_folder().await);
        let app = router(state.clone());
        let mut login = expected.clone();
        login.id = AccountId("claude:dev-example".into());
        login.label = "Work".into();
        let body = serde_json::to_vec(&vapor_proto::AddLogin {
            account: login,
            claude: Some(vapor_proto::ClaudeAdd {
                address: "dev@example.org".into(),
                inferred_folder: Some(folder.to_str().unwrap().into()),
            }),
        })
        .unwrap();
        let add = || {
            app.clone().oneshot(
                Request::post("/v1/accounts/add/claude?allocate=true&relabel=true")
                    .header("authorization", "Bearer person")
                    .header("content-type", "application/json")
                    .body(Body::from(body.clone()))
                    .unwrap(),
            )
        };
        // [usage.actions] A stale suggestion from the command must leave the login alone.
        assert_eq!(add().await.unwrap().status(), StatusCode::CONFLICT);
        assert_eq!(state.accounts().await, [expected.clone()]);
        std::fs::write(
            home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"Dev@example.org"}}"#,
        )
        .unwrap();
        expected.config_dir = Some(folder.to_str().unwrap().into());
        expected.label = "Work".into();
        for _ in 0..2 {
            assert_eq!(add().await.unwrap().status(), StatusCode::OK);
            assert_eq!(state.accounts().await, [expected.clone()]);
        }
    }

    #[tokio::test]
    async fn a_new_login_is_read_at_once() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let app = router(state.clone());
        let add = async |mut login: serde_json::Value| {
            login["readiness"] = "ready".into();
            login["supports_images"] = true.into();
            login["active_sessions"] = 0.into();
            login["active_frontier_sessions"] = 0.into();
            let request = Request::post("/v1/accounts/new")
                .header("authorization", "Bearer person")
                .header("content-type", "application/json")
                .body(Body::from(login.to_string()));
            let answer = app.clone().oneshot(request.unwrap()).await;
            assert_eq!(answer.unwrap().status(), StatusCode::OK);
        };
        add(serde_json::json!({
            "id": "codex:a", "label": "a@example.test", "provider": "codex",
            "host_id": "elsewhere", "config_dir": std::env::temp_dir(),
        }))
        .await;
        assert!(!state.has_read_logins(), "it's on another machine");
        // Parked, so that no client starts here.
        add(serde_json::json!({
            "id": "antigravity:a", "label": "a@example.test", "provider": "antigravity",
            "facets": { vapor_proto::EXCLUSIVE_SLOT_FACET: { "state": "parked" } },
        }))
        .await;
        assert!(state.has_read_logins());
    }

    fn nearly_full_login() -> AccountRecord {
        let now = DaemonState::now_secs();
        let login = serde_json::json!({
            "id": "codex:a", "label": "a", "provider": "codex", "readiness": "ready",
            "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
            "usage": {
                "observed_at_secs": now, "groups": [], "earned_reset_available": false,
                "weekly": {
                    "used": 9_500, "resets_at_secs": now + 90_000, "window_secs": 604_800,
                },
            },
        });
        serde_json::from_value(login).unwrap()
    }

    #[tokio::test]
    async fn an_old_mission_wrapper_can_switch_only_to_its_own_lease_with_room_for_work() {
        use axum::body::{Body, to_bytes};
        use serde_json::json;
        use std::io::Write;
        use tower::ServiceExt;
        use vapor_os::private_file;

        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        let run = format!("mission-{:032x}", 1);
        let dir = home
            .path()
            .join(".local/state/vapor/mission-runs")
            .join(&run);
        private_file::create_dir(&dir, true).unwrap();
        let capability = "a".repeat(64);
        private_file::open(&dir.join("capability"), private_file::Create::New)
            .unwrap()
            .write_all(capability.as_bytes())
            .unwrap();
        state.upsert_account(nearly_full_login()).await.unwrap();
        let acquire = async |id: &str| {
            let ask = json!({
                "session_id": id, "host_id": "here", "provider": "codex", "tier": "standard",
                "exclude_accounts": [], "allow_model_fallback": false,
                "allow_cross_provider": false, "has_queued_images": false, "ttl_secs": 60,
            });
            state
                .acquire_lease(serde_json::from_value(ask).unwrap())
                .await
                .unwrap()
                .unwrap()
        };
        let lease = acquire(&run).await;
        let other = acquire("other").await;
        let check = async |token: LeaseToken, proof: &str| {
            let body = json!({"capability": proof, "lease": token, "model": "gpt-5"});
            let request = Request::post(format!("/v1/missions/runs/{run}/capacity"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = router(state.clone()).oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 32).await.unwrap();
            serde_json::from_slice::<bool>(&bytes).unwrap()
        };
        assert!(check(lease.token, &capability).await);
        state.connections_only_for_test(true);
        assert!(!check(lease.token, &capability).await);
        state.connections_only_for_test(false);
        assert!(!check(other.token, &capability).await);
        assert!(!check(lease.token, &"b".repeat(64)).await);
        state.mission_memory().note(true, 0);
        assert!(!check(lease.token, &capability).await);
        let mut second = nearly_full_login();
        second.id = AccountId("codex:b".into());
        second.label = "b".into();
        second.usage.as_mut().unwrap().weekly.as_mut().unwrap().used =
            vapor_proto::BasisPoints::ZERO;
        state.upsert_account(second).await.unwrap();
        assert!(check(lease.token, &capability).await);
        assert!(state.snapshot().await.leases.contains(&lease));
        state.release_lease(lease.token).await.unwrap();
        assert!(!check(lease.token, &capability).await);
        let next = acquire(&run).await;
        state
            .hold_account(&next.account_id, "held".into())
            .await
            .unwrap();
        assert!(!check(next.token, &capability).await);
    }

    /// The person can let a session use what is left for managers, and one that opens again
    /// can wait on a full login. The wrapper of a session that began under an earlier version
    /// sends and reads less.
    #[tokio::test]
    async fn a_login_with_little_or_no_room_goes_only_to_a_session_that_asks_for_it() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use serde_json::{Value, json};
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        state.upsert_account(nearly_full_login()).await.unwrap();
        state.mission_memory().note(true, 0);
        let post = |path: &str, body: &Value| {
            let request = Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let answer = router(state.clone()).oneshot(request);
            async {
                let bytes = to_bytes(answer.await.unwrap().into_body(), 4096)
                    .await
                    .unwrap();
                serde_json::from_slice::<Value>(&bytes).unwrap()
            }
        };
        let mut ask = json!({
            "session_id": "one", "host_id": "here", "provider": "codex", "tier": "standard",
            "exclude_accounts": [], "allow_model_fallback": false,
            "allow_cross_provider": false, "has_queued_images": false, "ttl_secs": 60,
        });
        assert_eq!(post("/v1/leases/acquire", &ask).await, Value::Null);
        ask["use_reserve"] = true.into();
        let lease = post("/v1/leases/acquire", &ask).await;
        assert_eq!(lease["account_id"], "codex:a");
        let renew = json!({"token": lease["token"], "ttl_secs": 60});
        // A mission waiting on connections cannot use the reserve. Let the
        // active wrapper stay on its login until the policy changes back.
        state.connections_only_for_test(true);
        let answer = post("/v1/leases/renew", &renew).await;
        assert_eq!(answer, json!({"renewed": true, "leave": false}));
        state.connections_only_for_test(false);
        for on in [true, false] {
            state.mission_memory().note(on, 0);
            let answer = post("/v1/leases/renew", &renew).await;
            assert_eq!(answer, json!({"renewed": true, "leave": on}));
        }
        let mut full = nearly_full_login();
        full.usage.as_mut().unwrap().weekly.as_mut().unwrap().used = vapor_proto::BasisPoints::FULL;
        state.upsert_account(full).await.unwrap();
        assert_eq!(post("/v1/leases/acquire", &ask).await, Value::Null);
        ask["at_limit"] = true.into();
        let lease = post("/v1/leases/acquire", &ask).await;
        assert_eq!(lease["account_id"], "codex:a");
    }

    #[tokio::test]
    async fn a_remote_listener_serves_neither_model_starts_nor_mission_capacity_checks() {
        use tower::ServiceExt;
        let app = scoped_router(
            DaemonState::new(Default::default(), None, None),
            Some("fixture".into()),
            false,
            HostRule::Remote,
        );
        for path in ["/v2/dispatch", "/v1/missions/runs/one/capacity"] {
            let req = axum::http::Request::post(path)
                .header("authorization", "Bearer fixture")
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap();
            let status = app.clone().oneshot(req).await.unwrap().status();
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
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
            "/v1/history/forget",
            "/v1/history/auto-summaries",
            "/v1/history/auto-summaries/selection",
            "/v1/mission",
            "/v1/missions/runs/one/capacity",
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

    proptest::proptest! {
        #[test]
        fn a_named_launch_never_decodes_as_an_unpinned_request(
            name in proptest::prop_oneof![".{0,64}", "claude|codex|antigravity|agy|grok|Codex"],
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
            let valid = vapor_proto::ProviderKind::ALL.iter().any(|kind| kind.as_str() == name)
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

    #[tokio::test]
    async fn only_a_known_caller_reads_the_texts_of_a_session() {
        use axum::body::{Body, to_bytes};
        use tower::ServiceExt;
        use vapor_proto::{
            AttachTaskRequest, AttentionKind, SessionActivity, SessionId, TaskAttention,
        };

        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person".into());
        let read = async |path: &str, token: &str, program: u32| {
            let request = Request::get(format!("/v1/{path}"))
                .header("authorization", format!("Bearer {token}"))
                .extension(ConnectInfo(Peer::Process(program)))
                .body(Body::empty())
                .unwrap();
            let reply = router(state.clone()).oneshot(request).await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
            String::from_utf8(body.to_vec()).unwrap()
        };
        let (here, elsewhere) = (std::process::id(), 1);
        let texts = ["the first request", "the next request", "hunter2"];
        let held = |body: &str| texts.map(|text| body.contains(text));

        // The wrapper of a new pane has no token, and needs what it sends to its client.
        let mut task = crate::missions::bench::task("one");
        task.title = "Move the database".into();
        task.prompt = texts[0].into();
        let resume = serde_json::json!({"id": "c", "prompt": texts[1]});
        task.facets.insert(vapor_proto::RESUME_FACET.into(), resume);
        state.hold_tasks().upsert(task);
        assert_eq!(
            held(&read("tasks/one", "", here).await),
            [true, true, false]
        );
        assert_eq!(held(&read("tasks", "", here).await), [false; 3]);

        let attach = local_wrapper(&state);
        let session = attach.session_id.clone();
        state.attach_task("one", attach).await.unwrap().unwrap();
        // The token of another session opens only that session's texts.
        state
            .hold_tasks()
            .upsert(crate::missions::bench::task("two"));
        let next = AttachTaskRequest {
            session_id: SessionId("another".into()),
            rex_block: Some("block:2".into()),
            ..local_wrapper(&state)
        };
        state.attach_task("two", next).await.unwrap().unwrap();
        let issue = |session: &str| state.tokens().issue(session, "report").unwrap().unwrap();
        let ((wrapper, own), (_, other)) = (issue(&session.0), issue("another"));
        let asks = TaskAttention {
            kind: AttentionKind::Permission,
            message: "Allow Bash: mysql --password=hunter2".into(),
            since_secs: 1,
        };
        let previous = asks.message.clone();
        for (activity, attention, saved) in [
            (SessionActivity::NeedsYou, Some(asks), None),
            (SessionActivity::Working, None, None),
            (SessionActivity::Working, None, Some(previous)),
        ] {
            let includes_question = attention.is_some() || saved.is_some();
            state.emit_event(PoolEvent::SessionStatus {
                session_id: session.clone(),
                activity,
                attention,
                detail: None,
            });
            // [queue.changed] Older daemons kept the prompt as a headline
            // after work resumed. Its contents need the same protection.
            if let Some(headline) = saved {
                let mut old = state.get_task("one").unwrap();
                assert!(old.attention.is_none());
                old.headline = headline;
                state.hold_tasks().upsert(old);
            }
            for path in ["tasks", "tasks/one"] {
                for (token, program) in [
                    ("", here),
                    ("guess", here),
                    (&*wrapper, elsewhere),
                    (&*other, here),
                ] {
                    let body = read(path, token, program).await;
                    assert_eq!(held(&body), [false; 3], "{body}");
                    assert_eq!(
                        body.contains("Allow Bash: mysql"),
                        includes_question,
                        "{body}"
                    );
                }
                for (token, program) in [("person", elsewhere), (&*wrapper, here), (&*own, here)] {
                    let body = read(path, token, program).await;
                    assert_eq!(held(&body), [true, true, includes_question], "{body}");
                }
            }
            // A search asks for no token.
            let found = read("search?q=database", "", here).await;
            assert_eq!(held(&found), [false; 3], "{found}");
            assert_eq!(
                found.contains("Allow Bash: mysql"),
                includes_question,
                "{found}"
            );
        }
    }

    #[tokio::test]
    async fn registering_the_same_wrapper_leaves_the_browser_request_visible() {
        let state = DaemonState::new(Default::default(), None, None);
        state.browser_fixture(true).await;
        let id = "session-wrapper";
        let mut wrapper = local_wrapper(&state);
        wrapper.session_id = vapor_proto::SessionId("wrapper".into());
        let mut body = serde_json::to_value(&wrapper).unwrap();
        body["options"] = serde_json::json!(vapor_providers::rex_recovery::Options {
            permissions: "off".into(),
            effort: Some("high".into()),
            ..Default::default()
        });
        let Json(attached) = attach_task(
            State(state.clone()),
            Path(id.into()),
            axum::Extension(HostRule::Socket),
            None,
            PrivateJson(serde_json::from_value(body).unwrap()),
        )
        .await
        .unwrap();
        let Json(adopted) = adopt_session(
            State(state.clone()),
            axum::Extension(HostRule::Socket),
            None,
            PrivateJson(WithOptions {
                choices: Default::default(),
                request: AdoptSessionRequest {
                    pid: wrapper.pid,
                    host_id: wrapper.host_id,
                    session_id: wrapper.session_id,
                    account_id: wrapper.account_id,
                    provider: ProviderKind::Codex,
                    cwd: "/w".into(),
                    rex_block: wrapper.rex_block,
                    rex_session: None,
                    native_session_id: None,
                },
            }),
        )
        .await
        .unwrap();
        let task = state.get_task(id).unwrap();
        assert!(!task.facets.contains_key("vapor.browser"));
        let started = state.presented_dispatch(DispatchResponse { task });
        for reply in [attached, adopted, started.task] {
            let options = &reply.facets[vapor_providers::session_options::FACET];
            assert_eq!(options["permissions"], "off");
            assert_eq!(options["effort"], "high");
            assert_eq!(reply.facets["vapor.browser"]["kind"], "handoff");
            assert!(reply.attention.is_some());
        }
        assert_eq!(state.vapor_store().unwrap().needs_you_count().unwrap(), 1);
    }
}
