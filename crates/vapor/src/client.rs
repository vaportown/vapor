// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Zero-dependency HTTP/1.1 client for `vapord` (TCP + Unix domain socket)
//! with optional standalone `LocalPoolStore` fallback (`~/.config/vapor/pool.json`).

pub(crate) mod spaces;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::TcpStream as StdTcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use vapor_core::contracts::{PoolTransport, RoutingPolicy};
use vapor_core::lease::{PoolLedger, RemoveAccountError};
use vapor_os::secrets::Zeroizing;
use vapor_proto::{
    AccountId, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest, AttachTaskRequest,
    ClaimResetResponse, ClaimResetStatus, DispatchRequest, DispatchResponse, EmitEventRequest,
    HandoffReceipt, HealthResponse, HoldAccountRequest, ImportAccountsResponse, Lease, LeaseToken,
    PluginInfo, PoolEvent, PoolSnapshot, ProviderKind, RemoveAccountConflict,
    RemoveAccountResponse, TaskRecord,
};
use vapor_providers::onboarding::{EnrollmentScan, LocalAccountInventory};

#[cfg(unix)]
use std::os::unix::net::UnixStream as StdUnixStream;
#[cfg(unix)]
use tokio::net::UnixStream;

/// Default `vapord` HTTP endpoint when `VAPOR_DAEMON_URL` is unset.
pub const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:7845";

/// A scoped client must never replace its credential with the local person's.
pub(crate) fn local_history_home(purpose: &str) -> Result<PathBuf, String> {
    if [AUTH_TOKEN_ENV, CLOUD_TOKEN_ENV]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err(format!("{purpose} requires the person's local client"));
    }
    local_person_home(purpose)
}

pub(crate) fn local_person_home(purpose: &str) -> Result<PathBuf, String> {
    let home = vapor_os::paths::local_client_home().ok_or("HOME is not set")?;
    // The person's local token must never be sent to an endpoint chosen by input.
    if std::env::var("VAPOR_DAEMON_URL")
        .is_ok_and(|v| v.trim_end_matches('/') != DEFAULT_DAEMON_URL)
    {
        return Err(format!("{purpose} runs on the default local Vapor host"));
    }
    require_person_context(purpose)?;
    Ok(home)
}

pub(crate) fn require_person_context(purpose: &str) -> Result<(), String> {
    if [
        SESSION_TOKEN_ENV,
        SESSION_CREDENTIAL_ENV,
        session_access::LINK_ENV,
        "VAPOR_SESSION_ID",
        "VAPOR_TASK_ID",
        "VAPOR_ACCOUNT_ID",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
    {
        return Err(format!("{purpose} requires the person's local client"));
    }
    Ok(())
}

/// Environment variable overriding the `vapord` URL.
pub const DAEMON_URL_ENV: &str = "VAPOR_DAEMON_URL";

/// Environment variable supplying a Bearer token for local or remote `vapord`.
pub const AUTH_TOKEN_ENV: &str = "VAPOR_AUTH_TOKEN";

/// Environment variable supplying a Vapor Cloud Bearer token.
pub const CLOUD_TOKEN_ENV: &str = "VAPOR_CLOUD_TOKEN";

mod input;
mod report;
pub(crate) use report::ReportCarry;
pub(crate) mod session_access;
mod session_approval;
pub(crate) mod session_summary;

// Share the Tokio task implementation across the wrapper's background jobs.
// Box once per task, outside the event and approval loops.
pub(crate) fn spawn_session_task(
    runtime: &tokio::runtime::Handle,
    task: impl std::future::Future<Output = ()> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let task: futures_util::future::BoxFuture<'static, ()> = Box::pin(task);
    runtime.spawn(task)
}

pub(crate) use report::{
    SESSION_CREDENTIAL_ENV, SESSION_CREDENTIAL_ENVS, SESSION_TOKEN_ENV, has_session_credential_env,
    local_token_path, read_token, session_token_from_env, session_token_from_env_strict,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const RESET_CLAIM_TIMEOUT: Duration = Duration::from_secs(60);

fn request_io_timeout(method: &str, path: &str) -> Duration {
    let route = path.split('?').next().unwrap_or(path);
    match (method, route) {
        ("POST", "/v1/routing/preview") => ROUTING_PREVIEW_TIMEOUT,
        ("POST", "/v1/dispatch") if path.contains("?beside=") => Duration::from_secs(60),
        ("POST", route)
            if route.starts_with("/v1/accounts/") && route.ends_with("/claim-reset") =>
        {
            RESET_CLAIM_TIMEOUT
        }
        _ => IO_TIMEOUT,
    }
}

#[test]
fn reset_claim_waits_for_the_provider_without_changing_other_response_deadlines() {
    assert_eq!(
        request_io_timeout("POST", "/v1/accounts/claude%3Awork/claim-reset?by=person"),
        RESET_CLAIM_TIMEOUT
    );
    assert_eq!(
        request_io_timeout("POST", "/v1/accounts/codex%3Awork/claim-reset"),
        RESET_CLAIM_TIMEOUT
    );
    assert_eq!(request_io_timeout("GET", "/v1/snapshot"), IO_TIMEOUT);
}

// Discovery can use 20 seconds on the host. A paired relay waits 30 seconds.
const ROUTING_PREVIEW_TIMEOUT: Duration = Duration::from_secs(35);

fn actor_io_timeout(method: &str, path: &str) -> Duration {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    match (method, route) {
        // The host may take 15 seconds each to project and verify a chapter prefix.
        ("GET", "/v1/history/chapters" | "/v1/history/turn") => Duration::from_secs(40),
        // Resolve the selected turn, capture one attachment, and check the revision again.
        ("GET", "/v1/history/attachment") => Duration::from_secs(55),
        ("POST", "/v1/history/session-summaries") => Duration::from_secs(10),
        // The catalog's four workers share one 20-second discovery deadline.
        ("GET", "/v1/history/auto-summaries/models")
        | ("POST", "/v1/history/auto-summaries" | "/v1/history/auto-summaries/selection") => {
            Duration::from_secs(25)
        }
        // A cold local model can use the host's whole 60-second inference budget.
        ("POST", "/v1/history/embed") => Duration::from_secs(70),
        ("GET", "/v1/history/prompts") if query.split('&').any(|param| param == "hybrid=true") => {
            Duration::from_secs(70)
        }
        // PR shepherd sweeps query GitHub for every tracked pull request.
        ("POST", "/v1/prs/sweep") => Duration::from_secs(90),
        _ => IO_TIMEOUT,
    }
}

// Keep local settings failures actionable without printing arbitrary error bodies.
fn settings_error(path: &str, status: u16, version: Option<&str>) -> Option<String> {
    let feature = match path {
        "/v1/history/auto-summaries" => "automatic summaries",
        "/v1/history/auto-summaries/models" | "/v1/history/auto-summaries/selection" => {
            "summary model selection"
        }
        "/v1/routing/review" => "routing review",
        _ => return None,
    };
    let message = match status {
        401 | 403 => "Open a personal terminal on this host to review these settings.".to_owned(),
        404 => {
            let running = version.filter(|v| {
                v.len() <= 40 && v.split('.').count() == 3
                    && v.split('.').all(|n| !n.is_empty() && n.bytes().all(|b|b.is_ascii_digit()))
            }).unwrap_or("unknown version");
            format!("The running host ({running}) doesn’t offer {feature}. This CLI is {}. Check `vapor daemon status`. If an update is pending, run `vapor daemon restart` when sessions and jobs are idle.", env!("CARGO_PKG_VERSION"))
        }
        409 if path == "/v1/routing/review" => "Routing changed or is managed on this host. Run `vapor routing review` before editing.".to_owned(),
        409 => "The summary settings changed or the selected model or effort is unavailable. Check `vapor history auto-summaries status` and `vapor history auto-summaries models`.".to_owned(),
        _ => format!("The host couldn’t confirm {feature}. Check the host and review the settings before trying again."),
    };
    Some(format!("{message} (HTTP {status})"))
}

/// Parsed daemon transport endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonEndpoint {
    Tcp {
        host: String,
        port: u16,
        base_path: String,
        tls: bool,
    },
    #[cfg(unix)]
    Unix { path: PathBuf, base_path: String },
}

impl DaemonEndpoint {
    /// Parses `http://host:port[/prefix]`, `https://host[:port][/prefix]`,
    /// or `unix:///path/to/vapord.sock`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty daemon URL".to_string());
        }
        if trimmed.chars().any(char::is_control) {
            return Err("daemon URL contains invalid control characters".to_string());
        }

        #[cfg(unix)]
        if let Some(rest) = trimmed
            .strip_prefix("unix://")
            .or_else(|| trimmed.strip_prefix("http+unix://"))
        {
            if rest.is_empty() {
                return Err(format!("missing Unix socket path in `{raw}`"));
            }
            return Ok(Self::Unix {
                path: PathBuf::from(rest),
                base_path: String::new(),
            });
        }

        if trimmed.chars().any(|ch| ch.is_ascii_whitespace()) || trimmed.contains(['\\', '#']) {
            return Err("daemon URL contains invalid whitespace, escape, or fragment".to_string());
        }

        let (tls, default_port, after_scheme) = if let Some(rest) = trimmed.strip_prefix("https://")
        {
            (true, 443u16, rest)
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            (false, 80u16, rest)
        } else {
            return Err(format!("unsupported daemon URL scheme in `{raw}`"));
        };

        let (authority, base_path) = match after_scheme.find('/') {
            Some(idx) => {
                let path = after_scheme[idx..].trim_end_matches('/').to_string();
                (&after_scheme[..idx], path)
            }
            None => (after_scheme, String::new()),
        };

        if authority.is_empty() {
            return Err(format!("missing host in `{raw}`"));
        }
        if authority.contains(['@', '?']) {
            return Err(
                "daemon URL must not contain user information or an authority query".to_string(),
            );
        }

        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            // IPv6 literal `[::1]:7845`
            let end = rest
                .find(']')
                .ok_or_else(|| format!("invalid IPv6 host in `{raw}`"))?;
            let host = &rest[..end];
            let port_part = &rest[end + 1..];
            let port = if let Some(p) = port_part.strip_prefix(':') {
                p.parse::<u16>()
                    .map_err(|e| format!("invalid port in `{raw}`: {e}"))?
            } else if port_part.is_empty() {
                default_port
            } else {
                return Err(format!("invalid authority in `{raw}`"));
            };
            (host.to_string(), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            let port = p
                .parse::<u16>()
                .map_err(|e| format!("invalid port in `{raw}`: {e}"))?;
            (h.to_string(), port)
        } else {
            (authority.to_string(), default_port)
        };

        if host.is_empty() {
            return Err(format!("empty host in `{raw}`"));
        }
        if authority.starts_with('[') {
            host.parse::<std::net::Ipv6Addr>()
                .map_err(|_| "invalid IPv6 daemon host".to_string())?;
        } else if !host
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-'))
        {
            return Err("invalid daemon host".to_string());
        }

        Ok(Self::Tcp {
            host,
            port,
            base_path,
            tls,
        })
    }

    pub(crate) fn is_local(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::Unix { .. } => true,
            Self::Tcp {
                host, base_path, ..
            } => {
                base_path.is_empty()
                    && (host.eq_ignore_ascii_case("localhost")
                        || host
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback()))
            }
        }
    }

    /// Returns the WebSocket URL for `/v1/events` (`ws://` for HTTP, `wss://` for HTTPS).
    /// Returns `None` for Unix domain sockets.
    pub fn events_ws_url(&self) -> Option<String> {
        match self {
            Self::Tcp {
                host,
                port,
                base_path,
                tls,
            } => {
                let scheme = if *tls { "wss" } else { "ws" };
                let default_port = if *tls { 443 } else { 80 };
                let host_fmt = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                let authority = if *port == default_port {
                    host_fmt
                } else {
                    format!("{host_fmt}:{port}")
                };
                Some(format!("{scheme}://{authority}{base_path}/v1/events"))
            }
            #[cfg(unix)]
            Self::Unix { .. } => None,
        }
    }

    /// Returns `true` if this endpoint uses HTTPS/TLS.
    pub fn is_tls(&self) -> bool {
        matches!(self, Self::Tcp { tls: true, .. })
    }

    /// Compares origins without paths; saved cloud credentials never cross origins.
    pub fn same_origin(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Tcp {
                    host: a,
                    port: ap,
                    tls: at,
                    ..
                },
                Self::Tcp {
                    host: b,
                    port: bp,
                    tls: bt,
                    ..
                },
            ) => a.eq_ignore_ascii_case(b) && ap == bp && at == bt,
            #[cfg(unix)]
            (Self::Unix { path: a, .. }, Self::Unix { path: b, .. }) => a == b,
            #[cfg(unix)]
            _ => false,
        }
    }

    pub(crate) fn host_header(&self) -> String {
        match self {
            Self::Tcp {
                host, port, tls, ..
            } => {
                let default_port = if *tls { 443 } else { 80 };
                let host_fmt = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                if *port == default_port {
                    host_fmt
                } else {
                    format!("{host_fmt}:{port}")
                }
            }
            #[cfg(unix)]
            Self::Unix { .. } => "localhost".to_string(),
        }
    }

    pub(crate) fn surface_target(&self) -> io::Result<(String, bool)> {
        match self {
            Self::Tcp { tls, base_path, .. } => {
                let scheme = if *tls { "https" } else { "http" };
                Ok((
                    format!("{scheme}://{}{base_path}", self.host_header()),
                    base_path == "/api/relay",
                ))
            }
            #[cfg(unix)]
            Self::Unix { path, .. } => Ok((
                format!(
                    "unix://{}",
                    path.to_str()
                        .ok_or_else(|| io::Error::other("invalid Unix socket path"))?
                ),
                false,
            )),
        }
    }

    fn full_path(&self, path: &str) -> String {
        let base = match self {
            Self::Tcp { base_path, .. } => base_path.as_str(),
            #[cfg(unix)]
            Self::Unix { base_path, .. } => base_path.as_str(),
        };
        if base.is_empty() {
            path.to_string()
        } else {
            format!("{base}{path}")
        }
    }
}

/// On-disk JSON representation for standalone `~/.config/vapor/pool.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedPool {
    #[serde(default)]
    accounts: Vec<AccountRecord>,
    #[serde(default)]
    policy: RoutingPolicy,
    #[serde(default)]
    handoffs: Vec<HandoffReceipt>,
}

fn removal_conflict(id: &AccountId, count: Option<u32>) -> String {
    let sessions = match count {
        Some(1) => "one active session".to_owned(),
        Some(n) => format!("{n} active sessions"),
        None => "active sessions".to_owned(),
    };
    format!(
        "Harness `{}` has {sessions}. Check `vapor sessions` and wait for the work to finish before removal.",
        id.0
    )
}

/// Standalone local pool backed by `PoolLedger` and optional JSON file persistence.
#[derive(Debug)]
pub struct LocalPoolStore {
    path: Option<PathBuf>,
    state: Mutex<LocalPoolState>,
}

#[derive(Debug)]
struct LocalPoolState {
    ledger: PoolLedger,
    policy: RoutingPolicy,
    handoffs: Vec<HandoffReceipt>,
}

impl LocalPoolStore {
    /// Creates an in-memory local pool (no disk persistence).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(LocalPoolState {
                ledger: PoolLedger::new(),
                policy: RoutingPolicy::default(),
                handoffs: Vec::new(),
            }),
        }
    }

    /// Opens or initializes a local pool backed by `path` (e.g. `~/.config/vapor/pool.json`).
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let mut ledger = PoolLedger::new();
        let mut policy = RoutingPolicy::default();
        let mut handoffs = Vec::new();

        if path.as_os_str().is_empty() {
            return Err("Missing local pool path".into());
        }
        let file = match vapor_os::private_file::profile::open_entry(&path) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(format!(
                    "failed to open local pool `{}`: {error}",
                    path.display()
                ));
            }
        };
        if let Some(file) = file {
            let raw = io::read_to_string(file)
                .map_err(|e| format!("failed to read local pool `{}`: {e}", path.display()))?;
            if !raw.trim().is_empty() {
                let persisted: PersistedPool = serde_json::from_str(&raw)
                    .map_err(|e| format!("failed to parse local pool `{}`: {e}", path.display()))?;
                for mut acc in persisted.accounts {
                    if vapor_providers::onboarding::is_retired_managed_codex(&acc) {
                        continue;
                    }
                    // A persisted file cannot attest to the current provider sign-in.
                    acc.facets.remove(vapor_proto::NATIVE_LOGIN);
                    ledger.upsert_account(acc);
                }
                policy = persisted.policy;
                handoffs = persisted.handoffs;
            }
        }

        Ok(Self {
            path: Some(path),
            state: Mutex::new(LocalPoolState {
                ledger,
                policy,
                handoffs,
            }),
        })
    }

    /// Returns the default local pool path or an empty path without an absolute profile.
    /// Never source local accounts from a project or a relative home.
    pub fn default_path() -> PathBuf {
        vapor_os::paths::local_client_home()
            .filter(|home| home.is_absolute())
            .map(|home| home.join(".config/vapor/pool.json"))
            .unwrap_or_default()
    }

    /// Returns the configured persistence path, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Inserts or updates an account and persists to disk if a path is configured.
    pub fn upsert_account(&self, account: AccountRecord) -> Result<AccountRecord, String> {
        self.save_account(account, false)
    }

    fn save_account(
        &self,
        mut account: AccountRecord,
        allocate: bool,
    ) -> Result<AccountRecord, String> {
        account.facets.remove(vapor_proto::NATIVE_LOGIN);
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        if allocate {
            let _ = vapor_providers::onboarding::prepare_add(
                &mut guard.ledger,
                &mut account,
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .and_then(|home| vapor_providers::host_identity::load_host_id(&home))
                    .as_ref(),
            );
        }
        let id = account.id.clone();
        guard.ledger.upsert_account(account);
        let stored = guard
            .ledger
            .get_account(&id)
            .cloned()
            .ok_or_else(|| "added harness missing from the ledger".to_string())?;
        self.persist_locked(&guard)?;
        Ok(stored)
    }

    /// Insert-only import of discovered accounts into the local pool.
    pub fn import_accounts(
        &self,
        discovered: LocalAccountInventory,
    ) -> Result<ImportAccountsResponse, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let applied = discovered.apply(&mut guard.ledger, now_secs());
        if !applied.changed.is_empty() {
            self.persist_locked(&guard)?;
        }
        Ok(applied.response)
    }

    /// Marks an account as `Held` in the local pool without clobbering `usage`.
    pub fn hold_account(&self, id: &AccountId, reason: String) -> Result<AccountRecord, String> {
        self.hold_account_until(id, reason, None)
    }

    /// Holds a harness, until `until` (Unix seconds) when given, when the hold lifts by
    /// itself.
    pub fn hold_account_until(
        &self,
        id: &AccountId,
        reason: String,
        until: Option<u64>,
    ) -> Result<AccountRecord, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let updated = guard
            .ledger
            .set_account_readiness(id, vapor_core::ranking::hold_readiness(reason, until))
            .ok_or_else(|| format!("harness `{}` not found", id.0))?;
        self.persist_locked(&guard)?;
        Ok(updated)
    }

    /// Releases a hold after verifying the local enrollment's Claude sign-in when applicable.
    pub fn unhold_account(&self, id: &AccountId) -> Result<AccountRecord, String> {
        use vapor_providers::claude_auth;
        let (revision, profile) = {
            let guard = self
                .state
                .lock()
                .map_err(|_| "pool mutex poisoned".to_owned())?;
            let row = guard
                .ledger
                .get_account(id)
                .ok_or_else(|| format!("harness `{}` not found", id.0))?;
            let profile = std::env::var_os("HOME").and_then(|home| {
                let home = Path::new(&home);
                let path = claude_auth::enrolled_profile(row, home)?;
                let host = vapor_providers::host_identity::load_host_id(home);
                let matches = |h: &vapor_proto::HostId| {
                    Some(h) == host.as_ref() || h.0 == vapor_providers::import::local_hostname()
                };
                (row.host_id.as_ref().is_none_or(matches)
                    && row
                        .pinned_host
                        .as_ref()
                        .is_none_or(|h| h.0 == "local" || matches(h)))
                .then(|| path.to_owned())
            });
            (guard.ledger.account_revision(id), profile)
        };
        let native = profile.map(|p| {
            claude_auth::readiness(
                claude_auth::status(&claude_auth::bin(), &p, Duration::from_secs(3)).as_ref(),
            )
        });
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_owned())?;
        let updated =
            claude_auth::finish_unhold(&mut guard.ledger, id, revision, native, now_secs())
                .ok_or_else(|| format!("harness `{}` not found", id.0))?;
        self.persist_locked(&guard)?;
        Ok(updated)
    }

    /// Removes an account from the local pool (never touching disk profiles).
    pub fn remove_account(
        &self,
        id: &AccountId,
        force: bool,
    ) -> Result<RemoveAccountResponse, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let revoked = guard
            .ledger
            .remove_account(id, force)
            .map_err(|err| match err {
                RemoveAccountError::NotFound => format!("harness `{}` not found", id.0),
                RemoveAccountError::ActiveSessions(n) => removal_conflict(id, Some(n)),
            })?;
        self.persist_locked(&guard)?;
        Ok(RemoveAccountResponse {
            removed: true,
            revoked_leases: revoked.len() as u32,
        })
    }

    /// Returns a current `PoolSnapshot`.
    pub fn snapshot(&self) -> Result<PoolSnapshot, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let now = now_secs();
        let _ = guard.ledger.expire_stale(now);
        let mut snap = guard.ledger.snapshot(now);
        snap.metadata
            .insert("mode".to_string(), "local".to_string());
        Ok(snap)
    }

    /// Records a committed handoff receipt.
    pub fn record_handoff(&self, receipt: HandoffReceipt) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        guard.handoffs.push(receipt);
        self.persist_locked(&guard)
    }

    /// Returns recorded handoff receipts.
    pub fn handoffs(&self) -> Result<Vec<HandoffReceipt>, String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        Ok(guard.handoffs.clone())
    }

    fn persist_locked(&self, state: &LocalPoolState) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        use std::io::Write;
        use vapor_os::private_file::{self, Create, profile};
        let _parent = profile::hold_parent_for_write(path)
            .map_err(|e| format!("failed to open local pool directory: {e}"))?;
        let persisted = PersistedPool {
            accounts: state.ledger.accounts().cloned().collect(),
            policy: state.policy.clone(),
            handoffs: state.handoffs.clone(),
        };
        let payload = serde_json::to_vec_pretty(&persisted)
            .map_err(|e| format!("failed to serialize local pool: {e}"))?;

        let mut nonce = [0; 8];
        vapor_os::secrets::fill_random(&mut nonce).map_err(|e| e.to_string())?;
        let tmp = path.with_extension(format!("json.tmp.{:016x}", u64::from_le_bytes(nonce)));
        let mut staged = private_file::open(&tmp, Create::New)
            .map_err(|e| format!("failed to create a staged local pool: {e}"))?;
        let write = staged.write_all(&payload);
        drop(staged);
        write.and_then(|()| fs::rename(&tmp, path)).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to save local pool `{}`: {e}", path.display())
        })
    }
}

