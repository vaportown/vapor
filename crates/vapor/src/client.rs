// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Zero-dependency HTTP/1.1 client for the `vapord` on this computer (loopback TCP or a Unix
//! socket), with the pool file (`~/.config/vapor/pool.json`) for when none runs.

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
use vapor_core::contracts::{PoolTransport, Renewal, RoutingPolicy};
use vapor_core::lease::{PoolLedger, RemoveAccountError};
use vapor_os::secrets::Zeroizing;
use vapor_proto::{
    AccountId, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest, AttachTaskRequest,
    ClaimResetResponse, ClaimResetStatus, DispatchRequest, DispatchResponse, EmitEventRequest,
    HandoffReceipt, HealthResponse, ImportAccountsResponse, Lease, LeaseToken, PoolEvent,
    PoolSnapshot, ProviderKind, RemoveAccountConflict, RemoveAccountResponse, TaskRecord,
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
    if std::env::var_os(AUTH_TOKEN_ENV).is_some() {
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

/// Environment variable with the token of a `vapord` that was started with `--auth-token`.
pub const AUTH_TOKEN_ENV: &str = "VAPOR_AUTH_TOKEN";

mod below;
mod input;
mod permission_menu;
pub(crate) mod question;
mod report;
pub(crate) use report::{ReportCarry, Sent};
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

fn actor_io_timeout(method: &str, path: &str) -> Duration {
    let route = path.split('?').next().unwrap_or(path);
    match (method, route) {
        // The host may take 15 seconds each to project and verify a chapter prefix.
        ("GET", "/v1/history/chapters") => Duration::from_secs(40),
        ("POST", "/v1/history/session-summaries") => Duration::from_secs(10),
        // The catalog's four workers share one 20-second discovery deadline.
        ("GET", "/v1/history/auto-summaries/models")
        | ("POST", "/v1/history/auto-summaries" | "/v1/history/auto-summaries/selection") => {
            Duration::from_secs(25)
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
        409 => "The summary settings changed or the selected model or effort is unavailable. Check `vapor history auto-summaries status` and `vapor history auto-summaries models`.".to_owned(),
        _ => format!("The host couldn’t confirm {feature}. Check the host and review the settings before trying again."),
    };
    Some(format!("{message} (HTTP {status})"))
}

/// Where the daemon on this computer listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonEndpoint {
    Tcp {
        host: String,
        port: u16,
    },
    #[cfg(unix)]
    Unix {
        path: PathBuf,
    },
}

/// What any other address gets.
const ELSEWHERE: &str = "Vapor uses only the daemon on this computer, so unset VAPOR_DAEMON_URL or set it to an address like http://127.0.0.1:7845.";

impl DaemonEndpoint {
    /// Parses `http://127.0.0.1:port`, or `unix:///path/to/vapord.sock`.
    pub fn parse(url: &str) -> Result<Self, String> {
        Self::here(url.trim()).ok_or_else(|| ELSEWHERE.to_owned())
    }

    fn here(url: &str) -> Option<Self> {
        if url.chars().any(char::is_control) {
            return None;
        }
        #[cfg(unix)]
        if let Some(path) = url
            .strip_prefix("unix://")
            .or_else(|| url.strip_prefix("http+unix://"))
        {
            let path = PathBuf::from(path);
            return path.is_absolute().then_some(Self::Unix { path });
        }
        let address = url.strip_prefix("http://")?.trim_end_matches('/');
        let (host, port) = match address.strip_prefix('[') {
            Some(v6) => {
                let (host, rest) = v6.split_once(']')?;
                let port = if rest.is_empty() { ":80" } else { rest };
                (host, port.strip_prefix(':')?)
            }
            None => address.split_once(':').unwrap_or((address, "80")),
        };
        let here = host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        let port = port.parse().ok()?;
        here.then(|| Self::Tcp {
            host: host.to_owned(),
            port,
        })
    }

    pub(crate) fn url(&self) -> String {
        match self {
            Self::Tcp { .. } => format!("http://{}", self.host_header()),
            #[cfg(unix)]
            Self::Unix { path } => format!("unix://{}", path.display()),
        }
    }

    pub(crate) fn host_header(&self) -> String {
        match self {
            Self::Tcp { host, port } => {
                let host = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                match port {
                    80 => host,
                    port => format!("{host}:{port}"),
                }
            }
            #[cfg(unix)]
            Self::Unix { .. } => "localhost".to_string(),
        }
    }
}

/// Keep the original JSON alongside the fields a standalone session uses. Daemon leases
/// and their watermark must never enter the local ledger's separate token sequence.
#[derive(Deserialize)]
struct PersistedPool {
    #[serde(flatten)]
    snapshot: PoolSnapshot,
    policy: RoutingPolicy,
    handoffs: Vec<HandoffReceipt>,
}

impl PersistedPool {
    fn read(path: &Path) -> Result<(Self, serde_json::Value), String> {
        if path.as_os_str().is_empty() {
            return Err("Missing local pool path".into());
        }
        let invalid = || {
            format!(
                "Vapor can't read the login data in `{}`. Restore the file from a backup or move it aside and add your logins again.",
                path.display()
            )
        };
        let mut file: serde_json::Map<String, serde_json::Value> =
            match vapor_os::private_file::profile::open_entry(path) {
                Ok(file) => {
                    serde_json::from_reader(io::BufReader::new(file)).map_err(|_| invalid())?
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    serde_json::Map::from_iter([("accounts".into(), serde_json::json!([]))])
                }
                Err(error) => {
                    return Err(format!(
                        "Can't open `{}` ({error}). Check the file permissions.",
                        path.display()
                    ));
                }
            };
        file.entry("generated_at_secs").or_insert(0.into());
        file.entry("leases")
            .or_insert_with(|| serde_json::json!([]));
        file.entry("metadata")
            .or_insert_with(|| serde_json::json!({}));
        file.entry("policy")
            .or_insert_with(|| serde_json::json!(RoutingPolicy::default()));
        file.entry("handoffs")
            .or_insert_with(|| serde_json::json!([]));
        let raw = serde_json::Value::Object(file);
        let saved = Self::deserialize(&raw).map_err(|_| invalid())?;
        if saved
            .snapshot
            .metadata
            .get("lease_token_watermark")
            .is_some_and(|n| n.parse::<u64>().is_err())
        {
            return Err(invalid());
        }
        Ok((saved, raw))
    }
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

enum AccountEdit {
    Replace,
    SignIn,
    Add,
}

/// A matching login in the pool can confirm a lost response. It cannot
/// overrule a refusal, regardless of the words the service used.
#[derive(Debug)]
pub(crate) enum RegistrationError {
    Failed(String),
    Unconfirmed(String),
}

impl RegistrationError {
    fn message(self) -> String {
        match self {
            Self::Failed(why) | Self::Unconfirmed(why) => why,
        }
    }
}

struct PoolWriter {
    file: fs::File,
    _parent: vapor_os::private_file::profile::Profile,
}

impl Drop for PoolWriter {
    fn drop(&mut self) {
        // A child between fork and exec can still have a copy of the file.
        let _ = self.file.unlock();
    }
}

#[derive(Debug)]
struct LocalPoolState {
    ledger: PoolLedger,
    // Local tokens start at one and have no gaps, even after leases expire.
    last_issued: LeaseToken,
    file: serde_json::Value,
    policy: RoutingPolicy,
    handoffs: Vec<HandoffReceipt>,
}

impl LocalPoolState {
    fn for_disk(&self) -> Result<serde_json::Value, String> {
        use serde_json::{Value, json};
        let mut file = self.file.clone();
        file["generated_at_secs"] = now_secs().into();
        let Value::Array(original) = file["accounts"].take() else {
            return Err("Missing saved logins".into());
        };
        let mut added: BTreeMap<_, _> = self.ledger.accounts().map(|a| (&a.id, a)).collect();
        let mut rows = Vec::new();
        for mut raw in original {
            let prior = AccountRecord::deserialize(&raw).map_err(|e| e.to_string())?;
            if let Some(account) = added.remove(&prior.id) {
                update_saved_login(&mut raw, prior, account);
            } else if !vapor_providers::onboarding::is_retired_managed_codex(&prior) {
                continue;
            }
            rows.push(raw);
        }
        rows.extend(added.into_values().map(|account| json!(account)));
        file["accounts"] = Value::Array(rows);
        if let Some(receipts) = file["handoffs"].as_array_mut() {
            receipts.extend(
                self.handoffs
                    .iter()
                    .skip(receipts.len())
                    .map(|receipt| json!(receipt)),
            );
        }
        Ok(file)
    }
}

/// Change only fields the CLI edited. The daemon counts its own sessions, and a newer
/// version may have saved fields this version can't interpret.
fn update_saved_login(
    raw: &mut serde_json::Value,
    mut prior: AccountRecord,
    account: &AccountRecord,
) {
    prior.active_sessions = account.active_sessions;
    prior.active_frontier_sessions = account.active_frontier_sessions;
    if &prior == account {
        return;
    }
    let old = serde_json::json!(prior);
    let new = serde_json::json!(account);
    if let (Some(row), Some(before), Some(after)) =
        (raw.as_object_mut(), old.as_object(), new.as_object())
    {
        row.retain(|key, _| !before.contains_key(key) || after.contains_key(key));
        for (key, value) in after {
            if before.get(key) != Some(value) {
                row.insert(key.clone(), value.clone());
            }
        }
    }
}

impl LocalPoolStore {
    /// Creates an in-memory local pool (no disk persistence).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(LocalPoolState {
                ledger: PoolLedger::new(),
                last_issued: LeaseToken(0),
                file: serde_json::Value::Null,
                policy: RoutingPolicy::default(),
                handoffs: Vec::new(),
            }),
        }
    }

    /// Opens or initializes a local pool backed by `path` (e.g. `~/.config/vapor/pool.json`).
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let store = Self {
            path: Some(path),
            ..Self::in_memory()
        };
        drop(store.current_pool()?);
        Ok(store)
    }

    fn current_pool(&self) -> Result<std::sync::MutexGuard<'_, LocalPoolState>, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        let Some(path) = &self.path else {
            return Ok(guard);
        };
        let (saved, file) = PersistedPool::read(path)?;
        guard.file = file;
        guard.policy = saved.policy;
        guard.handoffs = saved.handoffs;

        // Update the existing ledger so live leases and the next token survive a reload.
        let accounts: BTreeMap<_, _> = saved
            .snapshot
            .accounts
            .into_iter()
            .filter(|a| !vapor_providers::onboarding::is_retired_managed_codex(a))
            .map(|a| (a.id.clone(), a))
            .collect();
        let removed: Vec<_> = guard
            .ledger
            .accounts()
            .filter(|a| {
                accounts
                    .get(&a.id)
                    .is_none_or(|new| new.provider != a.provider)
            })
            .map(|a| a.id.clone())
            .collect();
        for id in removed {
            let _ = guard.ledger.remove_account(&id, true);
        }
        for mut account in accounts.into_values() {
            // A persisted file cannot attest to the current provider sign-in.
            account.facets.remove(vapor_proto::NATIVE_LOGIN);
            if let Some(current) = guard.ledger.get_account(&account.id) {
                // A different set of daemon leases isn't an edit to the login.
                account.active_sessions = current.active_sessions;
                account.active_frontier_sessions = current.active_frontier_sessions;
                if current == &account {
                    continue;
                }
            }
            guard.ledger.upsert_account(account);
        }
        Ok(guard)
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
        self.save_account(account, AccountEdit::Replace)
    }

    fn save_account(
        &self,
        account: AccountRecord,
        edit: AccountEdit,
    ) -> Result<AccountRecord, String> {
        let relabel = !matches!(edit, AccountEdit::Add);
        self.save_login(account, edit, relabel, None)
            .map(|(row, _)| row)
    }

    fn save_login(
        &self,
        mut account: AccountRecord,
        edit: AccountEdit,
        relabel: bool,
        claude: Option<&vapor_proto::ClaudeAdd>,
    ) -> Result<(AccountRecord, bool), String> {
        account.facets.remove(vapor_proto::NATIVE_LOGIN);
        let _writer = self.begin_write()?;
        let mut guard = self.current_pool()?;
        vapor_providers::onboarding::guard_login_edit(
            &guard.ledger,
            &mut account,
            matches!(edit, AccountEdit::Add),
        )
        .map_err(|err| err.to_string())?;
        let previous = self.path.as_ref().map(|_| guard.ledger.clone());
        if matches!(edit, AccountEdit::Add) {
            use vapor_providers::onboarding::{Addition, prepare_add};
            let host = std::env::var_os("HOME")
                .map(PathBuf::from)
                .and_then(|home| vapor_providers::host_identity::load_host_id(&home));
            if let Addition::Existing(mut saved) = prepare_add(
                &mut guard.ledger,
                &mut account,
                host.as_ref(),
                vapor_os::paths::local_client_home().as_deref(),
                claude,
            )
            .map_err(|e| e.to_string())?
            {
                if !relabel || account.label == saved.label {
                    return Ok((saved, false));
                }
                // A rename can remove the only evidence of a legacy profile's folder.
                if saved.provider == ProviderKind::Claude
                    && saved.config_dir.as_deref().is_none_or(str::is_empty)
                {
                    saved.config_dir = account.config_dir;
                }
                saved.label = account.label;
                account = saved;
            }
        } else if matches!(edit, AccountEdit::SignIn)
            && vapor_core::ranking::operator_hold(&account.readiness)
        {
            vapor_providers::onboarding::keep_login_status(&guard.ledger, &mut account)
                .map_err(|err| err.to_string())?;
        } else if matches!(edit, AccountEdit::SignIn)
            && let Some(live) = guard.ledger.get_account(&account.id)
            && vapor_providers::onboarding::keep_login_restriction(live, &account)
        {
            account.readiness.clone_from(&live.readiness);
        }
        let id = account.id.clone();
        let added = guard.ledger.get_account(&id).is_none();
        if let Some(saved) = guard.ledger.get_account(&id)
            && saved.provider == account.provider
        {
            if !relabel {
                account.label.clone_from(&saved.label);
            }
            account.keep_sharing_of(saved);
        }
        guard.ledger.upsert_account(account);
        let stored = guard
            .ledger
            .get_account(&id)
            .cloned()
            .ok_or_else(|| "added harness missing from the ledger".to_string())?;
        if let Some(previous) = previous
            && let Err(why) = self.persist_locked(&guard)
        {
            guard.ledger = previous;
            return Err(why);
        }
        Ok((stored, added))
    }

    /// Insert-only import of discovered accounts into the local pool.
    pub fn import_accounts(
        &self,
        discovered: LocalAccountInventory,
    ) -> Result<ImportAccountsResponse, String> {
        let _writer = self.begin_write()?;
        let mut guard = self.current_pool()?;
        let applied = discovered.apply(&mut guard.ledger, now_secs());
        if !applied.changed.is_empty() {
            self.persist_locked(&guard)?;
        }
        Ok(applied.response)
    }

    /// Marks an account as `Held` in the local pool without clobbering `usage`.
    #[cfg(test)]
    pub(crate) fn hold_account(
        &self,
        id: &AccountId,
        reason: String,
    ) -> Result<AccountRecord, String> {
        self.hold_account_until(id, reason, None)
    }

    /// Holds a harness, until `until` (Unix seconds) when given, when the hold lifts by
    /// itself.
    #[cfg(test)]
    pub(crate) fn hold_account_until(
        &self,
        id: &AccountId,
        reason: String,
        until: Option<u64>,
    ) -> Result<AccountRecord, String> {
        let _writer = self.begin_write()?;
        let mut guard = self.current_pool()?;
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
            let guard = self.current_pool()?;
            let row = guard
                .ledger
                .get_account(id)
                .ok_or_else(|| format!("harness `{}` not found", id.0))?;
            // [usage.actions] Ignore a stale Resume after a sign-in or a new limit.
            if !vapor_core::ranking::operator_hold(&row.readiness) {
                return Ok(row.clone());
            }
            let profile = std::env::var_os("HOME").and_then(|home| {
                // A provider restriction can outlast the pause that covers it.
                if vapor_providers::interrupted::account_held(row) {
                    return None;
                }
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
        let _writer = self.begin_write()?;
        let mut guard = self.current_pool()?;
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
        let _writer = self.begin_write()?;
        let mut guard = self.current_pool()?;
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
        let mut guard = self.current_pool()?;
        let now = now_secs();
        let _ = guard.ledger.expire_stale(now);
        let mut snap = guard.ledger.snapshot(now);
        snap.metadata
            .insert("mode".to_string(), "local".to_string());
        Ok(snap)
    }

    /// Records a committed handoff receipt.
    pub fn record_handoff(&self, receipt: HandoffReceipt) -> Result<(), String> {
        let _writer = self.begin_write()?;
        let mut guard = self.current_pool()?;
        guard.handoffs.push(receipt);
        self.persist_locked(&guard)
    }

    /// Returns recorded handoff receipts.
    pub fn handoffs(&self) -> Result<Vec<HandoffReceipt>, String> {
        let guard = self.current_pool()?;
        Ok(guard.handoffs.clone())
    }

    // Each offline command has its own mutex. Lock a stable sibling before
    // reloading the pool and keep it until the rename, never across a sign-in.
    fn begin_write(&self) -> Result<Option<PoolWriter>, String> {
        use vapor_os::private_file::{self, Create, profile};
        let Some(path) = &self.path else {
            return Ok(None);
        };
        let parent = profile::hold_parent_for_write(path)
            .map_err(|e| format!("failed to open local pool directory: {e}"))?;
        let file = private_file::open(&path.with_added_extension("lock"), Create::OpenOrCreate)
            .map_err(|e| format!("Could not open the login file lock ({e})."))?;
        file.try_lock()
            .map_err(|e| format!("Could not lock the login file ({e}). Try again."))?;
        Ok(Some(PoolWriter {
            file,
            _parent: parent,
        }))
    }

    fn persist_locked(&self, state: &LocalPoolState) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        use std::io::Write;
        use vapor_os::private_file::{self, Create};
        let persisted = state.for_disk()?;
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

impl LocalPoolStore {
    fn acquire(&self, req: &AcquireLeaseRequest, at_limit: bool) -> Result<Option<Lease>, String> {
        vapor_providers::connections::allow_subscriptions()?;
        let mut guard = self.current_pool()?;
        let now = now_secs();
        let _ = guard.ledger.expire_stale(now);
        let policy = guard.policy.clone();
        let slot = vapor_providers::antigravity::slot_admission(&guard.ledger, req, true, || {
            vapor_os::paths::local_client_home()
                .and_then(|home| vapor_providers::host_identity::load_host_id(&home))
        });
        let selection = vapor_core::lease::LeaseSelection {
            slot: &slot,
            ..Default::default()
        };
        let ledger = &mut guard.ledger;
        let lease = if at_limit {
            ledger.acquire_at_limit(req, now, &slot)
        } else {
            ledger.acquire_with_selection(req, now, &policy, selection)
        };
        if let Some(lease) = &lease {
            guard.last_issued = lease.token;
        }
        Ok(lease)
    }
}

impl PoolTransport for LocalPoolStore {
    fn acquire_lease(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        self.acquire(&req, false)
    }

    fn acquire_at_limit(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        self.acquire(&req, true)
    }

    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "pool mutex poisoned".to_string())?;
        // A refusal would make the heartbeat take a second lease during a daemon restart.
        if token.0 == 0 || token > guard.last_issued {
            return Err("The local pool did not issue this lease.".into());
        }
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
        let mut guard = self.current_pool()?;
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
    /// [missions.reserve] Supplied only by the tracked worker record.
    spare_task: Option<String>,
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
struct AcquireLeaseBody<'a> {
    #[serde(flatten)]
    lease: &'a AcquireLeaseRequest,
    agy_profiles: bool,
    use_reserve: bool,
    at_limit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    at_work: Option<u32>,
}

#[derive(Debug, Serialize)]
struct RenewLeaseBody {
    token: LeaseToken,
    ttl_secs: u64,
}

#[derive(Debug, Deserialize)]
struct RenewLeaseResponse {
    renewed: bool,
    #[serde(default)]
    leave: bool,
}

#[derive(Debug, Serialize)]
struct ReleaseLeaseBody {
    token: LeaseToken,
}

impl VaporClient {
    pub(crate) fn check_mission_lease(&mut self, task: &vapor_proto::TaskRecord) {
        if task.facets.contains_key(vapor_proto::missions::SPARE) {
            self.spare_task = Some(task.id.clone());
            self.fallback = None;
        }
    }

    // Keep the ordinary request unchanged. An older service cannot mistake
    // this envelope for an ordinary lease and grant it without checking.
    fn lease_body(&self, request: AcquireLeaseBody<'_>) -> Result<Vec<u8>, String> {
        match &self.spare_task {
            Some(worker) => {
                #[derive(Serialize)]
                struct ForWorker<'a> {
                    spare_task: &'a str,
                    request: AcquireLeaseBody<'a>,
                }
                serde_json::to_vec(&ForWorker {
                    spare_task: worker,
                    request,
                })
            }
            None => serde_json::to_vec(&request),
        }
        .map_err(|e| format!("failed to serialize acquire request: {e}"))
    }

    /// Creates a client using `VAPOR_DAEMON_URL` (default `http://127.0.0.1:7845`) and
    /// `VAPOR_AUTH_TOKEN`, with a fallback to `~/.config/vapor/pool.json`.
    pub fn from_env() -> Result<Self, String> {
        let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.to_string());
        let endpoint = DaemonEndpoint::parse(&url)?;
        let path = LocalPoolStore::default_path();
        let fallback = (!path.as_os_str().is_empty())
            .then(|| LocalPoolStore::open(path))
            .transpose()?;
        Ok(Self {
            endpoint: Some(endpoint),
            fallback: fallback.map(Arc::new),
            bearer_token: auth_token_from_env(),
            reports: Arc::new(report::Reports::from_env()),
            spare_task: None,
        })
    }

    /// Creates a client for the daemon at `VAPOR_DAEMON_URL` without reading the pool file.
    pub fn local_from_env() -> Result<Self, String> {
        let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.to_string());
        let endpoint = DaemonEndpoint::parse(&url)?;
        Ok(Self {
            endpoint: Some(endpoint),
            fallback: None,
            bearer_token: auth_token_from_env(),
            reports: Arc::new(report::Reports::from_env()),
            spare_task: None,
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
            spare_task: None,
        })
    }

    /// Creates a standalone client backed solely by a `LocalPoolStore`.
    pub fn standalone(local: LocalPoolStore) -> Self {
        Self {
            endpoint: None,
            fallback: Some(Arc::new(local)),
            bearer_token: None,
            reports: Arc::new(report::Reports::from_env()),
            spare_task: None,
        }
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

    async fn req_async(
        &self,
        ep: &DaemonEndpoint,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        http_request_async_with_auth(
            ep,
            method,
            path,
            body,
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            IO_TIMEOUT,
        )
        .await
    }

    /// A long list, which a busy daemon may take a while to send.
    async fn read_list(
        &self,
        ep: &DaemonEndpoint,
        path: &str,
    ) -> Result<HttpResponse, RequestFailure> {
        let token = self.bearer_token.as_deref();
        let wait = Duration::from_secs(18);
        dispatch_http(ep, "GET", path, None, token, CONNECT_TIMEOUT, wait).await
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
            match self.read_list(ep, "/v1/snapshot").await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    return serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid snapshot JSON from vapord: {e}"));
                }
                Ok(resp) => {
                    return Err(format!("vapord /v1/snapshot returned HTTP {}", resp.status));
                }
                // The daemon saves each login in the pool file. A sandbox that denies the
                // connection doesn't mean that no daemon runs.
                Err(failure) => {
                    let pool = self.fallback.as_ref().filter(|_| !failure.is_denied());
                    return pool.ok_or_else(|| failure.message())?.snapshot();
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .snapshot()
    }

    /// A missing row in the fallback file cannot authorize deleting a profile.
    /// A standalone client has only the local pool, which it rereads from disk.
    pub(crate) async fn snapshot_for_cleanup(&self) -> Result<PoolSnapshot, String> {
        let mut direct = self.clone();
        if direct.endpoint.is_some() {
            direct.fallback = None;
        }
        direct.snapshot().await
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

    /// The pool file, when no daemon runs on this computer. A change to a login goes there then.
    async fn pool_file(&self) -> Option<&Arc<LocalPoolStore>> {
        let pool = self.fallback.as_ref()?;
        let Some(ep) = &self.endpoint else {
            return Some(pool);
        };
        let nobody = matches!(
            plain_stream(ep, CONNECT_TIMEOUT, None).await,
            Err(RequestFailure::Connect(error)) if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            )
        );
        nobody.then_some(pool)
    }

    /// Sends a change to a login. The token says who makes it: the session it comes from, or the
    /// person.
    async fn send_login(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        wait: Duration,
    ) -> Result<(u16, Vec<u8>), String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("Start Vapor's daemon first: vapor daemon start")?;
        if self.bearer_token.is_none() {
            return crate::shared::send(self, method, path, body, wait).await;
        }
        // A daemon that has its own token takes no other one.
        let token = self.bearer_token.as_deref();
        let reply =
            http_request_async_with_auth(ep, method, path, body, token, CONNECT_TIMEOUT, wait)
                .await?;
        Ok((reply.status, reply.body))
    }

    async fn change_login<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        wait: Duration,
    ) -> Result<T, String> {
        let (status, reply) = self.send_login(method, path, body, wait).await?;
        changed_login(status, &reply)
    }

    /// Older services can refuse a new registration method. Retrying as an
    /// ordinary save would overwrite the current login or create a second one.
    async fn register_login(
        &self,
        method: &str,
        path: &str,
        account: &impl serde::Serialize,
        wait: Duration,
    ) -> Result<(AccountRecord, bool), RegistrationError> {
        use RegistrationError::{Failed, Unconfirmed};
        let body = serde_json::to_vec(account).map_err(|e| Failed(e.to_string()))?;
        let (status, reply) = self
            .send_login(method, path, Some(&body), wait)
            .await
            .map_err(Unconfirmed)?;
        if matches!(status, 404 | 405) {
            return Err(Failed("Vapor's service is older than this command. When sessions and jobs are idle, run `vapor daemon restart` and try again.".into()));
        }
        // A server error may follow a successful write. Only a direct refusal
        // can let the sign-in command discard a newly created private home.
        let error = if (200..300).contains(&status)
            || path == vapor_proto::AgySignIn::ROUTE && !matches!(status, 400 | 403 | 409 | 422)
        {
            Unconfirmed
        } else {
            Failed
        };
        Ok((changed_login(status, &reply).map_err(error)?, status == 201))
    }

    /// Saves a login. Only the ledger knows whether an earlier pause still applies.
    pub async fn upsert_account(&self, account: &AccountRecord) -> Result<AccountRecord, String> {
        vapor_providers::connections::allow_subscriptions()?;
        if let Some(pool) = self.pool_file().await {
            return pool.save_account(account.clone(), AccountEdit::SignIn);
        }
        // [usage.actions] Never turn a paused snapshot into a Ready observation.
        let method = if vapor_core::ranking::operator_hold(&account.readiness) {
            "PATCH"
        } else {
            "POST"
        };
        self.register_login(method, "/v1/accounts", account, IO_TIMEOUT)
            .await
            .map(|(row, _)| row)
            .map_err(RegistrationError::message)
    }

    /// A new harness may need a suffix. A lost reply cannot be retried as an upsert.
    pub(crate) async fn add_harness(
        &self,
        account: &AccountRecord,
    ) -> Result<AccountRecord, RegistrationError> {
        if let Some(pool) = self.pool_file().await {
            return pool
                .save_account(account.clone(), AccountEdit::Add)
                .map_err(RegistrationError::Failed);
        }
        let wait = Duration::from_secs(30);
        self.register_login("POST", "/v1/accounts/new", account, wait)
            .await
            .map(|(row, _)| row)
    }

    /// A private login requires a local service that knows its storage rules.
    /// Do this before asking anyone to sign in.
    pub(crate) async fn supports_agy_profiles(&self) -> Result<(), String> {
        let (status, body) = crate::shared::send_authenticated(
            self,
            "POST",
            vapor_proto::AgySignIn::CHECK,
            Some(b"{}"),
            Duration::from_secs(8),
        )
        .await?;
        if matches!(status, 404 | 405) {
            return Err(
                "Update Vapor's service before signing in separately to Antigravity.".into(),
            );
        }
        if changed_login::<bool>(status, &body)? {
            Ok(())
        } else {
            Err("Vapor's service cannot save a separate Antigravity login.".into())
        }
    }

    pub(crate) async fn save_agy_sign_in(
        &self,
        login: &vapor_proto::AgySignIn,
    ) -> Result<AccountRecord, RegistrationError> {
        self.register_login(
            "POST",
            vapor_proto::AgySignIn::ROUTE,
            login,
            // The service checks the version, private identity, and shared
            // identity in order before saving the login and replying.
            3 * vapor_providers::LOGIN_STATUS_TIMEOUT + Duration::from_secs(15),
        )
        .await
        .map(|(row, _)| row)
    }

    /// Only an explicit label in `harness add` renames a matching login.
    pub(crate) async fn add_from_command(
        &self,
        login: vapor_proto::AddLogin,
        allocate: bool,
        relabel: bool,
    ) -> Result<(AccountRecord, bool), String> {
        if let Some(pool) = self.pool_file().await {
            let edit = if allocate {
                AccountEdit::Add
            } else {
                AccountEdit::SignIn
            };
            return pool.save_login(login.account, edit, relabel, login.claude.as_ref());
        }
        let route = if login.claude.is_some() {
            vapor_proto::ClaudeAdd::ROUTE
        } else {
            "/v1/accounts/add"
        };
        let path = format!("{route}?allocate={allocate}&relabel={relabel}");
        self.register_login("POST", &path, &login, Duration::from_secs(30))
            .await
            .map_err(RegistrationError::message)
    }

    /// Finds the logins on this computer and adds the new ones (`POST /v1/accounts/import`).
    pub async fn import_accounts(&self) -> Result<ImportAccountsResponse, String> {
        let Some(pool) = self.pool_file().await else {
            let wait = Duration::from_secs(35);
            return self
                .change_login("POST", "/v1/accounts/import", None, wait)
                .await;
        };
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME environment variable is not set".to_owned())?;
        let scan = {
            let pool = pool
                .state
                .lock()
                .map_err(|_| "pool mutex poisoned".to_owned())?;
            EnrollmentScan::new(&pool.ledger)
        };
        let discovered = tokio::task::spawn_blocking(move || scan.discover(&home))
            .await
            .map_err(|e| e.to_string())?;
        pool.import_accounts(discovered)
    }

    /// Renews a Claude Code sign-in through Vapor Browser
    /// (`POST /v1/accounts/{id}/renew-sign-in`). Waits up to 11 minutes, the
    /// renewal's own limit plus a margin.
    pub async fn renew_sign_in(
        &self,
        account_id: &AccountId,
    ) -> Result<vapor_proto::RenewSignInResponse, String> {
        let path = login_path(account_id, "/renew-sign-in");
        let wait = Duration::from_secs(660);
        self.change_login("POST", &path, Some(b"{}"), wait).await
    }

    /// Switches this host's exclusive login slot (such as Antigravity) to `account_id`
    /// through Vapor Browser (`POST /v1/accounts/{id}/activate`).
    pub async fn activate_slot(
        &self,
        account_id: &AccountId,
    ) -> Result<vapor_proto::SwitchSlotResponse, String> {
        let path = login_path(account_id, "/activate");
        let wait = Duration::from_secs(660);
        self.change_login("POST", &path, Some(b"{}"), wait).await
    }

    /// Reads the per-harness health comparison report (`GET /v1/accounts/health`).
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

    /// Releases an operator hold (`POST /v1/accounts/{id}/unhold`).
    pub async fn unhold_account(&self, account_id: &AccountId) -> Result<AccountRecord, String> {
        let Some(pool) = self.pool_file().await else {
            let path = login_path(account_id, "/unhold");
            return self.change_login("POST", &path, None, IO_TIMEOUT).await;
        };
        let (pool, id) = (pool.clone(), account_id.clone());
        tokio::task::spawn_blocking(move || pool.unhold_account(&id))
            .await
            .map_err(|e| e.to_string())?
    }

    /// Removes a login from the pool (`DELETE /v1/accounts/{id}[?force=true]`).
    pub async fn remove_account(
        &self,
        account_id: &AccountId,
        force: bool,
    ) -> Result<RemoveAccountResponse, String> {
        if let Some(pool) = self.pool_file().await {
            return pool.remove_account(account_id, force);
        }
        let path = login_path(account_id, if force { "?force=true" } else { "" });
        let (status, reply) = self.send_login("DELETE", &path, None, IO_TIMEOUT).await?;
        if status == 409 {
            let count = serde_json::from_slice::<RemoveAccountConflict>(&reply)
                .ok()
                .map(|conflict| conflict.active_sessions);
            return Err(removal_conflict(account_id, count));
        }
        changed_login(status, &reply)
    }

    /// Acquires a lease from `vapord` (`POST /v1/leases/acquire`), falling back locally.
    pub async fn acquire_lease(&self, req: &AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        vapor_providers::connections::allow_subscriptions()?;
        if let Some(ep) = &self.endpoint {
            let body = self.lease_body(AcquireLeaseBody {
                lease: req,
                agy_profiles: true,
                use_reserve: false,
                at_limit: false,
                at_work: None,
            })?;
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

    /// Asks the daemon for a lease. `use_reserve` lets this session use what is left for mission
    /// managers, and the local pool holds nothing back. `at_limit` asks for a login without room.
    /// For a move, `at_work` says how many sessions worked on that login when this one looked.
    fn acquire(
        &self,
        req: &AcquireLeaseRequest,
        use_reserve: bool,
        at_limit: bool,
        at_work: Option<u32>,
    ) -> Result<Option<Lease>, String> {
        vapor_providers::connections::allow_subscriptions()?;
        if let Some(ep) = &self.endpoint {
            let body = self.lease_body(AcquireLeaseBody {
                lease: req,
                agy_profiles: true,
                use_reserve,
                at_limit,
                at_work,
            })?;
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
                Err(err) if self.fallback.is_none() => return Err(err),
                Err(_) => {}
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .acquire(req, at_limit)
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

    /// Claims a reset for the session of this wrapper, which has reached a limit
    /// (`POST /v1/accounts/{id}/claim-reset`). The daemon redeems at most one credit per limit
    /// window for such a claim.
    ///
    /// In standalone mode or when `vapord` is unreachable, returns a `ClaimResetResponse`
    /// with `ClaimResetStatus::Unavailable` and reason `"vapord daemon not reachable"`.
    pub async fn claim_reset(&self, account_id: &AccountId) -> Result<ClaimResetResponse, String> {
        let token = match &self.bearer_token {
            Some(token) => Some(token.clone()),
            None => self.reports.wrapper_token().await,
        };
        self.claim_reset_with(account_id, token).await
    }

    /// Claims a reset that the person asked for, with `vapor harness claim-reset`.
    pub async fn claim_reset_by_person(
        &self,
        account_id: &AccountId,
    ) -> Result<ClaimResetResponse, String> {
        let token = match &self.bearer_token {
            Some(token) => token.clone(),
            None => crate::shared::token(self).await?,
        };
        self.claim_reset_with(account_id, Some(token)).await
    }

    async fn claim_reset_with(
        &self,
        account_id: &AccountId,
        token: Option<String>,
    ) -> Result<ClaimResetResponse, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(self.unavailable_claim_reset(account_id));
        };
        let path = login_path(account_id, "/claim-reset");
        let sent = http_request_async_with_auth(
            ep,
            "POST",
            &path,
            None,
            token.as_deref(),
            CONNECT_TIMEOUT,
            RESET_CLAIM_TIMEOUT,
        );
        match sent.await {
            Ok(reply) => changed_login(reply.status, &reply.body),
            Err(error) => Ok(self.failed_claim_reply(account_id, &error)),
        }
    }

    /// Dispatches a prompt to Rex via `vapord` (`POST /v1/dispatch`).
    pub async fn dispatch_task(&self, req: &DispatchRequest) -> Result<DispatchResponse, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        let resp = self
            .req_async(ep, "POST", "/v1/dispatch", Some(&body))
            .await?;
        if !(200..300).contains(&resp.status) {
            let why = String::from_utf8_lossy(&resp.body);
            return Err(match why.trim() {
                "" => format!("vapord /v1/dispatch returned HTTP {}", resp.status),
                why => format!("Vapor started no session (HTTP {}): {why}", resp.status),
            });
        }
        serde_json::from_slice(&resp.body)
            .map_err(|e| format!("invalid dispatch JSON from vapord: {e}"))
    }

    /// Lists tracked Rex tasks (`GET /v1/tasks`).
    pub async fn list_tasks(&self) -> Result<Vec<TaskRecord>, String> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "vapord daemon not configured".to_string())?;
        let resp = self
            .read_list(ep, "/v1/tasks")
            .await
            .map_err(RequestFailure::message)?;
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
            "/v1/search?q={}&project={}",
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
        match response.status {
            200 => serde_json::from_slice(&response.body).map_err(|e| e.to_string()),
            // Version 0.7.85 and earlier searched at another address.
            404 => {
                Err("The daemon runs another version of Vapor. Run `vapor daemon restart`.".into())
            }
            status => Err(format!("Search returned HTTP {status}")),
        }
    }

    /// Reads a `/v2` resource from a daemon on this host and returns its status and
    /// body.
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
        self.try_send(method, path, body, token, timeout)
            .await
            .map_err(RequestFailure::service_message)
    }

    /// A caller that waits for a restart needs to distinguish a refused
    /// connection from a lost reply before turning the error into words.
    pub(crate) async fn try_send(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), RequestFailure> {
        let ep = self
            .endpoint
            .as_ref()
            .ok_or_else(|| "Connect to vapord to reach its /v2 routes.".to_owned())?;
        let response =
            dispatch_http(ep, method, path, body, token, CONNECT_TIMEOUT, timeout).await?;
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
                Box::new(|| crate::shared::write_token(None, None, Some(home))),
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
            .ok_or("vapord daemon not configured")?;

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
        let ep = self
            .endpoint
            .as_ref()
            .ok_or("vapord daemon not configured")?;
        let resp = self.req_async(ep, "GET", &path, None).await?;
        if resp.status != 200 {
            return Err(format!("vapord returned HTTP {}", resp.status));
        }
        serde_json::from_slice(&resp.body).map_err(|e| e.to_string())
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

    pub async fn task_launch_failed(&self, id: &str) -> Result<(), String> {
        let Some(ep) = &self.endpoint else {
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
            .ok_or("vapord daemon not configured")?;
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
        // Rex starts the panes together, but the daemon checks one claim at a time.
        let response = http_request_async_with_auth(
            ep,
            "POST",
            "/v1/sessions/recover-rex",
            Some(&body),
            self.bearer_token.as_deref(),
            CONNECT_TIMEOUT,
            Duration::from_secs(60),
        )
        .await?;
        match response.status {
            200 => serde_json::from_slice::<bool>(&response.body)
                .map(Some)
                .map_err(|_| "The host could not confirm recovery.".into()),
            409 if response.body == vapor_proto::REX_RECOVERY_LIMIT.as_bytes() => {
                Err(vapor_proto::REX_RECOVERY_LIMIT.into())
            }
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
    ) -> Result<TaskRecord, NotRegistered> {
        self.attach_launch(
            id,
            &vapor_providers::session_options::WithOptions {
                choices: Default::default(),
                request: vapor_proto::dispatch::Attachment {
                    request: req.clone(),
                    launch: None,
                },
            },
        )
        .await
    }

    pub(crate) async fn attach_launch(
        &self,
        id: &str,
        req: &vapor_providers::session_options::WithOptions<vapor_proto::dispatch::Attachment>,
    ) -> Result<TaskRecord, NotRegistered> {
        let path = format!("/v1/tasks/{}/attach", encode_path_segment(id));
        self.register(&path, req).await
    }

    /// Registers a session started in the user's own terminal (`POST /v1/sessions/adopt`) so
    /// its status is tracked like a dispatched task.
    pub async fn adopt_session(
        &self,
        req: &AdoptSessionRequest,
    ) -> Result<TaskRecord, NotRegistered> {
        self.adopt_with_options(&vapor_providers::session_options::WithOptions {
            request: req.clone(),
            choices: Default::default(),
        })
        .await
    }

    pub(crate) async fn adopt_with_options(
        &self,
        req: &vapor_providers::session_options::WithOptions<AdoptSessionRequest>,
    ) -> Result<TaskRecord, NotRegistered> {
        self.register("/v1/sessions/adopt", req).await
    }

    async fn register(
        &self,
        path: &str,
        req: &impl serde::Serialize,
    ) -> Result<TaskRecord, NotRegistered> {
        let never = |why| NotRegistered { why, later: false };
        let later = |why| NotRegistered { why, later: true };
        let Some(ep) = &self.endpoint else {
            return Err(never("vapord daemon not configured".into()));
        };
        let body = serde_json::to_vec(req).map_err(|e| never(e.to_string()))?;
        let resp = self.req_async(ep, "POST", path, Some(&body)).await;
        let resp = resp.map_err(later)?;
        let why = format!("vapord {path} returned HTTP {}", resp.status);
        match resp.status {
            200..300 => serde_json::from_slice(&resp.body)
                .map_err(|e| never(format!("invalid session JSON from vapord: {e}"))),
            // The pane is about to change hands, or the daemon is in trouble.
            409 | 500.. => Err(later(why)),
            _ => Err(never(why)),
        }
    }

    /// Claims the next inbox message that fits the wrapper's current delivery readiness
    /// (`GET /v1/sessions/{id}/inbox?readiness=...&supports_btw=...`).
    pub async fn session_inbox_with_readiness(
        &self,
        session: &str,
        readiness: vapor_proto::SessionDeliveryState,
        supports_btw: bool,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        let path = inbox_claim_path(session, readiness, supports_btw);
        self.claim_session_inbox(&path).await
    }

    pub(crate) async fn session_inbox_for_turn(
        &self,
        session: &str,
        readiness: vapor_proto::SessionDeliveryState,
        supports_btw: bool,
        merge_summary: bool,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        let mut path = inbox_claim_path(session, readiness, supports_btw);
        path.push_str("&peer_batch=true&peer_backlog=true");
        if merge_summary {
            path.push_str("&merge_summary=true");
        }
        self.claim_session_inbox(&path).await
    }

    async fn claim_session_inbox(
        &self,
        path: &str,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(None);
        };
        let requested = now_secs();
        let resp = self.req_async(ep, "GET", path, None).await?;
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

    /// A late or uncertain decision expires. Never replay it across a registration.
    pub(crate) async fn tell_finished(&self, session: &str, finish: &vapor_proto::work::Finish) {
        let Some(endpoint) = self.session_access_endpoint() else {
            return;
        };
        let Some(token) = self.reports.session_approval_token(session).await else {
            return;
        };
        let Ok(body) = serde_json::to_vec(finish) else {
            return;
        };
        let _ = http_request_async_with_auth(
            endpoint,
            "POST",
            vapor_proto::work::COMPLETE,
            Some(&body),
            Some(&token),
            Duration::from_millis(200),
            Duration::from_secs(1),
        )
        .await;
    }

    /// Report review items only to the local daemon that enrolled this wrapper.
    /// Never fall back to the person's token when a wrapper is reconnecting.
    pub(crate) async fn tell_followups(
        &self,
        session: &str,
        answer: &vapor_proto::work::Answer,
    ) -> bool {
        let Some(endpoint) = self.session_access_endpoint() else {
            return true;
        };
        let Some(token) = self.reports.session_approval_token(session).await else {
            return false;
        };
        let result = post_followups(endpoint, &token, answer).await;
        // A lost reply is safe to retry. A malformed item or an older
        // daemon without the route should not hold later reports back.
        match result {
            Ok(reply) if matches!(reply.status, 401 | 403) => {
                // A stale wrapper token can be replaced during enrollment.
                // Refusal by the current host is final for this report.
                self.reports.session_approval_token(session).await.as_ref() == Some(&token)
            }
            Ok(reply) => matches!(reply.status, 204 | 400..=499),
            Err(_) => false,
        }
    }

    /// Says what the session's terminal shows of its work (`PUT /v1/sessions/{id}/sight`). An
    /// error means that it is worth another try.
    pub(crate) async fn tell_sight(
        &self,
        session: &str,
        sight: &vapor_proto::home::Sight,
    ) -> Result<(), String> {
        let Some(ep) = &self.endpoint else {
            return Ok(());
        };
        let path = format!("/v1/sessions/{}/sight", encode_path_segment(session));
        let body =
            serde_json::to_vec(sight).map_err(|e| format!("failed to serialize a sight: {e}"))?;
        // An older daemon has no place for it and answers 404.
        match self.req_async(ep, "PUT", &path, Some(&body)).await?.status {
            status @ 500.. => Err(format!("vapord sight returned HTTP {status}")),
            _ => Ok(()),
        }
    }

    /// Evaluates a native harness approval hook (`POST /v1/sessions/{id}/approve-hook`)
    /// against the local daemon's guarded endpoint, safety floor, and warm mid-tier judge.
    pub async fn evaluate_approve_hook(
        &self,
        session: &str,
        request: &vapor_proto::ApproveHookRequest,
    ) -> Result<Option<vapor_proto::ApproveHookResponse>, String> {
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

    async fn guarded_local_json<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
        label: &str,
    ) -> Result<T, String> {
        let (status, resp_body) = crate::shared::send(self, method, path, body, timeout).await?;
        Self::parse_local_json(status, &resp_body, label)
    }

    async fn guarded_local_auth_json<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
        label: &str,
    ) -> Result<T, String> {
        let (status, resp_body) =
            crate::shared::send_authenticated(self, method, path, body, timeout).await?;
        Self::parse_local_json(status, &resp_body, label)
    }

    fn parse_local_json<T: serde::de::DeserializeOwned>(
        status: u16,
        resp_body: &[u8],
        label: &str,
    ) -> Result<T, String> {
        if !(200..300).contains(&status) {
            let detail = String::from_utf8_lossy(resp_body);
            return Err(format!(
                "vapord {label} returned HTTP {status}: {}",
                detail.trim()
            ));
        }
        serde_json::from_slice(resp_body)
            .map_err(|e| format!("invalid {label} response from vapord: {e}"))
    }

    async fn post_message<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        request: &impl Serialize,
        label: &str,
    ) -> Result<T, String> {
        let body =
            serde_json::to_vec(request).map_err(|e| format!("failed to serialize {label}: {e}"))?;
        self.guarded_local_auth_json("POST", path, Some(&body), IO_TIMEOUT, label)
            .await
    }

    /// Sends a courteous message to a running session (`POST /v1/sessions/{id}/messages`).
    pub async fn send_session_message(
        &self,
        session: &str,
        request: &vapor_proto::SendSessionMessageRequest,
    ) -> Result<vapor_proto::SendSessionMessageResponse, String> {
        let path = format!("/v1/sessions/{}/messages", encode_path_segment(session));
        self.post_message(&path, request, "session message").await
    }

    /// Older hosts reject this route. Retrying without the condition could wake a finished session.
    pub(crate) async fn send_session_message_until(
        &self,
        session: &str,
        request: &vapor_proto::ScopedMessage,
    ) -> Result<vapor_proto::SendSessionMessageResponse, String> {
        let path = format!(
            "/v1/sessions/{}/messages/until",
            encode_path_segment(session)
        );
        self.post_message(&path, request, "session message").await
    }

    /// Replies back to the session that asked a correlated question
    /// (`POST /v1/messages/{correlation_id}/reply`).
    pub async fn reply_session_message(
        &self,
        correlation_id: &str,
        request: &vapor_proto::ReplySessionMessageRequest,
    ) -> Result<vapor_proto::SendSessionMessageResponse, String> {
        let path = format!("/v1/messages/{}/reply", encode_path_segment(correlation_id));
        self.post_message(&path, request, "session reply").await
    }

    pub(crate) async fn message_status(
        &self,
        id: &str,
    ) -> Result<vapor_proto::MessageStatus, String> {
        let status: vapor_proto::MessageStatus = self
            .post_message(
                "/v1/messages/status",
                &serde_json::json!({ "id": id }),
                "message status",
            )
            .await?;
        if status.id != id {
            return Err("Vapor returned the status of a different message.".into());
        }
        Ok(status)
    }

    pub(crate) async fn read_message_batch(
        &self,
        id: &str,
    ) -> Result<vapor_proto::MessageBatch, String> {
        self.post_message(
            "/v1/messages/read",
            &serde_json::json!({ "id": id }),
            "message batch",
        )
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
        let path = format!("/v1/prs/revivals/{}/ack", encode_path_segment(event_key));
        let (status, resp_body) =
            crate::shared::send(self, "POST", &path, None, IO_TIMEOUT).await?;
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
        let path = format!("/v1/prs/{}", encode_path_segment(id));
        let (status, resp_body) =
            crate::shared::send(self, "DELETE", &path, None, IO_TIMEOUT).await?;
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

    /// Registers a cross-harness session monitor (`POST /v1/monitors`).
    pub async fn create_monitor(
        &self,
        request: &vapor_proto::monitors::CreateMonitorRequest,
    ) -> Result<vapor_proto::monitors::MonitorRecord, String> {
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize monitor request: {e}"))?;
        self.guarded_local_json(
            "POST",
            "/v1/monitors",
            Some(&body),
            IO_TIMEOUT,
            "create monitor",
        )
        .await
    }

    /// Lists session monitors on this host (`GET /v1/monitors`).
    pub async fn list_monitors(
        &self,
        session_id: Option<&str>,
        all: bool,
    ) -> Result<Vec<vapor_proto::monitors::MonitorRecord>, String> {
        let mut params = Vec::new();
        if let Some(session) = session_id {
            params.push(format!("session_id={}", encode_path_segment(session)));
        }
        if all {
            params.push("all=true".to_owned());
        }
        let path = if params.is_empty() {
            "/v1/monitors".to_owned()
        } else {
            format!("/v1/monitors?{}", params.join("&"))
        };
        self.guarded_local_auth_json("GET", &path, None, IO_TIMEOUT, "list monitors")
            .await
    }

    /// Reads one session monitor by ID (`GET /v1/monitors/{id}`).
    pub async fn get_monitor(
        &self,
        id: &str,
    ) -> Result<vapor_proto::monitors::MonitorRecord, String> {
        let path = format!("/v1/monitors/{}", encode_path_segment(id));
        self.guarded_local_auth_json("GET", &path, None, IO_TIMEOUT, "get monitor")
            .await
    }

    /// Marks an active session monitor completed (`POST /v1/monitors/{id}/done`).
    pub async fn complete_monitor(
        &self,
        id: &str,
        request: &vapor_proto::monitors::CompleteMonitorRequest,
    ) -> Result<vapor_proto::monitors::MonitorRecord, String> {
        let body = serde_json::to_vec(request)
            .map_err(|e| format!("failed to serialize monitor completion: {e}"))?;
        let path = format!("/v1/monitors/{}/done", encode_path_segment(id));
        self.guarded_local_json("POST", &path, Some(&body), IO_TIMEOUT, "complete monitor")
            .await
    }

    /// Cancels an active session monitor (`DELETE /v1/monitors/{id}`).
    pub async fn cancel_monitor(
        &self,
        id: &str,
    ) -> Result<vapor_proto::monitors::MonitorRecord, String> {
        let path = format!("/v1/monitors/{}", encode_path_segment(id));
        self.guarded_local_json("DELETE", &path, None, IO_TIMEOUT, "cancel monitor")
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
        let Some(ep) = &self.endpoint else {
            return Ok(());
        };
        use vapor_proto::session_input;
        if let Some(id) = message.strip_prefix(session_input::INBOX_REF) {
            use vapor_proto::selection_effects::{SettleSelection, WrapperObservation};
            let path = "/v2/session-input/settle";
            let token = self.reports.input_token(session).await;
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
            if !serde_json::from_slice::<session_input::Receipt>(&answer)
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
        let Some(ep) = &self.endpoint else {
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

    /// The session token the daemon issued for `session` in answer to this
    /// wrapper's reports, once it has.
    pub(crate) fn session_token_for(&self, session: &str) -> Option<String> {
        self.reports.session_token_for(session)
    }

    /// Publishes a lifecycle `PoolEvent` to `vapord`: a wrapper report goes on
    /// `POST /v2/events/reports` when the daemon serves it, and everything else, or
    /// everything on an older daemon, on `POST /v1/events/emit`.
    ///
    /// Best-effort no-op if `vapord` is unreachable or not configured.
    pub async fn emit_event(&self, event: &PoolEvent) -> Result<(), String> {
        self.emit_progress(event, None).await
    }

    pub(crate) async fn emit_progress(
        &self,
        event: &PoolEvent,
        progress: Option<&vapor_proto::LimitProgress>,
    ) -> Result<(), String> {
        if let Some(ep) = &self.endpoint
            && self.reports.send_progress(ep, event, progress).await == Sent::UseV1
        {
            self.emit_v1(ep, event).await?;
        }
        Ok(())
    }

    /// The session sender is the sole listener for a lost wrapper registration.
    pub(crate) fn daemon_restarted(&self) -> &tokio::sync::Notify {
        &self.reports.restarted
    }

    /// Keep `retry_id` with this event until acknowledged. A new state gets its own ID.
    #[cfg(test)]
    pub(crate) async fn report_event(
        &self,
        event: &PoolEvent,
        retry_id: &mut Option<String>,
    ) -> Result<Sent, String> {
        self.report_progress(event, retry_id, None).await
    }

    pub(crate) async fn report_progress(
        &self,
        event: &PoolEvent,
        retry_id: &mut Option<String>,
        progress: Option<&vapor_proto::LimitProgress>,
    ) -> Result<Sent, String> {
        let Some(ep) = &self.endpoint else {
            return Ok(Sent::Unsupported);
        };
        // Let the sender process newer state before trying this report again.
        match self
            .reports
            .send_with_id(ep, event, retry_id, &[], progress)
            .await
        {
            Sent::UseV1 => self.emit_v1(ep, event).await,
            outcome => Ok(outcome),
        }
    }

    async fn emit_v1(&self, ep: &DaemonEndpoint, event: &PoolEvent) -> Result<Sent, String> {
        let payload = EmitEventRequest {
            event: event.clone(),
        };
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("failed to serialize pool event: {e}"))?;
        match self
            .req_async(ep, "POST", "/v1/events/emit", Some(&body))
            .await
        {
            Ok(resp) if (200..300).contains(&resp.status) => Ok(Sent::Accepted),
            Ok(resp) => Err(format!(
                "vapord /v1/events/emit returned HTTP {}",
                resp.status
            )),
            Err(_) => Ok(Sent::Retry),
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
    ProviderKind::ALL
        .into_iter()
        .find(|p| lower.starts_with(p.command()) || lower.starts_with(p.as_str()))
        .unwrap_or(ProviderKind::Claude)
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

fn inbox_claim_path(
    session: &str,
    readiness: vapor_proto::SessionDeliveryState,
    supports_btw: bool,
) -> String {
    format!(
        "{}?readiness={}&supports_btw={supports_btw}",
        inbox_path(session, None),
        readiness.as_str()
    )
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

impl PoolTransport for VaporClient {
    fn trail_binding(&self, token: LeaseToken) -> Option<vapor_proto::TrailLeaseBinding> {
        let endpoint = self.endpoint.as_ref()?;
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

    fn acquire_lease(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        self.acquire(&req, false, false, None)
    }

    fn acquire_next(
        &self,
        req: AcquireLeaseRequest,
        use_reserve: bool,
        at_work: u32,
    ) -> Result<Option<Lease>, String> {
        self.acquire(&req, use_reserve, false, Some(at_work))
    }

    fn acquire_at_limit(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        self.acquire(&req, false, true, None)
    }

    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        Ok(self.renew_or_leave(token, ttl_secs)? != Renewal::Lost)
    }

    fn renew_or_leave(&self, token: LeaseToken, ttl_secs: u64) -> Result<Renewal, String> {
        if let Some(ep) = &self.endpoint {
            let body = serde_json::to_vec(&RenewLeaseBody { token, ttl_secs })
                .map_err(|e| format!("failed to serialize renew request: {e}"))?;
            match self.req_sync(ep, "POST", "/v1/leases/renew", Some(&body)) {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    let answer: RenewLeaseResponse = serde_json::from_slice(&resp.body)
                        .map_err(|e| format!("invalid renew response from vapord: {e}"))?;
                    return Ok(match answer {
                        RenewLeaseResponse { renewed: false, .. } => Renewal::Lost,
                        RenewLeaseResponse { leave: true, .. } => Renewal::Leave,
                        _ => Renewal::Kept,
                    });
                }
                Ok(resp) if resp.status == 404 || resp.status == 409 => return Ok(Renewal::Lost),
                Ok(resp) => {
                    return Err(format!(
                        "vapord /v1/leases/renew returned HTTP {}",
                        resp.status
                    ));
                }
                Err(err) => {
                    if let Some(fb) = &self.fallback {
                        return fb.renew_or_leave(token, ttl_secs);
                    }
                    return Err(err);
                }
            }
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| "no daemon endpoint or local pool configured".to_string())?
            .renew_or_leave(token, ttl_secs)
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
    DaemonEndpoint::parse(&url)
}

/// Starting a session requires the person.
fn local_dispatch_endpoint() -> Result<(DaemonEndpoint, String), String> {
    let endpoint = local_endpoint()?;
    let token = local_actor_token(Some(
        "Starting a session requires the person's confirmation.",
    ))?;
    Ok((endpoint, token))
}

/// Whether this program runs in a session: its wrapper sets some of these.
pub(crate) fn in_a_session() -> bool {
    [
        crate::swap::SESSION_ID_ENV,
        SESSION_TOKEN_ENV,
        SESSION_CREDENTIAL_ENV,
        session_access::LINK_ENV,
        crate::swap::SESSION_LINES_ENV,
        "VAPOR_ACCOUNT_ID",
        "VAPOR_TASK_ID",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

/// A wrapped caller always uses its session credential, including after a failed refresh.
pub(crate) fn local_actor_token(person_required: Option<&str>) -> Result<String, String> {
    if in_a_session() {
        if let Some(message) = person_required {
            return Err(message.into());
        }
        session_token_from_env().ok_or_else(|| session_access::MISSING.to_owned())
    } else {
        crate::shared::write_token(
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
    if as_json {
        println!(
            "{}",
            serde_json::to_string(&receipt).map_err(|_| "Could not encode the session receipt.")?
        );
    } else {
        let said = format!("Dispatched {} to {}", receipt.task.id, receipt.task.project);
        println!("{}", crate::shared::label(&said));
    }
    Ok(0)
}

/// The token of a daemon that was started with `--auth-token`.
fn auth_token_from_env() -> Option<String> {
    let token = std::env::var(AUTH_TOKEN_ENV).ok()?;
    Some(token.trim().to_owned()).filter(|token| !token.is_empty())
}

#[derive(Debug)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

async fn post_followups(
    endpoint: &DaemonEndpoint,
    token: &str,
    answer: &vapor_proto::work::Answer,
) -> Result<HttpResponse, String> {
    let mut message = answer.clone();
    loop {
        let body = serde_json::to_vec(&message).map_err(|e| e.to_string())?;
        let reply = http_request_async_with_auth(
            endpoint,
            "POST",
            vapor_proto::work::FOLLOWUPS,
            Some(&body),
            Some(token),
            Duration::from_millis(250),
            Duration::from_secs(1),
        )
        .await?;
        // Older hosts reject an unknown field during decoding, before
        // saving anything. Remove only the optional message ID, once.
        if reply.status != 422 || message.source.take().is_none() {
            return Ok(reply);
        }
    }
}

/// Why the daemon has no registration of a session, and whether it may take it later.
#[derive(Debug)]
pub struct NotRegistered {
    why: String,
    pub later: bool,
}

impl std::fmt::Display for NotRegistered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl From<NotRegistered> for String {
    fn from(no: NotRegistered) -> Self {
        no.why
    }
}

/// The path of a login, with what follows its ID.
fn login_path(id: &AccountId, rest: &str) -> String {
    format!("/v1/accounts/{}{rest}", encode_path_segment(&id.0))
}

/// The daemon's answer to a change to a login. A refusal says why, in a sentence or as JSON.
fn changed_login<T: serde::de::DeserializeOwned>(status: u16, reply: &[u8]) -> Result<T, String> {
    if (200..300).contains(&status) {
        return serde_json::from_slice(reply)
            .map_err(|e| format!("Vapor couldn't read the daemon's answer: {e}"));
    }
    let json = serde_json::from_slice::<serde_json::Value>(reply).ok();
    let why = json
        .as_ref()
        .and_then(|json| json["error"].as_str())
        .map_or_else(
            || String::from_utf8_lossy(reply).into_owned(),
            str::to_owned,
        );
    let why = crate::shared::label(why.trim());
    Err(if why.is_empty() {
        format!("The daemon refused this with HTTP {status}.")
    } else {
        format!("The daemon refused this: {why}")
    })
}

/// Some changes to logins are for the person alone. In a session, the answer has the command that
/// the person can type.
pub(crate) fn only_the_person(what: &str, command: &str) -> Result<(), String> {
    if !in_a_session() {
        return Ok(());
    }
    Err(format!(
        "A session can't {what}, so ask the person to type this in a terminal of their own: vapor harness {command}"
    ))
}

fn build_http_request(
    endpoint: &DaemonEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    bearer_token: Option<&str>,
    acting_session: Option<&str>,
) -> Vec<u8> {
    let host = endpoint.host_header();
    let payload = body.unwrap_or(&[]);

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\n"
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

pub(crate) enum RequestFailure {
    Connect(std::io::Error),
    Other(String),
}
impl From<String> for RequestFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl RequestFailure {
    fn is_denied(&self) -> bool {
        matches!(self, Self::Connect(error) if error.kind() == std::io::ErrorKind::PermissionDenied)
    }

    pub(crate) fn service_message(self) -> String {
        // A denied connect sent no bytes. After a timeout the host may have
        // queued the message already, so don't suggest sending it again.
        match self {
            denied if denied.is_denied() => "A sandbox or local rule blocked the connection to Vapor. The request was not sent. Ask for permission to connect to the local service for this command. Retry only if allowed.".into(),
            Self::Connect(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                format!("Vapor refused the connection ({e}). Start the service with `vapor daemon start`.")
            }
            other => other.message(),
        }
    }

    fn message(self) -> String {
        match self {
            denied if denied.is_denied() => {
                "a sandbox or another rule on this computer denied the connection".into()
            }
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
    let stream = plain_stream(endpoint, connect_timeout, None).await?;
    tokio::time::timeout(io_timeout, exchange_http_async(stream, &raw_req))
        .await
        .map_err(|_| "HTTP request timed out".to_string())?
        .map_err(Into::into)
}

async fn plain_stream(
    endpoint: &DaemonEndpoint,
    limit: Duration,
    managed_pid: Option<u32>,
) -> Result<Box<dyn crate::http1::Stream>, RequestFailure> {
    match endpoint {
        DaemonEndpoint::Tcp { host, port } => {
            let stream = tokio::time::timeout(limit, TcpStream::connect((host.as_str(), *port)))
                .await
                .map_err(|_| format!("connect timeout to {host}:{port}"))?
                .map_err(RequestFailure::Connect)?;
            // `localhost` is whatever this computer's settings say. A peer
            // lookup fails after connect, so it cannot authorize a retry.
            if !stream
                .peer_addr()
                .map_err(|e| e.to_string())?
                .ip()
                .is_loopback()
            {
                return Err(ELSEWHERE.to_owned().into());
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
        DaemonEndpoint::Unix { path } => {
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

pub(crate) fn unverified_service() -> String {
    "could not verify the local endpoint belongs to the managed vapord process".into()
}

/// Issues a read only on a connection whose peer is the service manager's process.
/// The request, including any local daemon credential, follows the identity check.
pub(crate) async fn managed_service_get(
    endpoint: &DaemonEndpoint,
    pid: u32,
    path: &str,
) -> Result<HttpResponse, String> {
    let stream = plain_stream(endpoint, CONNECT_TIMEOUT, Some(pid))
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
    plain_stream(endpoint, CONNECT_TIMEOUT, None)
        .await
        .map_err(RequestFailure::message)
}

/// No answer of the daemon is longer than this many bytes.
const LARGEST_REPLY: u64 = 64 * 1024 * 1024;

async fn exchange_http_async<S>(stream: S, raw_req: &[u8]) -> Result<HttpResponse, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    exchange_up_to(LARGEST_REPLY, stream, raw_req).await
}

async fn exchange_up_to<S>(
    limit: u64,
    mut stream: S,
    raw_req: &[u8],
) -> Result<HttpResponse, String>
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

    let mut raw_resp = Vec::new();
    stream
        .take(limit + 1)
        .read_to_end(&mut raw_resp)
        .await
        .map_err(|e| format!("failed to read HTTP response: {e}"))?;
    if raw_resp.len() as u64 > limit {
        return Err("The daemon's answer is too long.".into());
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
    let raw_req = build_http_request(endpoint, method, path, body, bearer_token, None);

    match endpoint {
        DaemonEndpoint::Tcp { host, port } => {
            let mut stream = StdTcpStream::connect((host.as_str(), *port))
                .map_err(|e| format!("failed to connect to {host}:{port}: {e}"))?;
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            exchange_http_sync(&mut stream, &raw_req)
        }
        #[cfg(unix)]
        DaemonEndpoint::Unix { path: sock_path } => {
            let mut stream = StdUnixStream::connect(sock_path).map_err(|e| {
                format!(
                    "failed to connect to vapord socket {}: {e}",
                    sock_path.display()
                )
            })?;
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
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

    #[test]
    fn a_missing_daemon_preserves_the_login_client() {
        for provider in ProviderKind::ALL {
            for name in [provider.command(), provider.as_str()] {
                assert_eq!(infer_provider_from_id(&format!("{name}:work")), provider);
            }
        }
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::TcpListener;
    use vapor_proto::{
        AccountId, AccountReadiness, HostId, ModelTier, ProviderKind, SessionId, SwapEpoch,
    };

    #[test]
    fn a_blocked_connection_can_retry_with_permission_but_a_lost_reply_cannot() {
        let blocked = RequestFailure::Connect(std::io::ErrorKind::PermissionDenied.into());
        let advice = blocked.service_message();
        assert!(advice.contains("not sent"));
        assert!(advice.contains("permission"));
        assert!(!advice.contains("daemon start"));
        let lost = RequestFailure::Other("HTTP request timed out".into());
        assert_eq!(lost.service_message(), "HTTP request timed out");
        let stopped = RequestFailure::Connect(std::io::ErrorKind::ConnectionRefused.into());
        assert!(stopped.service_message().contains("daemon start"));
    }

    // [usage.actions] A second sign-in can finish after the person chose Resume.
    #[tokio::test]
    async fn a_stale_sign_in_cannot_restore_a_pause() {
        for until in [None, Some(now_secs() + 60)] {
            let store = LocalPoolStore::in_memory();
            let row = sample_account("codex:home");
            let mut login = AccountRecord {
                provider: ProviderKind::Codex,
                ..row
            };
            login.readiness = vapor_core::ranking::hold_readiness("old".into(), until);
            store.upsert_account(login.clone()).unwrap();
            let client = VaporClient::standalone(store);
            let saved = client.upsert_account(&login).await.unwrap();
            assert_eq!(saved.readiness, login.readiness);
            let resumed = client.unhold_account(&login.id).await.unwrap();
            assert_eq!(resumed.readiness, AccountReadiness::Ready);
            let saved = client.upsert_account(&login).await.unwrap();
            assert_eq!(saved.readiness, resumed.readiness);
        }
    }

    // [usage.actions] An older daemon cannot save just the login details.
    #[tokio::test]
    async fn a_paused_login_on_an_older_daemon_explains_how_to_retry() {
        let address = crate::onboarding::stand_in::serve(|request| {
            assert_eq!(request.what, "PATCH /v1/accounts");
            request.answer(405, "");
        });
        let mut client = VaporClient::new(&format!("http://{address}"), None).unwrap();
        client.bearer_token = Some("fixture".into());
        let mut login = sample_account("claude:work");
        login.readiness = vapor_core::ranking::hold_readiness("old".into(), None);
        let message = client.upsert_account(&login).await.unwrap_err();
        assert!(message.contains("vapor daemon restart"), "{message}");
    }

    // [usage.actions] A repeated Resume can arrive after a provider or sign-in change.
    #[test]
    fn a_stale_resume_preserves_a_login_that_isnt_paused_offline() {
        for readiness in [
            AccountReadiness::SignedOut,
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
            },
            AccountReadiness::Limited {
                resets_at_secs: Some(now_secs() + 60),
                reason: "usage limit".into(),
            },
        ] {
            let store = LocalPoolStore::in_memory();
            let mut row = sample_account("claude:away");
            row.readiness = readiness;
            store.upsert_account(row.clone()).unwrap();
            assert_eq!(store.unhold_account(&row.id).unwrap(), row);
            assert_eq!(store.snapshot().unwrap().accounts, [row]);
        }
    }

    // [usage.actions] A paused login snapshot can outlive both the pause and
    // the reading it showed. Saving the name must not restore either one.
    #[tokio::test]
    async fn a_late_sign_in_keeps_a_newer_sign_out_or_session_limit() {
        for readiness in [
            AccountReadiness::SignedOut,
            AccountReadiness::Limited {
                resets_at_secs: Some(now_secs() + 3600),
                reason: vapor_core::ranking::LIMIT_SEEN.into(),
            },
        ] {
            let store = LocalPoolStore::in_memory();
            let mut row = sample_account("codex:work");
            row.provider = ProviderKind::Codex;
            row.readiness = readiness.clone();
            store.upsert_account(row.clone()).unwrap();
            let mut paused = store
                .hold_account_until(&row.id, "travel".into(), Some(now_secs() + 120))
                .unwrap();
            let client = VaporClient::standalone(store);
            assert_eq!(
                client.unhold_account(&row.id).await.unwrap().readiness,
                readiness
            );
            paused.label = "New name".into();
            paused.supports_images = !row.supports_images;
            let saved = client.upsert_account(&paused).await.unwrap();
            assert_eq!(saved.readiness, readiness);
            assert_eq!(saved.label, paused.label);
            assert_eq!(saved.supports_images, row.supports_images);
        }
    }

    // [usage.actions] An older screen may finish saving the paused row after
    // Resume has restored a restriction reported by the provider.
    #[tokio::test]
    async fn a_late_sign_in_keeps_the_provider_restriction_after_resume() {
        let store = LocalPoolStore::in_memory();
        let mut row = sample_account("claude:work");
        row.readiness = AccountReadiness::Limited {
            reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
            resets_at_secs: None,
        };
        store.upsert_account(row.clone()).unwrap();
        let paused = store
            .hold_account_until(&row.id, "travel".into(), Some(now_secs() + 3600))
            .unwrap();
        let client = VaporClient::standalone(store);
        assert_eq!(
            client.unhold_account(&row.id).await.unwrap().readiness,
            row.readiness
        );
        let saved = client.upsert_account(&paused).await.unwrap();
        assert_eq!(saved.readiness, row.readiness);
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
            vapor_test_support::write_ready_script(
                &bin,
                r#"#!/bin/sh
dir="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
: > "$dir/entered"
[ "$*" = 'auth status --json' ] || exit 2
: > "$dir/args-matched"
printf '%s\n' '{"loggedIn":false}' || exit 3
: > "$dir/output-written"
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
        // [usage.actions] A temporary pause can cover a provider restriction.
        // Resume must leave that restriction alone, even on an enrolled profile.
        local.readiness = AccountReadiness::Limited {
            reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
            resets_at_secs: None,
        };
        store.upsert_account(local.clone()).unwrap();
        store
            .hold_account_until(&local.id, "travel".into(), Some(now_secs() + 3600))
            .unwrap();
        let resumed = store.unhold_account(&local.id).unwrap();
        assert_eq!(resumed.readiness, local.readiness);
        assert!(!home.join(".claude/entered").exists());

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
        assert!(settings_error("/v2/missions", 404, None).is_none());
    }

    #[test]
    fn history_reads_wait_for_the_host_to_verify_the_requested_chapters() {
        assert!(
            actor_io_timeout("GET", "/v1/history/chapters?task_id=fixture")
                >= Duration::from_secs(36)
        );
        assert_eq!(
            actor_io_timeout("POST", "/v1/history/session-summaries"),
            Duration::from_secs(10)
        );
        assert_eq!(actor_io_timeout("POST", "/v1/history/chapters"), IO_TIMEOUT);
    }

    // [sessions.reopen] The pane explains when automatic recovery has stopped.
    #[cfg(unix)]
    #[tokio::test]
    async fn rex_restore_waits_one_minute_for_its_pane_and_never_replays_a_claim() {
        use tokio::net::UnixListener;
        use tokio::time::{pause, resume, timeout};
        use vapor_providers::rex_recovery::{Claim, FEATURE};

        async fn receive(listener: &UnixListener, route: &str, body: &[u8]) -> UnixStream {
            let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(stream.read_u8().await.unwrap());
            }
            assert!(headers.starts_with(route.as_bytes()));
            let mut received = vec![0; body.len()];
            stream.read_exact(&mut received).await.unwrap();
            assert_eq!(received, body);
            stream
        }

        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let client = VaporClient::new(&format!("unix://{}", path.display()), None).unwrap();
        let host = HostId("local".into());
        let meta = serde_json::json!({
            "host": host.0,
            "features": [{"name": vapor_proto::session_approval::FEATURE}, {"name": FEATURE}]
        })
        .to_string();
        let claim = Claim {
            reference: "saved".into(),
            session: SessionId("restored".into()),
            pid: std::process::id(),
            block: "original-pane".into(),
            digest: "fixture".into(),
        };
        let body = serde_json::to_vec(&claim).unwrap();
        let begin = || async {
            let mut request = Box::pin(client.claim_rex_restore(&claim, &host));
            let serve = async {
                let mut socket = receive(&listener, "GET /v2/meta ", &[]).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{meta}",
                    meta.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                drop(socket);
                receive(&listener, "POST /v1/sessions/recover-rex ", &body).await
            };
            let socket = tokio::select! {
                socket = serve => socket,
                result = &mut request => panic!("claim ended before reaching the daemon: {result:?}"),
            };
            (request, socket)
        };

        let (request, mut socket) = begin().await;
        drop(request);
        let mut byte = [0];
        let read = timeout(IO_TIMEOUT, socket.read(&mut byte)).await.unwrap();
        assert_eq!(
            read.unwrap(),
            0,
            "canceling a claim should close the socket"
        );

        let (request, socket) = begin().await;
        drop(socket);
        tokio::select! {
            _ = listener.accept() => panic!("replayed a claim after losing its reply"),
            result = request => assert!(result.is_err()),
        }

        // Pause only after the client has sent the claim, so the socket setup
        // and the metadata exchange don't advance the simulated clock.
        let (mut request, mut socket) = begin().await;
        pause();
        let wait = timeout(Duration::from_secs(59), &mut request).await;
        assert!(wait.is_err(), "claim ended before the reply: {wait:?}");
        resume();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue")
            .await
            .unwrap();
        drop(socket);
        assert_eq!(request.await.unwrap(), Some(true));

        for reason in [vapor_proto::REX_RECOVERY_LIMIT, "other refusal"] {
            let (request, mut socket) = begin().await;
            let response = format!(
                "HTTP/1.1 409 Conflict\r\nContent-Length: {}\r\n\r\n{reason}",
                reason.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            drop(socket);
            let message = request.await.unwrap_err();
            if reason == vapor_proto::REX_RECOVERY_LIMIT {
                assert_eq!(message, reason);
            } else {
                assert_eq!(message, "The host declined this recovery (HTTP 409).");
            }
        }

        let (request, _silent) = begin().await;
        pause();
        let result = timeout(Duration::from_secs(61), request).await.unwrap();
        assert!(result.unwrap_err().contains("timed out"));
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
    async fn a_post_is_not_sent_again_after_its_reply_is_lost() {
        for path in ["/v2/session-input/send", "/v2/session-approval/set"] {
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
    async fn actor_request_cannot_refresh_a_session_as_the_person() {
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
            // The first connection only shows that a daemon is there.
            drop(accept_tcp_bounded(&listener).await);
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
            bearer_token: Some("person".into()),
            reports: Arc::new(report::Reports::from_env()),
            spare_task: None,
        };
        assert!(client.import_accounts().await.is_err());
        join_bounded(server).await;
        assert!(local.snapshot().unwrap().accounts.is_empty());
    }

    #[test]
    fn an_address_elsewhere_gets_a_sentence_that_says_so() {
        let tcp = |host: &str, port| DaemonEndpoint::Tcp {
            host: host.into(),
            port,
        };
        for (url, endpoint, name) in [
            (
                "http://127.0.0.1:7845",
                tcp("127.0.0.1", 7845),
                "127.0.0.1:7845",
            ),
            (
                " http://localhost:8432/ ",
                tcp("localhost", 8432),
                "localhost:8432",
            ),
            ("http://127.0.0.1", tcp("127.0.0.1", 80), "127.0.0.1"),
            ("http://[::1]:8080", tcp("::1", 8080), "[::1]:8080"),
            ("http://[::1]", tcp("::1", 80), "[::1]"),
        ] {
            assert_eq!(DaemonEndpoint::parse(url).as_ref(), Ok(&endpoint), "{url}");
            assert_eq!(endpoint.host_header(), name);
            assert_eq!(endpoint.url(), format!("http://{name}"));
        }
        #[cfg(unix)]
        for path in ["/tmp/vapord.sock", "/tmp/Vapor Support/vapord.sock"] {
            let socket = DaemonEndpoint::parse(&format!("unix://{path}")).unwrap();
            assert_eq!(socket, DaemonEndpoint::Unix { path: path.into() });
            assert_eq!(socket.url(), format!("unix://{path}"));
        }
        for url in [
            "",
            "unix://",
            "unix://relative.sock",
            "https://127.0.0.1:7845",
            "https://vapor.town/api/relay",
            "http://vapor.town",
            "http://192.0.2.1:7845",
            "http://127.0.0.1:7845/api/relay",
            "http://127.0.0.1:7845@vapor.town",
            "http://127.0.0.1.vapor.town",
            "http://user:secret@127.0.0.1",
            "http://127.0.0.1\r\nInjected:yes",
            "http://[::1]7845",
            "127.0.0.1:7845",
        ] {
            assert_eq!(DaemonEndpoint::parse(url), Err(ELSEWHERE.into()), "{url}");
        }
    }

    #[test]
    fn a_request_line_and_a_token_take_no_second_line() {
        assert!(validate_http_request("GET", "/v1/tasks", Some("token\r\nInjected:yes")).is_err());
        assert!(validate_http_request("GET", "/v1/tasks\r\nInjected:yes", None).is_err());
        let endpoint = DaemonEndpoint::parse(DEFAULT_DAEMON_URL).unwrap();
        let request = build_http_request(&endpoint, "GET", "/v1/tasks", None, Some("one"), None);
        let request = String::from_utf8(request).unwrap();
        assert!(
            request.contains("Authorization: Bearer one\r\n"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn an_answer_without_an_end_is_cut_off() {
        let (stream, mut server) = tokio::io::duplex(64);
        let reply = tokio::spawn(async move {
            let mut request = [0; 4];
            server.read_exact(&mut request).await.unwrap();
            while server.write_all(&[b'x'; 64]).await.is_ok() {}
        });
        let answer = exchange_up_to(1024, stream, b"GET ").await;
        assert!(answer.unwrap_err().contains("too long"));
        join_bounded(reply).await;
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

    #[test]
    fn a_sign_in_without_the_daemon_keeps_what_the_person_chose_about_sharing() {
        use vapor_proto::Sharing;
        let dir = tempfile::tempdir().unwrap();
        let store = LocalPoolStore::open(dir.path().join("private/pool.json")).unwrap();
        let mut login = sample_account("claude:b");
        login.set_sharing(Sharing::Separate);
        let saved = store.save_account(login, AccountEdit::Add).unwrap();
        assert_eq!(saved.sharing(), Sharing::Separate);

        for edit in [AccountEdit::SignIn, AccountEdit::Replace] {
            let mut before = sample_account(&saved.id.0);
            before.set_sharing(Sharing::With("/home/dev/.claude"));
            let again = store.save_account(before, edit).unwrap();
            assert_eq!(again.sharing(), Sharing::Separate);
        }
        let reopened = LocalPoolStore::open(dir.path().join("private/pool.json")).unwrap();
        let row = reopened.snapshot().unwrap().accounts.remove(0);
        assert_eq!(row.sharing(), Sharing::Separate);
    }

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

    /// What a client sends for one request, and what it makes of the daemon's `answer`.
    async fn exchange<T: Send + 'static>(
        answer: &str,
        ask: impl FnOnce(VaporClient) -> T + Send + 'static,
    ) -> (String, T) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = VaporClient::new(&url, None).unwrap();
        let asks = tokio::task::spawn_blocking(move || ask(client));
        let mut daemon = accept_tcp_bounded(&listener).await;
        let mut sent = Vec::new();
        while !sent.ends_with(b"}") {
            assert!(daemon.read_buf(&mut sent).await.unwrap() > 0);
        }
        let length = answer.len();
        let head =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
        daemon.write_all((head + answer).as_bytes()).await.unwrap();
        drop(daemon);
        (String::from_utf8(sent).unwrap(), asks.await.unwrap())
    }

    #[tokio::test]
    async fn a_renewal_says_when_only_the_managers_reserve_is_left() {
        for (answer, renewal) in [
            // The daemon can be of an earlier version.
            (r#"{"renewed":true}"#, Renewal::Kept),
            (r#"{"renewed":true,"leave":false}"#, Renewal::Kept),
            (r#"{"renewed":true,"leave":true}"#, Renewal::Leave),
            (r#"{"renewed":false,"leave":false}"#, Renewal::Lost),
        ] {
            let renew = |client: VaporClient| client.renew_or_leave(LeaseToken(7), 60);
            assert_eq!(exchange(answer, renew).await.1, Ok(renewal), "{answer}");
        }
    }

    #[tokio::test]
    async fn a_session_says_when_it_takes_the_reserve_or_a_full_login() {
        let request = AcquireLeaseRequest {
            session_id: SessionId("one".into()),
            host_id: HostId("here".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        type Ask = fn(&VaporClient, AcquireLeaseRequest) -> Result<Option<Lease>, String>;
        let asks: [(Ask, &str); 3] = [
            (
                PoolTransport::acquire_lease,
                r#""use_reserve":false,"at_limit":false}"#,
            ),
            (
                |client, request| client.acquire_next(request, true, 3),
                r#""use_reserve":true,"at_limit":false,"at_work":3}"#,
            ),
            (
                PoolTransport::acquire_at_limit,
                r#""use_reserve":false,"at_limit":true}"#,
            ),
        ];
        for (ask, says) in asks {
            let request = request.clone();
            let (sent, _) = exchange("null", move |client| ask(&client, request)).await;
            assert!(sent.contains(r#""session_id":"one""#), "{sent}");
            assert!(sent.ends_with(says), "{sent}");
        }
    }

    #[test]
    fn local_fallback_cannot_declare_a_daemon_lease_lost() {
        let store = LocalPoolStore::in_memory();
        assert!(store.renew_or_leave(LeaseToken(1), 60).is_err());
    }

    #[test]
    fn offline_add_reuses_only_a_local_folder_of_the_same_client() {
        crate::onboarding::stand_in::alone(|home| async move {
            let first = home.store();
            let second = home.store();
            let mut row = sample_account("claude:first");
            row.config_dir = Some(home.0.to_string_lossy().into_owned());
            let mut remote = row.clone();
            remote.host_id = Some(HostId("other-installation".into()));
            first.save_account(remote, AccountEdit::Add).unwrap();
            let saved = first.save_account(row.clone(), AccountEdit::Add).unwrap();
            assert_ne!(saved.id, row.id);
            assert_eq!(
                second.save_account(row.clone(), AccountEdit::Add).unwrap(),
                saved
            );
            row.provider = ProviderKind::Codex;
            row.id = AccountId("codex:first".into());
            let added = second.save_account(row, AccountEdit::Add).unwrap();
            assert_eq!(added.provider, ProviderKind::Codex);
            assert_eq!(first.snapshot().unwrap().accounts.len(), 3);
        });
    }

    #[test]
    #[cfg(unix)]
    fn a_failed_offline_save_leaves_no_login_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        // The pool doesn't exist, and the missing parent can't be created.
        let parent = dir.path().join("private");
        std::os::unix::fs::symlink("missing", &parent).unwrap();
        let store = LocalPoolStore::open(parent.join("pool.json")).unwrap();
        let row = sample_account("claude:new");
        assert!(store.upsert_account(row.clone()).is_err());
        assert!(
            store
                .state
                .lock()
                .unwrap()
                .ledger
                .get_account(&row.id)
                .is_none()
        );
        assert!(store.snapshot().unwrap().accounts.is_empty());
    }

    #[tokio::test]
    async fn an_offline_renewal_keeps_a_hold_placed_after_the_last_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pool.json");
        let editor = LocalPoolStore::open(path.clone()).unwrap();
        let mut login = editor.upsert_account(sample_account("claude:a")).unwrap();
        let client = VaporClient::standalone(LocalPoolStore::open(path.clone()).unwrap());
        login.label = "New name".into();
        {
            // An overlapping save must retry from disk, even if both edits
            // have the same timestamp. Readers still see the old login.
            let _writer = editor.begin_write().unwrap();
            assert!(client.upsert_account(&login).await.is_err());
            assert!(editor.hold_account(&login.id, "Busy".into()).is_err());
            assert_ne!(
                client.snapshot().await.unwrap().accounts[0].label,
                login.label
            );
        }
        let held = editor.hold_account(&login.id, "Review".into()).unwrap();
        let stored = client.upsert_account(&login).await.unwrap();
        assert_eq!(stored.label, login.label);
        assert_eq!(stored.readiness, held.readiness);
        assert_eq!(
            LocalPoolStore::open(path)
                .unwrap()
                .snapshot()
                .unwrap()
                .accounts,
            [stored]
        );
    }

    #[test]
    fn offline_login_keeps_the_latest_daemon_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/pool.json");
        let editor = LocalPoolStore::open(path.clone()).unwrap();
        let first = editor.upsert_account(sample_account("claude:a")).unwrap();
        let read = || fs::read(&path).unwrap();
        let fresh: PoolSnapshot = serde_json::from_slice(&read()).unwrap();
        assert_eq!(fresh.accounts, [first]);
        assert!(fresh.leases.is_empty());

        // A daemon wrote the pool while the person was signing in.
        let mut saved: serde_json::Value = serde_json::from_slice(&read()).unwrap();
        saved["accounts"][0]["active_sessions"] = 1.into();
        saved["accounts"][0]["future_field"] = true.into();
        saved["policy"]["allow_cross_provider"] = false.into();
        saved["policy"]["future_rule"] = 7.into();
        saved["leases"] = serde_json::json!([{
            "token":42, "session_id":"session", "host_id":"local", "account_id":"claude:a",
            "provider":"claude", "tier":"standard", "acquired_at_secs":1, "expires_at_secs":100
        }]);
        saved["metadata"] = serde_json::json!({"lease_token_watermark":"75", "other":"value"});
        saved["future"] = serde_json::json!({"keep":[1,2]});
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

        let second = editor.upsert_account(sample_account("claude:b")).unwrap();
        let after: serde_json::Value = serde_json::from_slice(&read()).unwrap();
        for field in ["leases", "metadata", "policy", "future"] {
            assert_eq!(after[field], saved[field]);
        }
        assert_eq!(after["accounts"][0], saved["accounts"][0]);
        let snapshot: PoolSnapshot = serde_json::from_value(after).unwrap();
        assert_eq!(snapshot.accounts[1], second);
        assert_eq!(snapshot.leases[0].token, LeaseToken(42));
        assert!(editor.renew_lease(LeaseToken(42), 60).is_err());
        editor
            .hold_account(&snapshot.accounts[0].id, "pause".into())
            .unwrap();
        let held: serde_json::Value = serde_json::from_slice(&read()).unwrap();
        assert_ne!(
            held["accounts"][0]["readiness"],
            saved["accounts"][0]["readiness"]
        );
        assert_eq!(held["accounts"][0]["future_field"], true);
        assert_eq!(held["accounts"][0]["active_sessions"], 1);
    }

    #[test]
    fn offline_switch_reads_holds_before_listing_and_again_before_leasing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/pool.json");
        let editor = LocalPoolStore::open(path.clone()).unwrap();
        editor.upsert_account(sample_account("claude:a")).unwrap();
        let next = editor.upsert_account(sample_account("claude:b")).unwrap();
        let session = LocalPoolStore::open(path.clone()).unwrap();
        let mut request = AcquireLeaseRequest {
            session_id: SessionId("switch".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let active = session.acquire_lease(request.clone()).unwrap().unwrap();
        request.exclude_accounts.push(active.account_id.clone());

        let held = editor.hold_account(&next.id, "pause".into()).unwrap();
        assert!(session.list_accounts().unwrap().contains(&held));
        editor.upsert_account(next.clone()).unwrap();
        assert!(session.list_accounts().unwrap().contains(&next));
        editor.hold_account(&next.id, "pause".into()).unwrap();
        assert!(session.acquire_lease(request.clone()).unwrap().is_none());

        let backup = fs::read(&path).unwrap();
        fs::write(&path, "{").unwrap();
        assert!(session.list_accounts().is_err());
        assert!(session.acquire_lease(request.clone()).is_err());
        assert!(session.renew_lease(active.token, 60).unwrap());
        assert!(editor.remove_account(&next.id, false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{");
        fs::write(&path, backup).unwrap();

        editor.remove_account(&next.id, false).unwrap();
        let added = editor.upsert_account(sample_account("claude:c")).unwrap();
        session.release_lease(active.token).unwrap();
        let replacement = session.acquire_lease(request).unwrap().unwrap();
        assert_eq!(replacement.account_id, added.id);
        assert!(replacement.token > active.token);
        assert!(
            !session
                .list_accounts()
                .unwrap()
                .iter()
                .any(|a| a.id == next.id)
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
            // Sessions use up one login before the next.
            assert_eq!(second.account_id.0, "claude:a");
            store.release_lease(second.token).unwrap();
            assert_eq!(store.renew_or_leave(second.token, 60), Ok(Renewal::Lost));
            assert!(
                store
                    .renew_or_leave(LeaseToken(second.token.0 + 1), 60)
                    .is_err()
            );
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
        // The wrapper advertises that it can start a private Antigravity login,
        // including on a request that allows a move from another client.
        let body = serde_json::to_vec(&AcquireLeaseBody {
            lease: &request,
            agy_profiles: true,
            use_reserve: false,
            at_limit: false,
            at_work: None,
        })
        .unwrap();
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

    // [missions.reserve] No service or an older service must refuse the
    // first lease, including when there is a perfectly usable local login.
    #[tokio::test]
    async fn an_optional_worker_cannot_fall_back_to_an_ordinary_lease() {
        let local = LocalPoolStore::in_memory();
        local
            .upsert_account(sample_account("claude:local-1"))
            .unwrap();
        let mut client = VaporClient::standalone(local);
        let mut task: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"one", "prompt":"Review one example", "title":"", "provider":"claude",
            "cwd":"/", "project":"/", "rex_session":"", "state":"launching",
            "headline":"", "created_at_secs":1, "updated_at_secs":1
        }))
        .unwrap();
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
        let payload = |client: &VaporClient| {
            client
                .lease_body(AcquireLeaseBody {
                    lease: &request,
                    agy_profiles: true,
                    use_reserve: false,
                    at_limit: false,
                    at_work: None,
                })
                .unwrap()
        };
        client.check_mission_lease(&task);
        let ordinary = payload(&client);
        assert_eq!(
            serde_json::from_slice::<AcquireLeaseRequest>(&ordinary).unwrap(),
            request
        );
        assert!(client.fallback.is_some());
        task.facets
            .insert(vapor_proto::missions::SPARE.into(), serde_json::Value::Null);
        client.check_mission_lease(&task);
        let pinned = payload(&client);
        assert!(serde_json::from_slice::<AcquireLeaseRequest>(&pinned).is_err());
        let body: serde_json::Value = serde_json::from_slice(&pinned).unwrap();
        assert_eq!(body["spare_task"], "one");
        assert_eq!(
            body["request"],
            serde_json::from_slice::<serde_json::Value>(&ordinary).unwrap()
        );
        assert!(client.fallback.is_none());
        assert!(client.acquire(&request, false, false, None).is_err());
        assert!(client.acquire_lease(&request).await.is_err());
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

        // The v1 requests below, and the GET /v2/meta a lifecycle report asks first: this
        // daemon answers 404, so the report goes through v1 as it does on an older one.
        let server = tokio::spawn(async move {
            for _ in 0..14 {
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

        let client = VaporClient {
            bearer_token: Some("person".into()),
            ..VaporClient::new(&format!("http://{addr}"), None).unwrap()
        };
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

    #[tokio::test]
    async fn a_search_on_a_daemon_without_the_route_says_what_to_run() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("bind failed: {e}"),
        };
        let client = VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None);
        let server = tokio::spawn(async move {
            let mut sock = accept_tcp_bounded(&listener).await;
            let _ = sock.read(&mut [0; 4096]).await.unwrap();
            let missing =
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            sock.write_all(missing.as_bytes()).await.unwrap();
        });
        let error = client.unwrap().search("login", None).await.unwrap_err();
        assert!(error.contains("Run `vapor daemon restart`."), "{error}");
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
        let claim = |client: &VaporClient| {
            let client = client.clone();
            async move {
                client
                    .session_inbox_with_readiness(
                        "wrap-1",
                        vapor_proto::SessionDeliveryState::ActivelyWorking,
                        true,
                    )
                    .await
            }
        };
        let message = claim(&client).await.unwrap().unwrap();
        assert_eq!(message.id, "landing/7/failed/abc/1");
        assert_eq!(message.text, "Check lint failed.");
        assert_eq!(
            client
                .session_inbox_for_turn(
                    "wrap-1",
                    vapor_proto::SessionDeliveryState::ActivelyWorking,
                    true,
                    false,
                )
                .await
                .unwrap(),
            None
        );
        client
            .settle_inbox("wrap-1", &message.id, vapor_proto::InboxSettle::SENT)
            .await
            .unwrap();
        assert!(claim(&client).await.is_err());
        assert!(
            client
                .settle_inbox("wrap-1", "gone", vapor_proto::InboxSettle::SENT)
                .await
                .is_err()
        );
        let next = || claim(&client);
        let legacy = next().await.unwrap().unwrap();
        assert!(legacy.expires_at_secs.is_some());
        assert_eq!(next().await.unwrap().unwrap().expires_at_secs, Some(7));

        let seen = join_bounded(server).await;
        assert_eq!(
            seen[0].0,
            "GET /v1/sessions/wrap-1/inbox?readiness=actively_working&supports_btw=true HTTP/1.1"
        );
        assert_eq!(
            seen[1].0,
            "GET /v1/sessions/wrap-1/inbox?readiness=actively_working&supports_btw=true&peer_batch=true&peer_backlog=true HTTP/1.1"
        );
        assert_eq!(
            seen[2],
            (
                "POST /v1/sessions/wrap-1/inbox/landing%2F7%2Ffailed%2Fabc%2F1 HTTP/1.1".to_owned(),
                r#"{"outcome":"sent"}"#.to_owned()
            )
        );

        // No daemon on this machine: there is no inbox to ask, and that is not an error.
        let standalone = VaporClient::standalone(LocalPoolStore::in_memory());
        assert_eq!(claim(&standalone).await.unwrap(), None);
        standalone
            .settle_inbox("wrap-1", "m", "sent")
            .await
            .unwrap();
        standalone.reset_session_inbox("wrap-1").await.unwrap();
    }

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
            "GET /v1/sessions/wrap-1/inbox?readiness=idle_prompt&supports_btw=true&peer_batch=true&peer_backlog=true&merge_summary=true HTTP/1.1"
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