impl PoolTransport for LocalPoolStore {
    fn acquire_lease(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let now = now_secs();
        let _ = guard.ledger.expire_stale(now);
        let policy = guard.policy.clone();
        let slot = vapor_providers::antigravity::slot_admission(&guard.ledger, &req, true, || {
            vapor_os::paths::local_client_home()
                .and_then(|home| vapor_providers::host_identity::load_host_id(&home))
        });
        let selection = vapor_core::lease::LeaseSelection {
            slot: &slot,
            ..Default::default()
        };
        Ok(guard
            .ledger
            .acquire_with_selection(&req, now, &policy, selection))
    }

    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let now = now_secs();
        let _ = guard.ledger.expire_stale(now);
        Ok(guard.ledger.renew(token, now, ttl_secs))
    }

    fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let _ = guard.ledger.release(token);
        Ok(())
    }

    fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let now = now_secs();
        let _ = guard.ledger.expire_stale(now);
        Ok(guard.ledger.accounts_at(now).collect())
    }
}

/// Whether the host retired messages from the previous conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxReset {
    Cleared,
    Unsupported,
}

/// Client for `vapord` over HTTP/1.1 (TCP, TLS/HTTPS, or Unix socket) with optional local fallback.
#[derive(Clone)]
pub struct VaporClient {
    endpoint: Option<DaemonEndpoint>,
    fallback: Option<Arc<LocalPoolStore>>,
    bearer_token: Option<String>,
    /// The wrapper's lifecycle reports, and the wrapper token they hold in memory.
    reports: Arc<report::Reports>,
}

impl std::fmt::Debug for VaporClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaporClient")
            .field("endpoint", &self.endpoint)
            .field("fallback", &self.fallback)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

#[derive(Debug, Serialize)]
struct RenewLeaseBody {
    token: LeaseToken,
    ttl_secs: u64,
}

#[derive(Debug, Deserialize)]
struct RenewLeaseResponse {
    renewed: bool,
}

#[derive(Debug, Serialize)]
struct ReleaseLeaseBody {
    token: LeaseToken,
}

impl VaporClient {
    /// Creates a client using `VAPOR_DAEMON_URL` (default `http://127.0.0.1:7845`)
    /// with optional Bearer token (`VAPOR_AUTH_TOKEN`, `VAPOR_CLOUD_TOKEN`, or
    /// `~/.config/vapor/cloud.json` for HTTPS endpoints) and fallback to `~/.config/vapor/pool.json`.
    pub fn from_env() -> Result<Self, String> {
        let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.to_string());
        let endpoint = DaemonEndpoint::parse(&url)?;
        let bearer_token = resolve_env_bearer_token(&endpoint);
        let path = LocalPoolStore::default_path();
        let fallback = (!path.as_os_str().is_empty())
            .then(|| LocalPoolStore::open(path))
            .transpose()?;
        Ok(Self {
            endpoint: Some(endpoint),
            fallback: fallback.map(Arc::new),
            bearer_token,
            reports: Arc::new(report::Reports::from_env()),
        })
    }

    /// Creates a lightweight client targeting the local daemon (`VAPOR_DAEMON_URL` or
    /// `http://127.0.0.1:7845`) without opening or parsing `~/.config/vapor/pool.json`.
    pub fn local_from_env() -> Result<Self, String> {
        let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.to_string());
        let endpoint = DaemonEndpoint::parse(&url)?;
        if !endpoint.is_local() {
            return Err("local vapord endpoint required".to_string());
        }
        let bearer_token = resolve_env_bearer_token(&endpoint);
        Ok(Self {
            endpoint: Some(endpoint),
            fallback: None,
            bearer_token,
            reports: Arc::new(report::Reports::from_env()),
        })
    }

    /// Creates a client targeting `daemon_url` with an optional local pool fallback.
    pub fn new(daemon_url: &str, fallback: Option<LocalPoolStore>) -> Result<Self, String> {
        let endpoint = DaemonEndpoint::parse(daemon_url)?;
        Ok(Self {
            endpoint: Some(endpoint),
            fallback: fallback.map(Arc::new),
            bearer_token: None,
            reports: Arc::new(report::Reports::from_env()),
        })
    }

    /// Creates a standalone client backed solely by a `LocalPoolStore`.
    pub fn standalone(local: LocalPoolStore) -> Self {
        Self {
            endpoint: None,
            fallback: Some(Arc::new(local)),
            bearer_token: None,
            reports: Arc::new(report::Reports::from_env()),
        }
    }

    /// Attaches an optional Bearer token sent as `Authorization: Bearer <token>`.
    pub fn with_bearer_token(mut self, token: Option<String>) -> Self {
        self.bearer_token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        self
    }

    /// Returns the configured Bearer token, if any.
    pub fn bearer_token(&self) -> Option<&str> {
        self.bearer_token.as_deref()
    }

    /// Returns the configured daemon endpoint, if any.
    /// The report roles this wrapper holds, for the copy of Vapor it hands its session
    /// to. Call from a thread outside the async runtime.
    pub(crate) fn report_carry(&self) -> report::ReportCarry {
        self.reports.carry()
    }

    /// Takes over report roles an earlier copy of Vapor in this process held. Call
    /// before the first report.
    pub(crate) fn adopt_report_carry(&self, carry: report::ReportCarry) {
        self.reports.adopt(carry, self.endpoint());
    }

    pub fn endpoint(&self) -> Option<&DaemonEndpoint> {
        self.endpoint.as_ref()
    }

    pub(crate) fn session_access_endpoint(&self) -> Option<&DaemonEndpoint> {
        self.endpoint().filter(|ep| self.reports.can_enroll(ep))
    }

    pub async fn surface_feed(&self) -> Option<crate::surface_session::SurfaceFeed> {
        crate::surface_session::SurfaceFeed::open(self.endpoint.as_ref()?, self.bearer_token())
            .await
            .ok()
    }

    pub fn allows_standalone_view(&self) -> bool {
        self.endpoint.as_ref().is_none_or(DaemonEndpoint::is_local)
    }

    pub fn standalone_snapshot(&self) -> Option<PoolSnapshot> {
        self.fallback
            .as_ref()
            .and_then(|store| store.snapshot().ok())
    }

    pub(crate) fn standalone_path(&self) -> Option<&Path> {
        self.fallback.as_ref()?.path()
    }

    async fn surface_read(
        &self,
        ep: &DaemonEndpoint,
        resource: &str,
    ) -> Result<HttpResponse, crate::surface_session::ReadFailure> {
        if let Some(response) =
            crate::surface_session::fetch(ep, self.bearer_token(), resource).await?
        {
            return Ok(response);
        }
        self.req_async(ep, "GET", &format!("/v1/{resource}"), None)
            .await
            .map_err(crate::surface_session::ReadFailure::Unavailable)
    }

    async fn req_async(
        &self,
        ep: &DaemonEndpoint,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        let io_timeout = request_io_timeout(method, path);
        http_request_async_with_auth(
            ep,
            method,
            path,
            body,
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            io_timeout,
        )
        .await
    }

    fn req_sync(
        &self,
        ep: &DaemonEndpoint,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        http_request_sync_with_auth(ep, method, path, body, self.bearer_token.as_deref())
    }

    /// Checks whether `vapord` is reachable and healthy (`GET /v1/health`).
    pub async fn health(&self) -> Result<bool, String> {
        Ok(self.health_info().await?.is_some())
    }

    /// Setup needs a live snapshot. A refusal can offer service setup, but a
    /// timeout, denial, or malformed response cannot establish that it's stopped.
    pub(crate) async fn setup_snapshot(&self) -> Result<Option<PoolSnapshot>, &'static str> {
        let endpoint = self
            .endpoint()
            .filter(|ep| ep.is_local())
            .ok_or("Open Vapor on the host that runs your coding client.")?;
        let reply = dispatch_http(
            endpoint,
            "GET",
            "/v1/snapshot",
            None,
            self.bearer_token(),
            CONNECT_TIMEOUT,
            IO_TIMEOUT,
        )
        .await;
        match reply {
            Err(RequestFailure::Connect(e)) if e.kind() == io::ErrorKind::ConnectionRefused => Ok(None),
            Err(_) => Err("The service did not answer. Wait for it to start, then retry."),
            Ok(response) if response.status == 200 => serde_json::from_slice(&response.body)
                .map(Some)
                .map_err(|_| "The service returned an unreadable list of harnesses. Check the local Vapor version and retry."),
            Ok(response) if matches!(response.status, 401 | 403) => {
                Err("The service denied access. Check the local service settings and retry.")
            }
            Ok(_) => Err("The service could not list harnesses. Check the local service and retry."),
        }
    }

    /// Fetches `GET /v1/health` from `vapord`, returning `Ok(None)` if unreachable or non-2xx.
    pub async fn health_info(&self) -> Result<Option<HealthResponse>, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(None);
        };
        match self.req_async(ep, "GET", "/v1/health", None).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                if let Ok(parsed) = serde_json::from_slice::<HealthResponse>(&resp.body) {
                    Ok(Some(parsed))
                } else {
                    Ok(Some(HealthResponse {
                        status: "ok".to_string(),
                        version: "unknown".to_string(),
                    }))
                }
            }
            Ok(_) | Err(_) => Ok(None),
        }
    }

    /// Fetches the current `PoolSnapshot` (`GET /v1/snapshot`), falling back locally if configured.
    pub async fn snapshot(&self) -> Result<PoolSnapshot, String> {
        if let Some(ep) = &self.endpoint {
            match self.surface_read(ep, "snapshot").await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid snapshot JSON from vapord: {e}"));
                }
                Ok(resp) => {
                    return Err(format!("vapord /v1/snapshot returned HTTP {}", resp.status));
                }
                Err(crate::surface_session::ReadFailure::Invalid(error)) => return Err(error),
                Err(crate::surface_session::ReadFailure::Unavailable(err)) => {
                    if self.allows_standalone_view()
                        && let Some(fb) = &self.fallback
                    {
                        return fb.snapshot();
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .snapshot()
    }

    /// Triggers an immediate probe on `vapord` (`POST /v1/probe`) and returns the refreshed
    /// `PoolSnapshot`, falling back to `self.snapshot().await` if the daemon is unreachable.
    pub async fn probe(&self) -> Result<PoolSnapshot, String> {
        if let Some(ep) = &self.endpoint {
            match self.req_async(ep, "POST", "/v1/probe", None).await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if resp.body.is_empty() {
                        return self.snapshot().await;
                    }
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid probe snapshot JSON from vapord: {e}"));
                }
                Ok(resp) => {
                    return Err(format!("vapord /v1/probe returned HTTP {}", resp.status));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.snapshot();
                    }
                    return Err(err);
                }
            }
        }
        self.snapshot().await
    }

    /// Inserts or updates an account in `vapord` (`POST /v1/accounts`), falling back locally.
    pub async fn upsert_account(&self, account: &AccountRecord) -> Result<AccountRecord, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(account)
                .map_err(|e| format!("failed to serialize harness: {e}"))?;
            match self
                .req_async(ep, "POST", "/v1/accounts", Some(&body))
                .await
            {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if resp.body.is_empty() {
                        return Ok(account.clone());
                    }
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid harness JSON from vapord: {e}"));
                }
                Ok(resp) => {
                    return Err(format!("vapord /v1/accounts returned HTTP {}", resp.status));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.upsert_account(account.clone());
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .upsert_account(account.clone())
    }

    /// A new harness may need a suffix. A lost reply cannot be retried as an upsert.
    pub(crate) async fn add_harness(
        &self,
        account: &AccountRecord,
    ) -> Result<AccountRecord, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(account).map_err(|e| e.to_string())?;
            match dispatch_http(
                ep,
                "POST",
                "/v1/accounts/new",
                Some(&body),
                self.bearer_token.as_deref(),
                CONNECT_TIMEOUT,
                Duration::from_secs(30),
            )
            .await
            {
                Ok(response) if (200..300).contains(&response.status) => {
                    return serde_json::from_slice(&response.body)
                        .map_err(|_| "Invalid harness response.".to_owned());
                }
                Ok(response) => {
                    return Err(format!(
                        "vapord /v1/accounts/new returned HTTP {}",
                        response.status
                    ));
                }
                Err(RequestFailure::Connect(error))
                    if self.allows_standalone_view()
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                        ) => {}
                Err(error) => return Err(error.message()),
            }
        }
        self.fallback
            .as_ref()
            .ok_or("No local pool configured")?
            .save_account(account.clone(), true)
    }

    /// Triggers insert-only local account discovery and import (`POST /v1/accounts/import`),
    /// falling back locally if `vapord` is unreachable.
    pub async fn import_accounts(&self) -> Result<ImportAccountsResponse, String> {
        if let Some(ep) = &self.endpoint {
            let result = dispatch_http(
                ep,
                "POST",
                "/v1/accounts/import",
                None,
                self.bearer_token.as_deref(),
                CONNECT_TIMEOUT,
                Duration::from_secs(35),
            )
            .await;
            match result {
                Ok(reply) if (200..300).contains(&reply.status) => {
                    return serde_json::from_slice(&reply.body)
                        .map_err(|e| format!("Invalid import response: {e}"));
                }
                Ok(reply) => {
                    return Err(format!(
                        "vapord /v1/accounts/import returned HTTP {}",
                        reply.status
                    ));
                }
                Err(RequestFailure::Connect(error))
                    if self.allows_standalone_view()
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                        ) => {}
                Err(error) => return Err(error.message()),
            }
        }
        let fb = self
            .fallback
            .as_ref()
            .ok_or_else(|| "No local pool configured".to_owned())?;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME environment variable is not set".to_owned())?;
        let scan = {
            let pool = fb
                .state
                .lock()
                .map_err(|_| "pool mutex poisoned".to_owned())?;
            EnrollmentScan::new(&pool.ledger)
        };
        let discovered = tokio::task::spawn_blocking(move || scan.discover(&home))
            .await
            .map_err(|e| e.to_string())?;
        fb.import_accounts(discovered)
    }

    /// Renews a Claude Code sign-in through Vapor Browser
    /// (`POST /v1/accounts/{id}/renew-sign-in`). Waits up to 11 minutes, the
    /// renewal's own limit plus a margin.
    pub async fn renew_sign_in(
        &self,
        account_id: &AccountId,
    ) -> Result<vapor_proto::RenewSignInResponse, String> {
        let endpoint = self
            .endpoint
            .as_ref()
            .ok_or("Start the local Vapor daemon to renew a sign-in")?;
        let path = format!(
            "/v1/accounts/{}/renew-sign-in",
            encode_path_segment(&account_id.0)
        );
        let response = http_request_async_with_auth(
            endpoint,
            "POST",
            &path,
            Some(b"{}"),
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            Duration::from_secs(660),
        )
        .await?;
        if response.status != 200 {
            return Err(format!(
                "The sign-in renewal returned HTTP {}.",
                response.status
            ));
        }
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())
    }

    /// Switches this host's exclusive login slot (such as Antigravity) to `account_id`
    /// through Vapor Browser (`POST /v1/accounts/{id}/activate`).
    pub async fn activate_slot(
        &self,
        account_id: &AccountId,
    ) -> Result<vapor_proto::SwitchSlotResponse, String> {
        let endpoint = self
            .endpoint
            .as_ref()
            .ok_or("Start the local Vapor daemon to switch a harness login slot")?;
        let path = format!(
            "/v1/accounts/{}/activate",
            encode_path_segment(&account_id.0)
        );
        let response = http_request_async_with_auth(
            endpoint,
            "POST",
            &path,
            Some(b"{}"),
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            Duration::from_secs(660),
        )
        .await?;
        if response.status != 200 {
            return Err(format!(
                "The harness switch returned HTTP {}.",
                response.status
            ));
        }
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())
    }

    /// Reads the per-harness health comparison report and live pool fuel horizon
    /// (`GET /v1/accounts/health`).
    pub async fn health_report(
        &self,
        provider: Option<ProviderKind>,
    ) -> Result<vapor_proto::HealthComparisonReport, String> {
        let endpoint = self
            .endpoint
            .as_ref()
            .ok_or("Start the local Vapor daemon to inspect harness health")?;
        let path = match provider {
            Some(p) => format!("/v1/accounts/health?provider={}", p.as_str()),
            None => "/v1/accounts/health".to_string(),
        };
        let response = self.req_async(endpoint, "GET", &path, None).await?;
        if response.status != 200 {
            return Err(format!("Harness health returned HTTP {}.", response.status));
        }
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())
    }

    /// Reads usage resets and reached limits kept for each harness, or for `harness`,
    /// since `since_secs` (`GET /v1/harnesses/resets`).
    pub async fn quota_history(
        &self,
        harness: Option<&str>,
        since_secs: u64,
    ) -> Result<vapor_proto::HarnessQuotaHistory, String> {
        let endpoint = self
            .endpoint
            .as_ref()
            .ok_or("Start the local Vapor daemon to read harness resets")?;
        let mut path = format!("/v1/harnesses/resets?since_secs={since_secs}");
        if let Some(harness) = harness {
            path.push_str("&harness=");
            path.push_str(&encode_path_segment(harness));
        }
        let response = self.req_async(endpoint, "GET", &path, None).await?;
        if response.status != 200 {
            return Err(format!("Harness resets returned HTTP {}.", response.status));
        }
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())
    }

    /// Places an account into `Held` state (`POST /v1/accounts/{id}/hold`), falling back locally.
    pub async fn hold_account(
        &self,
        account_id: &AccountId,
        reason: Option<&str>,
    ) -> Result<AccountRecord, String> {
        self.hold_account_until(account_id, reason, None).await
    }

    /// Holds a harness (`POST /v1/accounts/{id}/hold`), until `until` (Unix seconds) when
    /// given, when the hold lifts by itself. Falls back to the local pool.
    pub async fn hold_account_until(
        &self,
        account_id: &AccountId,
        reason: Option<&str>,
        until: Option<u64>,
    ) -> Result<AccountRecord, String> {
        let resolved_reason = reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or("held by operator")
            .to_string();

        if let Some(ep) = &self.endpoint {
            let path = format!("/v1/accounts/{}/hold", encode_path_segment(&account_id.0));
            let body = serde_json::to_vec(&HoldAccountRequest {
                reason: Some(resolved_reason.clone()),
                until_secs: until,
            })
            .map_err(|e| format!("failed to serialize hold request: {e}"))?;
            match self.req_async(ep, "POST", &path, Some(&body)).await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid harness JSON from vapord: {e}"));
                }
                Ok(resp) if resp.status == 404 => {
                    return Err(format!("harness `{}` not found", account_id.0));
                }
                Ok(resp) => {
                    return Err(format!("vapord {path} returned HTTP {}", resp.status));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.hold_account_until(account_id, resolved_reason, until);
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .hold_account_until(account_id, resolved_reason, until)
    }

    /// Releases an operator hold (`POST /v1/accounts/{id}/unhold`), falling back locally.
    pub async fn unhold_account(&self, account_id: &AccountId) -> Result<AccountRecord, String> {
        if let Some(ep) = &self.endpoint {
            let path = format!("/v1/accounts/{}/unhold", encode_path_segment(&account_id.0));
            match self.req_async(ep, "POST", &path, None).await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid harness JSON from vapord: {e}"));
                }
                Ok(resp) if resp.status == 404 => {
                    return Err(format!("harness `{}` not found", account_id.0));
                }
                Ok(resp) => {
                    return Err(format!("vapord {path} returned HTTP {}", resp.status));
                }
                Err(err) if self.fallback.is_none() => return Err(err),
                Err(_) => {}
            }
        }
        let store = self
            .fallback
            .clone()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_owned())?;
        let id = account_id.clone();
        tokio::task::spawn_blocking(move || store.unhold_account(&id))
            .await
            .map_err(|e| e.to_string())?
    }

    /// Removes an account from the pool (`DELETE /v1/accounts/{id}[?force=true]`), falling back locally.
    pub async fn remove_account(
        &self,
        account_id: &AccountId,
        force: bool,
    ) -> Result<RemoveAccountResponse, String> {
        if let Some(ep) = &self.endpoint {
            let base = format!("/v1/accounts/{}", encode_path_segment(&account_id.0));
            let path = if force {
                format!("{base}?force=true")
            } else {
                base
            };
            match self.req_async(ep, "DELETE", &path, None).await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid remove response JSON from vapord: {e}"));
                }
                Ok(resp) if resp.status == 404 => {
                    return Err(format!("harness `{}` not found", account_id.0));
                }
                Ok(resp) if resp.status == 409 => {
                    let count = serde_json::from_slice::<RemoveAccountConflict>(&resp.body)
                        .ok()
                        .map(|conflict| conflict.active_sessions);
                    return Err(removal_conflict(account_id, count));
                }
                Ok(resp) => {
                    return Err(format!("vapord {path} returned HTTP {}", resp.status));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.remove_account(account_id, force);
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .remove_account(account_id, force)
    }

    /// Acquires a lease from `vapord` (`POST /v1/leases/acquire`), falling back locally.
    pub async fn acquire_lease(&self, req: &AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(req)
                .map_err(|e| format!("failed to serialize acquire request: {e}"))?;
            match self
                .req_async(ep, "POST", "/v1/leases/acquire", Some(&body))
                .await
            {
                Ok(resp) if resp.status == 204 || resp.status == 404 => return Ok(None),
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if resp.body.is_empty() || resp.body.trim_ascii() == b"null" {
                        return Ok(None);
                    }
                    let lease: Option<Lease> = serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid lease JSON from vapord: {e}"))?;
                    return Ok(lease);
                }
                Ok(resp) => {
                    return Err(format!(
                        "vapord /v1/leases/acquire returned HTTP {}",
                        resp.status
                    ));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.acquire_lease(req.clone());
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .acquire_lease(req.clone())
    }

    /// Renews a lease (`POST /v1/leases/renew`), falling back locally.
    pub async fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(&RenewLeaseBody { token, ttl_secs })
                .map_err(|e| format!("failed to serialize renew request: {e}"))?;
            match self
                .req_async(ep, "POST", "/v1/leases/renew", Some(&body))
                .await
            {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if resp.body.is_empty() {
                        return Ok(true);
                    }
                    if let Ok(parsed) = serde_json::from_slice::<RenewLeaseResponse>(&resp.body) {
                        return Ok(parsed.renewed);
                    }
                    serde_json::from_slice::<bool>(&resp.body)
                        .map_err(|e| format!("invalid renew response from vapord: {e}"))
                }
                Ok(resp) if resp.status == 404 || resp.status == 409 => Ok(false),
                Ok(resp) => Err(format!(
                    "vapord /v1/leases/renew returned HTTP {}",
                    resp.status
                )),
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.renew_lease(token, ttl_secs);
                    }
                    Err(err)
                }
            }
        } else {
            self.fallback
                .as_ref()
                .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
                .renew_lease(token, ttl_secs)
        }
    }

    /// Releases a lease (`POST /v1/leases/release`), falling back locally.
    pub async fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(&ReleaseLeaseBody { token })
                .map_err(|e| format!("failed to serialize release request: {e}"))?;
            match self
                .req_async(ep, "POST", "/v1/leases/release", Some(&body))
                .await
            {
                Ok(resp) if (200..300).contains(&resp.status) || resp.status == 404 => Ok(()),
                Ok(resp) => Err(format!(
                    "vapord /v1/leases/release returned HTTP {}",
                    resp.status
                )),
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.release_lease(token);
                    }
                    Err(err)
                }
            }
        } else {
            self.fallback
                .as_ref()
                .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
                .release_lease(token)
        }
    }

    /// Records a committed handoff receipt (`POST /v1/handoffs`), falling back locally.
    pub async fn record_handoff(&self, receipt: &HandoffReceipt) -> Result<(), String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(receipt)
                .map_err(|e| format!("failed to serialize handoff receipt: {e}"))?;
            match self
                .req_async(ep, "POST", "/v1/handoffs", Some(&body))
                .await
            {
                Ok(resp) if (200..300).contains(&resp.status) => Ok(()),
                Ok(resp) => Err(format!("vapord /v1/handoffs returned HTTP {}", resp.status)),
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.record_handoff(receipt.clone());
                    }
                    Err(err)
                }
            }
        } else {
            self.fallback
                .as_ref()
                .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
                .record_handoff(receipt.clone())
        }
    }

    /// Requests an earned-reset claim for `account_id` (`POST /v1/accounts/{id}/claim-reset`)
    /// with no person asking, as a session does at a limit. The daemon redeems at most one
    /// credit per limit window for such a claim.
    ///
    /// In standalone mode or when `vapord` is unreachable, returns a `ClaimResetResponse`
    /// with `ClaimResetStatus::Unavailable` and reason `"vapord daemon not reachable"`.
    pub async fn claim_reset(&self, account_id: &AccountId) -> Result<ClaimResetResponse, String> {
        self.claim_reset_as(account_id, "").await
    }

    /// Requests an earned-reset claim that a person asked for, with
    /// `vapor harness claim-reset`. Inside a session (`VAPOR_SESSION_ID` set) the claim
    /// names the session instead and counts as unattended: this marks a person's request
    /// so a repeated automatic claim is refused; it does not authenticate the person.
    pub async fn claim_reset_by_person(
        &self,
        account_id: &AccountId,
    ) -> Result<ClaimResetResponse, String> {
        let session = std::env::var(crate::swap::SESSION_ID_ENV).ok();
        self.claim_reset_asked_from(account_id, session.as_deref())
            .await
    }

    /// [`Self::claim_reset_by_person`] asked from inside `session`, or from outside any.
    pub async fn claim_reset_asked_from(
        &self,
        account_id: &AccountId,
        session: Option<&str>,
    ) -> Result<ClaimResetResponse, String> {
        self.claim_reset_as(account_id, &person_claim_query(session))
            .await
    }

    async fn claim_reset_as(
        &self,
        account_id: &AccountId,
        query: &str,
    ) -> Result<ClaimResetResponse, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(self.unavailable_claim_reset(account_id));
        };
        let path = format!(
            "/v1/accounts/{}/claim-reset{query}",
            encode_path_segment(&account_id.0)
        );
        match self.req_async(ep, "POST", &path, None).await {
            Ok(resp) if (200..300).contains(&resp.status) => serde_json::from_slice(&resp.body)
                .map_err(|e| format!("invalid claim-reset JSON from vapord: {e}")),
            Ok(resp) => Err(format!("vapord {path} returned HTTP {}", resp.status)),
            Err(error) => Ok(self.failed_claim_reply(account_id, &error)),
        }
    }

    /// Synchronous wrapper for `claim_reset` (used by blocking PTY loops without a Tokio runtime).
    pub fn claim_reset_sync(&self, account_id: &AccountId) -> Result<ClaimResetResponse, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(self.unavailable_claim_reset(account_id));
        };
        let path = format!(
            "/v1/accounts/{}/claim-reset",
            encode_path_segment(&account_id.0)
        );
        match self.req_sync(ep, "POST", &path, None) {
            Ok(resp) if (200..300).contains(&resp.status) => serde_json::from_slice(&resp.body)
                .map_err(|e| format!("invalid claim-reset JSON from vapord: {e}")),
            Ok(resp) => Err(format!("vapord {path} returned HTTP {}", resp.status)),
            Err(error) => Ok(self.failed_claim_reply(account_id, &error)),
        }
    }

    /// Lists discovered lifecycle plugins (`GET /v1/plugins`).
    ///
    /// Returns an empty list if `vapord` is unreachable or not configured.
    pub async fn list_plugins(&self) -> Result<Vec<PluginInfo>, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(Vec::new());
        };
        match self.req_async(ep, "GET", "/v1/plugins", None).await {
            Ok(resp) if (200..300).contains(&resp.status) => parse_plugin_list(&resp.body),
            Ok(resp) => Err(format!("vapord /v1/plugins returned HTTP {}", resp.status)),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// Runs a synthetic test dispatch against a plugin (`POST /v1/plugins/{name}/test`)
    /// and returns the `"output"` field from the JSON response.
    pub async fn test_plugin(&self, name: &str) -> Result<String, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not reachable".to_string())?;
        let path = format!("/v1/plugins/{}/test", encode_path_segment(name));
        let resp = self.req_async(ep, "POST", &path, None).await?;
        if !(200..300).contains(&resp.status) {
            let detail = String::from_utf8_lossy(&resp.body);
            let detail = detail.trim();
            return if detail.is_empty() {
                Err(format!("vapord {path} returned HTTP {}", resp.status))
            } else {
                Err(format!(
                    "vapord {path} returned HTTP {}: {detail}",
                    resp.status
                ))
            };
        }
        let val: serde_json::Value = serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid plugin test JSON from vapord: {e}"))?;
        if let Some(output) = val.get("output").and_then(serde_json::Value::as_str) {
            Ok(output.to_string())
        } else {
            serde_json::to_string_pretty(&val)
                .map_err(|e| format!("failed to format plugin test response: {e}"))
        }
    }

    /// Dispatches a prompt to Rex via `vapord` (`POST /v1/dispatch`).
    pub async fn dispatch_task(&self, req: &DispatchRequest) -> Result<DispatchResponse, String> {
        self.dispatch_from_panel(req, None)
            .await
            .map_err(crate::rex_panel::LaunchFailure::message)
    }

    pub(crate) async fn dispatch_from_panel(
        &self,
        req: &DispatchRequest,
        panel: Option<&str>,
    ) -> Result<DispatchResponse, crate::rex_panel::LaunchFailure> {
        self.dispatch_legacy(req, panel, false).await
    }

    /// Only the terminal composer reaches this path. Unattributed CLI and
    /// Mission starts deliberately use the unchanged legacy transport.
    pub(crate) async fn dispatch_composed(
        &self,
        mut req: DispatchRequest,
        panel: Option<&str>,
    ) -> Result<DispatchResponse, crate::rex_panel::LaunchFailure> {
        if req.prompt.contains("://")
            && let Some(ep) = self.endpoint.as_ref().filter(|ep| ep.is_local())
            && let Ok(token) = local_actor_token(Some("Enter a prompt outside the session."))
            && let Ok(Ok(reply)) = tokio::time::timeout(
                Duration::from_secs(1),
                self.req_async(ep, "GET", "/v2/meta", None),
            )
            .await
            && reply.status == 200
            && reply.body.len() <= 256 * 1024
            && let Ok(meta) = serde_json::from_slice::<vapor_events::Meta>(&reply.body)
            && !meta.host.trim().is_empty()
            && meta
                .features
                .iter()
                .any(|f| f.name == vapor_proto::dispatch::WRITING_FEATURE)
        {
            req.host_id = Some(vapor_proto::HostId(meta.host));
            let mut client = self.clone();
            client.bearer_token = Some(token);
            return client.dispatch_legacy(&req, panel, true).await;
        }
        self.dispatch_from_panel(&req, panel).await
    }

    async fn dispatch_legacy(
        &self,
        req: &DispatchRequest,
        panel: Option<&str>,
        person: bool,
    ) -> Result<DispatchResponse, crate::rex_panel::LaunchFailure> {
        use crate::rex_panel::LaunchFailure::{Rejected, Unconfirmed};
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| Rejected("vapord daemon not configured".into()))?;
        let submission = if ep.is_local() {
            crate::health::Submission::begin().await
        } else {
            None
        };
        let body = serde_json::to_vec(req)
            .map_err(|e| Rejected(format!("failed to serialize dispatch request: {e}")))?;
        let path;
        let target = if let Some(block) =
            panel.filter(|b| ep.is_local() && vapor_core::dispatch::panel::valid_block(b))
        {
            let marker = if person { "&prompt_author=person" } else { "" };
            path = format!("/v1/dispatch?beside={block}{marker}");
            path.as_str()
        } else if person {
            "/v1/dispatch?prompt_author=person"
        } else {
            "/v1/dispatch"
        };
        let resp = self
            .req_async(ep, "POST", target, Some(&body))
            .await
            .map_err(Unconfirmed)?;
        if !(200..300).contains(&resp.status) {
            return Err(crate::rex_panel::LaunchFailure::http(
                resp.status,
                &resp.body,
            ));
        }
        let receipt: DispatchResponse = serde_json::from_slice(&resp.body)
            .map_err(|e| Unconfirmed(format!("invalid dispatch JSON from vapord: {e}")))?;
        if let Some(submission) = submission {
            submission.confirmed(&receipt.task.id).await;
        }
        Ok(receipt)
    }

    /// Lists tracked Rex tasks (`GET /v1/tasks`).
    pub async fn list_tasks(&self) -> Result<Vec<TaskRecord>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_string())?;
        let resp = self
            .surface_read(ep, "tasks")
            .await
            .map_err(crate::surface_session::ReadFailure::message)?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("vapord /v1/tasks returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid sessions JSON from vapord: {e}"))
    }

    pub async fn search(
        &self,
        query: &str,
        project: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        let path = format!(
            "/v1/forum/search?q={}&project={}",
            encode_path_segment(query),
            encode_path_segment(project.unwrap_or(""))
        );
        let response = http_request_async_with_auth(
            ep,
            "GET",
            &path,
            None,
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            Duration::from_secs(65),
        )
        .await?;
        if response.status != 200 {
            return Err(format!("Search returned HTTP {}", response.status));
        }
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())
    }

    pub async fn index_media(
        &self,
        file: &Path,
        project: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        let local = match ep {
            DaemonEndpoint::Tcp {
                host, base_path, ..
            } => {
                base_path.is_empty()
                    && host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|addr| addr.is_loopback())
            }
            #[cfg(unix)]
            DaemonEndpoint::Unix { base_path, .. } => base_path.is_empty(),
        };
        if !local {
            return Err(
                "Media indexing requires a loopback IP or a local Vapor Unix socket".into(),
            );
        }
        let title = file
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Invalid media filename")?;
        let bytes = crate::media::read_file(file)?;
        let (format, body) = crate::media::payload(&bytes)?;
        let path = format!(
            "/v1/search/media?format={format}&title={}&project={}",
            encode_path_segment(title),
            encode_path_segment(project.unwrap_or(""))
        );
        let response = http_request_async_with_auth(
            ep,
            "POST",
            &path,
            Some(body),
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            Duration::from_secs(70),
        )
        .await?;
        if response.status != 200 {
            return Err(format!(
                "Local media indexing returned HTTP {}",
                response.status
            ));
        }
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())
    }
    pub async fn registry(
        &self,
        action: &str,
        selector: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        let (verb, path) = match action {
            "list" => ("GET", "/v1/registry"),
            "preview" => ("POST", "/v1/registry/preview"),
            "install" => ("POST", "/v1/registry/install"),
            _ => return Err("Unknown registry action".into()),
        };
        let body = selector
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| e.to_string())?;
        let resp = http_request_async_with_auth(
            ep,
            verb,
            path,
            body.as_deref(),
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            Duration::from_secs(50),
        )
        .await?;
        if resp.status != 200 {
            return Err(format!(
                "Registry HTTP {}: {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            ));
        }
        serde_json::from_slice(&resp.body).map_err(|e| e.to_string())
    }

    /// Build a native deep link after the selected host confirmed this exact page and owner.
    pub fn native_page_link(
        &self,
        page: &vapor_proto::WorkspacePage,
        host: Option<&str>,
    ) -> Option<String> {
        if !vapor_proto::valid_workspace_page_id(&page.id)
            || page.plugin_id.is_empty()
            || page.plugin_id.len() > 128
            || !page.plugin_id.bytes().all(|b| b.is_ascii_graphic())
        {
            return None;
        }
        let ep = self.endpoint.as_ref()?;
        let mut uri = format!(
            "vapor://workspace/page?id={}&plugin_id={}",
            encode_path_segment(&page.id),
            encode_path_segment(&page.plugin_id)
        );
        let local = match ep {
            DaemonEndpoint::Tcp {
                host, base_path, ..
            } => {
                base_path.is_empty()
                    && (host.eq_ignore_ascii_case("localhost")
                        || host
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback()))
            }
            #[cfg(unix)]
            DaemonEndpoint::Unix { base_path, .. } => base_path.is_empty(),
        };
        let authenticated_remote = matches!(ep, DaemonEndpoint::Tcp { tls: true, .. })
            && self
                .bearer_token
                .as_deref()
                .is_some_and(|token| !token.is_empty());
        if host.is_some_and(|id| {
            id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        }) {
            return None;
        }
        if cfg!(target_os = "macos") && local && host.is_none() {
            return Some(uri);
        }
        match host {
            Some(id) if local || authenticated_remote => {
                uri.push_str("&host_id=");
                uri.push_str(&encode_path_segment(id));
            }
            _ => return None,
        }
        Some(uri)
    }

    pub async fn workspace_pages(
        &self,
        host: Option<&str>,
    ) -> Result<Vec<vapor_proto::WorkspacePage>, String> {
        let path = workspace_page_path(None, host)?;
        serde_json::from_slice(&self.workspace_resource(&path).await?).map_err(|e| e.to_string())
    }

    pub async fn workspace_page(
        &self,
        page: &vapor_proto::WorkspacePage,
        host: Option<&str>,
    ) -> Result<vapor_proto::ViewNode, String> {
        let path = workspace_page_path(Some(page), host)?;
        serde_json::from_slice(&self.workspace_resource(&path).await?).map_err(|e| e.to_string())
    }

    pub async fn mission_list(
        &self,
        host: Option<&str>,
    ) -> Result<vapor_proto::missions::MissionList, String> {
        self.mission_page(host, None, 64).await
    }

    pub async fn mission_page(
        &self,
        host: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<vapor_proto::missions::MissionList, String> {
        let mut path = format!("/v1/missions?limit={limit}");
        if let Some(after) = after {
            path.push_str("&after=");
            path.push_str(&encode_path_segment(after));
        }
        let page: vapor_proto::missions::MissionList =
            self.mission_request("GET", &path, host, None).await?;
        if page.host.is_empty()
            || host.is_some_and(|h| h != page.host)
            || page
                .next_cursor
                .as_ref()
                .is_some_and(|c| page.missions.last().map(|m| &m.id) != Some(c))
            || page.missions.len() > limit
            || page
                .missions
                .iter()
                .any(|m| m.host != page.host || after.is_some_and(|cursor| m.id.as_str() <= cursor))
            || page
                .missions
                .windows(2)
                .any(|pair| pair[0].id >= pair[1].id)
        {
            return Err("The host returned an inconsistent Mission page.".into());
        }
        Ok(page)
    }

    pub async fn mission_passes(
        &self,
        host: &str,
        id: &str,
        after: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        self.mission_pass_page(host, id, after)
            .await
            .map_err(String::from)
    }

    pub(crate) async fn mission_pass_page(
        &self,
        host: &str,
        id: &str,
        after: Option<&str>,
    ) -> Result<serde_json::Value, MissionFailure> {
        let mut path = format!("/v1/missions/{}/passes?limit=32", encode_path_segment(id));
        if let Some(after) = after {
            path.push_str("&after=");
            path.push_str(&encode_path_segment(after));
        }
        let result: serde_json::Value = self
            .mission_exchange("GET", &path, Some(host), None)
            .await?;
        if result["host"].as_str() != Some(host)
            || !result["passes"].as_array().is_some_and(|rows| {
                rows.len() <= 32
                    && rows
                        .iter()
                        .all(|row| row["mission_id"].as_str() == Some(id))
            })
        {
            return Err("The host returned a different Mission history.".into());
        }
        Ok(result)
    }

    pub async fn mission_get(
        &self,
        host: Option<&str>,
        id: &str,
    ) -> Result<vapor_proto::missions::Mission, String> {
        let mission: vapor_proto::missions::Mission = self
            .mission_request(
                "GET",
                &format!("/v1/missions/{}", encode_path_segment(id)),
                host,
                None,
            )
            .await?;
        if mission.id != id || host.is_some_and(|h| h != mission.host) {
            return Err("The host returned a different Mission.".into());
        }
        Ok(mission)
    }

    pub async fn mission_command(
        &self,
        cmd: &vapor_proto::missions::MissionCommand,
    ) -> Result<vapor_proto::missions::Mission, String> {
        self.post_mission_command(cmd, MISSION_COMMANDS)
            .await
            .map_err(String::from)
    }

    pub(crate) async fn reviewed_mission_command(
        &self,
        cmd: &vapor_proto::missions::MissionCommand,
    ) -> Result<vapor_proto::missions::Mission, MissionFailure> {
        self.post_mission_command(cmd, REVIEWED_MISSION_COMMANDS)
            .await
    }

    async fn post_mission_command(
        &self,
        cmd: &vapor_proto::missions::MissionCommand,
        resource: &str,
    ) -> Result<vapor_proto::missions::Mission, MissionFailure> {
        let body = serde_json::to_vec(cmd).map_err(|e| e.to_string())?;
        let mission: vapor_proto::missions::Mission = self
            .mission_exchange("POST", resource, Some(&cmd.host), Some(&body))
            .await?;
        if mission.id != cmd.mission_id || mission.host != cmd.host {
            return Err(MissionFailure::Other(
                "The host returned a different Mission.".into(),
            ));
        }
        Ok(mission)
    }

    /// Reads a `/v2` resource from a daemon on this host and returns its status and
    /// body. The `/v2` event routes are not served through Cloud Relay.
    pub(crate) async fn v2_get(
        &self,
        path: &str,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), String> {
        self.v2_send("GET", path, None, self.bearer_token.as_deref(), timeout)
            .await
    }

    /// Sends a `/v2` request to a daemon on this host with `token` as its bearer
    /// token, and returns the status and body.
    pub(crate) async fn v2_send(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("Connect to vapord to reach its /v2 routes.")?;
        if matches!(ep, DaemonEndpoint::Tcp { base_path, .. } if !base_path.is_empty()) {
            return Err(
                "The event log and triggers are reachable only on their own host. Run this command there.".into(),
            );
        }
        let response =
            http_request_async_with_auth(ep, method, path, body, token, CONNECT_TIMEOUT, timeout)
                .await
                .map_err(|err| {
                    format!("Could not reach vapord: {err}. Start it with `vapor daemon start`.")
                })?;
        Ok((response.status, response.body))
    }

    pub(crate) async fn session_summaries(
        &self,
        query: &vapor_proto::chapters::SessionSummaryQuery,
        home: &std::path::Path,
    ) -> Result<vapor_proto::chapters::SessionSummaries, String> {
        let body = serde_json::to_vec(query).map_err(|_| "Invalid session summary query")?;
        let bytes = self
            .actor_response(
                "POST",
                "/v1/history/session-summaries",
                Some(&body),
                None,
                None,
                Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(home))),
            )
            .await?;
        serde_json::from_slice(&bytes)
            .ok()
            .filter(|batch| query.accepts(batch))
            .ok_or_else(|| "Invalid session summaries".into())
    }

    /// A mission command or receipt is local and always authenticates the issuer.
    pub(crate) async fn actor_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        session_token: Option<&str>,
        session: Option<&str>,
        local_token: impl FnOnce() -> Result<String, String> + Send,
    ) -> Result<serde_json::Value, String> {
        let bytes = self
            .actor_response(
                method,
                path,
                body,
                session_token,
                session,
                Box::new(local_token),
            )
            .await?;
        serde_json::from_slice(&bytes).map_err(|err| format!("Invalid mission answer: {err}"))
    }

    /// Keep authentication, refresh and transport in one shared implementation across CLI
    /// operations. The callback stays lazy so a valid session never opens the local token.
    pub(crate) async fn actor_response(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        session_token: Option<&str>,
        session: Option<&str>,
        local_token: Box<dyn FnOnce() -> Result<String, String> + Send + '_>,
    ) -> Result<Vec<u8>, String> {
        let endpoint = self
            .endpoint
            .as_ref()
            .filter(|e| e.is_local())
            .ok_or("Run this command on the mission's host.")?;

        if session.is_some_and(|s| {
            s.is_empty() || s.len() > 256 || !s.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err("The wrapper's session id is invalid.".into());
        }
        let send = |token: &str| {
            let request = validate_http_request(method, path, Some(token))
                .map(|_| build_http_request(endpoint, method, path, body, Some(token), session));
            async move {
                send_prepared_http(
                    endpoint,
                    request?,
                    CONNECT_TIMEOUT,
                    actor_io_timeout(method, path),
                )
                .await
                .map_err(RequestFailure::message)
            }
        };
        let response = if let Some(token) = session_token {
            let first = send(token).await?;
            if first.status == 401 && session.is_some() {
                // After a daemon restart its issued tokens expire. The authenticated
                // replacement is still attributed to exactly this wrapper session.
                send(&local_token()?).await?
            } else {
                first
            }
        } else {
            send(&local_token()?).await?
        };
        if !(200..300).contains(&response.status) {
            if let Some(message) = settings_error(path, response.status, None) {
                if response.status == 404
                    && let Ok(Some(health)) = self.health_info().await
                {
                    return Err(settings_error(path, response.status, Some(&health.version))
                        .unwrap_or(message));
                }
                return Err(message);
            }
            let message = match response.status {
                401 => "Your session credential has expired. Resume the session to refresh it.",
                403 => "The mission did not grant this action to the caller.",
                404 => "This mission or request is unavailable on this host.",
                409 => {
                    "The request conflicts with the mission or an earlier use of this request id."
                }
                422 => "The mission request is invalid.",
                _ => "The mission host could not complete this request.",
            };
            return Err(format!("{message} (HTTP {})", response.status));
        }
        Ok(response.body)
    }

    pub(crate) async fn mission_request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        resource: &str,
        host: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<T, String> {
        self.mission_exchange(method, resource, host, body)
            .await
            .map_err(String::from)
    }

    async fn mission_exchange<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        resource: &str,
        host: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<T, MissionFailure> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "Connect to vapord to open Missions.".to_owned())?;
        let relay =
            matches!(ep, DaemonEndpoint::Tcp { base_path, .. } if base_path == "/api/relay");
        if relay && host.is_none() {
            return Err(MissionFailure::Other(
                "Set VAPOR_HOST_ID to the Mac that owns this Mission.".into(),
            ));
        }
        let mut path = resource.to_owned();
        if let Some(host) = host {
            path.push_str(if path.contains('?') {
                "&host_id="
            } else {
                "?host_id="
            });
            path.push_str(&encode_path_segment(host));
        }
        let response = self
            .req_async(ep, method, &path, body)
            .await
            .map_err(|message| {
                if method == "GET" {
                    MissionFailure::Interrupted(message)
                } else {
                    MissionFailure::Other(message)
                }
            })?;
        if !(200..300).contains(&response.status) {
            if let Some(hint) = mission_project_hint(method, resource, &response) {
                return Err(MissionFailure::Project(format!(
                    "{hint} (HTTP {})",
                    response.status
                )));
            }
            let message = match response.status {
                404 => "The Mission or endpoint is unavailable on this host.",
                409 if relay
                    && resource.starts_with("/v1/fuel-pools/")
                    && serde_json::from_slice::<serde_json::Value>(&response.body).is_ok_and(
                        |error| {
                            error.pointer("/error/code").and_then(|code| code.as_str())
                                == Some("HOST_UPDATE_REQUIRED")
                        },
                    ) =>
                {
                    "Update the selected host to Vapor 0.7.2 or later, or run the fuel pool command directly on it."
                }
                409 => {
                    "The Mission changed or the request conflicts with a previous command. Read its current state."
                }
                403 | 401 => "Check the selected host and its authorization.",
                _ => "The host could not complete the Mission request.",
            };
            let message = format!("{message} (HTTP {})", response.status);
            return Err(
                if method == "GET" && matches!(response.status, 408 | 429 | 502..=504) {
                    MissionFailure::Interrupted(message)
                } else {
                    MissionFailure::Other(message)
                },
            );
        }
        serde_json::from_slice(&response.body)
            .map_err(|e| MissionFailure::Other(format!("Invalid Mission response: {e}")))
    }

    pub(crate) async fn forum_matches(
        &self,
        host: &str,
        project: &str,
        q: &str,
        semantic: bool,
    ) -> Result<vapor_proto::search::ForumMatches, String> {
        let path = format!(
            "/v1/forum/search/posts?host_id={}&project={}&q={}&semantic={semantic}",
            encode_path_segment(host),
            encode_path_segment(project),
            encode_path_segment(q)
        );
        let bytes = self.workspace_resource(&path).await?;
        if bytes.len() > 128 * 1024 {
            return Err("Forum results too large".into());
        }
        serde_json::from_slice(&bytes).map_err(|_| "Invalid Forum search response".into())
    }

    pub async fn forum_page(
        &self,
        project: &str,
        thread: Option<&str>,
    ) -> Result<vapor_proto::ViewNode, String> {
        self.forum_page_at(project, thread, None).await
    }

    pub async fn forum_page_at(
        &self,
        project: &str,
        thread: Option<&str>,
        cursor: Option<&vapor_proto::ForumPageCursor>,
    ) -> Result<vapor_proto::ViewNode, String> {
        let mut path = format!("/v1/forum?project={}", encode_path_segment(project));
        if let Some(thread) = thread {
            path.push_str("&thread=");
            path.push_str(&encode_path_segment(thread));
        }
        if let Some(cursor) = cursor {
            path.push_str("&post=");
            path.push_str(&encode_path_segment(&cursor.post));
            path.push_str("&offset=");
            path.push_str(&cursor.offset.to_string());
        }
        let body = self.workspace_resource(&path).await?;
        let page =
            serde_json::from_slice(&body).map_err(|err| format!("Invalid Forum page: {err}"))?;
        if cursor.is_some()
            && !matches!(&page, vapor_proto::ViewNode::ThreadView {thread_id, start, ..}
            if Some(thread_id.as_str()) == thread && start.as_ref() == cursor)
        {
            return Err("The host could not open this page. Press Esc to return to Forum.".into());
        }
        Ok(page)
    }

    pub async fn session_slots(
        &self,
        ids: &[String],
    ) -> Result<BTreeMap<String, BTreeMap<String, vapor_proto::ViewNode>>, String> {
        self.session_slots_for(None, ids).await
    }

    pub(crate) async fn session_slots_for(
        &self,
        host: Option<&str>,
        ids: &[String],
    ) -> Result<BTreeMap<String, BTreeMap<String, vapor_proto::ViewNode>>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        let body = serde_json::to_vec(
            &serde_json::json!({"ids":ids,"slots":vapor_proto::UiSlotId::SESSION_SLOTS}),
        )
        .map_err(|e| e.to_string())?;
        let path = session_slots_path(host);
        let resp = self.req_async(ep, "POST", &path, Some(&body)).await?;
        if resp.status != 200 {
            return Err(format!("Session visuals returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body).map_err(|e| e.to_string())
    }

    pub async fn session_icon(&self, sha: &str) -> Result<Vec<u8>, String> {
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid icon digest".into());
        }
        self.workspace_resource(&format!("/v1/blobs/{sha}")).await
    }

    pub async fn trail_advice(
        &self,
        provider: ProviderKind,
        fuel: f64,
        model: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let mut path = format!(
            "/v1/trail/advice?provider={}&fuel={fuel}",
            provider.as_str()
        );
        if let Some(model) = model {
            path.push_str("&model=");
            path.push_str(&encode_path_segment(model));
        }
        serde_json::from_slice(&self.workspace_resource(&path).await?).map_err(|e| e.to_string())
    }

    async fn workspace_resource(&self, path: &str) -> Result<Vec<u8>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_owned())?;
        let resp = self.req_async(ep, "GET", path, None).await?;
        if resp.status != 200 {
            return Err(format!("vapord returned HTTP {}", resp.status));
        }
        Ok(resp.body)
    }

    /// Fetches a single tracked task by ID (`GET /v1/tasks/{id}`).
    pub async fn get_task(&self, id: &str) -> Result<TaskRecord, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_string())?;
        let path = format!("/v1/tasks/{}", encode_path_segment(id));
        let resp = self.req_async(ep, "GET", &path, None).await?;
        if resp.status == 404 {
            return Err(format!("session `{id}` not found"));
        }
        if !(200..300).contains(&resp.status) {
            return Err(format!("vapord {path} returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid session JSON from vapord: {e}"))
    }

    /// Ask the local host to select the pane that is still bound to the visible row.
    pub(crate) async fn focus_in_rex(&self, target: &TaskRecord) -> Result<bool, ()> {
        let ep = self.endpoint().filter(|ep| ep.is_local()).ok_or(())?;
        let fresh = self.get_task(&target.id).await.map_err(|_| ())?;
        if !vapor_tui::app::same_rex_target(target, &fresh) {
            return Err(());
        }
        let block = target.rex_block.as_deref().ok_or(())?;
        let mut path = format!(
            "/v1/tasks/{}/focus-pane?block={}",
            encode_path_segment(&target.id),
            encode_path_segment(block)
        );
        if let Some(session) = &target.session_id {
            path.push_str("&wrapper=");
            path.push_str(&encode_path_segment(&session.0));
        }
        let resp = self
            .req_async(ep, "POST", &path, None)
            .await
            .map_err(|_| ())?;
        if resp.status != 200 {
            return Err(());
        }
        let focus: vapor_proto::FocusTaskResponse =
            serde_json::from_slice(&resp.body).map_err(|_| ())?;
        if !focus.focused_block || focus.rex_block != target.rex_block {
            return Err(());
        }
        Ok(focus.needs_app_activate)
    }

    /// An older daemon has no versioned routing endpoint and only supports file orders.
    pub(crate) async fn launch_orders(
        &self,
        task: &str,
        recorded: bool,
    ) -> Result<Option<vapor_core::mission_routing::MissionRoutingPreferences>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        if !ep.is_local() {
            return Err("Recorded launch routing must be read from the local daemon".into());
        }
        let path = format!("/v1/routing/launch/{}", encode_path_segment(task));
        let response = self.req_async(ep, "GET", &path, None).await?;
        match response.status {
            404 => Ok(None),
            200 => {
                let orders: Option<vapor_core::mission_routing::MissionRoutingPreferences> =
                    serde_json::from_slice(&response.body).map_err(|e| e.to_string())?;
                if let Some(prefs) = &orders {
                    prefs.validate()?;
                } else if recorded {
                    return Err("The admitted session's routing version is missing".into());
                }
                Ok(orders)
            }
            status => Err(format!(
                "Cannot read the admitted session's routing version (HTTP {status})"
            )),
        }
    }

    /// Opens a new session that resumes the conversation a lost session was running
    /// (`POST /v1/tasks/{id}/resume`).
    pub async fn resume_task(&self, id: &str) -> Result<TaskRecord, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_string())?;
        let path = format!("/v1/tasks/{}/resume", encode_path_segment(id));
        let resp = self.req_async(ep, "POST", &path, None).await?;
        if !(200..300).contains(&resp.status) {
            let detail = String::from_utf8_lossy(&resp.body);
            let detail = detail.trim();
            return Err(if detail.is_empty() {
                format!("vapord {path} returned HTTP {}", resp.status)
            } else {
                format!("cannot resume `{id}`: {detail}")
            });
        }
        serde_json::from_slice::<vapor_proto::ResumeTaskResponse>(&resp.body)
            .map(|r| r.task)
            .map_err(|e| format!("invalid resume response from vapord: {e}"))
    }

    /// Asks the daemon to scan its plugins folder again (`POST /v1/plugins/reload`) and
    /// returns the plugins it then has.
    pub async fn reload_plugins(&self) -> Result<Vec<PluginInfo>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not reachable".to_string())?;
        let resp = self
            .req_async(ep, "POST", "/v1/plugins/reload", None)
            .await?;
        if !(200..300).contains(&resp.status) {
            return Err(format!(
                "vapord /v1/plugins/reload returned HTTP {}",
                resp.status
            ));
        }
        parse_plugin_list(&resp.body)
    }

    pub async fn task_launch_failed(&self, id: &str) -> Result<(), String> {
        let Some(ep) = self.endpoint.as_ref().filter(|ep| ep.is_local()) else {
            return Ok(());
        };
        let path = format!("/v1/tasks/{}/launch-failed", encode_path_segment(id));
        let resp = self.req_async(ep, "POST", &path, None).await?;
        if resp.status != 204 {
            return Err(format!("vapord {path} returned HTTP {}", resp.status));
        }
        Ok(())
    }

    pub(crate) async fn claim_rex_restore(
        &self,
        claim: &vapor_providers::rex_recovery::Claim,
        host: &vapor_proto::HostId,
    ) -> Result<Option<bool>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .filter(|ep| ep.is_local())
            .ok_or("Rex recovery needs a local host.")?;
        // spec[impl naming.compat.features]
        // A missing feature on a known local host admits an in-pane restore.
        // A failed request or denied claim never permits a second path.
        let reply = self.req_async(ep, "GET", "/v2/meta", None).await?;
        let meta = (reply.status == 200 && reply.body.len() <= 256 * 1024)
            .then(|| serde_json::from_slice::<vapor_events::Meta>(&reply.body).ok())
            .flatten()
            .filter(|m| {
                m.host == host.0
                    && m.features
                        .iter()
                        .any(|f| f.name == vapor_proto::session_approval::FEATURE)
            })
            .ok_or("Vapor could not confirm the original local host.")?;
        if !meta
            .features
            .iter()
            .any(|f| f.name == vapor_providers::rex_recovery::FEATURE)
        {
            return Ok(None);
        }
        let body = serde_json::to_vec(claim).map_err(|err| err.to_string())?;
        let response = self
            .req_async(ep, "POST", "/v1/sessions/recover-rex", Some(&body))
            .await?;
        match response.status {
            200 => serde_json::from_slice::<bool>(&response.body)
                .map(Some)
                .map_err(|_| "The host could not confirm recovery.".into()),
            _ => Err(format!(
                "The host declined this recovery (HTTP {}).",
                response.status
            )),
        }
    }

    /// Attaches a live PTY process/session/account to a tracked task (`POST /v1/tasks/{id}/attach`).
    pub async fn attach_task(
        &self,
        id: &str,
        req: &AttachTaskRequest,
    ) -> Result<TaskRecord, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_string())?;
        let path = format!("/v1/tasks/{}/attach", encode_path_segment(id));
        let body = serde_json::to_vec(req)
            .map_err(|e| format!("failed to serialize attach request: {e}"))?;
        let resp = self.req_async(ep, "POST", &path, Some(&body)).await?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("vapord {path} returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid attach session JSON from vapord: {e}"))
    }

    /// Registers a session started in the user's own terminal (`POST /v1/sessions/adopt`) so
    /// its status is tracked like a dispatched task.
    pub async fn adopt_session(&self, req: &AdoptSessionRequest) -> Result<TaskRecord, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_string())?;
        let path = "/v1/sessions/adopt";
        let body = serde_json::to_vec(req)
            .map_err(|e| format!("failed to serialize adopt request: {e}"))?;
        let resp = self.req_async(ep, "POST", path, Some(&body)).await?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("vapord {path} returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid adopt session JSON from vapord: {e}"))
    }

    /// Claims the next message the daemon holds for wrapper session `session`
    /// (`GET /v1/sessions/{id}/inbox`). `None` when nothing waits, or when the daemon is
    /// not on this machine. A daemon without the route answers 404, which is an error
    /// here like any other, for the caller to pass over.
    pub async fn session_inbox(
        &self,
        session: &str,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        let Some(ep) = self.endpoint.as_ref().filter(|ep| ep.is_local()) else {
            return Ok(None);
        };
        let resp = self
            .req_async(ep, "GET", &inbox_path(session, None), None)
            .await?;
        if resp.status != 200 {
            return Err(format!("vapord inbox returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid inbox JSON from vapord: {e}"))
    }

    /// Claims the next inbox message that fits the wrapper's current delivery readiness
    /// (`GET /v1/sessions/{id}/inbox?readiness=...&supports_btw=...`).
    pub async fn session_inbox_with_readiness(
        &self,
        session: &str,
        readiness: vapor_proto::SessionDeliveryState,
        supports_btw: bool,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        let Some(ep) = self.endpoint.as_ref().filter(|ep| ep.is_local()) else {
            return Ok(None);
        };
        let path = format!(
            "{}?readiness={}&supports_btw={supports_btw}",
            inbox_path(session, None),
            readiness.as_str()
        );
        let requested = now_secs();
        let resp = self.req_async(ep, "GET", &path, None).await?;
        if resp.status != 200 {
            return Err(format!("vapord inbox returned HTTP {}", resp.status));
        }
        let mut message: Option<vapor_proto::InboxMessage> = serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid inbox JSON from vapord: {e}"))?;
        // Older hosts omit queue age. Bound the time held by this wrapper
        // from the request, including a delayed response or channel handoff.
        if let Some(m) = &mut message
            && let Some(end) =
                vapor_proto::InboxMessage::live_deadline(&m.id, m.delivery_mode, requested)
        {
            m.expires_at_secs = Some(m.expires_at_secs.unwrap_or(end).min(end));
        }
        Ok(message)
    }

    /// Evaluates a native harness approval hook (`POST /v1/sessions/{id}/approve-hook`)
    /// against the local daemon's guarded endpoint, safety floor, and warm mid-tier judge.
    pub async fn evaluate_approve_hook(
        &self,
        session: &str,
        request: &vapor_proto::ApproveHookRequest,
    ) -> Result<Option<vapor_proto::ApproveHookResponse>, String> {
        if !self.endpoint.as_ref().is_some_and(DaemonEndpoint::is_local) {
            return Ok(None);
        }
        let path = format!("/v1/sessions/{}/approve-hook", encode_path_segment(session));
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize approve-hook request: {e}"))?;
        self.guarded_local_json(
            "POST",
            &path,
            Some(&body),
            vapor_providers::approval_hook::HOOK_CLIENT_TIMEOUT,
            "approve-hook",
        )
        .await
        .map(Some)
    }

    pub(crate) async fn receive_selection(
        &self,
        session: &str,
        presence: &vapor_proto::selection_effects::SelectionPresence,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        use vapor_proto::selection_effects::*;
        if !self.endpoint.as_ref().is_some_and(DaemonEndpoint::is_local) {
            return Ok(None);
        }
        let Some(token) = self.reports.wrapper_token_for(session).await else {
            return Ok(None);
        };
        let body = serde_json::to_vec(presence).map_err(|_| "invalid selection receiver")?;
        let (status, body) = self
            .v2_send(
                "POST",
                "/v2/selection-effects/receive",
                Some(&body),
                Some(&token),
                IO_TIMEOUT,
            )
            .await?;
        if status != 200 {
            return Ok(None);
        }
        let Some(answer) = serde_json::from_slice::<Option<ClaimedSelection>>(&body)
            .map_err(|_| "invalid selection response")?
        else {
            return Ok(None);
        };
        if !request_id(&answer.request_id) || answer.binding != presence.binding {
            return Ok(None);
        }
        let mut m = vapor_proto::InboxMessage::simple(
            format!("{INBOX_REF}{}", answer.request_id),
            answer.passage,
        );
        m.selection_binding = Some(answer.binding);
        Ok(Some(m))
    }

    async fn guarded_local_json<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
        label: &str,
    ) -> Result<T, String> {
        if !self.endpoint.as_ref().is_some_and(DaemonEndpoint::is_local) {
            return Err(format!("{label} requires a local vapord"));
        }
        let token = match method {
            "GET" => self.bearer_token().map(str::to_owned),
            _ => Some(crate::trigger_cli::token(self)?),
        };
        let (status, resp_body) = self
            .v2_send(method, path, body, token.as_deref(), timeout)
            .await?;
        if !(200..300).contains(&status) {
            let detail = String::from_utf8_lossy(&resp_body);
            return Err(format!(
                "vapord {label} returned HTTP {status}: {}",
                detail.trim()
            ));
        }
        serde_json::from_slice(&resp_body)
            .map_err(|e| format!("invalid {label} response from vapord: {e}"))
    }

    /// Sends a courteous message to a running session (`POST /v1/sessions/{id}/messages`).
    pub async fn send_session_message(
        &self,
        session: &str,
        request: &vapor_proto::SendSessionMessageRequest,
    ) -> Result<vapor_proto::SendSessionMessageResponse, String> {
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize session message: {e}"))?;
        let path = format!("/v1/sessions/{}/messages", encode_path_segment(session));
        self.guarded_local_json("POST", &path, Some(&body), IO_TIMEOUT, "session message")
            .await
    }

    /// Replies back to the session that asked a correlated question
    /// (`POST /v1/messages/{correlation_id}/reply`).
    pub async fn reply_session_message(
        &self,
        correlation_id: &str,
        request: &vapor_proto::ReplySessionMessageRequest,
    ) -> Result<vapor_proto::SendSessionMessageResponse, String> {
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize session reply: {e}"))?;
        let path = format!("/v1/messages/{}/reply", encode_path_segment(correlation_id));
        self.guarded_local_json("POST", &path, Some(&body), IO_TIMEOUT, "session reply")
            .await
    }

    /// Lists every pull request tracked by the daemon's PR shepherd (`GET /v1/prs`).
    pub async fn list_tracked_prs(&self) -> Result<Vec<vapor_proto::TrackedPrRecord>, String> {
        self.guarded_local_json("GET", "/v1/prs", None, IO_TIMEOUT, "list prs")
            .await
    }

    /// Lists unacknowledged revival packets persisted by the PR shepherd (`GET /v1/prs/revivals`).
    pub async fn list_pr_revivals(&self) -> Result<Vec<vapor_proto::RevivalPacket>, String> {
        self.guarded_local_json(
            "GET",
            "/v1/prs/revivals",
            None,
            IO_TIMEOUT,
            "list pr revivals",
        )
        .await
    }

    /// Marks a persisted revival packet acknowledged (`POST /v1/prs/revivals/{event_key}/ack`).
    pub async fn ack_pr_revival(&self, event_key: &str) -> Result<bool, String> {
        if !self.endpoint.as_ref().is_some_and(DaemonEndpoint::is_local) {
            return Err("pull request tracking requires a local vapord".to_owned());
        }
        let token = crate::trigger_cli::token(self)?;
        let path = format!("/v1/prs/revivals/{}/ack", encode_path_segment(event_key));
        let (status, resp_body) = self
            .v2_send("POST", &path, None, Some(&token), IO_TIMEOUT)
            .await?;
        match status {
            204 => Ok(true),
            404 => Ok(false),
            code => {
                let detail = String::from_utf8_lossy(&resp_body);
                Err(format!(
                    "vapord ack pr revival returned HTTP {code}: {}",
                    detail.trim()
                ))
            }
        }
    }

    /// Registers or updates a tracked pull request (`POST /v1/prs/track`).
    pub async fn track_pr(
        &self,
        request: &vapor_proto::RegisterTrackedPrRequest,
    ) -> Result<vapor_proto::TrackedPrRecord, String> {
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize tracked pull request: {e}"))?;
        self.guarded_local_json("POST", "/v1/prs/track", Some(&body), IO_TIMEOUT, "track pr")
            .await
    }

    /// Removes a tracked pull request (`DELETE /v1/prs/{id}`).
    pub async fn untrack_pr(&self, id: &str) -> Result<bool, String> {
        if !self.endpoint.as_ref().is_some_and(DaemonEndpoint::is_local) {
            return Err("pull request tracking requires a local vapord".to_owned());
        }
        let token = crate::trigger_cli::token(self)?;
        let path = format!("/v1/prs/{}", encode_path_segment(id));
        let (status, resp_body) = self
            .v2_send("DELETE", &path, None, Some(&token), IO_TIMEOUT)
            .await?;
        match status {
            204 => Ok(true),
            404 => Ok(false),
            code => {
                let detail = String::from_utf8_lossy(&resp_body);
                Err(format!(
                    "vapord untrack pr returned HTTP {code}: {}",
                    detail.trim()
                ))
            }
        }
    }

    /// Triggers an immediate pull request shepherd sweep (`POST /v1/prs/sweep`).
    pub async fn sweep_tracked_prs(
        &self,
        request: &vapor_proto::SweepTrackedPrsRequest,
    ) -> Result<vapor_proto::SweepTrackedPrsResponse, String> {
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize pr sweep request: {e}"))?;
        self.guarded_local_json(
            "POST",
            "/v1/prs/sweep",
            Some(&body),
            Duration::from_secs(90),
            "pr sweep",
        )
        .await
    }

    /// Reports what became of a claimed message
    /// (`POST /v1/sessions/{id}/inbox/{message}`).
    pub async fn settle_inbox(
        &self,
        session: &str,
        message: &str,
        outcome: &str,
    ) -> Result<(), String> {
        let Some(ep) = self.endpoint.as_ref().filter(|ep| ep.is_local()) else {
            return Ok(());
        };
        use vapor_proto::{selection_effects, session_input};
        let person = message.strip_prefix(session_input::INBOX_REF);
        if let Some(id) = person.or_else(|| message.strip_prefix(selection_effects::INBOX_REF)) {
            use selection_effects::{SettleSelection, WrapperObservation};
            let (path, token) = if person.is_some() {
                (
                    "/v2/session-input/settle",
                    self.reports.input_token(session).await,
                )
            } else {
                (
                    "/v2/selection-effects/settle",
                    self.reports.wrapper_token_for(session).await,
                )
            };
            let token = token.ok_or("no current wrapper enrollment")?;
            let observation = match outcome {
                vapor_proto::InboxSettle::SENT => WrapperObservation::Submitted,
                crate::autopilot::INBOX_REFUSED
                | crate::autopilot::INBOX_EMPTY
                | crate::autopilot::INBOX_TOO_LONG => WrapperObservation::Untyped,
                _ => WrapperObservation::Uncertain,
            };
            let body = serde_json::to_vec(&SettleSelection {
                request_id: id.to_owned(),
                observation,
            })
            .map_err(|_| "invalid inbox settlement")?;
            let (status, answer) = self
                .v2_send("POST", path, Some(&body), Some(&token), IO_TIMEOUT)
                .await?;
            if status != 200 {
                return Err(format!("vapord {path} returned HTTP {status}"));
            }
            if person.is_some()
                && !serde_json::from_slice::<session_input::Receipt>(&answer)
                    .is_ok_and(|r| r.request_id == id)
            {
                return Err("The host returned a different reply receipt.".into());
            }
            return Ok(());
        }
        let body = serde_json::to_vec(&vapor_proto::InboxSettle {
            outcome: outcome.to_owned(),
        })
        .map_err(|e| format!("failed to serialize inbox outcome: {e}"))?;
        let path = inbox_path(session, Some(message));
        let resp = self.req_async(ep, "POST", &path, Some(&body)).await?;
        if resp.status != 204 {
            return Err(format!("vapord inbox returned HTTP {}", resp.status));
        }
        Ok(())
    }

    /// Retires queued or claimed inbox messages and mutes earlier landings for
    /// `session` after an in-place conversation reset (`DELETE /v1/sessions/{id}/inbox`).
    ///
    /// An older host can serve notices without supporting a reset. Its
    /// queued messages cannot be tied to the new conversation.
    pub async fn reset_session_inbox(&self, session: &str) -> Result<InboxReset, String> {
        let Some(ep) = self.endpoint.as_ref().filter(|ep| ep.is_local()) else {
            return Ok(InboxReset::Unsupported);
        };
        let path = inbox_path(session, None);
        let resp = self.req_async(ep, "DELETE", &path, None).await?;
        match resp.status {
            200 | 204 => Ok(InboxReset::Cleared),
            404 | 405 => Ok(InboxReset::Unsupported),
            _ => Err(format!("vapord inbox reset returned HTTP {}", resp.status)),
        }
    }

    /// Publishes a lifecycle `PoolEvent` to `vapord`: a wrapper report goes on
    /// `POST /v2/events/reports` when the daemon serves it, and everything else, or
    /// everything on an older daemon, on `POST /v1/events/emit`.
    ///
    /// Best-effort no-op if `vapord` is unreachable or not configured.
    /// The session token the daemon issued for `session` in answer to this
    /// wrapper's reports, once it has.
    pub(crate) fn session_token_for(&self, session: &str) -> Option<String> {
        self.reports.session_token_for(session)
    }

    pub async fn emit_event(&self, event: &PoolEvent) -> Result<(), String> {
        let Some(ep) = &self.endpoint else {
            return Ok(());
        };
        if self.reports.send(ep, event).await == report::Sent::Done {
            return Ok(());
        }
        let payload = EmitEventRequest {
            event: event.clone(),
        };
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("failed to serialize pool event: {e}"))?;
        match self
            .req_async(ep, "POST", "/v1/events/emit", Some(&body))
            .await
        {
            Ok(resp) if (200..300).contains(&resp.status) => Ok(()),
            Ok(resp) => Err(format!(
                "vapord /v1/events/emit returned HTTP {}",
                resp.status
            )),
            Err(_) => Ok(()),
        }
    }

    /// Synchronous best-effort wrapper for `emit_event`.
    pub fn emit_event_sync(&self, event: &PoolEvent) -> Result<(), String> {
        let Some(ep) = &self.endpoint else {
            return Ok(());
        };
        let payload = EmitEventRequest {
            event: event.clone(),
        };
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("failed to serialize pool event: {e}"))?;
        match self.req_sync(ep, "POST", "/v1/events/emit", Some(&body)) {
            Ok(resp) if (200..300).contains(&resp.status) => Ok(()),
            Ok(resp) => Err(format!(
                "vapord /v1/events/emit returned HTTP {}",
                resp.status
            )),
            Err(_) => Ok(()),
        }
    }

    fn failed_claim_reply(&self, account_id: &AccountId, error: &str) -> ClaimResetResponse {
        let mut response = self.unavailable_claim_reset(account_id);
        if !error.contains("failed to connect") && !error.contains("Connection refused") {
            response.reason = Some(
                "Vapor did not receive the reset result. Check provider Usage before retrying."
                    .into(),
            );
        }
        response
    }

    fn unavailable_claim_reset(&self, account_id: &AccountId) -> ClaimResetResponse {
        let provider = self
            .fallback
            .as_ref()
            .and_then(|fb| fb.list_accounts().ok())
            .and_then(|accounts| {
                accounts
                    .into_iter()
                    .find(|a| &a.id == account_id)
                    .map(|a| a.provider)
            })
            .unwrap_or_else(|| infer_provider_from_id(&account_id.0));
        ClaimResetResponse {
            account_id: account_id.clone(),
            provider,
            status: ClaimResetStatus::Unavailable,
            reason: Some("vapord daemon not reachable".to_string()),
            reason_code: None,
            claim_url: None,
            source: "local".to_string(),
        }
    }
}

fn infer_provider_from_id(id: &str) -> ProviderKind {
    let lower = id.to_ascii_lowercase();
    if lower.starts_with("codex") {
        ProviderKind::Codex
    } else if lower.starts_with("agy") || lower.starts_with("antigravity") {
        ProviderKind::Antigravity
    } else {
        ProviderKind::Claude
    }
}

fn session_slots_path(host: Option<&str>) -> String {
    let mut path = String::from("/v1/ui/session-slots");
    if let Some(host) = host {
        path.push_str("?host_id=");
        path.push_str(&encode_path_segment(host));
    }
    path
}

fn workspace_page_path(
    page: Option<&vapor_proto::WorkspacePage>,
    host: Option<&str>,
) -> Result<String, String> {
    let mut route = String::from("/v1/ui/pages");
    let mut query = Vec::new();
    if let Some(page) = page {
        if !vapor_proto::valid_workspace_page_id(&page.id) {
            return Err("Invalid workspace page".into());
        }
        route.push('/');
        route.push_str(&page.id);
        query.push(format!(
            "plugin_id={}",
            encode_path_segment(&page.plugin_id)
        ));
    }
    if let Some(host) = host.filter(|s| !s.is_empty()) {
        query.push(format!("host_id={}", encode_path_segment(host)));
    }
    if !query.is_empty() {
        route.push('?');
        route.push_str(&query.join("&"));
    }
    Ok(route)
}

/// The inbox route of wrapper session `session`, or of one message in it. A message id
/// holds slashes, and goes in as one path segment.
fn inbox_path(session: &str, message: Option<&str>) -> String {
    let mut path = format!("/v1/sessions/{}/inbox", encode_path_segment(session));
    if let Some(message) = message {
        path.push('/');
        path.push_str(&encode_path_segment(message));
    }
    path
}

pub(crate) fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn parse_plugin_list(body: &[u8]) -> Result<Vec<PluginInfo>, String> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(list) = serde_json::from_slice::<Vec<PluginInfo>>(body) {
        return Ok(list);
    }
    #[derive(Deserialize)]
    struct PluginListWrapper {
        plugins: Vec<PluginInfo>,
    }
    serde_json::from_slice::<PluginListWrapper>(body)
        .map(|w| w.plugins)
        .map_err(|e| format!("invalid plugins JSON from vapord: {e}"))
}

impl PoolTransport for VaporClient {
    fn trail_binding(&self, token: LeaseToken) -> Option<vapor_proto::TrailLeaseBinding> {
        let endpoint = self.endpoint.as_ref()?;
        match endpoint {
            DaemonEndpoint::Tcp {
                host, base_path, ..
            } if base_path.is_empty()
                && matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") => {}
            #[cfg(unix)]
            DaemonEndpoint::Unix { path, base_path }
                if path.is_absolute() && base_path.is_empty() => {}
            _ => return None,
        }
        let home = vapor_os::paths::local_client_home()?;
        let local_id = vapor_providers::host_identity::load_host_id(&home)?;
        let res = self
            .req_sync(
                endpoint,
                "GET",
                &format!("/v1/trail/leases/{}", token.0),
                None,
            )
            .ok()?;
        if res.status != 200 {
            return None;
        }
        let proof: vapor_proto::TrailLeaseBinding = serde_json::from_slice(&res.body).ok()?;
        (proof.daemon_host == local_id).then_some(proof)
    }

    fn permits_spare_capacity(
        &self,
        run: &str,
        lease: LeaseToken,
        model: &str,
    ) -> Result<bool, String> {
        if !self.allows_standalone_view() || !crate::mission::is_run_id(run) {
            return Ok(false);
        }
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("Spare capacity requires the owning daemon")?;
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .ok_or("Missing Mission home")?;
        let token =
            vapor_providers::mission_receipts::capability(&home, run).map_err(|e| e.to_string())?;
        let body = serde_json::to_vec(
            &serde_json::json!({"capability":token,"lease":lease,"model":model}),
        )
        .map_err(|e| e.to_string())?;
        let resp = self.req_sync(
            ep,
            "POST",
            &format!("/v1/missions/runs/{run}/capacity"),
            Some(&body),
        )?;
        if resp.status != 200 {
            return Ok(false);
        }
        serde_json::from_slice(&resp.body).map_err(|e| e.to_string())
    }

    fn acquire_lease(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(&req)
                .map_err(|e| format!("failed to serialize acquire request: {e}"))?;
            match self.req_sync(ep, "POST", "/v1/leases/acquire", Some(&body)) {
                Ok(resp) if resp.status == 204 || resp.status == 404 => return Ok(None),
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if resp.body.is_empty() || resp.body.trim_ascii() == b"null" {
                        return Ok(None);
                    }
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid lease JSON from vapord: {e}"));
                }
                Ok(resp) => {
                    return Err(format!(
                        "vapord /v1/leases/acquire returned HTTP {}",
                        resp.status
                    ));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.acquire_lease(req);
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .acquire_lease(req)
    }

    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(&RenewLeaseBody { token, ttl_secs })
                .map_err(|e| format!("failed to serialize renew request: {e}"))?;
            match self.req_sync(ep, "POST", "/v1/leases/renew", Some(&body)) {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if resp.body.is_empty() {
                        return Ok(true);
                    }
                    if let Ok(parsed) = serde_json::from_slice::<RenewLeaseResponse>(&resp.body) {
                        return Ok(parsed.renewed);
                    }
                    return serde_json::from_slice::<bool>(&resp.body)
                        .map_err(|e| format!("invalid renew response from vapord: {e}"));
                }
                Ok(resp) if resp.status == 404 || resp.status == 409 => return Ok(false),
                Ok(resp) => {
                    return Err(format!(
                        "vapord /v1/leases/renew returned HTTP {}",
                        resp.status
                    ));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.renew_lease(token, ttl_secs);
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .renew_lease(token, ttl_secs)
    }

    fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(&ReleaseLeaseBody { token })
                .map_err(|e| format!("failed to serialize release request: {e}"))?;
            match self.req_sync(ep, "POST", "/v1/leases/release", Some(&body)) {
                Ok(resp) if (200..300).contains(&resp.status) || resp.status == 404 => {
                    return Ok(());
                }
                Ok(resp) => {
                    return Err(format!(
                        "vapord /v1/leases/release returned HTTP {}",
                        resp.status
                    ));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.release_lease(token);
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .release_lease(token)
    }

    fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
        if let Some(ep) = &self.endpoint {
            match self.req_sync(ep, "GET", "/v1/snapshot", None) {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    let snap: PoolSnapshot = serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid snapshot JSON from vapord: {e}"))?;
                    return Ok(snap.accounts);
                }
                Ok(resp) => {
                    return Err(format!("vapord /v1/snapshot returned HTTP {}", resp.status));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.list_accounts();
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .list_accounts()
    }
}

pub(crate) fn local_endpoint() -> Result<DaemonEndpoint, String> {
    let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.into());
    let endpoint = DaemonEndpoint::parse(&url)?;
    if !endpoint.is_local() {
        return Err("Run this command on the host that owns the session.".into());
    }
    Ok(endpoint)
}

/// Starting a session requires the person.
fn local_dispatch_endpoint() -> Result<(DaemonEndpoint, String), String> {
    let endpoint = local_endpoint()?;
    let token = local_actor_token(Some(
        "Starting a session requires the person's confirmation.",
    ))?;
    Ok((endpoint, token))
}

/// A wrapped caller always uses its session credential, including after a failed refresh.
pub(crate) fn local_actor_token(person_required: Option<&str>) -> Result<String, String> {
    let inside = [
        crate::swap::SESSION_ID_ENV,
        SESSION_TOKEN_ENV,
        SESSION_CREDENTIAL_ENV,
        session_access::LINK_ENV,
        crate::swap::SESSION_LINES_ENV,
        "VAPOR_ACCOUNT_ID",
        "VAPOR_TASK_ID",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some());
    if inside {
        if let Some(message) = person_required {
            return Err(message.into());
        }
        session_token_from_env().ok_or_else(|| session_access::MISSING.to_owned())
    } else {
        crate::trigger_cli::write_token(
            true,
            None,
            std::env::var(AUTH_TOKEN_ENV).ok(),
            vapor_os::paths::local_client_home().as_deref(),
        )
    }
}

fn decode_dispatch_receipt(
    request: &vapor_proto::dispatch::RoutedDispatchRequest,
    body: &[u8],
) -> Result<DispatchResponse, String> {
    let receipt: vapor_proto::dispatch::RoutedDispatchResponse =
        serde_json::from_slice(body).map_err(|_| "Invalid session start receipt.")?;
    if receipt.receipt != request.receipt {
        return Err("The receipt does not match this launch request.".into());
    }
    if request.host_id.is_some() && receipt.task.host_id != request.host_id {
        return Err("The receipt names a different host.".into());
    }
    let task = &receipt.task;
    if request.receipt.is_some()
        && (!task.origin.is_dispatch()
            || task.prompt != request.prompt
            || !task.has_launch_evidence())
    {
        return Err("The host could not confirm the original session.".into());
    }
    Ok(DispatchResponse { task: receipt.task })
}

/// Return a machine-readable refusal only when the host confirms nothing launched.
/// A lost connection may already have opened a pane, so this function never retries.
pub(crate) async fn dispatch_with_route(
    request: &vapor_proto::dispatch::RoutedDispatchRequest,
    as_json: bool,
    person_prompt: bool,
) -> Result<i32, String> {
    let submission = if request
        .receipt
        .as_ref()
        .is_some_and(|r| r.action == vapor_proto::dispatch::ReceiptAction::Check)
    {
        None
    } else {
        crate::health::Submission::begin().await
    };
    let (endpoint, token) = match local_dispatch_endpoint() {
        Ok(local) => local,
        Err(_) if as_json => {
            // No HTTP write was attempted. Do not expose credentials or local paths.
            println!(
                "{}",
                serde_json::json!({"status":403,"error":"Start this session from the local Vapor app or a terminal outside a session."})
            );
            return Ok(2);
        }
        Err(error) => return Err(error),
    };
    let body = serde_json::to_vec(request).map_err(|_| "Could not encode the selected model.")?;
    let response = http_request_async_with_auth(
        &endpoint,
        "POST",
        if person_prompt {
            "/v2/dispatch?prompt_author=person"
        } else {
            "/v2/dispatch"
        },
        Some(&body),
        Some(&token),
        CONNECT_TIMEOUT,
        Duration::from_secs(60),
    )
    .await?;
    if as_json && matches!(response.status, 401 | 403) {
        println!(
            "{}",
            serde_json::json!({"status":response.status,"error":"The host could not verify permission to start a session."})
        );
        return Ok(2);
    }
    if response.status == 422 {
        let message = serde_json::from_slice::<serde_json::Value>(&response.body)
            .ok()
            .and_then(|v| {
                v.get("error")?
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                "The host refused this model selection before starting the session.".into()
            });
        if as_json {
            println!("{}", serde_json::json!({"status":422,"error":message}));
            return Ok(2);
        }
        return Err(message);
    }
    if response.status != 200 {
        return Err(format!(
            "The host did not confirm the session start (HTTP {}).",
            response.status
        ));
    }
    let receipt = decode_dispatch_receipt(request, &response.body)?;
    if let Some(submission) = submission {
        submission.confirmed(&receipt.task.id).await;
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string(&receipt).map_err(|_| "Could not encode the session receipt.")?
        );
    } else {
        println!("Dispatched {} to {}", receipt.task.id, receipt.task.project);
    }
    Ok(0)
}

pub(crate) async fn start_forum_session(id: &str) -> Result<DispatchResponse, String> {
    use std::io::Read;
    let (endpoint, token) = local_dispatch_endpoint()?;
    let mut body = Vec::new();
    const LIMIT: usize = 16 * 1024;
    io::stdin()
        .lock()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    if body.len() > LIMIT {
        return Err("Forum confirmation is too large.".into());
    }
    let confirmed: vapor_proto::ForumDispatchRequest =
        serde_json::from_slice(&body).map_err(|_| "Invalid Forum project confirmation.")?;
    let path = format!("/v1/forum/posts/{}/dispatch", encode_path_segment(id));
    let response = http_request_async_with_auth(
        &endpoint,
        "POST",
        &path,
        Some(&body),
        Some(&token),
        CONNECT_TIMEOUT,
        Duration::from_secs(60),
    )
    .await?;
    if response.status != 200 {
        return Err(format!(
            "The host did not confirm the Forum start (HTTP {}).",
            response.status
        ));
    }
    let reply: DispatchResponse =
        serde_json::from_slice(&response.body).map_err(|_| "Invalid Forum start receipt.")?;
    if reply.task.host_id.as_ref() != Some(&confirmed.host_id)
        || reply.task.project != confirmed.project
        || reply.task.cwd != confirmed.cwd
    {
        return Err("The session receipt did not match the confirmed project.".into());
    }
    Ok(reply)
}

pub(crate) async fn read_forum_post(
    id: &str,
    location_only: bool,
) -> Result<serde_json::Value, String> {
    let endpoint = local_endpoint()?;
    let token = session_access::for_delivery(&endpoint).await?;
    let mut path = format!("/v1/forum/posts/{}", encode_path_segment(id));
    let host = std::env::var_os("VAPOR_HOST_ID")
        .map(|id| id.into_string().map_err(|_| "Invalid selected host."))
        .transpose()?;
    if let Some(host) = &host {
        path.push_str("?host_id=");
        path.push_str(&encode_path_segment(host));
    }
    let response = http_request_async_with_auth(
        &endpoint,
        "GET",
        &path,
        None,
        Some(&token),
        CONNECT_TIMEOUT,
        IO_TIMEOUT,
    )
    .await?;
    match response.status {
        200 => {}
        401 | 403 => return Err("The daemon refused this Forum credential.".into()),
        404 => return Err(
            "The post is unavailable on this host. A daemon with Forum post lookup is required."
                .into(),
        ),
        code => return Err(format!("The Forum read failed (HTTP {code}).")),
    }
    #[derive(Deserialize)]
    struct Answer {
        host: String,
        post: vapor_proto::ForumPost,
    }
    let answer: Answer =
        serde_json::from_slice(&response.body).map_err(|_| "Invalid Forum post answer.")?;
    if answer.post.id != id
        || answer.host.is_empty()
        || host.as_ref().is_some_and(|id| id != &answer.host)
    {
        return Err("The daemon returned a different Forum post or host.".into());
    }
    let post = answer.post;
    let record = if location_only {
        serde_json::json!({"id":post.id,"thread_id":post.thread_id,"project":post.project})
    } else {
        serde_json::to_value(post).map_err(|e| e.to_string())?
    };
    Ok(serde_json::json!({"host":answer.host,"post":record}))
}

fn resolve_env_bearer_token(endpoint: &DaemonEndpoint) -> Option<String> {
    for key in [AUTH_TOKEN_ENV, CLOUD_TOKEN_ENV] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    if endpoint.is_tls()
        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Some(cfg) = crate::cloud::load_cloud_config(&home)
        && let Ok(configured) = DaemonEndpoint::parse(&cfg.relay_url)
        && endpoint.same_origin(&configured)
        && !cfg.token.trim().is_empty()
    {
        return Some(cfg.token);
    }
    None
}

/// Both executables ship with this sibling transport, so certificate verification and
/// TLS versions match the daemon. The helper receives credentials only after its handshake.
async fn exchange_https(
    endpoint: &DaemonEndpoint,
    request: &[u8],
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<HttpResponse, String> {
    let helper = crate::surface_session::installed_helper().map_err(|e| e.to_string())?;
    let mut child = tokio::process::Command::new(helper)
        .arg("--relay-stream")
        .env_clear()
        .envs(vapor_os::process::network_helper_environment().map_err(|e| e.to_string())?)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start the installed Vapor TLS helper: {e}"))?;
    let mut input = child.stdin.take().ok_or("missing TLS writer")?;
    let mut output = child.stdout.take().ok_or("missing TLS reader")?;
    let origin = format!("https://{}\n", endpoint.host_header());
    tokio::time::timeout(connect_timeout, async {
        input.write_all(origin.as_bytes()).await?;
        let ready = output.read_u8().await?;
        if ready != 1 {
            return Err(std::io::Error::other("invalid TLS handshake response"));
        }
        Ok(())
    })
    .await
    .map_err(|_| "TLS handshake timed out")?
    .map_err(|e| format!("TLS handshake failed: {e}"))?;
    let response = tokio::time::timeout(
        io_timeout,
        exchange_http_async(tokio::io::join(output, input), request),
    )
    .await
    .map_err(|_| "TLS request timed out")??;
    let status = tokio::time::timeout(io_timeout, child.wait())
        .await
        .map_err(|_| "TLS helper shutdown timed out")?
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("TLS response was interrupted".into());
    }
    Ok(response)
}

#[derive(Debug)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

/// A rejected project can be chosen again. A lost write may already have
/// succeeded, so only its original request can be retried.
#[derive(Debug)]
pub(crate) enum MissionFailure {
    Project(String),
    Interrupted(String),
    Other(String),
}

impl From<&str> for MissionFailure {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}

impl From<String> for MissionFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<MissionFailure> for String {
    fn from(error: MissionFailure) -> Self {
        match error {
            MissionFailure::Project(message)
            | MissionFailure::Interrupted(message)
            | MissionFailure::Other(message) => message,
        }
    }
}

const MISSION_COMMANDS: &str = "/v1/missions/commands";
const REVIEWED_MISSION_COMMANDS: &str = "/v1/missions/commands?reviewed_cwd=true";
const ROUTING_PREVIEW: &str = "/v1/routing/preview";

// spec[impl mission.compat.earlier-apps]
// Older hosts return a sentence for a rejected directory. Match known replies
// exactly and keep arbitrary host or proxy text out of the terminal.
fn mission_project_hint(
    method: &str,
    resource: &str,
    response: &HttpResponse,
) -> Option<&'static str> {
    if method != "POST"
        || !matches!(
            resource,
            MISSION_COMMANDS | REVIEWED_MISSION_COMMANDS | ROUTING_PREVIEW
        )
        || !matches!(response.status, 400 | 412)
    {
        return None;
    }
    #[derive(serde::Deserialize)]
    struct Rejection<'a> {
        error: &'a str,
    }
    if resource == ROUTING_PREVIEW {
        // Earlier hosts answer a rejected preview directory with this plain text.
        let error = match serde_json::from_slice::<Rejection<'_>>(&response.body) {
            Ok(rejection) => rejection.error,
            Err(_) if response.body == b"Select a project on this host" => {
                "Select a project and its matching directory on this host."
            }
            Err(_) => return None,
        };
        return match (response.status, error) {
            (400, "Select a project and its matching directory on this host.") => Some(
                "Run `vapor routing preview taste` from a Git project directly under ~/src or a folder open in Rex, or pass `--project NAME --cwd PATH` for one.",
            ),
            (400, "Choose an absolute project directory.") => {
                Some("Pass `--project NAME --cwd PATH` with an absolute folder path on the host.")
            }
            (400, "The project directory is unavailable." | "Choose a project directory.") => {
                Some("The project folder is unavailable. Check the `--cwd` path on the host.")
            }
            _ => None,
        };
    }
    let rejection: Rejection<'_> = serde_json::from_slice(&response.body).ok()?;
    match (response.status, rejection.error) {
        (400, "Select a project and its matching directory on this host.") => Some(
            "Choose a Git project directly under ~/src or a folder open in Rex on the selected host. Match the project name to the folder or Rex session.",
        ),
        (400, "Choose an absolute project directory.") => {
            Some("Give the project name and an absolute folder path on the selected host.")
        }
        (400, "The project directory is unavailable.") => {
            Some("The project folder is unavailable. Check the path on the selected host.")
        }
        (400, "Choose a project directory.") => Some("Select the project folder on the host."),
        (412, "The Mission project directory changed.")
            if resource == REVIEWED_MISSION_COMMANDS =>
        {
            Some("The project folder changed. Review the Mission again.")
        }
        _ => None,
    }
}

/// The query of a claim a person asked for: `by=person`, unless it is asked from inside
/// the session `session`, which it names instead.
fn person_claim_query(session: Option<&str>) -> String {
    match session.map(str::trim).filter(|s| !s.is_empty()) {
        Some(session) => format!("?session={}", encode_path_segment(session)),
        None => "?by=person".to_string(),
    }
}

fn build_http_request(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    bearer_token: Option<&str>,
    acting_session: Option<&str>,
) -> Vec<u8> {
    let full_path = endpoint.full_path(path);
    let host = endpoint.host_header();
    let payload = body.unwrap_or(&[]);

    let mut req = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(token) = bearer_token.map(str::trim).filter(|t| !t.is_empty()) {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(session) = acting_session {
        req.push_str("Vapor-Acting-Session: ");
        req.push_str(session);
        req.push_str("\r\n");
    }
    if !payload.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");

    // Reserved first, so the body is copied once and no outgrown buffer holds it.
    let mut bytes = req.into_bytes();
    bytes.reserve_exact(payload.len());
    bytes.extend_from_slice(payload);
    bytes
}

#[cfg(test)]
async fn http_request_async(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<HttpResponse, String> {
    http_request_async_with_auth(
        endpoint,
        method,
        path,
        body,
        None,
        CONNECT_TIMEOUT,
        IO_TIMEOUT,
    )
    .await
}

pub(crate) async fn http_request_async_with_timeout(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    http_request_async_with_auth(endpoint, method, path, body, None, timeout, timeout).await
}

enum RequestFailure {
    Connect(std::io::Error),
    Other(String),
}
impl From<String> for RequestFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl RequestFailure {
    fn message(self) -> String {
        match self {
            Self::Connect(error) => error.to_string(),
            Self::Other(message) => message,
        }
    }
}

pub(crate) async fn http_request_async_with_auth(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    bearer_token: Option<&str>,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<HttpResponse, String> {
    dispatch_http(
        endpoint,
        method,
        path,
        body,
        bearer_token,
        connect_timeout,
        io_timeout,
    )
    .await
    .map_err(RequestFailure::message)
}

async fn dispatch_http(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    bearer_token: Option<&str>,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<HttpResponse, RequestFailure> {
    validate_http_request(method, path, bearer_token)?;
    let raw_req = build_http_request(endpoint, method, path, body, bearer_token, None);

    send_prepared_http(endpoint, raw_req, connect_timeout, io_timeout).await
}

async fn send_prepared_http(
    endpoint: &DaemonEndpoint,
    raw_req: Vec<u8>,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<HttpResponse, RequestFailure> {
    // The serialized buffer may carry a connection value or acting credential.
    let raw_req = Zeroizing::new(raw_req);
    if matches!(endpoint, DaemonEndpoint::Tcp { tls: true, .. }) {
        return exchange_https(endpoint, &raw_req, connect_timeout, io_timeout)
            .await
            .map_err(Into::into);
    }
    let stream = plain_stream(endpoint, connect_timeout, false, None).await?;
    tokio::time::timeout(io_timeout, exchange_http_async(stream, &raw_req))
        .await
        .map_err(|_| "HTTP request timed out".to_string())?
        .map_err(Into::into)
}

async fn plain_stream(
    endpoint: &DaemonEndpoint,
    limit: Duration,
    local_only: bool,
    managed_pid: Option<u32>,
) -> Result<Box<dyn crate::http1::Stream>, RequestFailure> {
    match endpoint {
        DaemonEndpoint::Tcp {
            host, port, tls, ..
        } => {
            if *tls {
                return Err("A plain connection cannot serve a TLS endpoint."
                    .to_owned()
                    .into());
            }
            let stream = tokio::time::timeout(limit, TcpStream::connect((host.as_str(), *port)))
                .await
                .map_err(|_| format!("connect timeout to {host}:{port}"))?
                .map_err(RequestFailure::Connect)?;
            if local_only
                && !stream
                    .peer_addr()
                    .map_err(RequestFailure::Connect)?
                    .ip()
                    .is_loopback()
            {
                return Err("The file daemon must be on the loopback interface."
                    .to_owned()
                    .into());
            }
            if let Some(pid) = managed_pid {
                let peer = stream.peer_addr().map_err(|_| unverified_service())?;
                let local = stream.local_addr().map_err(|_| unverified_service())?;
                if !peer.ip().is_loopback() || !local.ip().is_loopback() {
                    return Err(unverified_service().into());
                }
                // A successful connect can precede accept() on the service.
                let owned = tokio::task::spawn_blocking(move || {
                    for _ in 0..4 {
                        if vapor_os::peer::owns_loopback_connection(pid, peer, local) {
                            return true;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    false
                })
                .await
                .map_err(|_| unverified_service())?;
                if !owned {
                    return Err(unverified_service().into());
                }
            }
            Ok(Box::new(stream))
        }
        #[cfg(unix)]
        DaemonEndpoint::Unix { path, .. } => {
            if local_only && !path.is_absolute() {
                return Err("The local daemon socket requires an absolute path."
                    .to_owned()
                    .into());
            }
            let stream = tokio::time::timeout(limit, UnixStream::connect(path))
                .await
                .map_err(|_| format!("connect timeout to socket {}", path.display()))?
                .map_err(RequestFailure::Connect)?;
            if let Some(pid) = managed_pid
                && stream
                    .peer_cred()
                    .ok()
                    .and_then(|cred| cred.pid())
                    .and_then(|value| u32::try_from(value).ok())
                    != Some(pid)
            {
                return Err(unverified_service().into());
            }
            Ok(Box::new(stream))
        }
    }
}

fn unverified_service() -> String {
    "could not verify the local endpoint belongs to the managed vapord process".into()
}

/// Issues a read only on a connection whose peer is the service manager's process.
/// The request, including any local daemon credential, follows the identity check.
pub(crate) async fn managed_service_get(
    endpoint: &DaemonEndpoint,
    pid: u32,
    path: &str,
) -> Result<HttpResponse, String> {
    if !endpoint.is_local() || endpoint.is_tls() {
        return Err(unverified_service());
    }
    let stream = plain_stream(endpoint, CONNECT_TIMEOUT, true, Some(pid))
        .await
        .map_err(RequestFailure::message)?;
    let token = std::env::var(AUTH_TOKEN_ENV).ok().map(Zeroizing::new);
    let bearer = token.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty());
    validate_http_request("GET", path, bearer)?;
    let request = Zeroizing::new(build_http_request(
        endpoint, "GET", path, None, bearer, None,
    ));
    tokio::time::timeout(IO_TIMEOUT, exchange_http_async(stream, &request))
        .await
        .map_err(|_| "managed daemon read timed out".to_string())?
}

pub(crate) async fn local_stream(
    endpoint: &DaemonEndpoint,
) -> Result<Box<dyn crate::http1::Stream>, String> {
    if !endpoint.is_local() {
        return Err("File commands require the local daemon.".into());
    }
    plain_stream(endpoint, CONNECT_TIMEOUT, true, None)
        .await
        .map_err(RequestFailure::message)
}

async fn exchange_http_async<S>(mut stream: S, raw_req: &[u8]) -> Result<HttpResponse, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream
        .write_all(raw_req)
        .await
        .map_err(|e| format!("failed to write HTTP request: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("failed to flush HTTP request: {e}"))?;

    // Local launches and form reads have bounded records. Limit the wire
    // response before parsing headers or decoding chunks. Allow 1 MiB for
    // framing above the largest decoded mailbox page. Other callers, including
    // snapshots and downloads, keep their own response contracts.
    let mission = raw_req
        .strip_prefix(b"GET /v2/missions")
        .or_else(|| raw_req.strip_prefix(b"POST /v2/missions"))
        .is_some_and(|rest| matches!(rest.first(), Some(b' ' | b'?' | b'/')));
    let bounded = mission
        || raw_req.starts_with(b"GET /api/native/spaces ")
        || raw_req.starts_with(b"POST /api/native/spaces ")
        || raw_req.starts_with(b"POST /v2/dispatch ")
        || raw_req.starts_with(b"POST /v2/dispatch?")
        || raw_req.starts_with(b"GET /v1/history/turn?")
        || raw_req.starts_with(b"GET /v2/meta ")
        || raw_req.starts_with(b"POST /v2/session-approval/")
        || raw_req.starts_with(b"POST /v2/session-input/")
        || raw_req.starts_with(b"POST /v2/paired-session-input/")
        || raw_req.starts_with(b"POST /v2/session-views/")
        || raw_req.starts_with(b"POST /v2/selection-effects/")
        || raw_req.starts_with(b"POST /v2/field/fuel-marks/")
        || raw_req.starts_with(b"GET /v2/files/preview/visit ")
        || raw_req.starts_with(b"GET /v2/notifications?mailbox_for=mac&")
        || raw_req.starts_with(b"GET /v2/notifications/")
        || raw_req.starts_with(b"POST /v2/paired-notifications/")
        || raw_req.starts_with(b"POST /v2/notifications/");
    // One scrubbed, oversized pending edit can include the same value twice,
    // in the row and in its changes. Bound an explicit local recovery read.
    let limit: u64 =
        if raw_req.starts_with(b"GET /v2/sync/") || raw_req.starts_with(b"POST /v2/sync/") {
            64 * 1024 * 1024
        } else if raw_req.starts_with(b"GET /v1/history/attachment?") {
            17 * 1024 * 1024
        } else if raw_req.starts_with(b"POST /rpc ") {
            // Local Browser metadata or a small preview, plus HTTP framing.
            1024 * 1024
        } else if bounded {
            4 * 1024 * 1024
        } else {
            u64::MAX
        };
    let mut raw_resp = Vec::new();
    stream
        .take(limit.saturating_add(1))
        .read_to_end(&mut raw_resp)
        .await
        .map_err(|e| format!("failed to read HTTP response: {e}"))?;
    if raw_resp.len() as u64 > limit {
        return Err(format!(
            "The host response exceeded {} MiB.",
            limit / (1024 * 1024)
        ));
    }
    parse_http_response(&raw_resp)
}

fn http_request_sync_with_auth(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    bearer_token: Option<&str>,
) -> Result<HttpResponse, String> {
    validate_http_request(method, path, bearer_token)?;
    let io_timeout = request_io_timeout(method, path);
    let raw_req = build_http_request(endpoint, method, path, body, bearer_token, None);

    match endpoint {
        DaemonEndpoint::Tcp {
            host, port, tls, ..
        } => {
            if *tls {
                // Blocking clients also run inside async applications. Own this runtime on a
                // scoped thread rather than nesting a Tokio runtime on the calling thread.
                return std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())?
                                .block_on(exchange_https(
                                    endpoint,
                                    &raw_req,
                                    CONNECT_TIMEOUT,
                                    io_timeout,
                                ))
                        })
                        .join()
                        .map_err(|_| "TLS worker exited unexpectedly")?
                });
            }
            let mut stream = StdTcpStream::connect((host.as_str(), *port))
                .map_err(|e| format!("failed to connect to {host}:{port}: {e}"))?;
            let _ = stream.set_read_timeout(Some(io_timeout));
            let _ = stream.set_write_timeout(Some(io_timeout));
            exchange_http_sync(&mut stream, &raw_req)
        }
        #[cfg(unix)]
        DaemonEndpoint::Unix {
            path: sock_path, ..
        } => {
            let mut stream = StdUnixStream::connect(sock_path).map_err(|e| {
                format!(
                    "failed to connect to vapord socket {}: {e}",
                    sock_path.display()
                )
            })?;
            let _ = stream.set_read_timeout(Some(io_timeout));
            let _ = stream.set_write_timeout(Some(io_timeout));
            exchange_http_sync(&mut stream, &raw_req)
        }
    }
}

fn validate_http_request(method: &str, path: &str, token: Option<&str>) -> Result<(), String> {
    if method.is_empty()
        || !method.bytes().all(|ch| ch.is_ascii_uppercase())
        || !path.starts_with('/')
        || path
            .chars()
            .any(|ch| ch.is_ascii_whitespace() || ch.is_control())
        || token.is_some_and(|token| token.chars().any(|ch| ch.is_control()))
    {
        return Err("invalid HTTP request method, target, or credential header".to_string());
    }
    Ok(())
}

fn exchange_http_sync<S: io::Read + io::Write>(
    stream: &mut S,
    raw_req: &[u8],
) -> Result<HttpResponse, String> {
    stream
        .write_all(raw_req)
        .map_err(|e| format!("failed to write HTTP request: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("failed to flush HTTP request: {e}"))?;

    let mut raw_resp = Vec::new();
    stream
        .read_to_end(&mut raw_resp)
        .map_err(|e| format!("failed to read HTTP response: {e}"))?;

    parse_http_response(&raw_resp)
}

fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response: missing header terminator".to_string())?;

    let header_bytes = &raw[..header_end];
    let body_bytes = &raw[header_end + 4..];

    let header_str = std::str::from_utf8(header_bytes)
        .map_err(|e| format!("invalid UTF-8 in HTTP headers: {e}"))?;
    let mut lines = header_str.split("\r\n");

    let status_line = lines
        .next()
        .ok_or_else(|| "empty HTTP response".to_string())?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| format!("malformed HTTP status line: `{status_line}`"))?
        .parse::<u16>()
        .map_err(|e| format!("invalid HTTP status code in `{status_line}`: {e}"))?;

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if matches!(name.as_str(), "content-length" | "transfer-encoding")
                && headers.contains_key(&name)
            {
                return Err("Repeated HTTP response framing header.".to_owned());
            }
            headers.insert(name, value.trim().to_string());
        }
    }

    let body = if let Some(encoding) = headers.get("transfer-encoding") {
        if !encoding.eq_ignore_ascii_case("chunked") || headers.contains_key("content-length") {
            return Err("Ambiguous HTTP response framing.".to_owned());
        }
        decode_chunked_body(body_bytes)?
    } else if let Some(cl) = headers.get("content-length") {
        let len = cl
            .parse::<usize>()
            .map_err(|e| format!("invalid Content-Length `{cl}`: {e}"))?;
        if body_bytes.len() != len {
            return Err("HTTP response length differs from Content-Length.".to_owned());
        }
        body_bytes.to_vec()
    } else {
        body_bytes.to_vec()
    };

    Ok(HttpResponse { status, body })
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err("truncated chunked HTTP body".to_string());
        };
        let size_line = std::str::from_utf8(&input[..crlf])
            .map_err(|e| format!("invalid chunk size line: {e}"))?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|e| format!("invalid hex chunk size `{size_hex}`: {e}"))?;
        input = &input[crlf + 2..];
        if size == 0 {
            // Consume complete trailers and the empty line terminating the response.
            while input != b"\r\n" {
                let end = input
                    .windows(2)
                    .position(|w| w == b"\r\n")
                    .ok_or("truncated HTTP trailer")?;
                if !input[..end].contains(&b':') {
                    return Err("invalid HTTP trailer".into());
                }
                input = &input[end + 2..];
            }
            break;
        }
        let (chunk, rest) = input
            .split_at_checked(size)
            .ok_or("truncated chunk payload")?;
        input = rest
            .strip_prefix(b"\r\n")
            .ok_or("missing HTTP chunk separator")?;
        out.extend_from_slice(chunk);
    }
    Ok(out)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::TcpListener;
    use vapor_proto::{
        AccountId, AccountReadiness, HostId, ModelTier, ProviderKind, SessionId, SwapEpoch,
    };

    #[test]
    fn a_claim_asked_from_inside_a_session_names_it_and_carries_no_person_mark() {
        assert_eq!(person_claim_query(None), "?by=person");
        assert_eq!(person_claim_query(Some(" ")), "?by=person");
        assert_eq!(person_claim_query(Some("s-1")), "?session=s-1");
    }

    #[cfg(unix)]
    #[test]
    fn standalone_unhold_checks_native_claude_without_changing_other_profiles() {
        use std::{env, process::Command};
        const FLAG: &str = "VAPOR_STANDALONE_UNHOLD_FIXTURE";
        const TEST: &str =
            "client::tests::standalone_unhold_checks_native_claude_without_changing_other_profiles";
        if env::var_os(FLAG).is_none() {
            let home = unique_temp_path("claude-unhold");
            fs::create_dir_all(home.join(".claude")).unwrap();
            let bin = home.join("claude");
            vapor_test_support::write_executable(
                &bin,
                r#"#!/bin/sh
: > "$CLAUDE_CONFIG_DIR/entered"
[ "$*" = 'auth status --json' ] || exit 2
: > "$CLAUDE_CONFIG_DIR/args-matched"
printf '%s\n' '{"loggedIn":false}' || exit 3
: > "$CLAUDE_CONFIG_DIR/output-written"
exit 1
"#,
                0o700,
            );
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .env(FLAG, "1")
                .env("HOME", &home)
                .env("PATH", "/bin:/usr/bin")
                .env("VAPOR_CLAUDE_BIN", bin)
                .status()
                .unwrap();
            fs::remove_dir_all(home).unwrap();
            assert!(output.success());
            return;
        }
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        let store = LocalPoolStore::in_memory();
        let mut local = sample_account("claude:default");
        local.config_dir = Some(home.join(".claude").to_string_lossy().into_owned());
        local.readiness = AccountReadiness::Held {
            reason: "maintenance".into(),
        };
        for (mut row, expected) in [
            (local.clone(), AccountReadiness::SignedOut),
            (local, AccountReadiness::Ready),
        ] {
            if expected == AccountReadiness::Ready {
                row.host_id = Some(HostId("remote-fixture".into()));
            }
            store.upsert_account(row.clone()).unwrap();
            let actual = store.unhold_account(&row.id).unwrap().readiness;
            if actual != expected {
                let profile = home.join(".claude");
                let entered = profile.join("entered").exists();
                let matched = profile.join("args-matched").exists();
                let wrote = profile.join("output-written").exists();
                let cwd = env::temp_dir();
                // Compare the same fixture using an ordinary stdout pipe. Only the
                // numeric status and length are useful here. Never log its contents.
                let pipe = Command::new(home.join("claude"))
                    .args(["auth", "status", "--json"])
                    .env("CLAUDE_CONFIG_DIR", &profile)
                    .current_dir(&cwd)
                    .output()
                    .map(|out| (out.status.code(), out.stdout.len()))
                    .map_err(|err| (err.kind(), err.raw_os_error()));
                panic!(
                    "expected {expected:?}, got {actual:?}; fixture entered={entered}, \
                     args matched={matched}, stdout written={wrote}, temp directory \
                     available={}, path absolute={}, ordinary pipe={pipe:?}",
                    cwd.is_dir(),
                    home.is_absolute(),
                );
            }
        }
    }

    #[test]
    fn standalone_projection_only_admitted_for_direct_local_daemons() {
        for (target, expected) in [
            ("http://127.0.0.1:7845", true),
            ("http://localhost:8432/api/relay", false),
            ("https://vapor.town/api/relay", false),
            ("http://127.0.0.1:8432/custom-workspace", false),
        ] {
            assert_eq!(
                VaporClient::new(target, None)
                    .unwrap()
                    .allows_standalone_view(),
                expected,
                "{target}"
            );
        }
    }

    #[test]
    fn summary_picker_and_save_allow_discovery_and_old_hosts_show_recovery() {
        let status = "/v1/history/auto-summaries";
        let models = "/v1/history/auto-summaries/models";
        let selected = "/v1/history/auto-summaries/selection";
        assert_eq!(actor_io_timeout("POST", selected), Duration::from_secs(25));
        assert_eq!(
            settings_error(selected, 404, None),
            settings_error(models, 404, None)
        );
        assert!(actor_io_timeout("GET", models) > Duration::from_secs(20));
        assert!(actor_io_timeout("POST", status) > Duration::from_secs(20));
        assert_eq!(actor_io_timeout("GET", status), IO_TIMEOUT);
        let missing = settings_error(status, 404, Some("0.7.35")).unwrap();
        assert!(missing.contains("0.7.35") && missing.contains(env!("CARGO_PKG_VERSION")));
        assert!(missing.contains("vapor daemon restart") && !missing.contains("--force"));
        let malformed = settings_error(models, 404, Some("unknown\nPrivate")).unwrap();
        assert!(!malformed.contains("Private"));
        assert!(
            settings_error(status, 409, None)
                .unwrap()
                .contains("status")
        );
        assert!(
            settings_error("/v1/routing/review", 409, None)
                .unwrap()
                .contains("routing review")
        );
        assert!(settings_error("/v2/missions", 404, None).is_none());
    }

    #[test]
    fn local_history_inference_allows_the_model_deadline_only_for_explicit_requests() {
        assert!(
            actor_io_timeout("GET", "/v1/history/chapters?task_id=fixture")
                >= Duration::from_secs(36)
        );
        assert!(actor_io_timeout("GET", "/v1/history/turn?turn=1") >= Duration::from_secs(30));
        assert!(
            actor_io_timeout("GET", "/v1/history/attachment?turn=1") >= Duration::from_secs(45)
        );
        let cold_load = Duration::from_secs(65);
        assert!(
            actor_io_timeout("GET", "/v1/history/prompts?q=words&hybrid=true&limit=5") >= cold_load
        );
        assert!(actor_io_timeout("POST", "/v1/history/embed") >= cold_load);
        for (method, path) in [
            ("GET", "/v1/history/prompts?q=hybrid%3Dtrue"),
            ("GET", "/v1/history/prompts?hybrid=false"),
            ("GET", "/v1/history/embed"),
            ("GET", "/v2/missions?hybrid=true"),
            ("POST", "/v1/history/prompts?hybrid=true"),
        ] {
            assert_eq!(actor_io_timeout(method, path), IO_TIMEOUT);
        }
    }

    pub(super) async fn accept_tcp_bounded(listener: &TcpListener) -> tokio::net::TcpStream {
        tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("client test TCP server timed out waiting for connection")
            .unwrap()
            .0
    }

    async fn join_bounded<T>(server: tokio::task::JoinHandle<T>) -> T {
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("client test server timed out before completing")
            .unwrap()
    }

    #[tokio::test]
    async fn the_person_client_waits_for_a_cold_local_model() {
        use tokio::io::AsyncBufReadExt;
        for (method, path) in [
            ("POST", "/v1/history/embed"),
            ("GET", "/v1/history/prompts?hybrid=true&q=phrase"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None)
                    .unwrap();
            let call = tokio::spawn(async move {
                client
                    .actor_request(method, path, None, None, None, || {
                        Ok("fixture-person".into())
                    })
                    .await
            });
            let mut stream = accept_tcp_bounded(&listener).await;
            let mut header = String::new();
            tokio::io::BufReader::new(&mut stream)
                .read_line(&mut header)
                .await
                .unwrap();
            assert_eq!(header, format!("{method} {path} HTTP/1.1\r\n"));
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(59)).await;
            tokio::task::yield_now().await;
            tokio::time::resume();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await
                .unwrap();
            drop(stream);
            assert_eq!(call.await.unwrap().unwrap(), serde_json::json!({}));
        }
    }

    #[tokio::test]
    async fn paired_management_does_not_replay_a_post_after_losing_its_reply() {
        for path in [
            "/v2/paired-session-input/approve",
            "/v2/session-views/admit",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None)
                    .unwrap();
            let body = br#"{"receipt":"fixture"}"#;
            let serve = async {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(stream.read_u8().await.unwrap());
                }
                assert!(headers.starts_with(format!("POST {path} HTTP/1.1").as_bytes()));
                let mut bytes = vec![0; body.len()];
                stream.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes, body);
                // Close after receiving the entire request, without a reply.
            };
            let call = client.actor_response(
                "POST",
                path,
                Some(body),
                None,
                None,
                Box::new(|| Ok("fixture-person".into())),
            );
            let (_, result) =
                tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(serve, call) })
                    .await
                    .unwrap();
            assert!(result.is_err());
            assert!(
                tokio::time::timeout(Duration::from_millis(30), listener.accept())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn actor_request_preserves_the_issuer_and_body_on_credential_refresh() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let body = br#"{"request_id":"stable"}"#;
        let serve = async {
            for (token, status) in [
                ("expired", "401 Unauthorized"),
                ("replacement", "202 Accepted"),
            ] {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(stream.read_u8().await.unwrap());
                }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with("POST /v2/missions HTTP/1.1\r\n"));
                assert!(
                    headers
                        .lines()
                        .any(|h| h == format!("Authorization: Bearer {token}"))
                );
                assert!(
                    headers
                        .lines()
                        .any(|h| h == "Vapor-Acting-Session: same-session")
                );
                assert!(
                    headers
                        .lines()
                        .any(|h| h == format!("Content-Length: {}", body.len()))
                );
                let mut received = vec![0; body.len()];
                stream.read_exact(&mut received).await.unwrap();
                assert_eq!(received, body);
                stream
                    .write_all(
                        format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\n\r\n{{}}").as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        };
        let (_, result) = tokio::join!(
            serve,
            client.actor_request(
                "POST",
                "/v2/missions",
                Some(body),
                Some("expired"),
                Some("same-session"),
                || Ok("replacement".into())
            )
        );
        assert_eq!(result.unwrap(), serde_json::json!({}));
    }

    #[tokio::test]
    async fn actor_request_cannot_refresh_a_session_as_the_person_or_send_to_a_relay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let never = || -> Result<String, String> { panic!("unexpected credential lookup") };
        let serve = async {
            let mut stream = accept_tcp_bounded(&listener).await;
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(stream.read_u8().await.unwrap());
            }
            stream
                .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        };
        let (_, result) = tokio::join!(
            serve,
            client.actor_request("GET", "/v2/missions", None, Some("expired"), None, never)
        );
        assert!(result.unwrap_err().contains("HTTP 401"));
        assert!(
            client
                .actor_request("GET", "/v2/missions", None, None, Some("a\r\nb"), never)
                .await
                .unwrap_err()
                .contains("invalid")
        );
        let relay = VaporClient::new("http://localhost:7845/api/relay", None).unwrap();
        assert!(
            relay
                .actor_request("GET", "/v2/missions", None, None, None, never)
                .await
                .unwrap_err()
                .contains("mission's host")
        );
    }

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    #[must_use]
    struct TempPath(PathBuf);

    impl std::ops::Deref for TempPath {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for TempPath {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<std::ffi::OsStr> for TempPath {
        fn as_ref(&self) -> &std::ffi::OsStr {
            self.0.as_os_str()
        }
    }

    impl Drop for TempPath {
        fn drop(&mut self) {
            if self.0.is_dir() {
                let _ = fs::remove_dir_all(&self.0);
            } else {
                let _ = fs::remove_file(&self.0);
            }
        }
    }

    fn unique_temp_path(name: &str) -> TempPath {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        TempPath(std::env::temp_dir().join(format!("vc-{name}-{}-{seq}", std::process::id())))
    }

    fn sample_account(id: &str) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: id.to_string(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[tokio::test]
    async fn accepted_import_disconnect_never_replays_into_standalone_pool() {
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("{e}"),
        };
        let addr = listener.local_addr().unwrap();
        match TcpStream::connect(addr).await {
            Ok(probe) => {
                drop(probe);
                let _ = accept_tcp_bounded(&listener).await;
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("probe connect failed: {e}"),
        }
        let server = tokio::spawn(async move {
            let mut socket = accept_tcp_bounded(&listener).await;
            let mut buf = [0u8; 1024];
            use tokio::io::AsyncReadExt;
            let n = socket.read(&mut buf).await.unwrap();
            assert!(String::from_utf8_lossy(&buf[..n]).starts_with("POST /v1/accounts/import "));
        });
        let local = Arc::new(LocalPoolStore::in_memory());
        let client = VaporClient {
            endpoint: Some(DaemonEndpoint::parse(&format!("http://{addr}")).unwrap()),
            fallback: Some(local.clone()),
            bearer_token: None,
            reports: Arc::new(report::Reports::from_env()),
        };
        assert!(client.import_accounts().await.is_err());
        join_bounded(server).await;
        assert!(local.snapshot().unwrap().accounts.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires the installed sibling TLS helper and public Vapor health endpoint"]
    async fn installed_tls_transport_reaches_public_health_from_async_and_blocking_clients() {
        let endpoint = DaemonEndpoint::parse("https://vapor.town").unwrap();
        let asynchronous = http_request_async_with_auth(
            &endpoint,
            "GET",
            "/api/health",
            None,
            None,
            Duration::from_secs(15),
            Duration::from_secs(20),
        )
        .await
        .unwrap();
        assert_eq!(asynchronous.status, 200);
        let blocking =
            http_request_sync_with_auth(&endpoint, "GET", "/api/health", None, None).unwrap();
        assert_eq!(blocking.status, 200);
        for response in [asynchronous, blocking] {
            assert!(
                serde_json::from_slice::<serde_json::Value>(&response.body)
                    .unwrap()
                    .is_object()
            );
        }
    }

    #[test]
    fn parses_tcp_and_unix_endpoints() {
        let http_ep = DaemonEndpoint::parse("http://127.0.0.1:7845").unwrap();
        assert_eq!(
            http_ep,
            DaemonEndpoint::Tcp {
                host: "127.0.0.1".to_string(),
                port: 7845,
                base_path: String::new(),
                tls: false,
            }
        );
        assert_eq!(
            http_ep.events_ws_url().as_deref(),
            Some("ws://127.0.0.1:7845/v1/events")
        );

        let ipv6_ep = DaemonEndpoint::parse("http://[::1]:8080/api/").unwrap();
        assert_eq!(
            ipv6_ep,
            DaemonEndpoint::Tcp {
                host: "::1".to_string(),
                port: 8080,
                base_path: "/api".to_string(),
                tls: false,
            }
        );

        let https_ep = DaemonEndpoint::parse("https://vapor.town/relay/").unwrap();
        assert_eq!(
            https_ep,
            DaemonEndpoint::Tcp {
                host: "vapor.town".to_string(),
                port: 443,
                base_path: "/relay".to_string(),
                tls: true,
            }
        );
        assert_eq!(
            https_ep.events_ws_url().as_deref(),
            Some("wss://vapor.town/relay/v1/events")
        );
        assert_eq!(https_ep.host_header(), "vapor.town");

        let req_bytes = build_http_request(
            &https_ep,
            "GET",
            "/v1/snapshot",
            None,
            Some("tok-abc"),
            None,
        );
        let req_str = String::from_utf8(req_bytes).unwrap();
        assert!(req_str.contains("Authorization: Bearer tok-abc\r\n"));

        #[cfg(unix)]
        for path in ["/tmp/vapord.sock", "/tmp/Vapor Support/vapord.sock"] {
            assert_eq!(
                DaemonEndpoint::parse(&format!("unix://{path}")).unwrap(),
                DaemonEndpoint::Unix {
                    path: PathBuf::from(path),
                    base_path: String::new(),
                }
            );
        }
    }

    #[test]
    fn endpoint_credentials_are_origin_bound_and_headers_reject_injection() {
        let relay = DaemonEndpoint::parse("https://vapor.town").unwrap();
        assert!(relay.same_origin(&DaemonEndpoint::parse("https://vapor.town/api/relay").unwrap()));
        assert!(!relay.same_origin(&DaemonEndpoint::parse("https://another.example").unwrap()));
        assert!(!relay.same_origin(&DaemonEndpoint::parse("http://vapor.town").unwrap()));
        assert!(!relay.same_origin(&DaemonEndpoint::parse("https://vapor.town:444").unwrap()));
        for url in [
            "https://user:secret@vapor.town",
            "https://vapor.town\r\nInjected:yes",
            "https://vapor.town#fragment",
            "https://vapor.town?query",
        ] {
            assert!(DaemonEndpoint::parse(url).is_err());
        }
        assert!(validate_http_request("GET", "/v1/tasks", Some("token\r\nInjected:yes")).is_err());
        assert!(validate_http_request("GET", "/v1/tasks\r\nInjected:yes", None).is_err());
    }

    #[test]
    fn a_keyed_receipt_confirms_only_the_original_launch() {
        use serde_json::json;
        let request: vapor_proto::dispatch::RoutedDispatchRequest = serde_json::from_value(json!({
            "host_id": "studio", "prompt": "check the guide", "route":{"choice":"auto", "ultra": false},
            "receipt": {"id": "0123456789abcdef0123456789abcdef", "action":"check"}
        })).unwrap();
        let reply = json!({"receipt":request.receipt, "task":{
            "host_id":"studio","id":"test-1","prompt":"check the guide",
            "title":"Test", "provider":"codex", "cwd":"/demo","project":"demo",
            "rex_session":"s","rex_block":"b","state":"working","headline":"",
            "created_at_secs":10, "updated_at_secs":10
        }});
        let read = |value: &serde_json::Value| {
            decode_dispatch_receipt(&request, &serde_json::to_vec(value).unwrap())
        };
        read(&reply).unwrap();
        let mut stale = reply.clone();
        stale["receipt"]["id"] = json!("1123456789abcdef0123456789abcdef");
        assert!(
            read(&stale).is_err(),
            "same host and prompt, different request"
        );
        stale["receipt"] = reply["receipt"].clone();
        stale["receipt"]["action"] = json!("start");
        assert!(read(&stale).is_err(), "start response on a receipt check");
        stale["receipt"] = json!(null);
        assert!(read(&stale).is_err());
        stale.as_object_mut().unwrap().remove("receipt");
        assert!(read(&stale).is_err());
        let mut legacy = serde_json::to_value(&request).unwrap();
        legacy.as_object_mut().unwrap().remove("receipt");
        let unkeyed = serde_json::from_value(legacy).unwrap();
        decode_dispatch_receipt(&unkeyed, &serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(decode_dispatch_receipt(&unkeyed, &serde_json::to_vec(&reply).unwrap()).is_err());
        for (field, value) in [
            ("id", " "),
            ("prompt", "a different launch"),
            ("origin", "terminal"),
            ("host_id", "another"),
            ("rex_block", " "),
            ("rex_block", "block:1\n"),
            ("id", "task\0"),
        ] {
            let mut other = reply.clone();
            other["task"][field] = json!(value);
            assert!(read(&other).is_err(), "{field}");
        }
        let mut attached = reply;
        attached["task"]["rex_block"] = json!(null);
        for id in ["", "  ", "wrapper ", "wrapper\0"] {
            attached["task"]["session_id"] = json!(id);
            assert!(read(&attached).is_err());
        }
        attached["task"]["session_id"] = json!("wrapper");
        read(&attached).unwrap();
    }

    #[test]
    fn a_partial_or_ambiguous_http_frame_never_confirms_a_launch() {
        for wire in [
            "Content-Length: 3\r\n\r\n{}",
            "Content-Length: 2\r\n\r\n{}x",
            "Content-Length: 1\r\nContent-Length: 2\r\n\r\n{}",
            "Transfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n2\r\n{}xx0\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n",
            "Transfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\nextra",
            "Transfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n{}",
        ] {
            let raw = format!("HTTP/1.1 200 OK\r\n{wire}");
            assert!(parse_http_response(raw.as_bytes()).is_err(), "{wire:?}");
        }
    }

    #[test]
    fn decodes_chunked_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"ok\r\n7\r\n\":true}\r\n0\r\n\r\n";
        let resp = parse_http_response(raw).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, br#"{"ok":true}"#);
    }

    #[test]
    fn standalone_pool_cannot_keep_a_provider_display_as_verified() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/pool.json");
        let mut stale = sample_account("claude:old");
        stale.facets.insert(
            vapor_proto::NATIVE_LOGIN.into(),
            serde_json::json!({
                "email":"old@example.test","plan":"pro","observed_at_secs":1
            }),
        );
        {
            use vapor_os::private_file::{self, Create};
            private_file::create_dir(path.parent().unwrap(), false).unwrap();
            let file = private_file::open(&path, Create::New).unwrap();
            serde_json::to_writer(file, &serde_json::json!({"accounts":[&stale]})).unwrap();
        }
        let store = LocalPoolStore::open(path.clone()).unwrap();
        assert_eq!(store.snapshot().unwrap().accounts[0].login_email(), None);
        let stored = store.upsert_account(stale).unwrap();
        assert_eq!(stored.login_email(), None);
        assert!(
            !std::fs::read_to_string(path)
                .unwrap()
                .contains("old@example.test")
        );
    }

    // spec[verify harness.slot.exclusive-switching]
    #[test]
    fn standalone_leases_cannot_reach_a_paused_login_through_an_old_name() {
        let store = LocalPoolStore::in_memory();
        let mut local = sample_account("antigravity:local");
        local.provider = ProviderKind::Antigravity;
        let mut active = local.clone();
        active.id = AccountId("antigravity:work".into());
        active.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active"}),
        );
        let mut remote = local.clone();
        remote.id = AccountId("antigravity:remote".into());
        remote.host_id = Some(HostId("other-installation".into()));
        store.upsert_account(remote).unwrap();
        store.upsert_account(local).unwrap();
        store.upsert_account(active.clone()).unwrap();
        let request = AcquireLeaseRequest {
            session_id: SessionId("direct".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Antigravity,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        store.hold_account(&active.id, "pause".into()).unwrap();
        assert!(store.acquire_lease(request.clone()).unwrap().is_none());
        store.upsert_account(active.clone()).unwrap();
        assert_eq!(
            store.acquire_lease(request).unwrap().unwrap().account_id,
            active.id
        );
    }

    #[test]
    fn local_pool_store_persists_and_implements_pool_transport() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/pool.json");
        {
            let store = LocalPoolStore::open(path.to_path_buf()).unwrap();
            store.upsert_account(sample_account("claude:b")).unwrap();
            store.upsert_account(sample_account("claude:a")).unwrap();
            let request = AcquireLeaseRequest {
                session_id: SessionId("s1".into()),
                host_id: HostId("h1".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                exclude_accounts: vec![],
                allow_model_fallback: true,
                allow_cross_provider: true,
                has_queued_images: false,
                ttl_secs: 60,
            };
            let lease = store
                .acquire_lease(request.clone())
                .unwrap()
                .expect("lease");
            assert_eq!(lease.account_id.0, "claude:a");
            let second = store
                .acquire_lease(AcquireLeaseRequest {
                    session_id: SessionId("s2".into()),
                    ..request
                })
                .unwrap()
                .unwrap();
            assert_eq!(second.account_id.0, "claude:b");
            store.release_lease(second.token).unwrap();
            let conflict = store.remove_account(&lease.account_id, false).unwrap_err();
            assert!(conflict.contains("vapor sessions"));
            assert!(!conflict.contains("--force"));
            assert!(store.renew_lease(lease.token, 120).unwrap());
            store.release_lease(lease.token).unwrap();
        }

        // Reopen and verify persisted accounts.
        let file = vapor_os::private_file::open_regular(&path).unwrap();
        assert!(vapor_os::private_file::owned_private_regular(&file).unwrap());
        drop(file);
        let reopened = LocalPoolStore::open(path.to_path_buf()).unwrap();
        let accounts = reopened.list_accounts().unwrap();
        assert_eq!(accounts.len(), 2);

        let _ = fs::remove_file(&path);
    }

    // spec[verify mission.compat.earlier-apps]
    #[tokio::test]
    async fn mission_project_errors_offer_recovery_without_printing_host_text() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let command = "/v1/missions/commands";
        let reviewed = "/v1/missions/commands?reviewed_cwd=true";
        let preview = "/v1/routing/preview";
        let mismatch = r#"{"error":"Select a project and its matching directory on this host."}"#;
        let changed = r#"{"error":"The Mission project directory changed."}"#;
        let generic = "The host could not complete the Mission request.";
        for (path, status, body, hint) in [
            (command, 400, mismatch, "~/src"),
            (
                command,
                400,
                r#"{"error":"Choose an absolute project directory."}"#,
                "absolute",
            ),
            (
                command,
                400,
                r#"{"error":"The project directory is unavailable."}"#,
                "unavailable",
            ),
            (
                command,
                400,
                r#"{"error":"Choose a project directory."}"#,
                "folder",
            ),
            (reviewed, 400, mismatch, "project"),
            (reviewed, 412, changed, "Review the Mission again"),
            (
                command,
                400,
                r#"{"error":"Choose a project directory. /private/untrusted"}"#,
                generic,
            ),
            (
                command,
                400,
                r#"{"error":{"message":"/private/untrusted"}}"#,
                generic,
            ),
            (command, 400, "untrusted", generic),
            (command, 412, mismatch, generic),
            ("/v1/fuel-pools/commands", 400, mismatch, generic),
            (command, 409, mismatch, "Read its current state"),
            (preview, 400, mismatch, "--project NAME --cwd PATH"),
            (
                preview,
                400,
                "Select a project on this host",
                "--project NAME --cwd PATH",
            ),
            (
                preview,
                400,
                r#"{"error":"Choose an absolute project directory."}"#,
                "absolute",
            ),
            (
                preview,
                400,
                r#"{"error":"The project directory is unavailable."}"#,
                "--cwd",
            ),
            (
                preview,
                400,
                "Select a project on this host /private/untrusted",
                generic,
            ),
            (preview, 412, mismatch, generic),
        ] {
            let serve = async {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                let mut payload = [0; 2];
                stream.read_exact(&mut payload).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status} Error\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            };
            let ((), result) = tokio::join!(
                serve,
                client.mission_exchange::<bool>("POST", path, Some("studio"), Some(b"{}"))
            );
            let failure = result.unwrap_err();
            assert_eq!(
                matches!(failure, MissionFailure::Project(_)),
                hint != generic && status != 409
            );
            let error = String::from(failure);
            assert!(error.contains(hint), "{path} {status}: {error}");
            assert!(error.ends_with(&format!("(HTTP {status})")));
            assert!(!error.contains("untrusted"));
        }
    }

    #[tokio::test]
    async fn relay_pool_upgrade_and_revision_conflict_have_distinct_recovery() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/relay", listener.local_addr().unwrap());
        let client = VaporClient::new(&url, None).unwrap();
        for (code, expected) in [
            (
                "HOST_UPDATE_REQUIRED",
                "Update the selected host to Vapor 0.7.2",
            ),
            ("REVISION_CONFLICT", "Read its current state"),
        ] {
            let serve = async {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    header.push(stream.read_u8().await.unwrap());
                }
                let body = serde_json::json!({"error":{"code":code}}).to_string();
                let response = format!(
                    "HTTP/1.1 409 Conflict\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            };
            let ((), result) = tokio::join!(
                serve,
                client.mission_request::<bool>(
                    "GET",
                    "/v1/fuel-pools/guides",
                    Some("studio"),
                    None
                )
            );
            assert!(result.unwrap_err().contains(expected));
        }
    }

    #[tokio::test]
    async fn launch_orders_distinguish_a_legacy_endpoint_from_a_broken_pin() {
        use tokio::io::AsyncBufReadExt;
        use vapor_core::mission_routing::MissionRoutingPreferences;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let valid = serde_json::to_string(&MissionRoutingPreferences::default()).unwrap();
        let responses = [
            ("404 Not Found", ""),
            ("200 OK", "null"),
            ("200 OK", "null"),
            ("409 Conflict", ""),
            ("503 Service Unavailable", ""),
            ("200 OK", "{}"),
            (
                "200 OK",
                r#"{"version":2,"taste":[],"complex":[],"routine":[]}"#,
            ),
            ("200 OK", &valid),
        ];
        let server = async {
            for (status, body) in responses {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut first = String::new();
                tokio::io::BufReader::new(&mut stream)
                    .read_line(&mut first)
                    .await
                    .unwrap();
                assert_eq!(first, "GET /v1/routing/launch/task%20one HTTP/1.1\r\n");
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        };
        let wrapper = async {
            assert_eq!(client.launch_orders("task one", true).await.unwrap(), None);
            assert_eq!(client.launch_orders("task one", false).await.unwrap(), None);
            for _ in 0..5 {
                assert!(client.launch_orders("task one", true).await.is_err());
            }
            assert_eq!(
                client.launch_orders("task one", true).await.unwrap(),
                Some(MissionRoutingPreferences::default())
            );
        };
        tokio::join!(server, wrapper);
    }

    #[tokio::test]
    async fn slow_routing_preview_outlasts_an_ordinary_relay_request() {
        use tokio::io::AsyncBufReadExt;

        for (method, resource, should_complete) in [
            ("POST", "/v1/routing/preview", true),
            ("GET", "/v1/routing/preferences", false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/api/relay", listener.local_addr().unwrap());
            let client = VaporClient::new(&url, None).unwrap();
            let call = tokio::spawn(async move {
                client
                    .mission_request::<bool>(method, resource, Some("studio"), None)
                    .await
            });
            let mut stream = accept_tcp_bounded(&listener).await;
            let mut first_line = String::new();
            tokio::io::BufReader::new(&mut stream)
                .read_line(&mut first_line)
                .await
                .unwrap();
            assert_eq!(
                first_line,
                format!("{method} /api/relay{resource}?host_id=studio HTTP/1.1\r\n")
            );

            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(23)).await;
            tokio::task::yield_now().await;
            tokio::time::resume();
            if should_complete {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue")
                    .await
                    .unwrap();
            }
            drop(stream);
            let result = call.await.unwrap();
            if should_complete {
                assert!(result.unwrap());
            } else {
                assert!(result.unwrap_err().contains("timed out"));
            }
        }
    }

    #[tokio::test]
    async fn a_launch_or_form_reply_is_bounded_before_decoding_http() {
        let ep = DaemonEndpoint::parse("http://127.0.0.1:7845").unwrap();
        for (method, path) in [
            ("POST", "/v2/dispatch"),
            ("GET", "/v2/meta"),
            ("GET", "/v2/missions"),
            ("GET", "/v2/missions?host_id=local"),
            ("GET", "/v2/missions/kept?host_id=local&after=m_one"),
            ("GET", "/v2/missions/root/requests/keep"),
            ("GET", "/v2/missions/m_one/requests/work"),
            ("POST", "/v2/missions"),
            ("POST", "/v2/missions?host_id=local"),
            ("POST", "/v2/missions/keep"),
            ("POST", "/v2/missions/m_one/prompt"),
            ("POST", "/v2/missions/m_one/commands"),
            ("POST", "/v2/session-approval/sync"),
            ("POST", "/v2/session-input/receive"),
            ("POST", "/v2/paired-session-input/approve"),
            ("POST", "/v2/session-views/create-paired"),
            ("POST", "/v2/session-approval/launch-choice"),
            ("POST", "/v2/selection-effects/confirm"),
            ("POST", "/v2/field/fuel-marks/prepare"),
            ("GET", "/v2/files/preview/visit"),
            ("GET", "/v2/notifications?mailbox_for=mac&limit=32"),
            ("GET", "/v2/notifications/ntf_one"),
            ("POST", "/v2/notifications/ntf_one/answer"),
            ("POST", "/v2/paired-notifications/prepare"),
            ("POST", "/v2/paired-notifications/grants"),
        ] {
            let request = build_http_request(&ep, method, path, None, None, None);
            let (stream, mut server) = tokio::io::duplex(64 * 1024);
            let expected = request.clone();
            let task = tokio::spawn(async move {
                let mut buf = vec![0; expected.len()];
                server.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf, expected);
                server
                    .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                let block = [b'x'; 64 * 1024];
                for _ in 0..66 {
                    if server.write_all(&block).await.is_err() {
                        break;
                    }
                }
            });
            let wait = Duration::from_secs(5);
            let reply = tokio::time::timeout(wait, exchange_http_async(stream, &request))
                .await
                .expect("bounded duplex reply");
            assert!(
                reply.is_err_and(|error| error.contains("response exceeded")),
                "{path}"
            );
            tokio::time::timeout(wait, task)
                .await
                .expect("bounded mock server join")
                .unwrap();
        }
    }

    #[tokio::test]
    async fn http_exchange_round_trips_over_duplex_stream() {
        let ep = DaemonEndpoint::parse("http://127.0.0.1:7845").unwrap();
        let req_bytes = build_http_request(&ep, "GET", "/v1/snapshot", None, None, None);

        let snap = PoolSnapshot {
            generated_at_secs: 100,
            accounts: vec![sample_account("claude:a")],
            leases: vec![],
            metadata: BTreeMap::new(),
        };
        let snap_json = serde_json::to_string(&snap).unwrap();
        let raw_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{snap_json}",
            snap_json.len()
        );

        let (client_io, mut server_io) = tokio::io::duplex(8192);
        let server = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let n = server_io.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET /v1/snapshot HTTP/1.1\r\n"));
            assert!(req.contains("Host: 127.0.0.1:7845\r\n"));
            server_io.write_all(raw_resp.as_bytes()).await.unwrap();
            server_io.shutdown().await.unwrap();
        });

        let resp = exchange_http_async(client_io, &req_bytes).await.unwrap();
        server.await.unwrap();
        assert_eq!(resp.status, 200);
        let decoded: PoolSnapshot = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(decoded, snap);
    }

    #[tokio::test]
    async fn vapor_client_falls_back_to_local_pool_when_daemon_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/fallback-pool.json");
        let local = LocalPoolStore::open(path.to_path_buf()).unwrap();
        // Port 1 is unreachable (or blocked by sandbox); client should seamlessly fall back.
        let client = VaporClient::new("http://127.0.0.1:1", Some(local)).unwrap();

        let acc = client
            .upsert_account(&sample_account("claude:local-1"))
            .await
            .unwrap();
        assert_eq!(acc.id, AccountId("claude:local-1".into()));

        let snap = client.snapshot().await.unwrap();
        assert_eq!(snap.accounts.len(), 1);

        let probed = client.probe().await.unwrap();
        assert_eq!(probed.accounts.len(), 1);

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

        // A host with no eligible account is reachable. Never second-guess
        // its answer by granting a lease from the same local fallback.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut online = client.clone();
        online.endpoint = Some(DaemonEndpoint::parse(&url).unwrap());
        let body = serde_json::to_vec(&request).unwrap();
        let server = tokio::spawn(async move {
            let mut stream = accept_tcp_bounded(&listener).await;
            let mut bytes = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !bytes.ends_with(&body) {
                    assert!(bytes.len() < 4096);
                    assert!(stream.read_buf(&mut bytes).await.unwrap() > 0);
                }
            })
            .await
            .expect("lease request body timeout");
            assert!(bytes.starts_with(b"POST /v1/leases/acquire "));
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        assert!(online.acquire_lease(&request).await.unwrap().is_none());
        join_bounded(server).await;
        let lease = client
            .acquire_lease(&request)
            .await
            .unwrap()
            .expect("lease from local fallback");
        assert!(client.renew_lease(lease.token, 120).await.unwrap());
        client.release_lease(lease.token).await.unwrap();
        client
            .record_handoff(&HandoffReceipt {
                session_id: SessionId("s-local".into()),
                swap_epoch: SwapEpoch(1),
                from_account: AccountId("claude:local-1".into()),
                to_account: AccountId("claude:local-2".into()),
                to_provider: ProviderKind::Claude,
                committed_at_secs: 200,
                reason: None,
            })
            .await
            .unwrap();

        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn new_endpoints_fallback_gracefully_in_standalone_and_offline_modes() {
        let local = LocalPoolStore::in_memory();
        let mut codex_acc = sample_account("codex:work");
        codex_acc.provider = ProviderKind::Codex;
        local.upsert_account(codex_acc).unwrap();

        let standalone = VaporClient::standalone(local);
        let claim = standalone
            .claim_reset(&AccountId("codex:work".into()))
            .await
            .unwrap();
        assert_eq!(claim.status, ClaimResetStatus::Unavailable);
        assert_eq!(claim.provider, ProviderKind::Codex);
        assert_eq!(claim.reason.as_deref(), Some("vapord daemon not reachable"));

        assert!(standalone.list_plugins().await.unwrap().is_empty());
        assert!(standalone.test_plugin("tokscale").await.is_err());
        standalone
            .emit_event(&PoolEvent::LimitHit {
                session_id: SessionId("s1".into()),
                account_id: AccountId("codex:work".into()),
                provider: ProviderKind::Codex,
                reason: "limit".into(),
                resolved_by_reset: false,
            })
            .await
            .unwrap();

        // Offline daemon endpoint (port 1 unreachable) also falls back cleanly.
        let offline = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        let offline_claim = offline
            .claim_reset(&AccountId("codex:work".into()))
            .await
            .unwrap();
        assert_eq!(offline_claim.status, ClaimResetStatus::Unavailable);
        assert_eq!(
            offline_claim.reason.as_deref(),
            Some("vapord daemon not reachable")
        );
        assert!(offline.list_plugins().await.unwrap().is_empty());
        offline
            .emit_event(&PoolEvent::LimitHit {
                session_id: SessionId("s1".into()),
                account_id: AccountId("codex:work".into()),
                provider: ProviderKind::Codex,
                reason: "limit".into(),
                resolved_by_reset: false,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn tcp_http_client_talks_to_mock_vapord() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("bind failed: {e}"),
        };
        let addr = listener.local_addr().unwrap();

        // Probe whether loopback connect is permitted in this execution environment.
        match TcpStream::connect(addr).await {
            Ok(probe) => {
                drop(probe);
                let _ = accept_tcp_bounded(&listener).await;
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("probe connect failed: {e}"),
        }

        // Sixteen v1 requests, and the GET /v2/meta a lifecycle report asks first: this
        // daemon answers 404, so the report goes through v1 as it does on an older one.
        let server = tokio::spawn(async move {
            for _ in 0..18 {
                let mut sock = accept_tcp_bounded(&listener).await;
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("GET /v1/health ") {
                    ("200 OK", r#"{"status":"ok","version":"0.1.0"}"#.to_string())
                } else if first_line.starts_with("GET /v1/snapshot ") {
                    let snap = PoolSnapshot {
                        generated_at_secs: 100,
                        accounts: vec![sample_account("claude:a")],
                        leases: vec![],
                        metadata: BTreeMap::new(),
                    };
                    ("200 OK", serde_json::to_string(&snap).unwrap())
                } else if first_line.starts_with("POST /v1/probe ") {
                    let snap = PoolSnapshot {
                        generated_at_secs: 101,
                        accounts: vec![sample_account("claude:a")],
                        leases: vec![],
                        metadata: BTreeMap::new(),
                    };
                    ("200 OK", serde_json::to_string(&snap).unwrap())
                } else if first_line.starts_with("POST /v1/accounts/import ") {
                    let resp = ImportAccountsResponse {
                        inventory: vec![],
                        imported: vec![sample_account("claude:a")],
                        skipped: vec![AccountId("codex:existing".into())],
                    };
                    ("200 OK", serde_json::to_string(&resp).unwrap())
                } else if first_line.starts_with("POST /v1/accounts/claude:a/hold ") {
                    let mut acc = sample_account("claude:a");
                    acc.readiness = AccountReadiness::Held {
                        reason: "maintenance".into(),
                    };
                    ("200 OK", serde_json::to_string(&acc).unwrap())
                } else if first_line.starts_with("POST /v1/accounts/claude:a/unhold ") {
                    (
                        "200 OK",
                        serde_json::to_string(&sample_account("claude:a")).unwrap(),
                    )
                } else if first_line.starts_with("DELETE /v1/accounts/claude:a?force=true ") {
                    let resp = RemoveAccountResponse {
                        removed: true,
                        revoked_leases: 1,
                    };
                    ("200 OK", serde_json::to_string(&resp).unwrap())
                } else if first_line.starts_with("POST /v1/accounts/codex:a/claim-reset?by=person ")
                {
                    let resp = ClaimResetResponse {
                        account_id: AccountId("codex:a".into()),
                        provider: ProviderKind::Codex,
                        status: ClaimResetStatus::Restored,
                        reason: None,
                        reason_code: None,
                        claim_url: None,
                        source: "person".into(),
                    };
                    ("200 OK", serde_json::to_string(&resp).unwrap())
                } else if first_line.starts_with("POST /v1/accounts/codex:a/claim-reset ") {
                    let resp = ClaimResetResponse {
                        account_id: AccountId("codex:a".into()),
                        provider: ProviderKind::Codex,
                        status: ClaimResetStatus::Restored,
                        reason: Some("redeemed earned reset".into()),
                        reason_code: None,
                        claim_url: None,
                        source: "native:codex".into(),
                    };
                    ("200 OK", serde_json::to_string(&resp).unwrap())
                } else if first_line.starts_with("POST /v1/accounts ") {
                    (
                        "200 OK",
                        serde_json::to_string(&sample_account("claude:a")).unwrap(),
                    )
                } else if first_line.starts_with("POST /v1/leases/acquire ") {
                    let lease = Lease {
                        token: LeaseToken(7),
                        session_id: SessionId("s1".into()),
                        host_id: HostId("h1".into()),
                        account_id: AccountId("claude:a".into()),
                        provider: ProviderKind::Claude,
                        tier: ModelTier::Frontier,
                        acquired_at_secs: 100,
                        expires_at_secs: 400,
                    };
                    ("200 OK", serde_json::to_string(&lease).unwrap())
                } else if first_line.starts_with("POST /v1/leases/renew ") {
                    ("200 OK", r#"{"renewed":true}"#.to_string())
                } else if first_line.starts_with("POST /v1/leases/release ") {
                    ("204 No Content", String::new())
                } else if first_line.starts_with("POST /v1/handoffs ") {
                    ("201 Created", String::new())
                } else if first_line.starts_with("GET /v1/plugins ") {
                    let plugins = vec![PluginInfo {
                        name: "tokscale".into(),
                        mode: "hook".into(),
                        events: vec!["session_ended".into()],
                        capabilities: vec![],
                        command: vec!["tokscale".into(), "sync".into()],
                        manifest_path: "/tmp/plugins/tokscale/plugin.toml".into(),
                        enabled: true,
                        builtin: false,
                        last_error: None,
                        last_run_secs: None,
                    }];
                    ("200 OK", serde_json::to_string(&plugins).unwrap())
                } else if first_line.starts_with("POST /v1/plugins/tokscale/test ") {
                    ("200 OK", r#"{"output":"synced 42 tokens"}"#.to_string())
                } else if first_line.starts_with("POST /v1/events/emit ") {
                    ("202 Accepted", String::new())
                } else {
                    ("404 Not Found", String::new())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = VaporClient::new(&format!("http://{addr}"), None).unwrap();
        assert!(client.health().await.unwrap());
        let snap = client.snapshot().await.unwrap();
        assert_eq!(snap.accounts.len(), 1);
        let probed = client.probe().await.unwrap();
        assert_eq!(probed.generated_at_secs, 101);
        let acc = client
            .upsert_account(&sample_account("claude:a"))
            .await
            .unwrap();
        assert_eq!(acc.id, AccountId("claude:a".into()));

        let lease = client
            .acquire_lease(&AcquireLeaseRequest {
                session_id: SessionId("s1".into()),
                host_id: HostId("h1".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                exclude_accounts: vec![],
                allow_model_fallback: true,
                allow_cross_provider: true,
                has_queued_images: false,
                ttl_secs: 300,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.token, LeaseToken(7));
        assert!(client.renew_lease(lease.token, 300).await.unwrap());
        client.release_lease(lease.token).await.unwrap();
        client
            .record_handoff(&HandoffReceipt {
                session_id: SessionId("s1".into()),
                swap_epoch: SwapEpoch(1),
                from_account: AccountId("claude:a".into()),
                to_account: AccountId("claude:b".into()),
                to_provider: ProviderKind::Claude,
                committed_at_secs: 120,
                reason: None,
            })
            .await
            .unwrap();

        let claim = client
            .claim_reset(&AccountId("codex:a".into()))
            .await
            .unwrap();
        assert_eq!(claim.status, ClaimResetStatus::Restored);
        assert_eq!(claim.source, "native:codex");
        // A person's command says so; a session's claim carries nothing.
        let by_person = client
            .claim_reset_asked_from(&AccountId("codex:a".into()), None)
            .await
            .unwrap();
        assert_eq!(by_person.source, "person");

        let plugins = client.list_plugins().await.unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].name, "tokscale");

        let test_out = client.test_plugin("tokscale").await.unwrap();
        assert_eq!(test_out, "synced 42 tokens");

        client
            .emit_event(&PoolEvent::SessionStarted {
                session_id: SessionId("s1".into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                cwd: "/tmp".into(),
                started_at_secs: 100,
            })
            .await
            .unwrap();

        let imported = client.import_accounts().await.unwrap();
        assert_eq!(imported.imported.len(), 1);
        assert_eq!(imported.skipped, vec![AccountId("codex:existing".into())]);

        let held = client
            .hold_account(&AccountId("claude:a".into()), Some("maintenance"))
            .await
            .unwrap();
        assert_eq!(
            held.readiness,
            AccountReadiness::Held {
                reason: "maintenance".into()
            }
        );

        let unheld = client
            .unhold_account(&AccountId("claude:a".into()))
            .await
            .unwrap();
        assert_eq!(unheld.readiness, AccountReadiness::Ready);

        let removed = client
            .remove_account(&AccountId("claude:a".into()), true)
            .await
            .unwrap();
        assert!(removed.removed);
        assert_eq!(removed.revoked_leases, 1);

        join_bounded(server).await;
    }

    #[test]
    fn an_inbox_message_id_is_one_path_segment() {
        assert_eq!(inbox_path("s-1", None), "/v1/sessions/s-1/inbox");
        assert_eq!(
            inbox_path("s 1/x", Some("landing/7/failed/ab c?d#e%2F/1")),
            "/v1/sessions/s%201%2Fx/inbox/landing%2F7%2Ffailed%2Fab%20c%3Fd%23e%252F%2F1"
        );
    }

    #[tokio::test]
    async fn the_session_inbox_is_claimed_and_settled_and_an_older_daemon_is_an_error() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("bind failed: {e}"),
        };
        let addr = listener.local_addr().unwrap();
        match TcpStream::connect(addr).await {
            Ok(probe) => {
                drop(probe);
                let _ = accept_tcp_bounded(&listener).await;
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("probe connect failed: {e}"),
        }

        // A message, then nothing, then the settle, then a daemon without the routes.
        let server = tokio::spawn(async move {
            let answers = [
                (
                    "200 OK",
                    r#"{"id":"landing/7/failed/abc/1","text":"Check lint failed."}"#,
                ),
                ("200 OK", "null"),
                ("204 No Content", ""),
                ("404 Not Found", ""),
                ("404 Not Found", ""),
                (
                    "200 OK",
                    r#"{"id":"msg/q","text":"Status?","delivery_mode":"urgent_interrupt"}"#,
                ),
                (
                    "200 OK",
                    r#"{"id":"reply/q/2","text":"Done.","delivery_mode":"btw_side_chat","expires_at_secs":7}"#,
                ),
            ];
            let mut seen = Vec::new();
            for (status, body) in answers {
                let mut sock = accept_tcp_bounded(&listener).await;
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first = req.lines().next().unwrap_or("").to_owned();
                let sent = req.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
                seen.push((first, sent));
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            seen
        });

        let client = VaporClient::new(&format!("http://{addr}"), None).unwrap();
        let message = client.session_inbox("wrap-1").await.unwrap().unwrap();
        assert_eq!(message.id, "landing/7/failed/abc/1");
        assert_eq!(message.text, "Check lint failed.");
        assert_eq!(client.session_inbox("wrap-1").await.unwrap(), None);
        client
            .settle_inbox("wrap-1", &message.id, vapor_proto::InboxSettle::SENT)
            .await
            .unwrap();
        assert!(client.session_inbox("wrap-1").await.is_err());
        assert!(
            client
                .settle_inbox("wrap-1", "gone", vapor_proto::InboxSettle::SENT)
                .await
                .is_err()
        );
        let next = || {
            client.session_inbox_with_readiness(
                "wrap-1",
                vapor_proto::SessionDeliveryState::ActivelyWorking,
                true,
            )
        };
        let legacy = next().await.unwrap().unwrap();
        assert!(legacy.expires_at_secs.is_some());
        assert_eq!(next().await.unwrap().unwrap().expires_at_secs, Some(7));

        let seen = join_bounded(server).await;
        assert_eq!(seen[0].0, "GET /v1/sessions/wrap-1/inbox HTTP/1.1");
        assert_eq!(
            seen[2],
            (
                "POST /v1/sessions/wrap-1/inbox/landing%2F7%2Ffailed%2Fabc%2F1 HTTP/1.1".to_owned(),
                r#"{"outcome":"sent"}"#.to_owned()
            )
        );

        // No daemon on this machine: there is no inbox to ask, and that is not an error.
        let standalone = VaporClient::standalone(LocalPoolStore::in_memory());
        assert_eq!(standalone.session_inbox("wrap-1").await.unwrap(), None);
        standalone
            .settle_inbox("wrap-1", "m", "sent")
            .await
            .unwrap();
        standalone.reset_session_inbox("wrap-1").await.unwrap();
    }

    // spec[verify session.commands.durable+2]
    #[tokio::test]
    async fn reset_session_inbox_distinguishes_an_older_host_from_a_cleared_queue() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("bind failed: {e}"),
        };
        let addr = listener.local_addr().unwrap();
        match TcpStream::connect(addr).await {
            Ok(probe) => {
                drop(probe);
                let _ = accept_tcp_bounded(&listener).await;
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("probe connect failed: {e}"),
        }
        let server = tokio::spawn(async move {
            let answers = [
                ("204 No Content", ""),
                ("405 Method Not Allowed", ""),
                ("404 Not Found", ""),
                ("500 Internal Server Error", "boom"),
                ("200 OK", ""),
                (
                    "200 OK",
                    r#"{"id":"landing/fresh/merged","text":"Merged."}"#,
                ),
            ];
            let mut seen = Vec::new();
            for (status, body) in answers {
                let mut sock = accept_tcp_bounded(&listener).await;
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first = req.lines().next().unwrap_or("").to_owned();
                seen.push(first);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            seen
        });

        let client = VaporClient::new(&format!("http://{addr}"), None).unwrap();
        let watch = crate::swap::InboxWatch::default();
        let reset = || async {
            let epoch = watch.pending_reset().unwrap();
            let outcome = client.reset_session_inbox("wrap-1").await?;
            watch.complete_reset(epoch, outcome);
            Ok::<(), String>(())
        };
        let claim = || async {
            let epoch = watch.current_reset_epoch();
            watch
                .claim_notice(
                    &client,
                    "wrap-1",
                    epoch,
                    vapor_proto::SessionDeliveryState::IdlePrompt,
                    true,
                )
                .await
                .unwrap()
        };
        assert!(watch.accepts_notices(0));
        watch.request_reset();
        reset().await.unwrap();
        assert!(watch.accepts_notices(1));
        assert!(!watch.accepts_notices(0));
        for _ in 0..2 {
            watch.request_reset();
            reset().await.unwrap();
            assert_eq!(watch.pending_reset(), None, "do not loop on an old host");
            assert!(claim().await.is_none());
            assert!(claim().await.is_none());
        }
        watch.request_reset();
        assert!(reset().await.is_err());
        assert_eq!(watch.pending_reset(), Some(4));
        assert!(claim().await.is_none());
        reset().await.unwrap();
        assert_eq!(claim().await.unwrap().id, "landing/fresh/merged");

        let seen = join_bounded(server).await;
        assert_eq!(seen[..5], ["DELETE /v1/sessions/wrap-1/inbox HTTP/1.1"; 5]);
        assert_eq!(
            seen[5],
            "GET /v1/sessions/wrap-1/inbox?readiness=idle_prompt&supports_btw=true HTTP/1.1"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_http_client_works() {
        use tokio::net::UnixListener;

        let sock_path = unique_temp_path("vapord.sock");
        let _ = fs::remove_file(&sock_path);
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("unix bind failed: {e}"),
        };

        // Probe whether UDS connect is permitted in this execution environment.
        match UnixStream::connect(&sock_path).await {
            Ok(probe) => {
                drop(probe);
                let _ = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await;
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                let _ = fs::remove_file(&sock_path);
                return;
            }
            Err(e) => panic!("unix probe connect failed: {e}"),
        }

        let server = tokio::spawn(async move {
            let (mut sock, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .expect("client test Unix server timed out waiting for connection")
                .unwrap();
            let mut buf = vec![0u8; 1024];
            let _ = sock.read(&mut buf).await.unwrap();
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let client = VaporClient::new(&format!("unix://{}", sock_path.display()), None).unwrap();
        let resp = http_request_async(client.endpoint().unwrap(), "GET", "/healthz", None)
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"ok");

        join_bounded(server).await;
        let _ = fs::remove_file(&sock_path);
    }
}

#[cfg(test)]
mod native_page_link_tests {
    use super::*;

    #[test]
    fn host_visuals_send_one_encoded_host_or_an_unqualified_legacy_request() {
        assert_eq!(session_slots_path(None), "/v1/ui/session-slots");
        assert_eq!(
            session_slots_path(Some("studio&host_id=laptop")),
            "/v1/ui/session-slots?host_id=studio%26host_id%3Dlaptop"
        );
    }

    #[test]
    fn native_link_encodes_descriptor_and_requires_verified_local_or_remote_host() {
        let remote = VaporClient::new("https://relay.example.invalid/api/relay", None).unwrap();
        let local = VaporClient::new("http://127.0.0.1:7845", None).unwrap();
        let page = vapor_proto::WorkspacePage {
            id: "report".into(),
            title: "Reports".into(),
            plugin_id: "@sample/with&field".into(),
        };
        assert!(remote.native_page_link(&page, Some("host-a")).is_none());
        let remote = remote.with_bearer_token(Some("test-device".into()));
        let plaintext = VaporClient::new("http://relay.example.invalid/api/relay", None)
            .unwrap()
            .with_bearer_token(Some("test-device".into()));
        assert!(plaintext.native_page_link(&page, Some("host-a")).is_none());
        assert!(remote.native_page_link(&page, None).is_none());
        assert_eq!(
            remote.native_page_link(&page, Some("host-2.a")).as_deref(),
            Some(
                "vapor://workspace/page?id=report&plugin_id=%40sample%2Fwith%26field&host_id=host-2.a"
            )
        );
        assert_eq!(
            local.native_page_link(&page, None).is_some(),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            local.native_page_link(&page, Some("local-id")).as_deref(),
            Some(
                "vapor://workspace/page?id=report&plugin_id=%40sample%2Fwith%26field&host_id=local-id"
            )
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                local.native_page_link(&page, None).as_deref(),
                Some("vapor://workspace/page?id=report&plugin_id=%40sample%2Fwith%26field")
            );
        }
        assert!(remote.native_page_link(&page, Some("host&other")).is_none());
        assert!(local.native_page_link(&page, Some("\u{1b}")).is_none());
    }
}
