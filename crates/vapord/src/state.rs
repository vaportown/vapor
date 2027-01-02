// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Shared daemon state, atomic JSON persistence, lease reaper, and reset-hook dispatch.

mod agy_profiles;
pub(crate) mod archive;
mod browser_needs;
#[cfg(test)]
mod codex_reset_tests;
mod lease_origins;
pub(crate) use lease_origins::LocalLeases;
mod readings;
mod reset_checks;
pub(crate) mod rex_panes;
mod rex_recovery;
mod rotation_probe;
#[cfg(test)]
mod slot_owner;
#[cfg(test)]
mod summary_capacity_tests;
#[cfg(test)]
mod trail_lease_tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::{Mutex, RwLock, broadcast};
use vapor_core::dispatch::panel;
use vapor_core::naming::title_from_intent;
use vapor_core::{
    NameSignals, PoolLedger, RemoveAccountError, Renewal, RoutingPolicy, builtin_session_name,
};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest,
    AttachTaskRequest, ClaimResetResponse, ClaimResetStatus, FocusTaskResponse, HandoffReceipt,
    HostId, ImportAccountsResponse, Lease, LeaseToken, PoolEvent, PoolSnapshot, ProjectInfo,
    ProviderKind, TaskOrigin, TaskRecord, TaskState,
};
use vapor_store::locks::{Mutex as StdMutex, RwLock as StdRwLock};

use crate::rex_client::{CliRexClient, RexClient, block_missing_error};
use crate::tasks::TaskStore;
use vapor_providers::session_options::Choices;
use vapor_store::VaporStore;
use vapor_store::landings::{LandingReaders, LandingRow};

use crate::spawn_background;
pub(crate) use browser_needs::Raised;

pub use crate::tasks::{CLOSED_FROM_VAPOR, CLOSED_IN_REX};

/// Why a session could not be closed or stopped.
#[derive(Debug)]
pub enum TaskControlError {
    /// The session is in a state that does not allow it (closing while it works).
    Conflict(String),
    /// Rex refused or could not be reached.
    Rex(String),
    Store(io::Error),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    Pane,
    Archive,
    Detail,
}

/// Lives inside the blocking Rex worker even if the HTTP caller disconnects.
pub(crate) struct PaneControl {
    store: Arc<StdRwLock<TaskStore>>,
    block: Option<String>,
    archive_task: Option<String>,
}

impl Drop for PaneControl {
    fn drop(&mut self) {
        if let Ok(mut store) = self.store.write() {
            if let Some(block) = &self.block {
                store.controlling_panes.remove(block);
            }
            if let Some(task) = &self.archive_task {
                store.archiving_sessions.remove(task);
            }
        }
    }
}

fn changed_pane() -> TaskControlError {
    TaskControlError::Conflict(
        "this session or its Rex pane changed: look again before controlling it".into(),
    )
}

/// A process may have started this long after the task was last heard from and still be
/// the task's own (clock steps, coarse `ps` timing).
const PID_REUSE_SLACK_SECS: u64 = 120;

/// Whether a session last heard from at `updated_at` went down with the machine: it
/// started again (at `booted_at`) since. Its pane is then gone because Rex restarted,
/// not because a person closed it, so the session was lost, not closed.
fn lost_in_restart(updated_at: u64, booted_at: Option<u64>) -> bool {
    booted_at.is_some_and(|booted| updated_at < booted)
}

/// Whether a process that has run for `age_secs` started after a task was last heard from,
/// which means it is not the wrapper that registered the task: that one was already
/// running when it last reported.
pub(crate) fn started_after_task(age_secs: u64, task_updated_at_secs: u64, now_secs: u64) -> bool {
    let started_at = now_secs.saturating_sub(age_secs);
    started_at > task_updated_at_secs.saturating_add(PID_REUSE_SLACK_SECS)
}

const EVENT_CHANNEL_CAPACITY: usize = 256;
const CODEX_CLAIM_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SCANNED_PROJECTS: usize = 200;
/// How long `POST /v1/probe` waits for the usage pass before it answers with what the pool
/// holds. Shorter than the 45 seconds the apps give the request, so a slow pass is an
/// answer and not a timeout; the pass goes on, and its readings reach clients as events.
pub(crate) const PROBE_REPLY_WAIT: Duration = Duration::from_secs(25);
const MAX_LISTED_PROJECTS: usize = 25;
#[cfg(test)]
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn default_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolves the local machine hostname for multi-host identification.
pub fn local_hostname() -> String {
    vapor_providers::host_identity::local_hostname()
}

/// In-memory test/embedded fallback. The executable overrides this with its
/// persisted random installation ID before exposing any host routes or relay.
fn local_host_id() -> HostId {
    HostId(local_hostname())
}

pub(crate) enum LoginEdit {
    Save {
        allocate: bool,
        relabel: bool,
        claude: Option<vapor_proto::ClaudeAdd>,
    },
    Details,
}

/// Error returned by [`DaemonState::remove_account`].
#[derive(Debug)]
pub enum RemoveAccountStateError {
    Ledger(RemoveAccountError),
    Io(io::Error),
}

/// Error returned by [`DaemonState::dispatch_task`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    BadRequest(String),
    Failed(String),
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(msg) | Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for DispatchError {}

/// Why [`DaemonState::focus_task`] did not show a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusError {
    Changed,
    /// A later request, for another session, arrived before this one's turn. Rex shows
    /// that session, and showing this one after it would undo the later choice.
    Superseded,
    Failed(String),
}

impl std::fmt::Display for FocusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed => f.write_str("The session changed. Select it again."),
            Self::Superseded => {
                f.write_str("A later request to open another session in Rex replaced this one.")
            }
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FocusError {}

enum FocusSelection {
    Session,
    Pane,
}

impl FocusSelection {
    fn execute(
        &self,
        owner: &DaemonState,
        task: &TaskRecord,
    ) -> Result<FocusTaskResponse, FocusError> {
        let rex = &owner.inner.rex_client;
        match self {
            Self::Session => rex
                .focus_block(
                    &task.rex_session,
                    task.rex_window.as_deref(),
                    task.rex_block.as_deref(),
                )
                .map_err(FocusError::Failed),
            Self::Pane => {
                let block = task.rex_block.as_deref().ok_or(FocusError::Changed)?;
                rex.focus_exact_block(block).map_err(FocusError::Failed)
            }
        }
    }
}

/// A local mission worker can identify its task before it has a lease
/// and therefore before the normal wrapper registration exists.
pub(crate) enum LeaseSource<'a> {
    Ordinary { local: bool },
    Extra(&'a str),
}

/// Thread-safe, cheaply cloneable coordinator state shared across HTTP/WS handlers and background tasks.
#[derive(Clone)]
pub struct DaemonState {
    inner: Arc<DaemonStateInner>,
}

struct RuntimeNotes {
    /// Wakes the feed of every open screen.
    home: crate::home::Signal,
    home_kept: crate::home::sessions::Kept,
    usage: crate::home::usage::Notes,
    chapter_reads: crate::prompt_history::chapter_reads::ChapterReads,
    summary_checks: crate::prompt_history::automatic::check::Checks,
    account_import_lock: Mutex<()>,
    conversation_resume_lock: Mutex<()>,
    limit_persist_pending: std::sync::atomic::AtomicBool,
    applying_reports: tokio::sync::Mutex<()>,
    native_codex_displays: RwLock<Vec<vapor_providers::native_codex_display::NativeCodexDisplay>>,
    native_login: RwLock<crate::agy_login::LoginCache>,
    local_logins: RwLock<crate::signins::Logins>,
    /// Each local Claude harness's sign-in expiry, and its renewals.
    claude_logins: crate::claude_login::LoginNotes,
    network: crate::presence::Network,
    resets: crate::resets::Notes,
    trouble: crate::probe::Trouble,
    usage_payers: crate::probe::Payers,
    /// Host-exclusive login slot switch state (e.g., Antigravity).
    slot_switches: crate::slot_switch::SlotSwitchNotes,
    local_leases: LocalLeases,
    trail_leases: RwLock<HashMap<LeaseToken, (String, String)>>,
    trail_bindings: RwLock<HashMap<AccountId, crate::trail::Binding>>,
    missions: crate::missions::Memory,
    mission_wake: tokio::sync::Notify,
    used: crate::home::used::Board,
    database: StdMutex<Option<VaporStore>>,
    #[cfg(test)]
    connections_only: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    skip_auto_name: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    before_persist_write: StdMutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    panes: rex_panes::Presentation,
    /// When Vapor may next claim for each account by itself.
    auto_claims: Mutex<BTreeMap<AccountId, u64>>,
    reset_checks: Arc<reset_checks::Checks>,
    event_log: crate::events_v2::EventLogNotes,
    tokens: crate::tokens::TokenNotes,
    wrappers: crate::connections::Wrappers,
    notifications: crate::notifications_v2::NotificationNotes,
    browser: browser_needs::BrowserNeeds,
    /// Held while one wrapper report is checked and applied.
    reports: StdMutex<()>,
    /// Orders approval reports and inferred closures through publication.
    /// History reads and unrelated session changes do not take this lock.
    approval_order: StdMutex<()>,
    /// The approval requests wrappers reported, for timelines.
    approvals: crate::approvals::ApprovalHistory,
    approval_controls: crate::session_approval::Sessions,
    /// Persistent warm mid-tier standby judge shared by native PreToolUse / PermissionRequest hooks.
    hook_judge_standby: StdMutex<vapor_providers::judge::JudgeStandby>,
    /// The forge landings read and the supervisor's wake.
    landing: crate::landing::LandingNotes,
    /// The session monitors poller and supervisor wake.
    monitors: crate::monitors::MonitorNotes,
    /// The usage pass `POST /v1/probe` starts or joins.
    usage_pass: crate::shared_pass::SharedPass,
    /// Held while one session is shown in Rex, with the last one shown.
    focus_turn: Mutex<Option<RecentFocus>>,
    /// Counts the requests to show a session in Rex.
    focus_requests: AtomicU64,
}

/// The session Rex was last asked to show, and what it answered.
struct RecentFocus {
    task: String,
    at: tokio::time::Instant,
    response: FocusTaskResponse,
}

impl Default for RuntimeNotes {
    fn default() -> Self {
        Self {
            home: crate::home::Signal::default(),
            home_kept: crate::home::sessions::Kept::default(),
            usage: crate::home::usage::Notes::default(),
            native_login: RwLock::default(),
            local_logins: RwLock::default(),
            claude_logins: crate::claude_login::LoginNotes::default(),
            network: crate::presence::Network::default(),
            resets: crate::resets::Notes::default(),
            trouble: crate::probe::Trouble::default(),
            usage_payers: crate::probe::Payers::default(),
            slot_switches: crate::slot_switch::SlotSwitchNotes::default(),
            native_codex_displays: RwLock::default(),
            account_import_lock: Mutex::default(),
            conversation_resume_lock: Mutex::default(),
            chapter_reads: Default::default(),
            summary_checks: Default::default(),
            limit_persist_pending: std::sync::atomic::AtomicBool::new(false),
            applying_reports: tokio::sync::Mutex::new(()),
            local_leases: LocalLeases::default(),
            trail_leases: RwLock::default(),
            trail_bindings: RwLock::default(),
            database: StdMutex::default(),
            missions: crate::missions::Memory::default(),
            mission_wake: tokio::sync::Notify::new(),
            used: crate::home::used::Board::default(),
            #[cfg(test)]
            connections_only: false.into(),
            #[cfg(test)]
            skip_auto_name: false.into(),
            #[cfg(test)]
            before_persist_write: StdMutex::new(None),
            panes: Default::default(),
            auto_claims: Mutex::default(),
            reset_checks: Arc::default(),
            event_log: crate::events_v2::EventLogNotes::default(),
            tokens: crate::tokens::TokenNotes::default(),
            wrappers: crate::connections::Wrappers::default(),
            notifications: crate::notifications_v2::NotificationNotes::default(),
            browser: browser_needs::BrowserNeeds::default(),
            reports: StdMutex::default(),
            approval_order: StdMutex::default(),
            approvals: crate::approvals::ApprovalHistory::default(),
            approval_controls: crate::session_approval::Sessions::default(),
            hook_judge_standby: StdMutex::new(vapor_providers::judge::JudgeStandby::default()),
            landing: crate::landing::LandingNotes::default(),
            monitors: crate::monitors::MonitorNotes::default(),
            usage_pass: crate::shared_pass::SharedPass::default(),
            focus_turn: Mutex::default(),
            focus_requests: AtomicU64::new(0),
        }
    }
}

/// The title a session starts with: the start of its prompt, or its folder when it has no
/// prompt or was started by hand.
pub(crate) fn base_title(task: &TaskRecord) -> String {
    let words = match task.origin {
        TaskOrigin::Dispatch => title_from_intent(&vapor_search::history::scrub(&task.prompt)),
        TaskOrigin::Terminal => None,
    };
    let folder = || Path::new(task.cwd.trim_end_matches('/')).file_name();
    let folder = || folder().map(|name| name.to_string_lossy().into_owned());
    let title = words.or_else(folder);
    title.unwrap_or_else(|| task.cwd.clone())
}

/// The words that a title was made from, and the conversation they are in.
#[derive(Clone, Copy)]
pub(crate) enum TitleFrom<'a> {
    /// The revision of the turn that opened the chapter stays put as the chapter grows.
    Chapter { source: &'a str, first: u64 },
    /// The first request of a session that a person started.
    Request(&'a str),
    /// A client may supply a title before its conversation is known.
    Client(Option<&'a str>),
}

pub(crate) fn named_by_chapter(task: &TaskRecord, source: &str, first: u64) -> bool {
    task.facets
        .get(DaemonState::CHAPTER_TITLE)
        .is_some_and(|saved| saved["source"] == source && saved["first"] == first)
}

/// The conversation whose first request gave the session the title that it has.
fn named_by_request(task: &TaskRecord) -> Option<&str> {
    let saved = task.facets.get(DaemonState::CHAPTER_TITLE)?;
    let source = saved["source"].as_str();
    source.filter(|_| saved["request"] == task.title.as_str())
}

/// A client may improve the provisional title until a chapter names the session.
fn first_name(task: &TaskRecord, terminal_title: Option<&str>) -> Option<String> {
    if task.facets.contains_key(rex_panes::NAMED)
        || vapor_proto::missions::mission_of(task).is_some()
        || (task.facets.contains_key(DaemonState::CHAPTER_TITLE)
            && named_by_request(task).is_none())
    {
        return None;
    }
    // Dispatch already named the session. Activity reports can arrive many times
    // per second, and the prompt can be much longer than its title.
    if terminal_title.is_none()
        && (task.prompt.is_empty()
            || (task.origin == TaskOrigin::Dispatch && !task.title.trim().is_empty()))
    {
        return None;
    }
    let named = !task.title.trim().is_empty() && task.title != base_title(task);
    if named && named_by_request(task).is_none() {
        return None;
    }
    // A hand-started OpenCode session sends the shortened request through the
    // title event. It has no transcript fallback if that request ends in an ellipsis.
    let (terminal_title, prompt) = match terminal_title {
        Some(draft)
            if task.origin == TaskOrigin::Terminal
                && crate::home::sessions::client(task) == vapor_proto::home::Client::OpenCode =>
        {
            (None, draft)
        }
        _ => (terminal_title, task.prompt.as_str()),
    };
    builtin_session_name(&NameSignals {
        terminal_title: terminal_title.map(str::to_owned),
        // Rex shows the title, and a prompt may begin with a key or a password.
        prompt: vapor_search::history::scrub(prompt),
        cwd: task.cwd.clone(),
        ..NameSignals::default()
    })
    .filter(|title| *title != task.title)
}

/// This report repeated or regressed an identified approval. The reporter may stop
/// retrying it without appending a log row or changing the accepted decision.
#[derive(Debug)]
pub(crate) struct ApprovalReplay;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeterUpdate {
    Enrollment,
    Readiness,
    Probe,
    Rotation,
    Reset,
}

struct DaemonStateInner {
    /// A waiter can reuse the pass that held this lock. None covers
    /// the whole pool, Some covers only the named rotation candidates.
    probe_lock: Arc<Mutex<Option<rotation_probe::Candidates>>>,
    policy: RoutingPolicy,
    persist_lock: Arc<Mutex<()>>,
    runtime: Arc<RuntimeNotes>,
    reset_hook: Option<String>,
    home_dir: Option<PathBuf>,
    tasks: Arc<StdRwLock<TaskStore>>,
    tasks_path: Option<PathBuf>,
    tasks_persist_lock: Arc<Mutex<()>>,
    ledger: Arc<RwLock<PoolLedger>>,
    rex_client: Arc<dyn RexClient>,
    host_id: HostId,
    events: broadcast::Sender<PoolEvent>,
    state_path: Option<PathBuf>,
}

/// The wrapper also reports expired sign-ins and provider holds as LimitHit.
pub(crate) fn is_usage_limit(provider: ProviderKind, reason: &str) -> bool {
    !expired_sign_in(provider, reason)
        && !vapor_providers::interrupted::provider_hold(provider, reason)
}

fn expired_sign_in(provider: ProviderKind, reason: &str) -> bool {
    use vapor_providers::interrupted::{
        ANTIGRAVITY_SIGN_IN_EXPIRED, CLAUDE_SIGN_IN_EXPIRED, CODEX_SIGN_IN_EXPIRED,
    };
    matches!(
        (provider, reason),
        (ProviderKind::Claude, CLAUDE_SIGN_IN_EXPIRED)
            | (ProviderKind::Codex, CODEX_SIGN_IN_EXPIRED)
            | (ProviderKind::Antigravity, ANTIGRAVITY_SIGN_IN_EXPIRED)
    )
}

/// Whether `id` is the conversation that `task` runs, or ran last.
pub(crate) fn runs_conversation(task: &TaskRecord, id: &str) -> bool {
    let known = task.facets.get(vapor_proto::NATIVE_SESSION_FACET);
    known.is_some_and(|known| known["id"] == id)
}

/// The local launcher checks this digest before spending the subscription.
/// Exclude it from remote snapshots and events. [usage.actions]
fn with_local_identity(account: &mut AccountRecord, keep: impl FnOnce(&mut AccountRecord)) {
    let key = vapor_providers::grok::binding(account).map(str::to_owned);
    keep(account);
    if let Some(key) = key {
        vapor_providers::grok::bind(account, &key);
    }
}

/// Besides its own fields, a login shows which one has a client's only slot, whether it shares
/// the person's files and sessions, and which models it refused.
fn only_shown(account: &mut AccountRecord) {
    let own = [
        vapor_proto::EXCLUSIVE_SLOT_FACET,
        vapor_proto::SHARING,
        vapor_proto::AGY_PROFILE,
        vapor_proto::AGY_DEFAULT,
    ];
    let shown = [&own[..], &vapor_providers::model_cache::REFUSALS].concat();
    account
        .facets
        .retain(|name, _| shown.contains(&name.as_str()));
}

fn derive_tasks_path(state_path: Option<&Path>) -> Option<PathBuf> {
    state_path.map(|p| p.with_file_name("tasks.json"))
}

impl DaemonState {
    /// Creates a new in-memory `DaemonState` with an empty `PoolLedger`.
    pub fn new(
        policy: RoutingPolicy,
        state_path: Option<PathBuf>,
        reset_hook: Option<String>,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let tasks_path = derive_tasks_path(state_path.as_deref());
        Self {
            inner: Arc::new(DaemonStateInner {
                runtime: Arc::default(),
                ledger: Arc::new(RwLock::new(PoolLedger::new())),
                tasks: Arc::new(StdRwLock::new(TaskStore::new())),
                policy,
                events,
                state_path,
                tasks_path,
                reset_hook,
                rex_client: Arc::new(CliRexClient::new()),
                home_dir: None,
                host_id: local_host_id(),
                persist_lock: Arc::new(Mutex::new(())),
                tasks_persist_lock: Arc::new(Mutex::new(())),
                probe_lock: Arc::default(),
            }),
        }
    }

    /// Whether the person has answered `request` of the wrapper session `session` since a hook
    /// asked for a review at `asked_at`.
    pub(crate) fn person_answered(&self, session: &str, request: &str, asked_at: u64) -> bool {
        let (approvals, home) = (&self.inner.runtime.approvals, self.effective_home_dir());
        approvals.answered(session, request, asked_at, &home)
    }

    /// The approval requests reported for the session with record or wrapper id `id`,
    /// oldest first. `None` when no such session is known.
    pub fn session_approvals(&self, id: &str) -> Option<Vec<vapor_proto::ApprovalRecord>> {
        let wrapper = match self.get_task(id) {
            Some(task) => task.session_id.map(|s| s.0),
            None => Some(id.to_owned()),
        };
        let list = wrapper
            .map(|w| self.inner.runtime.approvals.for_session(&w))
            .unwrap_or_default();
        if list.is_empty() && self.get_task(id).is_none() {
            return None;
        }
        Some(list)
    }

    /// A mission that waits for usage looks again.
    fn mission_accounts_changed(&self) {
        self.mission_wake().notify_one();
    }

    pub(crate) fn mission_memory(&self) -> &crate::missions::Memory {
        &self.inner.runtime.missions
    }

    /// What each mission used, as it was counted last.
    pub(crate) fn used(&self) -> &crate::home::used::Board {
        &self.inner.runtime.used
    }

    pub(crate) fn mission_wake(&self) -> &tokio::sync::Notify {
        &self.inner.runtime.mission_wake
    }

    pub(crate) fn database_path(&self) -> Option<PathBuf> {
        let legacy = self.inner.tasks_path.as_ref()?;
        let home = default_home_dir();
        if *legacy == home.join(".config/vapor/tasks.json") {
            Some(vapor_store::default_vapor_db_path(&home))
        } else {
            Some(legacy.with_file_name("vapor.db"))
        }
    }

    /// Returns the already-opened local store without initializing a new database.
    pub(crate) fn vapor_store_if_open(&self) -> Option<VaporStore> {
        self.inner
            .runtime
            .database
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    pub fn vapor_store(&self) -> io::Result<VaporStore> {
        let mut slot = self
            .inner
            .runtime
            .database
            .lock()
            .map_err(|_| io::Error::other("database lock poisoned"))?;
        if let Some(db) = slot.as_ref() {
            return Ok(db.clone());
        }
        let db = match &self.inner.tasks_path {
            None => VaporStore::open_in_memory(&self.inner.host_id.0),
            Some(legacy) => {
                let path = self
                    .database_path()
                    .ok_or_else(|| io::Error::other("missing database path"))?;
                #[cfg(test)]
                assert!(
                    path != vapor_store::default_vapor_db_path(&default_home_dir()),
                    "Use a temporary pool or DaemonState::new for an in-memory test"
                );
                VaporStore::open(&path, &self.inner.host_id.0).and_then(|db| {
                    db.import_legacy_tasks_json_once(legacy)?;
                    Ok(db)
                })
            }
        }
        .map_err(io::Error::other)?;
        crate::home::missions::move_old(self, &db);
        *slot = Some(db.clone());
        Ok(db)
    }

    /// This daemon after a restart: the same database, and nothing in memory.
    #[cfg(test)]
    pub(crate) fn restarted(&self) -> Self {
        let next = Self::new(RoutingPolicy::default(), None, None);
        *next.inner.runtime.database.lock().unwrap() = Some(self.vapor_store().unwrap());
        next
    }

    /// Reads the session table from the database, as a daemon does when it starts.
    #[cfg(test)]
    pub(crate) fn reload_tasks(&self) {
        let db = self.vapor_store().unwrap();
        *self.inner.tasks.write().unwrap() = TaskStore::from_database(&db).unwrap();
    }

    /// Loads persisted account state from `state_path` if present, or starts with an empty ledger.
    pub fn load_or_new(
        policy: RoutingPolicy,
        state_path: Option<PathBuf>,
        reset_hook: Option<String>,
    ) -> io::Result<Self> {
        Self::load_for_host(policy, state_path, reset_hook, local_host_id())
    }

    pub fn load_for_host(
        policy: RoutingPolicy,
        state_path: Option<PathBuf>,
        reset_hook: Option<String>,
        host_id: HostId,
    ) -> io::Result<Self> {
        let mut ledger = PoolLedger::new();
        let local_leases = LocalLeases::default();
        let usage = crate::home::usage::Notes::default();
        let usage_payers = crate::probe::Payers::default();
        if let Some(ref path) = state_path {
            match load_snapshot(path) {
                Ok(snapshot) => {
                    usage.keep_same_client(saved_same_client(path));
                    local_leases.restore(&snapshot, &host_id);
                    usage_payers.restore(&snapshot);
                    usage.plans.restore(&snapshot);
                    if let Some(raw) = snapshot.metadata.get("lease_token_watermark") {
                        let watermark = raw.parse::<u64>().map_err(|_| invalid_pool(path))?;
                        ledger.restore_token_watermark(watermark);
                    }
                    let now = Self::now_secs();
                    for mut account in snapshot.accounts {
                        if let Some(mut meta) =
                            vapor_proto::ExclusiveSlotMeta::from_record(&account)
                            && meta.state == vapor_proto::ExclusiveSlotState::Switching
                        {
                            meta.state = vapor_proto::ExclusiveSlotState::Parked;
                            meta.apply_to_record(&mut account);
                        }
                        let account_id = account.id.clone();
                        ledger.upsert_account(account);
                        ledger.sync_meter_readiness(&account_id, now);
                    }
                    ledger.restore_leases(snapshot.leases, now);
                    let retired_ids: Vec<_> = ledger
                        .accounts()
                        .filter(|account| {
                            vapor_providers::onboarding::is_retired_managed_codex(account)
                        })
                        .map(|account| account.id.clone())
                        .collect();
                    for id in retired_ids {
                        if ledger.remove_account(&id, false).is_err() {
                            ledger.set_account_readiness(&id, AccountReadiness::SignedOut);
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }

        let tasks_path = derive_tasks_path(state_path.as_deref())
            .or_else(|| Some(default_home_dir().join(".config/vapor/tasks.json")));
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let state = Self {
            inner: Arc::new(DaemonStateInner {
                runtime: Arc::new(RuntimeNotes {
                    local_leases,
                    usage,
                    usage_payers,
                    ..RuntimeNotes::default()
                }),
                ledger: Arc::new(RwLock::new(ledger)),
                tasks: Arc::new(StdRwLock::new(TaskStore::new())),
                policy,
                events,
                state_path,
                tasks_path,
                reset_hook,
                rex_client: Arc::new(CliRexClient::new()),
                home_dir: None,
                host_id,
                persist_lock: Arc::new(Mutex::new(())),
                tasks_persist_lock: Arc::new(Mutex::new(())),
                probe_lock: Arc::default(),
            }),
        };
        if state.inner.tasks_path.is_some() {
            let db = state.vapor_store()?;
            *state
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store poisoned"))? =
                TaskStore::from_database(&db)?;
        }
        crate::settings::restore_client_limit(&state);
        Ok(state)
    }

    /// Replaces the active `RexClient` implementation (e.g., injecting a mock in tests).
    pub fn with_rex_client(self, rex_client: Arc<dyn RexClient>) -> Self {
        Self {
            inner: Arc::new(DaemonStateInner {
                runtime: Arc::clone(&self.inner.runtime),
                ledger: Arc::clone(&self.inner.ledger),
                tasks: Arc::clone(&self.inner.tasks),
                policy: self.inner.policy.clone(),
                events: self.inner.events.clone(),
                state_path: self.inner.state_path.clone(),
                tasks_path: self.inner.tasks_path.clone(),
                reset_hook: self.inner.reset_hook.clone(),
                rex_client,
                home_dir: self.inner.home_dir.clone(),
                host_id: self.inner.host_id.clone(),
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        }
    }

    /// Overrides the home directory used for local account discovery and probing (useful in tests).
    pub fn with_home_dir(self, home_dir: PathBuf) -> Self {
        let state = Self {
            inner: Arc::new(DaemonStateInner {
                runtime: Arc::clone(&self.inner.runtime),
                ledger: Arc::clone(&self.inner.ledger),
                tasks: Arc::clone(&self.inner.tasks),
                policy: self.inner.policy.clone(),
                events: self.inner.events.clone(),
                state_path: self.inner.state_path.clone(),
                tasks_path: self.inner.tasks_path.clone(),
                reset_hook: self.inner.reset_hook.clone(),
                rex_client: Arc::clone(&self.inner.rex_client),
                home_dir: Some(home_dir),
                host_id: self.inner.host_id.clone(),
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        };
        crate::settings::restore_client_limit(&state);
        state
    }

    /// Overrides the local `HostId` stamped onto discovered projects and dispatched tasks.
    pub fn with_host_id(self, host_id: HostId) -> Self {
        Self {
            inner: Arc::new(DaemonStateInner {
                runtime: Arc::clone(&self.inner.runtime),
                ledger: Arc::clone(&self.inner.ledger),
                tasks: Arc::clone(&self.inner.tasks),
                policy: self.inner.policy.clone(),
                events: self.inner.events.clone(),
                state_path: self.inner.state_path.clone(),
                tasks_path: self.inner.tasks_path.clone(),
                reset_hook: self.inner.reset_hook.clone(),
                rex_client: Arc::clone(&self.inner.rex_client),
                home_dir: self.inner.home_dir.clone(),
                host_id,
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        }
    }

    /// Returns this daemon's local `HostId`.
    pub fn host_id(&self) -> &HostId {
        &self.inner.host_id
    }

    pub(crate) fn effective_home_dir(&self) -> PathBuf {
        self.inner.home_dir.clone().unwrap_or_else(default_home_dir)
    }

    /// Where the clients keep the person's instructions and settings. A test that made up no
    /// home has none, so it can't touch the files of whoever runs it.
    pub(crate) fn clients_home(&self) -> Option<PathBuf> {
        match &self.inner.home_dir {
            None if cfg!(test) => None,
            _ => Some(self.effective_home_dir()),
        }
    }

    /// Recheck the machine policy for each new subscription action. No per-user
    /// default can turn a lease or a background job into a connection launch.
    pub(crate) fn allow_subscriptions(&self) -> Result<(), String> {
        #[cfg(test)]
        if self.inner.runtime.connections_only.load(Ordering::Relaxed) {
            return Err("This computer requires a connection.".into());
        }
        vapor_providers::connections::allow_subscriptions()
    }

    pub(crate) fn subscription_access(&self) -> io::Result<()> {
        self.allow_subscriptions()
            .map_err(|why| io::Error::new(io::ErrorKind::PermissionDenied, why))
    }

    /// On the screen and in a folder, consult the same catalog as the client.
    pub(crate) fn connection_catalog(
        &self,
    ) -> Result<Option<vapor_providers::connections::Catalog>, String> {
        let Some(home) = self.clients_home() else {
            self.allow_subscriptions()?;
            return Ok(None);
        };
        let catalog = vapor_providers::connections::read(&home)?;
        #[cfg(test)]
        let catalog = {
            let mut catalog = catalog;
            if self.inner.runtime.connections_only.load(Ordering::Relaxed) {
                catalog.policy.managed = true;
                catalog.policy.connections_only = true;
            }
            catalog
        };
        Ok(Some(catalog))
    }

    #[cfg(test)]
    pub(crate) fn connections_only_for_test(&self, on: bool) {
        self.inner
            .runtime
            .connections_only
            .store(on, Ordering::Relaxed);
    }

    /// Current Unix timestamp in seconds.
    pub fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    /// Returns the underlying ledger lock.
    pub fn ledger(&self) -> &Arc<RwLock<PoolLedger>> {
        &self.inner.ledger
    }

    /// Returns the active routing policy.
    pub fn policy(&self) -> &RoutingPolicy {
        &self.inner.policy
    }

    /// Returns the broadcast sender for `PoolEvent` push notifications.
    pub fn event_tx(&self) -> &broadcast::Sender<PoolEvent> {
        &self.inner.events
    }

    /// Subscribes to live `PoolEvent` broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<PoolEvent> {
        self.inner.events.subscribe()
    }

    /// The event log's in-memory notes: the latest position and the local token.
    pub(crate) fn event_log(&self) -> &crate::events_v2::EventLogNotes {
        &self.inner.runtime.event_log
    }

    pub(crate) fn summary_checks(&self) -> &crate::prompt_history::automatic::check::Checks {
        &self.inner.runtime.summary_checks
    }

    pub(crate) fn chapter_reads(&self) -> &crate::prompt_history::chapter_reads::ChapterReads {
        &self.inner.runtime.chapter_reads
    }

    /// The landing supervisor's in-memory notes.
    pub(crate) fn landing_notes(&self) -> &crate::landing::LandingNotes {
        &self.inner.runtime.landing
    }

    /// The session monitor supervisor's in-memory notes.
    pub(crate) fn monitor_notes(&self) -> &crate::monitors::MonitorNotes {
        &self.inner.runtime.monitors
    }

    /// A recovered session can have a new wrapper on the same record. Capture
    /// the wrapper that owns each notice before publishing it. Lock tasks
    /// before the store, in the same order as session recovery.
    pub(crate) fn landing_with_readers(
        &self,
        db: &VaporStore,
        id: &str,
    ) -> Result<Option<(LandingRow, LandingReaders)>, String> {
        let tasks = self
            .inner
            .tasks
            .read()
            .map_err(|_| "task store lock poisoned")?;
        db.landing_with_readers(id, |record| {
            Some(tasks.by_id(record)?.session_id.as_ref()?.0.as_str())
        })
    }

    /// Sets one facet of a session record and publishes the change. Returns whether
    /// the record changed; an unknown record and an equal value change nothing.
    pub(crate) fn set_task_facet(&self, id: &str, name: &str, value: serde_json::Value) -> bool {
        let changed = {
            let Ok(mut tasks) = self.inner.tasks.write() else {
                return false;
            };
            let Some(mut current) = tasks.get(id) else {
                return false;
            };
            if current.facets.get(name) == Some(&value) {
                return false;
            }
            current.facets.insert(name.to_owned(), value);
            tasks.upsert(current.clone());
            current
        };
        self.publish_if_present(changed);
        true
    }

    /// The wrapper and session tokens this daemon issued.
    pub(crate) fn tokens(&self) -> &crate::tokens::TokenNotes {
        &self.inner.runtime.tokens
    }

    /// The wrappers that registered a session here.
    pub(crate) fn wrappers(&self) -> &crate::connections::Wrappers {
        &self.inner.runtime.wrappers
    }

    /// Each local Claude harness's sign-in expiry, and its renewals.
    pub(crate) fn claude_logins(&self) -> &crate::claude_login::LoginNotes {
        &self.inner.runtime.claude_logins
    }

    pub(crate) fn network(&self) -> &crate::presence::Network {
        &self.inner.runtime.network
    }

    pub(crate) fn resets(&self) -> &crate::resets::Notes {
        &self.inner.runtime.resets
    }

    /// Where the daemon keeps its private files.
    pub(crate) fn state_dir(&self) -> PathBuf {
        let dir = self.inner.state_path.as_deref().and_then(Path::parent);
        dir.filter(|dir| !dir.as_os_str().is_empty()).map_or_else(
            || default_home_dir().join(".config/vapor"),
            Path::to_path_buf,
        )
    }

    /// Host-exclusive login slot switch state (e.g., Antigravity).
    pub(crate) fn slot_switches(&self) -> &crate::slot_switch::SlotSwitchNotes {
        &self.inner.runtime.slot_switches
    }

    /// What the notification records remember of each session's reported need.
    pub(crate) fn notifications(&self) -> &crate::notifications_v2::NotificationNotes {
        &self.inner.runtime.notifications
    }

    /// The lock one wrapper report holds while it is checked and applied.
    pub(crate) fn report_lock(&self) -> vapor_store::locks::MutexGuard<'_, ()> {
        self.inner
            .runtime
            .reports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn home_signal(&self) -> &crate::home::Signal {
        &self.inner.runtime.home
    }

    pub(crate) fn home_kept(&self) -> &crate::home::sessions::Kept {
        &self.inner.runtime.home_kept
    }

    pub(crate) fn usage_notes(&self) -> &crate::home::usage::Notes {
        &self.inner.runtime.usage
    }

    pub(crate) fn usage_payers(&self) -> &crate::probe::Payers {
        &self.inner.runtime.usage_payers
    }

    pub(crate) fn usage_trouble(&self) -> &crate::probe::Trouble {
        &self.inner.runtime.trouble
    }

    /// Broadcasts `event` on the live event channel, updates any linked task record,
    /// and wakes every open screen.
    pub fn emit_event(&self, event: PoolEvent) {
        self.emit_event_as(event, vapor_events::Origin::INTERNAL);
    }

    /// [`Self::emit_event`] for an event that arrived by `origin`. The log records it
    /// with that origin's trust mark, and the session record change it causes directly
    /// keeps the mark. Work the daemon schedules later (naming, Mission wakes) does not.
    pub fn emit_event_as(&self, event: PoolEvent, origin: vapor_events::Origin) {
        let _ = self.emit_event_with(event, origin, None);
    }

    /// [`Self::emit_event`] for a lifecycle report from Vapor's own wrapper, which
    /// arrived with a wrapper token or the person's local token. Its log event is
    /// `internal` and carries `id`, so the log records it at most once however often
    /// the wrapper repeats it.
    pub(crate) fn emit_report(
        &self,
        event: PoolEvent,
        id: &str,
    ) -> Result<(Option<u64>, Option<String>), ApprovalReplay> {
        self.emit_event_with(event, vapor_events::Origin::INTERNAL, Some(id))
    }

    /// Records the log event of a report already applied to the session table and
    /// broadcast, whose append the store did not take, under the session record it was
    /// filed under then. Changes nothing else. Returns its position when recorded.
    pub(crate) fn record_report(
        &self,
        event: &PoolEvent,
        record: Option<&str>,
        id: &str,
    ) -> Option<u64> {
        let deadline = self.event_log().deadline();
        crate::events_v2::record_with(
            self,
            event,
            vapor_events::Origin::INTERNAL,
            record,
            Some(id),
            &deadline,
        )
    }

    /// [`Self::emit_event_as`], giving the event the broadcast stands for the
    /// producer id `id` when there is one. Returns the event's position in the log,
    /// when the log took it, and the session record it was filed under.
    fn emit_event_with(
        &self,
        event: PoolEvent,
        origin: vapor_events::Origin,
        id: Option<&str>,
    ) -> Result<(Option<u64>, Option<String>), ApprovalReplay> {
        crate::telemetry::note_pool_event(&event);
        match &event {
            PoolEvent::SessionStarted {
                account_id,
                provider,
                ..
            } => {
                self.record_internal_health_event(
                    account_id,
                    *provider,
                    vapor_proto::HarnessHealthEventKind::Attempt,
                    1,
                );
            }
            PoolEvent::LimitHit {
                account_id,
                provider,
                reason,
                ..
            } if is_usage_limit(*provider, reason) => {
                self.record_internal_health_event(
                    account_id,
                    *provider,
                    vapor_proto::HarnessHealthEventKind::EarlyRateLimit,
                    1,
                );
            }
            _ => {}
        }
        let updated_task = if matches!(
            event,
            PoolEvent::LeaseAcquired(_)
                | PoolEvent::SessionStarted { .. }
                | PoolEvent::LimitHit { .. }
                | PoolEvent::HandoffCommitted(_)
                | PoolEvent::SessionEnded { .. }
                | PoolEvent::SessionStatus { .. }
        ) {
            #[cfg(test)]
            self.event_log().note_wait("tasks");
            self.inner.tasks.write().ok().and_then(|mut store| {
                // Invalidate the old prompt even when the list displays
                // NeedsYou without a reason as an unchanged idle task.
                if let PoolEvent::SessionStatus {
                    session_id,
                    activity,
                    attention,
                    ..
                } = &event
                    && (*activity != vapor_proto::SessionActivity::Idle || attention.is_some())
                {
                    self.approval_controls().interrupt_prompt(&session_id.0);
                }
                let (task, replaced) =
                    store.apply_pool_event_with_prompt_change(&event, Self::now_secs())?;
                // [queue.changed] The store can miss the entire pause. Drop
                // its controls at the transition, before a reader can see
                // another task state or a notification write can fail.
                self.notifications().menus.status(&task, replaced);
                Some(task)
            })
        } else {
            None
        };

        if let PoolEvent::SessionTitle { session_id, title } = &event {
            self.observe_terminal_title(session_id, title);
        }
        // Keep the legacy lookup outside the publication order. History below
        // also rejects a report that lost a race with a confirmed answer.
        if let PoolEvent::ApprovalUpdated(approval) = &event
            && origin.trust == vapor_events::Trust::Legacy
            && self
                .vapor_store()
                .ok()
                .and_then(|db| {
                    db.has_approval_answer(
                        &self.host_id().0,
                        &approval.session_id.0,
                        &approval.approval_id,
                    )
                    .ok()
                })
                .unwrap_or(true)
        {
            return Err(ApprovalReplay);
        }
        let approval_order = matches!(
            &event,
            PoolEvent::ApprovalUpdated(_) | PoolEvent::SessionEnded { .. }
        )
        .then(|| self.approval_order());
        if let PoolEvent::ApprovalUpdated(approval) = &event {
            if !self
                .inner
                .runtime
                .approvals
                .record_from(approval, origin.trust)
            {
                return Err(ApprovalReplay);
            }
            if tokio::runtime::Handle::try_current().is_ok() {
                self.inner.runtime.approvals.send_to_trail(approval.clone());
            }
        }
        let closed = match &event {
            PoolEvent::SessionStarted { session_id, .. } => {
                self.inner
                    .runtime
                    .approvals
                    .started(&session_id.0, origin.trust);
                Vec::new()
            }
            PoolEvent::SessionEnded { session_id, .. } => self.inner.runtime.approvals.settle_open(
                &session_id.0,
                Self::now_secs(),
                origin.trust,
            ),
            _ => Vec::new(),
        };
        // The log names a session by its record; a wrapper report names the wrapper's
        // session, so resolve it while the record is still in the table.
        let record = updated_task
            .as_ref()
            .map(|task| task.id.clone())
            .or_else(|| {
                // Never wait on the table's lock here: persisting the table holds it
                // while it waits on another process.
                let wrapper = vapor_events::map::wrapper_session(&event)?;
                self.event_log()
                    .session_record(wrapper)
                    .or_else(|| self.inner.tasks.try_read().ok()?.id_for_session(wrapper))
            });
        // A session update or removal takes its place in the publish order first (see
        // [`crate::events_v2::EventLogNotes`]). The deadline measures the log's hold on
        // the event, which begins once that order is settled: a wait behind another
        // publish is not the log's, and never costs the event its record.
        let host_local = event.is_host_local();
        let order = (!host_local
            && matches!(
                event,
                PoolEvent::TaskUpdated(_) | PoolEvent::TaskRemoved { .. }
            ))
        .then(|| {
            #[cfg(test)]
            self.event_log().note_wait("order");
            self.publish_order()
        });
        // The append's deadline starts after the wait on the session table above for the
        // same reason.
        let deadline = self.event_log().deadline();
        let seq = if host_local {
            crate::events_v2::record_with(self, &event, origin, record.as_deref(), id, &deadline)
        } else {
            self.broadcast_with(event, origin, record.as_deref(), id, &deadline)
        };
        drop(order);
        let caused = seq.map_or(origin, |seq| origin.caused_by(seq));
        self.publish_withdrawals(closed, caused, record.as_deref());
        drop(approval_order);

        if let Some(task) = updated_task {
            let ended = matches!(task.state, TaskState::Exited | TaskState::Failed);
            // The session's need is a record before any reader hears of the change.
            crate::notifications_v2::session_changed(self, &task);
            if ended
                && task
                    .host_id
                    .as_ref()
                    .is_none_or(|host| host == self.host_id())
                && let Some(wrapper) = task.session_id.as_ref()
            {
                crate::monitors::session_ended(self, &wrapper.0);
            }
            self.before_session_publish(&task.id);
            if ended && crate::tasks::leaves_nothing(&task) {
                if let Ok(mut store) = self.inner.tasks.write() {
                    store.remove(&task.id);
                }
                self.publish_removal(&task.id, caused);
            } else {
                self.publish_session(&task.id, caused);
            }
            if tokio::runtime::Handle::try_current().is_ok() {
                let state = self.clone();
                spawn_background(async move {
                    if let Err(err) = state.persist_tasks().await {
                        eprintln!("vapord: failed to persist vapor.db: {err}");
                    }
                });
            }
        }
        Ok((seq, record))
    }

    /// Sends an event to live subscribers.
    fn publish(&self, event: PoolEvent) {
        self.publish_as(event, vapor_events::Origin::INTERNAL, None, None);
    }

    /// [`Self::publish`], recording the event in the log first, so the log holds it
    /// before any reader is told. Returns its position in the log, if it has one.
    /// Never call it holding the session table's lock.
    ///
    /// A session update or removal is published under the publish order lock (see
    /// [`crate::events_v2::EventLogNotes`]). The daemon's own session changes go through
    /// [`Self::publish_session`] or [`Self::publish_removal`]; a session event that
    /// reaches here as it is, is only ordered.
    fn publish_as(
        &self,
        event: PoolEvent,
        origin: vapor_events::Origin,
        session: Option<&str>,
        id: Option<&str>,
    ) -> Option<u64> {
        let _order = matches!(
            event,
            PoolEvent::TaskUpdated(_) | PoolEvent::TaskRemoved { .. }
        )
        .then(|| self.publish_order());
        self.broadcast(event, origin, session, id)
    }

    /// Bind a summary reservation to the task's current login. The store
    /// transaction already holds its writer lock, so neither read may wait.
    /// The caller retains both guards until the reservation commits.
    pub(crate) fn hold_summary_sharing(
        &self,
        task: &str,
    ) -> Option<(
        vapor_store::locks::RwLockReadGuard<'_, TaskStore>,
        tokio::sync::OwnedRwLockReadGuard<PoolLedger>,
    )> {
        let tasks = self.inner.tasks.try_read().ok()?;
        let id = tasks.get(task)?.account_id?;
        let ledger = self.inner.ledger.clone().try_read_owned().ok()?;
        if ledger.get_account(&id)?.is_separate() {
            return None;
        }
        Some((tasks, ledger))
    }

    /// Holds the session table's write lock, as a persist of it does. For tests.
    #[cfg(test)]
    pub(crate) fn hold_tasks(&self) -> vapor_store::locks::RwLockWriteGuard<'_, TaskStore> {
        self.inner.tasks.write().unwrap()
    }

    /// Whether somebody may read the session table now. Nobody may while a change waits for it.
    #[cfg(test)]
    pub(crate) fn tasks_can_be_read(&self) -> bool {
        self.inner.tasks.try_read().is_ok()
    }

    fn publish_order(&self) -> vapor_store::locks::MutexGuard<'_, ()> {
        self.event_log()
            .order
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The session record as the table holds it now, read under the publish order lock.
    fn current_task(&self, id: &str) -> Option<TaskRecord> {
        self.inner.tasks.read().ok()?.get(id)
    }

    /// Records and sends one event. Callers hold the publish order lock for session
    /// updates and removals.
    fn broadcast(
        &self,
        event: PoolEvent,
        origin: vapor_events::Origin,
        session: Option<&str>,
        id: Option<&str>,
    ) -> Option<u64> {
        let deadline = self.event_log().deadline();
        self.broadcast_with(event, origin, session, id, &deadline)
    }

    fn broadcast_with(
        &self,
        event: PoolEvent,
        origin: vapor_events::Origin,
        session: Option<&str>,
        id: Option<&str>,
        deadline: &vapor_store::Deadline,
    ) -> Option<u64> {
        let seq = crate::events_v2::record_with(self, &event, origin, session, id, deadline);
        if let PoolEvent::TaskUpdated(task) = &event {
            crate::home::sessions::note(self, task);
            self.name_session(task, None);
        }
        let is_over = match &event {
            PoolEvent::TaskUpdated(task) => {
                matches!(task.state, TaskState::Exited | TaskState::Failed)
            }
            event => matches!(event, PoolEvent::TaskRemoved { .. }),
        };
        if is_over {
            crate::home::usage::session_ended(self);
        }
        let _ = self.inner.events.send(event);
        crate::home::touch(self);
        seq
    }

    /// Publishes that session record `id` changed: the record as the table holds it
    /// now, or nothing when it is gone (its removal was, or will be, published).
    /// Returns whether an update went out, and its position in the log.
    fn publish_session(&self, id: &str, origin: vapor_events::Origin) -> (bool, Option<u64>) {
        let _order = self.publish_order();
        match self.current_task(id) {
            Some(task) => (
                true,
                self.broadcast(PoolEvent::TaskUpdated(task), origin, None, None),
            ),
            None => (false, None),
        }
    }

    /// Publishes that session record `id` was removed, or, when the table holds a
    /// record with that id again, that record as it is now.
    fn publish_removal(&self, id: &str, origin: vapor_events::Origin) -> Option<u64> {
        let _order = self.publish_order();
        let event = match self.current_task(id) {
            Some(task) => PoolEvent::TaskUpdated(task),
            None => PoolEvent::TaskRemoved {
                task_id: id.to_owned(),
            },
        };
        self.broadcast(event, origin, None, None)
    }

    /// Runs a test's hook between a session change and its publish; nothing otherwise.
    fn before_session_publish(&self, _id: &str) {
        #[cfg(test)]
        {
            let hook = self
                .event_log()
                .before_publish
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(hook) = hook {
                (hook.0)(self, _id);
            }
        }
    }

    /// [`Self::publish_session`] for the daemon's own work; whether an update went out.
    fn publish_if_present(&self, task: TaskRecord) -> bool {
        self.publish_session(&task.id, vapor_events::Origin::INTERNAL)
            .0
    }

    /// The client wrote a title on its terminal. It names a session that has no name yet.
    fn observe_terminal_title(&self, session_id: &vapor_proto::SessionId, title: &str) {
        if let Some(task) = self.newest_wrapper_task(&session_id.0, |_| true) {
            self.name_session(&task, Some(title));
        }
    }

    /// Names a session on this host that still has its first title. The change runs on its
    /// own, because this is called while an event goes out.
    fn name_session(&self, task: &TaskRecord, terminal_title: Option<&str>) {
        #[cfg(test)]
        if self.inner.runtime.skip_auto_name.load(Ordering::Relaxed) {
            return;
        }
        if task
            .host_id
            .as_ref()
            .is_some_and(|host| host != self.host_id())
            || tokio::runtime::Handle::try_current().is_err()
        {
            return;
        }
        if let Some(title) = first_name(task, terminal_title) {
            let (state, id, old) = (self.clone(), task.id.clone(), task.title.clone());
            // Forgetting the first request takes back a title that came after it, too.
            let source = named_by_request(task).map(str::to_owned);
            spawn_background(async move {
                let _guard = state.home_kept().titles.lock().await;
                let from = TitleFrom::Client(source.as_deref());
                state.retitle_from(&id, &old, title, Some(from)).await
            });
        } else if terminal_title.is_none() {
            crate::home::sessions::name(self, task);
        }
    }

    /// Gives a session a new title, unless its title changed after `old` was read.
    pub(crate) async fn retitle(&self, id: &str, old: &str, title: String) -> bool {
        self.retitle_from(id, old, title, None).await
    }

    pub(crate) const CHAPTER_TITLE: &str = "vapor.chapter_title";

    pub(crate) async fn retitle_from(
        &self,
        id: &str,
        old: &str,
        title: String,
        from: Option<TitleFrom<'_>>,
    ) -> bool {
        let task = {
            let Ok(mut tasks) = self.inner.tasks.write() else {
                return false;
            };
            let Some(mut task) = tasks.get(id).filter(|task| task.title == old) else {
                return false;
            };
            if let Some(from) = from {
                // Rex can record a person's choice without changing the title text.
                if task.facets.contains_key(rex_panes::NAMED)
                    || vapor_proto::missions::mission_of(&task).is_some()
                {
                    return false;
                }
                // A delayed client or request can match the text of a chapter exactly.
                // Check what named the session as well as what the title says.
                let saved = task.facets.get(Self::CHAPTER_TITLE);
                let allowed = match from {
                    TitleFrom::Chapter { source, first } => !named_by_chapter(&task, source, first),
                    TitleFrom::Client(Some(source)) => {
                        named_by_request(&task) == Some(source)
                            && crate::home::sessions::current_source(&task, source)
                    }
                    TitleFrom::Request(source) => {
                        saved.is_none() && crate::home::sessions::current_source(&task, source)
                    }
                    TitleFrom::Client(None) => saved.is_none(),
                };
                if !allowed || saved.is_some_and(|s| s["generated"] != old) {
                    return false;
                }
                let previous = saved.and_then(|s| s["previous"].as_str()).unwrap_or(old);
                let (source, request, first) = match from {
                    TitleFrom::Chapter { source, first } => (Some(source), None, Some(first)),
                    TitleFrom::Request(source) => (Some(source), Some(&title), None),
                    TitleFrom::Client(source) => (source, None, None),
                };
                if let Some(source) = source {
                    let saved = serde_json::json!({
                        "source": source, "previous": previous, "generated": title,
                        "request": request, "first": first,
                    });
                    task.facets.insert(Self::CHAPTER_TITLE.into(), saved);
                }
            }
            task.title = title;
            tasks.upsert(task.clone());
            task
        };
        self.publish_if_present(task);
        self.inner.runtime.panes.wake.notify_one();
        if let Err(err) = self.persist_tasks().await {
            eprintln!("vapord: could not save a session's new title: {err}");
        }
        true
    }

    pub(crate) async fn restore_titles(&self, source: &str) -> io::Result<()> {
        let changed = {
            let mut tasks = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store poisoned"))?;
            let mut changed = Vec::new();
            for task in tasks.records() {
                let Some(saved) = task.facets.get(Self::CHAPTER_TITLE) else {
                    continue;
                };
                if saved["source"] != source
                    || task.host_id.as_ref().is_some_and(|id| id != self.host_id())
                {
                    continue;
                }
                let mut task = task.clone();
                task.facets.remove(Self::CHAPTER_TITLE);
                if task.facets.contains_key(rex_panes::LABEL) {
                    let known = rex_panes::given_labels(&task);
                    task.facets
                        .insert(rex_panes::LABEL.into(), serde_json::json!(known));
                }
                if !task.facets.contains_key(rex_panes::NAMED)
                    && saved["generated"] == task.title
                    && let Some(previous) = saved["previous"].as_str()
                {
                    task.title = previous.to_owned();
                }
                changed.push(task);
            }
            for task in &changed {
                tasks.upsert(task.clone());
            }
            changed
        };
        if !changed.is_empty() {
            self.wake_titles();
            for task in changed {
                self.publish_if_present(task);
            }
        }
        // A retry may have nothing left to change in memory after a failed flush.
        self.persist_tasks().await
    }

    /// Lists known local git repositories under `~/src`, those where a session runs first.
    pub async fn list_projects(&self) -> Vec<ProjectInfo> {
        let home = self.effective_home_dir();
        let host_id = self.inner.host_id.clone();
        let running = self.running_folders();
        let host_for_scan = host_id.clone();
        let scanned = crate::blocking::run(move || scan_src_git_repos(&home, &host_for_scan))
            .await
            .unwrap_or_default();
        cap_listed_projects(merge_running(scanned, &running, &host_id))
    }

    /// The project and the folder of each session that runs on this host.
    fn running_folders(&self) -> Vec<(String, String)> {
        let Ok(tasks) = self.inner.tasks.read() else {
            return Vec::new();
        };
        let ended =
            |task: &&TaskRecord| matches!(task.state, TaskState::Exited | TaskState::Failed);
        let here = |task: &&TaskRecord| task.host_id.as_ref().is_none_or(|h| h == self.host_id());
        let running = tasks.records().filter(|task| !ended(task) && here(task));
        running
            .map(|task| (task.project.clone(), task.cwd.clone()))
            .collect()
    }

    /// Lists all tracked tasks ordered most-recently-updated first.
    pub fn list_tasks(&self) -> Vec<TaskRecord> {
        self.inner
            .tasks
            .read()
            .map(|store| store.list())
            .unwrap_or_default()
    }

    /// Single-record consumers need the same tie breaks as the complete
    /// list without copying every retained prompt while holding the lock.
    pub(crate) fn newest_wrapper_task(
        &self,
        wrapper: &str,
        include: impl Fn(&TaskRecord) -> bool,
    ) -> Option<TaskRecord> {
        self.inner
            .tasks
            .read()
            .ok()?
            .newest_for_wrapper(wrapper, include)
            .cloned()
    }

    /// Reads the session table without copying it. `read` must not lock the table again.
    #[track_caller]
    pub(crate) fn with_tasks<T>(&self, read: impl FnOnce(&TaskStore) -> T) -> Option<T> {
        self.inner.tasks.read().ok().map(|tasks| read(&tasks))
    }

    pub(crate) fn count_tasks(&self, include: impl Fn(&TaskRecord) -> bool) -> usize {
        self.inner
            .tasks
            .read()
            .map(|store| store.records().filter(|row| include(row)).count())
            .unwrap_or_default()
    }

    /// The session record a wrapper session id names, as the log last heard or as
    /// the table holds it now.
    pub(crate) fn task_id_for_session(&self, wrapper: &str) -> Option<String> {
        self.event_log()
            .session_record(wrapper)
            .or_else(|| self.inner.tasks.read().ok()?.id_for_session(wrapper))
    }

    /// Looks up a tracked task by ID.
    pub fn get_task(&self, id: &str) -> Option<TaskRecord> {
        self.inner.tasks.read().ok().and_then(|store| store.get(id))
    }

    /// Records a local dispatch or a connection reopen whose wrapper exited before attaching.
    pub async fn task_launch_failed(&self, id: String) -> io::Result<()> {
        let state = self.clone();
        let published = {
            let _persist = self.inner.tasks_persist_lock.lock().await;
            crate::blocking::run(move || -> io::Result<Option<TaskRecord>> {
                let db = state.vapor_store()?;
                let mut tasks = state
                    .inner
                    .tasks
                    .write()
                    .map_err(|_| io::Error::other("task store lock poisoned"))?;
                let Some(mut task) = tasks.get(&id) else {
                    return Ok(None);
                };
                let reopened = task.uses_connection()
                    && crate::home::actions::opened_here(&task)
                    && task.facets.contains_key(vapor_proto::RESUME_FACET);
                if task.host_id.as_ref() != Some(state.host_id())
                    || (task.origin != TaskOrigin::Dispatch && !reopened)
                    || task.state != TaskState::Launching
                    || task.session_id.is_some()
                    || task.id.starts_with("mission-")
                {
                    return Ok(None);
                }
                task.state = TaskState::Failed;
                task.updated_at_secs = Self::now_secs();
                // Restore the saved offer before a failed resume can replace its loss record.
                let reason = "It couldn't start.";
                task.headline = if crate::home::needs::lost::refused(&mut task, reason) {
                    reason.into()
                } else if task.facets.contains_key(vapor_proto::RESUME_FACET) {
                    task.facets.insert(
                        vapor_proto::LOST_FACET.to_owned(),
                        serde_json::json!({"at": task.updated_at_secs}),
                    );
                    format!(
                        "Could not resume. Open its terminal for details, or try again with \
                         `vapor sessions resume {id}`"
                    )
                } else {
                    "Could not start the session. Open its terminal for details.".into()
                };
                db.upsert_task(&task).map_err(io::Error::other)?;
                tasks.refresh_synced(&id, Some(task.clone()));
                Ok(Some(task))
            })
            .await
            .map_err(io::Error::other)??
        };
        if let Some(task) = published {
            self.publish_if_present(task);
        }
        Ok(())
    }

    // A switch can leave two live leases for one session during registration.
    // Use the one for the client the wrapper actually registered.
    async fn registration_route(
        &self,
        session: &vapor_proto::SessionId,
        account: &AccountId,
        now: u64,
    ) -> Option<(ProviderKind, Option<vapor_proto::ModelTier>)> {
        let ledger = self.inner.ledger.read().await;
        ledger
            .leases()
            .filter(|lease| {
                &lease.session_id == session
                    && &lease.account_id == account
                    && lease.expires_at_secs > now
            })
            .max_by_key(|lease| lease.token.0)
            .map(|lease| (lease.provider, Some(lease.tier)))
            // A registration retried after an outage can outlive its lease.
            // The login still identifies the client, but not the model tier.
            .or_else(|| ledger.get_account(account).map(|row| (row.provider, None)))
    }

    /// A new login or wrapper can retire a terminal prompt before the next report.
    /// Check the Browser handoff under the same task lock and refresh both after dropping it.
    fn registration_changed_needs(&self, task: &TaskRecord, prior: Option<&TaskRecord>) -> bool {
        let changed = prior.is_some_and(|old| {
            old.pid != task.pid
                || old.session_id != task.session_id
                || old.account_id != task.account_id
        });
        if changed {
            // [queue.changed] A form can precede its first status report.
            self.notifications().menus.forget(&task.id);
        }
        self.inner
            .runtime
            .browser
            .registration(task, self.host_id())
            || (prior.is_some_and(|old| old.attention.is_some()) && task.attention.is_none())
    }

    /// Attaches a live `vapor` PTY process and session to a dispatched task.
    ///
    /// A record that this daemon opened takes only the wrapper that holds its start. Any
    /// other one goes to a new session once its own wrapper has ended.
    pub async fn attach_task(
        &self,
        id: &str,
        req: AttachTaskRequest,
    ) -> io::Result<Option<TaskRecord>> {
        self.attach_launch(id, req, None, Choices::default()).await
    }

    pub(crate) async fn attach_launch(
        &self,
        id: &str,
        req: AttachTaskRequest,
        launch: Option<vapor_proto::dispatch::Launched>,
        choices: Choices,
    ) -> io::Result<Option<TaskRecord>> {
        let now = Self::now_secs();
        let route = self
            .registration_route(&req.session_id, &req.account_id, now)
            .await;
        self.register_wrapper(&req.session_id, req.host_id.as_ref(), req.pid)
            .await?;
        let state = self.clone();
        let id = id.to_owned();
        let updated = crate::blocking::run(move || -> io::Result<Option<TaskRecord>> {
            let home = state.effective_home_dir();
            let holds = vapor_providers::mission_receipts::holds(&home, &id, req.pid);
            let wrapper = crate::connections::wrapper(&state, &id);
            // A form cannot register between checking its owner and replacing it.
            let report = state.report_lock();
            let mut store = state
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            let local_wrapper = req.host_id.as_ref() == Some(state.host_id())
                && req.pid != 0
                && vapor_proto::dispatch::usable_launch_id(&req.session_id.0);
            let prior = store.by_id(&id);
            let free = prior.is_none_or(|task| {
                // It registers again after a switch to another login.
                let again = task.session_id.as_ref() == Some(&req.session_id);
                if crate::home::actions::opened_here(task) {
                    local_wrapper && (again || holds)
                } else {
                    again || wrapper.is_none_or(|pid| pid == req.pid)
                }
            });
            if !free {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "This session belongs to another terminal.",
                ));
            }
            if req.host_id.as_ref().is_none_or(|h| h == state.host_id()) {
                store.allow_pane_registration(req.rex_block.as_deref(), Some(&id))?;
            }
            let prior = prior.cloned();
            let attached = store
                .attach_registered(
                    &id,
                    &req,
                    Some(state.host_id()),
                    route,
                    now,
                    launch.as_ref(),
                )
                .map(|task| store.keep_options(task, choices));
            let invalidated = attached
                .as_ref()
                .is_some_and(|task| state.registration_changed_needs(task, prior.as_ref()));
            drop(store);
            drop(report);
            if invalidated {
                crate::notifications_v2::refresh_session(&state, &id);
            }
            Ok(attached)
        })
        .await
        .map_err(io::Error::other)??;

        if let Some(ref task) = updated {
            self.persist_tasks().await?;
            self.publish_if_present(task.clone());
            self.inner.runtime.panes.wake.notify_one();
        }

        Ok(updated)
    }

    /// Registers a session a person started in their own terminal as a tracked task.
    pub async fn adopt_session(&self, req: AdoptSessionRequest) -> io::Result<TaskRecord> {
        self.adopt_with_options(req, Choices::default()).await
    }

    pub(crate) async fn adopt_with_options(
        &self,
        req: AdoptSessionRequest,
        choices: Choices,
    ) -> io::Result<TaskRecord> {
        self.register_wrapper(&req.session_id, req.host_id.as_ref(), req.pid)
            .await?;
        let now = Self::now_secs();
        let active_tier = self
            .registration_route(&req.session_id, &req.account_id, now)
            .await
            .filter(|(provider, _)| *provider == req.provider)
            .and_then(|(_, tier)| tier);
        let (task, invalidated) = {
            let _report = self.report_lock();
            let mut store = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            // A terminal row keeps its first wrapper's ID across a reopen.
            // A delayed adoption for that ID must not upsert over the new owner.
            if let Some(prior) = store.by_id(&format!("session-{}", req.session_id.0))
                && prior.session_id.as_ref() != Some(&req.session_id)
                && (prior.uses_connection() || choices.connection.is_some())
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "This connection has already reopened in another terminal.",
                ));
            }
            let prior = store
                .records()
                .find(|task| task.session_id.as_ref() == Some(&req.session_id));
            if req.host_id.as_ref().is_none_or(|h| h == self.host_id()) {
                store.allow_pane_registration(
                    req.rex_block.as_deref(),
                    prior.map(|task| task.id.as_str()),
                )?;
            }
            let prior = prior.cloned();
            let title = store.adoption_title(&req);
            let task = store.adopt_with_title(
                &req,
                Some(self.inner.host_id.clone()),
                active_tier,
                now,
                title,
            );
            let task = store.keep_options(task, choices);
            let invalidated = self.registration_changed_needs(&task, prior.as_ref());
            (task, invalidated)
        };
        if invalidated {
            let state = self.clone();
            let id = task.id.clone();
            crate::blocking::run(move || crate::notifications_v2::refresh_session(&state, &id))
                .await
                .map_err(io::Error::other)?;
        }
        self.persist_tasks().await?;
        self.publish_if_present(task.clone());
        self.inner.runtime.panes.wake.notify_one();
        Ok(task)
    }

    /// Shows the session `id` in Rex: its tab becomes the active one and its pane takes
    /// the focus.
    ///
    /// Requests take turns, in the order they arrived. A person who clicks a second
    /// session while Rex is slow to show the first has two requests running, and
    /// whichever finished last used to win. So a request that is not the latest when its
    /// turn comes is skipped ([`FocusError::Superseded`]), and Rex ends on the session
    /// asked for last. A repeat for the session shown while it waited gets that answer
    /// without asking Rex again.
    ///
    /// The turn belongs to the daemon, not to the request: a client that stops waiting
    /// does not let the next request start while `rex` still runs for this one.
    pub async fn focus_task(&self, id: &str) -> Result<Option<FocusTaskResponse>, FocusError> {
        self.focus_selected(id, None).await
    }

    pub(crate) async fn focus_selected(
        &self,
        id: &str,
        expected: Option<(&str, Option<&str>)>,
    ) -> Result<Option<FocusTaskResponse>, FocusError> {
        let Some(task) = self.get_task(id) else {
            return Ok(None);
        };
        if let Some((block, wrapper)) = expected
            && (block.trim().is_empty()
                || task.rex_block.as_deref() != Some(block)
                || task.session_id.as_ref().map(|id| id.0.as_str()) != wrapper
                || matches!(task.state, TaskState::Exited | TaskState::Failed))
        {
            return Err(FocusError::Changed);
        }
        if task.host_id.as_ref().is_some_and(|id| id != self.host_id()) {
            return Err(FocusError::Failed(
                "focus this session on its owning host".into(),
            ));
        }
        let selection = if expected.is_some() {
            FocusSelection::Pane
        } else {
            FocusSelection::Session
        };
        let cut_off = crate::tasks::cut_off(&task);
        let response = self.queue_focus(task, selection).await?;
        if cut_off
            && response.focused_block
            && !response.needs_app_activate
            && let Some(block) = &response.rex_block
        {
            self.change_session(id, |task| crate::tasks::seen(task, block))
                .await;
        }
        Ok(Some(response))
    }

    async fn queue_focus(
        &self,
        task: TaskRecord,
        selection: FocusSelection,
    ) -> Result<FocusTaskResponse, FocusError> {
        let request = self
            .inner
            .runtime
            .focus_requests
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let arrived = tokio::time::Instant::now();
        let state = self.clone();
        tokio::spawn(async move { state.focus_in_turn(task, request, arrived, selection).await })
            .await
            .map_err(|e| FocusError::Failed(format!("focus task panicked: {e}")))?
    }

    async fn focus_in_turn(
        &self,
        task: TaskRecord,
        request: u64,
        arrived: tokio::time::Instant,
        selection: FocusSelection,
    ) -> Result<FocusTaskResponse, FocusError> {
        let notes = &self.inner.runtime;
        let mut recent = notes.focus_turn.lock().await;
        let guarded = matches!(selection, FocusSelection::Pane);
        if guarded {
            let store = self.inner.tasks.read().map_err(|_| FocusError::Changed)?;
            if store
                .current_pane_owner(&task, self.host_id())
                .is_none_or(|row| matches!(row.state, TaskState::Exited | TaskState::Failed))
            {
                return Err(FocusError::Changed);
            }
        }
        if let Some(shown) = recent.as_ref()
            && shown.task == task.id
            && (!guarded
                || (shown.response.focused_block && shown.response.rex_block == task.rex_block))
            && shown.at > arrived
        {
            return Ok(shown.response.clone());
        }
        if notes.focus_requests.load(Ordering::SeqCst) != request {
            return Err(FocusError::Superseded);
        }
        let shown = task.id.clone();
        let expected_block = task.rex_block.clone();
        let owner = self.clone();
        let response = crate::blocking::run(move || selection.execute(&owner, &task))
            .await
            .map_err(|e| FocusError::Failed(format!("focus task panicked: {e}")))??;
        if guarded && (!response.focused_block || response.rex_block != expected_block) {
            return Err(FocusError::Changed);
        }
        *recent = Some(RecentFocus {
            task: shown,
            at: tokio::time::Instant::now(),
            response: response.clone(),
        });
        Ok(response)
    }

    /// Hold only through the local store write. The exclusive reservation in
    /// reserve_finish must see that write or reject it before Rex can close.
    /// Never await, call the forge, or reacquire the task lock under this guard.
    pub(crate) fn admit_delivery(
        &self,
        id: &str,
        wrapper: Option<&str>,
    ) -> Option<vapor_store::locks::RwLockReadGuard<'_, TaskStore>> {
        let tasks = self.inner.tasks.read().ok()?;
        if !tasks.accepts_work(id)
            || wrapper.is_some_and(|w| {
                tasks
                    .by_id(id)
                    .and_then(|t| t.session_id.as_ref())
                    .is_none_or(|s| s.0 != w)
            })
        {
            return None;
        }
        Some(tasks)
    }

    pub(crate) fn reserve_finish(&self, task: &TaskRecord) -> Option<PaneControl> {
        let wrapper = &task.session_id.as_ref()?.0;
        let db = self.vapor_store().ok()?;
        // Delivery holds a task read lock through its commit. Under the
        // matching write lock, check the store before publishing a reservation.
        // Even a brief reservation on an active watch could lose its callback.
        self.reserve_pane_control(task, true, |current| {
            current == task
                && db.session_can_finish(&self.host_id().0, &task.id, wrapper) == Ok(true)
        })
        .ok()
    }

    fn reserve_pane_control(
        &self,
        expected: &TaskRecord,
        archive: bool,
        allow: impl FnOnce(&TaskRecord) -> bool,
    ) -> Result<PaneControl, TaskControlError> {
        let mut tasks =
            self.inner.tasks.write().map_err(|_| {
                TaskControlError::Store(io::Error::other("task store lock poisoned"))
            })?;
        let block = expected.rex_block.as_ref().ok_or_else(changed_pane)?;
        if !tasks
            .current_pane_owner(expected, self.host_id())
            .filter(|task| {
                !archive
                    || !self
                        .notifications()
                        .menus
                        .has_native_request(task, self.host_id())
            })
            .is_some_and(allow)
            || (archive && tasks.archiving_sessions.contains(&expected.id))
            || !tasks.controlling_panes.insert(block.clone())
        {
            return Err(changed_pane());
        }
        let archive_task = archive.then(|| expected.id.clone());
        if let Some(id) = &archive_task {
            tasks.archiving_sessions.insert(id.clone());
        }
        Ok(PaneControl {
            archive_task,
            store: self.inner.tasks.clone(),
            block: Some(block.clone()),
        })
    }

    /// Closes a session's pane in Rex and lists the session as closed. A working session is
    /// stopped first, never closed out from under itself. A session that already ended
    /// only has its leftover pane closed. `Ok(None)` when there is no such task.
    ///
    /// `expected_updated_at` is when the task last changed as the client saw it: a session
    /// that changed since (it may have started working again) is refused, never closed on a
    /// stale view.
    pub async fn close_task(
        &self,
        id: &str,
        expected_updated_at: Option<u64>,
    ) -> Result<Option<TaskRecord>, TaskControlError> {
        let Some(task) = self.get_task(id) else {
            return Ok(None);
        };
        self.close_selected(task, expected_updated_at, Close::Pane)
            .await
    }

    async fn close_selected(
        &self,
        task: TaskRecord,
        expected_updated_at: Option<u64>,
        close: Close,
    ) -> Result<Option<TaskRecord>, TaskControlError> {
        let verify_archive = close != Close::Pane;
        let id = task.id.as_str();
        if expected_updated_at.is_some_and(|seen| seen != task.updated_at_secs) {
            return Err(TaskControlError::Conflict(
                "this session changed since it was shown: look again before closing it".into(),
            ));
        }
        if task.id.starts_with("mission-") {
            return Err(TaskControlError::Conflict(
                "a Mission session ends with its Mission".into(),
            ));
        }
        if task.host_id.as_ref().is_some_and(|h| h != self.host_id()) {
            return Err(TaskControlError::Conflict(
                "close this session on its owning host".into(),
            ));
        }
        if matches!(task.state, TaskState::Launching | TaskState::Working) {
            return Err(TaskControlError::Conflict(
                "this session is working: stop it before closing it".into(),
            ));
        }
        // A session that already ended is history: its block id may name nothing, or a pane
        // that now belongs to someone else, so nothing is closed for it.
        if matches!(task.state, TaskState::Exited | TaskState::Failed) {
            return Ok(Some(task));
        }
        let Some(block) = task.rex_block.clone().filter(|b| !b.trim().is_empty()) else {
            return Err(TaskControlError::Conflict(
                "this session runs in a terminal outside Rex: close it there".into(),
            ));
        };
        let prompt = if close == Close::Detail {
            let controls = self.approval_controls();
            let prompt = controls.archive_prompt(self, &task)?;
            controls
                .refresh_prompts(std::slice::from_ref(&prompt))
                .await
                .ok_or_else(changed_pane)?;
            Some(prompt)
        } else {
            None
        };
        let state = self.clone();
        let expected = task.clone();
        let _control = crate::blocking::run(move || {
            let control = if close == Close::Detail {
                // A watch, monitor, or delivery can start after the last screen update.
                state.reserve_finish(&expected).ok_or_else(|| {
                    TaskControlError::Conflict(
                        "Check for open work, watches, or pending replies before archiving.".into(),
                    )
                })?
            } else {
                state.reserve_pane_control(&expected, verify_archive, |now| {
                    now.updated_at_secs == expected.updated_at_secs
                        && matches!(now.state, TaskState::Idle | TaskState::Waiting)
                })?
            };
            if verify_archive {
                state.check_archive_questions(&expected)?;
                // The app can retry a prior close after losing its answer. The reader
                // always needs a live pane here, even before Rex sends the first layout.
                if close == Close::Archive && state.archive_pane_gone(&block)? {
                    return Ok(control);
                }
                // Recheck the binding and prompt together after the blocking Rex lookup.
                state.check_archive_owner(&expected, &block, |now| {
                    if let Some(prompt) = &prompt {
                        now == &expected
                            && !crate::home::sessions::busy_for_archive(&state, now)
                            && state
                                .approval_controls()
                                .archive_prompt(&state, now)
                                .is_ok_and(|current| &current == prompt)
                    } else {
                        matches!(now.state, TaskState::Idle | TaskState::Waiting)
                            && now.updated_at_secs == expected.updated_at_secs
                            && now.attention.is_none()
                    }
                })?;
            }
            // Block ids are unique across Rex, including when its session was renamed.
            match state.inner.rex_client.close_block("", &block) {
                Err(err) if block_missing_error(&err) => Ok(()),
                other => other.map_err(TaskControlError::Rex),
            }?;
            if verify_archive && !state.archive_pane_gone(&block)? {
                return Err(TaskControlError::Conflict(
                    "Rex has not confirmed that the pane closed. The session remains visible."
                        .into(),
                ));
            }
            Ok::<_, TaskControlError>(control)
        })
        .await
        .map_err(|e| TaskControlError::Rex(format!("closing the pane failed: {e}")))??;
        let closed = {
            let mut tasks = self.inner.tasks.write().map_err(|_| {
                TaskControlError::Store(io::Error::other("task store lock poisoned"))
            })?;
            let now = tasks
                .current_pane_owner(&task, self.host_id())
                .ok_or_else(changed_pane)?;
            // Rex could have answered after the task attached to a new wrapper,
            // or after the reaper already observed this pane's close.
            if matches!(now.state, TaskState::Exited | TaskState::Failed) {
                return Ok(Some(now.clone()));
            }
            if !matches!(now.state, TaskState::Idle | TaskState::Waiting)
                || (verify_archive
                    && (now.attention.is_some() || now.updated_at_secs != task.updated_at_secs))
            {
                return Err(changed_pane());
            }
            if close == Close::Detail {
                // [sessions.reopen] Rex Undo can restore the same wrapper for a minute.
                // Use the same marker as a close in Rex and let the wrapper report exit.
                use crate::home::actions::{ENDED, Ended};
                let mut closed = now.clone();
                closed
                    .facets
                    .insert(ENDED.into(), serde_json::json!(Ended::Closed));
                closed.updated_at_secs = Self::now_secs();
                tasks.upsert(closed.clone());
                closed
            } else {
                tasks
                    .close(id, CLOSED_FROM_VAPOR, Self::now_secs())
                    .ok_or_else(changed_pane)?
            }
        };
        self.publish_if_present(closed.clone());
        self.persist_tasks()
            .await
            .map_err(TaskControlError::Store)?;
        Ok(Some(closed))
    }

    /// Interrupts a working session the way a person would, with Escape in its pane. The
    /// session stays open and reports itself ready once the agent stops.
    pub async fn stop_task(&self, id: &str) -> Result<Option<TaskRecord>, TaskControlError> {
        let Some(task) = self.get_task(id) else {
            return Ok(None);
        };
        self.stop_selected(task, false).await
    }

    async fn stop_selected(
        &self,
        task: TaskRecord,
        verify_archive: bool,
    ) -> Result<Option<TaskRecord>, TaskControlError> {
        if task.host_id.as_ref().is_some_and(|h| h != self.host_id()) {
            return Err(TaskControlError::Conflict(
                "stop this session on its owning host".into(),
            ));
        }
        if !matches!(task.state, TaskState::Launching | TaskState::Working) {
            return Err(TaskControlError::Conflict(
                "this session is not working".into(),
            ));
        }
        let Some(block) = task.rex_block.clone().filter(|b| !b.trim().is_empty()) else {
            return Err(TaskControlError::Conflict(
                "this session runs in a terminal outside Rex: stop it there".into(),
            ));
        };
        let state = self.clone();
        let expected = task.clone();
        crate::blocking::run(move || {
            let _control = state.reserve_pane_control(&expected, false, |now| {
                matches!(now.state, TaskState::Launching | TaskState::Working)
            })?;
            if verify_archive {
                state.check_archive_owner(&expected, &block, |now| {
                    now.updated_at_secs == expected.updated_at_secs
                        && matches!(now.state, TaskState::Launching | TaskState::Working)
                })?;
            }
            state
                .inner
                .rex_client
                .send_key("", &block, "escape")
                .map_err(|err| {
                    TaskControlError::Rex(if block_missing_error(&err) {
                        "that session's pane is no longer open in Rex".into()
                    } else {
                        err
                    })
                })
        })
        .await
        .map_err(|e| TaskControlError::Rex(format!("stopping the session failed: {e}")))??;
        Ok(Some(task))
    }

    /// Dismisses (removes) a tracked task from `TaskStore`, persists `vapor.db`,
    /// and broadcasts `PoolEvent::TaskRemoved`.
    pub async fn dismiss_task(&self, id: &str) -> io::Result<bool> {
        self.dismiss_if(id, |_| true).await
    }

    /// [`Self::dismiss_task`], unless the session has changed and `same` says no.
    pub(crate) async fn dismiss_if(
        &self,
        id: &str,
        same: impl FnOnce(&TaskRecord) -> bool,
    ) -> io::Result<bool> {
        let removed = {
            let mut store = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            store.by_id(id).is_some_and(same) && store.remove(id)
        };

        if removed {
            self.persist_tasks().await?;
            self.publish_removal(id, vapor_events::Origin::INTERNAL);
        }

        Ok(removed)
    }

    /// Atomically persists the current `TaskStore` to SQLite.
    pub async fn persist_tasks(&self) -> io::Result<()> {
        let _guard = self.inner.tasks_persist_lock.lock().await;
        let state = self.clone();
        crate::blocking::run(move || {
            let db = state.vapor_store()?;
            let ops = state
                .inner
                .tasks
                .read()
                .map_err(|_| io::Error::other("task store poisoned"))?
                .snapshot_dirty();
            if ops.is_empty() {
                return Ok(());
            }
            #[cfg(test)]
            state.event_log().note_wait("persist_tasks_write");
            #[cfg(test)]
            {
                let hook = state
                    .inner
                    .runtime
                    .before_persist_write
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(hook) = hook {
                    hook();
                }
            }
            db.apply_task_batch(&ops, Self::now_secs())
                .map_err(io::Error::other)?;
            state
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store poisoned"))?
                .clear_persisted(&ops);
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Reads the Home screen state directly. For integration tests.
    #[doc(hidden)]
    pub fn read_home(&self) -> vapor_proto::home::Home {
        crate::home::read(self)
    }

    /// Returns the configured persistence file path, if any.
    pub fn state_path(&self) -> Option<&Path> {
        self.inner.state_path.as_deref()
    }

    /// Returns the configured reset-hook shell command, if any.
    pub fn reset_hook(&self) -> Option<&str> {
        self.inner.reset_hook.as_deref()
    }

    /// Captures a point-in-time `PoolSnapshot`.
    pub async fn snapshot(&self) -> PoolSnapshot {
        let mut snapshot = self.inner.ledger.read().await.snapshot(Self::now_secs());
        snapshot.accounts.iter_mut().for_each(only_shown);
        snapshot
    }

    /// For the screen on this computer, with what only this computer may show.
    pub(crate) async fn local_snapshot(&self) -> PoolSnapshot {
        let (mut snapshot, revisions) = {
            let ledger = self.inner.ledger.read().await;
            (
                ledger.snapshot(Self::now_secs()),
                ledger.account_revisions(),
            )
        };
        for row in &mut snapshot.accounts {
            with_local_identity(row, only_shown);
        }
        // A waiting session sees only these rows. Mark the room a normal lease
        // would leave for managers, without changing the stored login.
        let now = snapshot.generated_at_secs;
        if let Some(holders) = crate::home::usage::reserve(self, snapshot.accounts.iter(), now) {
            for row in &mut snapshot.accounts {
                if crate::trail::local_ready(row, self.host_id(), now)
                    && vapor_core::ranking::left_at(row, now).is_some_and(|left| left > 0)
                    && !vapor_core::ranking::leaves_reserve(row, &holders, now)
                {
                    let reserve = vapor_providers::at_limit::RESERVE;
                    row.facets.insert(reserve.into(), true.into());
                }
            }
        }
        self.note_for_limits(&mut snapshot);
        snapshot
            .metadata
            .insert(panel::SNAPSHOT_KEY.into(), "1".into());
        let runtime = &self.inner.runtime;
        self.present_logins(
            &mut snapshot.accounts,
            &revisions,
            snapshot.generated_at_secs,
            &*runtime.native_login.read().await,
            &*runtime.local_logins.read().await,
            &runtime.native_codex_displays.read().await,
        );
        snapshot
    }

    /// Adds what this machine's sign-ins say about the logins: name, plan, and expiry.
    fn present_logins(
        &self,
        rows: &mut [AccountRecord],
        revisions: &BTreeMap<AccountId, u64>,
        now: u64,
        antigravity: &crate::agy_login::LoginCache,
        profiles: &crate::signins::Logins,
        codex: &[vapor_providers::native_codex_display::NativeCodexDisplay],
    ) {
        for row in &mut *rows {
            self.claude_logins().present(row);
        }
        if let Some(login) = &antigravity.reading
            && !self.switching_antigravity()
            && let Some(index) = crate::agy_login::native_index(rows, self.host_id())
            && login.stamp == crate::agy_login::SignInStamp::read(&self.effective_home_dir())
        {
            login.present(&mut rows[index]);
        }
        crate::signins::present(profiles, codex, rows, revisions, self.host_id(), now);
    }

    fn local_login(&self, row: &AccountRecord) -> bool {
        crate::trail::local_enrollment(row, self.host_id())
            && !vapor_providers::onboarding::is_retired_managed_codex(row)
    }

    /// This machine's logins, with the names their clients gave. Async code reads them too,
    /// where waiting for a lock would panic, so it tries for a moment.
    pub(crate) fn logins_now(&self, now: u64) -> Option<Vec<AccountRecord>> {
        let runtime = &self.inner.runtime;
        for _ in 0..200 {
            if let Ok(ledger) = self.inner.ledger.try_read()
                && let Ok(antigravity) = runtime.native_login.try_read()
                && let Ok(profiles) = runtime.local_logins.try_read()
                && let Ok(codex) = runtime.native_codex_displays.try_read()
            {
                let mut rows: Vec<_> = ledger
                    .accounts_at(now)
                    .filter(|row| self.local_login(row))
                    .collect();
                let revisions = ledger.account_revisions();
                self.present_logins(&mut rows, &revisions, now, &antigravity, &profiles, &codex);
                return Some(rows);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    pub(crate) fn present_event(&self, event: &mut PoolEvent) {
        match event {
            PoolEvent::AccountUpdated(account) => only_shown(account),
            PoolEvent::TaskUpdated(task) => self.present_browser(task),
            _ => {}
        }
    }

    /// Inserts or updates an account, persists state, and broadcasts `PoolEvent::AccountUpdated`.
    ///
    /// A current enrollment with a reset offer also emits `PoolEvent::ResetEligible`
    /// and starts the configured reset hook.
    pub async fn upsert_account(&self, account: AccountRecord) -> io::Result<AccountRecord> {
        self.save_account(account, false).await.map(|(row, _)| row)
    }

    /// Retrying a sign-in must not rename a login that another screen saved.
    pub(crate) async fn save_account(
        &self,
        account: AccountRecord,
        allocate: bool,
    ) -> io::Result<(AccountRecord, bool)> {
        self.save_login(
            account,
            LoginEdit::Save {
                allocate,
                relabel: !allocate,
                claude: None,
            },
        )
        .await
    }

    /// Returns the saved login and whether it was new, under the same write lock.
    pub(crate) async fn save_login(
        &self,
        mut account: AccountRecord,
        edit: LoginEdit,
    ) -> io::Result<(AccountRecord, bool)> {
        use vapor_providers::onboarding::Addition;
        self.subscription_access()?;
        // Full account edits may contain a stale view; only the scoped facet endpoint owns
        // general facets, while daemon-validated exclusive-slot metadata stays on the record.
        let slot_meta = vapor_proto::ExclusiveSlotMeta::from_record(&account);
        with_local_identity(&mut account, |row| {
            row.facets
                .retain(|name, _| name == vapor_proto::SHARING || name == vapor_proto::AGY_PROFILE);
        });
        if let Some(meta) = slot_meta {
            meta.apply_to_record(&mut account);
        }
        let (mut stored, revision, promoted, added) = {
            // Stage the whole edit when a save can fail. Adding a login can also
            // change the previous slot owner.
            let writing = match self.inner.state_path.clone() {
                Some(path) => Some((path, self.inner.persist_lock.clone().lock_owned().await)),
                None => None,
            };
            let mut live = self.inner.ledger.clone().write_owned().await;
            let mut next = writing.as_ref().map(|_| live.clone());
            let ledger = next.as_mut().unwrap_or(&mut live);
            vapor_providers::onboarding::guard_login_edit(
                ledger,
                &mut account,
                matches!(&edit, LoginEdit::Save { allocate: true, .. }),
            )?;
            let (allocate, relabel, claude) = match edit {
                LoginEdit::Save {
                    allocate,
                    relabel,
                    claude,
                } => (allocate, relabel, claude),
                LoginEdit::Details => {
                    vapor_providers::onboarding::keep_login_status(ledger, &mut account)?;
                    (false, true, None)
                }
            };
            let known = !allocate && ledger.get_account(&account.id).is_some();
            let label = (allocate && relabel).then(|| account.label.clone());
            let (addition, mut added) = self
                .prepare_login(ledger, &mut account, allocate, claude.as_ref())
                .await?;
            let promoted = match addition {
                Addition::Existing(mut saved) => {
                    // A folderless Claude login matches only with proof from
                    // the client's settings. Make it usable without a restart.
                    let found = account.config_dir.filter(|_| {
                        saved.provider == ProviderKind::Claude
                            && saved.config_dir.as_deref().is_none_or(str::is_empty)
                    });
                    if label.as_ref().is_none_or(|name| *name == saved.label) {
                        if let Some(folder) = found {
                            self.remember_claude_folder(&mut saved, folder);
                            live.upsert_account(saved.clone());
                        }
                        only_shown(&mut saved);
                        return Ok((saved, false));
                    }
                    saved.config_dir = found.or(saved.config_dir);
                    account = saved;
                    added = false;
                    None
                }
                Addition::New { promoted } => promoted,
            };
            // Matching an existing Antigravity registration can replace the input row too.
            if let Some(label) = label {
                account.label = label;
            }
            let account_id = account.id.clone();
            if let Some(saved) = ledger.get_account(&account_id)
                && saved.provider == account.provider
            {
                if !relabel {
                    account.label.clone_from(&saved.label);
                }
                account.keep_sharing_of(saved);
            }
            // Recheck under the lock even for renamed logins.
            if let Some(live) = ledger.get_account(&account_id)
                && vapor_providers::onboarding::keep_login_restriction(live, &account)
            {
                account.readiness.clone_from(&live.readiness);
            }
            // Preserve previously stored exclusive-slot metadata if the edit omitted it.
            if vapor_proto::ExclusiveSlotMeta::from_record(&account).is_none()
                && let Some(prev) = ledger.get_account(&account_id)
                && prev.provider == account.provider
                && let Some(meta) = vapor_proto::ExclusiveSlotMeta::from_record(prev)
                && (meta.state != vapor_proto::ExclusiveSlotState::Switching
                    || crate::trail::local_enrollment(&account, self.host_id()))
            {
                meta.apply_to_record(&mut account);
            }
            self.park_during_switch(&mut account);
            ledger.upsert_account(account);
            ledger.sync_meter_readiness(&account_id, Self::now_secs());
            let stored = ledger
                .get_account(&account_id)
                .cloned()
                .expect("account was just upserted");
            let revision = ledger
                .account_revision(&account_id)
                .expect("enrolled harness");
            if let (Some((path, writer)), Some(next)) = (writing, next) {
                let file = self.pool_file(&next)?;
                // The write and the swap finish together even if the caller disconnects.
                crate::blocking::run(move || {
                    let _writer = writer;
                    save_snapshot_atomic(&path, &file)?;
                    *live = next;
                    Ok::<_, io::Error>(())
                })
                .await
                .map_err(io::Error::other)??;
            }
            (stored, revision, promoted, added && !known)
        };
        if let Some(mut owner) = promoted {
            self.slot_added(&owner, &stored);
            only_shown(&mut owner);
            self.emit_event(PoolEvent::AccountUpdated(owner));
        }
        only_shown(&mut stored);
        self.publish_meter(&stored, revision, MeterUpdate::Enrollment, |event| {
            self.emit_event(event)
        })
        .await;
        self.mission_accounts_changed();

        Ok((stored, added))
    }

    /// Discovers local accounts, preserves existing enrollment metadata and owner holds,
    /// and updates native harness readiness. Local display information is confined to
    /// memory. Durable changes are persisted and broadcast before returning.
    pub async fn import_local_accounts(&self) -> io::Result<ImportAccountsResponse> {
        let home = self.effective_home_dir();
        self.import_local_accounts_from_home(&home).await
    }

    /// Like [`Self::import_local_accounts`], using an explicit `home_dir`.
    pub async fn import_local_accounts_from_home(
        &self,
        home_dir: &Path,
    ) -> io::Result<ImportAccountsResponse> {
        self.subscription_access()?;
        let (response, changed) = self
            .reconcile_local_accounts(home_dir, vapor_providers::onboarding::Reconcile::Import)
            .await?;
        // A sign-in since startup can prove which folder an older login uses.
        // Resolve it after import, when an explicitly registered folder has priority.
        let found =
            self.clients_home().as_deref() == Some(home_dir) && self.find_claude_folder().await;
        self.invalidate_native_login().await;
        if (changed
            || found
            || response
                .inventory
                .iter()
                .any(|r| r.provider == ProviderKind::Antigravity))
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let state = self.clone();
            spawn_background(async move {
                if let Err(err) = state.probe_local_usage().await {
                    eprintln!("vapord: background probe after account import failed: {err}");
                }
            });
        }
        Ok(response)
    }

    pub(crate) async fn reconcile_local_accounts(
        &self,
        home_dir: &Path,
        scope: vapor_providers::onboarding::Reconcile,
    ) -> io::Result<(ImportAccountsResponse, bool)> {
        let _import = self.inner.runtime.account_import_lock.lock().await;
        let home = home_dir.to_path_buf();
        let scan = {
            let ledger = self.inner.ledger.read().await;
            vapor_providers::onboarding::EnrollmentScan::for_host(&ledger, self.host_id().clone())
        };
        let discovered = crate::blocking::run(move || scan.discover_for(&home, scope))
            .await
            .map_err(io::Error::other)?;
        let applied = {
            let mut ledger = self.inner.ledger.write().await;
            let mut applied = discovered.apply_for(&mut ledger, scope, Self::now_secs());
            // Only new registrations can claim the slot. A provider
            // observation on an existing row must keep the switch intact.
            for row in &mut applied.response.imported {
                if self.park_during_switch(row) {
                    ledger.upsert_account(row.clone());
                    if let Some(event) = applied.changed.iter_mut().find(|a| a.id == row.id) {
                        event.clone_from(row);
                    }
                }
            }
            applied
        };
        *self.inner.runtime.native_codex_displays.write().await = applied.native_displays;
        if !applied.changed.is_empty() {
            self.persist().await?;
            self.mission_accounts_changed();
            for acc in &applied.changed {
                self.emit_event(PoolEvent::AccountUpdated(acc.clone()));
            }
        }
        Ok((applied.response, !applied.changed.is_empty()))
    }

    /// Simulate a pause written by an earlier release.
    #[cfg(test)]
    pub(crate) async fn hold_account(
        &self,
        account_id: &AccountId,
        reason: String,
    ) -> io::Result<Option<AccountRecord>> {
        self.hold_account_until(account_id, reason, None).await
    }

    /// Holds a harness, until `until` (Unix seconds) when given: then the hold lifts by
    /// itself at that time.
    #[cfg(test)]
    pub(crate) async fn hold_account_until(
        &self,
        account_id: &AccountId,
        reason: String,
        until: Option<u64>,
    ) -> io::Result<Option<AccountRecord>> {
        let updated = {
            let mut ledger = self.inner.ledger.write().await;
            ledger.set_account_readiness(
                account_id,
                vapor_core::ranking::hold_readiness(reason, until),
            )
        };

        if let Some(ref stored) = updated {
            self.persist().await?;
            self.emit_event(PoolEvent::AccountUpdated(stored.clone()));
        }

        Ok(updated)
    }

    /// Saves whether a login shares the person's files and sessions.
    pub async fn set_sharing(
        &self,
        account_id: &AccountId,
        sharing: vapor_proto::Sharing<'_>,
    ) -> io::Result<Option<AccountRecord>> {
        let set = |ledger: &mut PoolLedger| ledger.set_account_sharing(account_id, sharing);
        self.change_sharing(set).await
    }

    /// The same as this copy of a login says it.
    pub(crate) async fn copy_sharing(&self, copy: &AccountRecord) -> io::Result<()> {
        let set = |ledger: &mut PoolLedger| ledger.copy_account_sharing(copy);
        self.change_sharing(set).await.map(drop)
    }

    async fn change_sharing(
        &self,
        change: impl FnOnce(&mut PoolLedger) -> Option<AccountRecord>,
    ) -> io::Result<Option<AccountRecord>> {
        let updated = {
            let mut ledger = self.inner.ledger.write().await;
            change(&mut ledger)
        };
        if let Some(stored) = &updated {
            self.persist().await?;
            self.emit_event(PoolEvent::AccountUpdated(stored.clone()));
        }
        Ok(updated)
    }

    /// Record a wrapper's refusal. Only a login-wide limit starts a cooldown.
    pub(crate) async fn note_limit_seen(
        &self,
        session_id: &vapor_proto::SessionId,
        account_id: &AccountId,
        provider: ProviderKind,
        reason: &str,
    ) -> io::Result<()> {
        // After a sign-in outside Vapor, an older session still leases the parked login. Nobody
        // knows which of the two accounts it ran on, so its report counts for neither.
        if provider == ProviderKind::Antigravity
            && self.account(account_id).await.is_some_and(|row| {
                vapor_proto::ExclusiveSlotMeta::from_record(&row)
                    .is_some_and(|slot| slot.state == vapor_proto::ExclusiveSlotState::Parked)
            })
        {
            return Ok(());
        }
        let held = vapor_providers::interrupted::provider_hold(provider, reason);
        if held || expired_sign_in(provider, reason) {
            let mut ledger = self.inner.ledger.write().await;
            let now = Self::now_secs();
            if !Self::holds_login(&ledger, session_id, account_id, provider, now)
                || ledger.get_account(account_id).is_none_or(|account| {
                    account.provider != provider
                        || vapor_providers::interrupted::account_held(account)
                        || matches!(account.readiness, AccountReadiness::Held { .. })
                })
            {
                return Ok(());
            }
            let readiness = if held {
                // A provider restriction has no quota deadline or manual unhold.
                AccountReadiness::Limited {
                    resets_at_secs: None,
                    reason: reason.to_owned(),
                }
            } else if provider == ProviderKind::Codex {
                // The next native reading checks the seat before restoring the profile.
                vapor_providers::onboarding::signed_out_of_codex()
            } else {
                AccountReadiness::SignedOut
            };
            let stored = ledger.observe_account_readiness(account_id, readiness);
            drop(ledger);
            if let Some(account) = stored {
                self.inner
                    .runtime
                    .limit_persist_pending
                    .store(true, Ordering::Release);
                self.mission_accounts_changed();
                if held {
                    if provider == ProviderKind::Claude {
                        self.forget_claude_login(account_id);
                        self.forget_resets(account_id);
                    } else if provider == ProviderKind::Antigravity {
                        crate::slot_switch::clear_switch_notification(self, account_id);
                    }
                    crate::home::usage::items::provider_held(self, &account, reason);
                } else if provider == ProviderKind::Claude {
                    crate::claude_login::notify(self, account_id, &account.label, now, None);
                } else {
                    crate::home::usage::items::sign_in_needed(self, &account);
                }
                self.emit_event(PoolEvent::AccountUpdated(account));
            }
            return Ok(());
        }
        if provider == ProviderKind::Antigravity
            && reason == "Antigravity third-party usage limit reached"
        {
            self.record_third_party_limit(session_id, account_id).await;
        } else if self
            .note_refusal(account_id, Some((session_id, provider, reason)), None)
            .await
        {
            self.record_limit_reached(account_id, provider).await;
        }
        Ok(())
    }

    fn holds_login(
        ledger: &PoolLedger,
        session: &vapor_proto::SessionId,
        account: &AccountId,
        provider: ProviderKind,
        now: u64,
    ) -> bool {
        ledger.leases().any(|lease| {
            &lease.session_id == session
                && &lease.account_id == account
                && lease.provider == provider
                && lease.expires_at_secs > now
        })
    }

    /// The top-level windows can belong to Gemini. Use only the third-party
    /// meter for history, leaving any existing login limit or hold untouched.
    async fn record_third_party_limit(
        &self,
        session: &vapor_proto::SessionId,
        account_id: &AccountId,
    ) {
        let now = Self::now_secs();
        let usage = {
            let ledger = self.inner.ledger.read().await;
            if !Self::holds_login(&ledger, session, account_id, ProviderKind::Antigravity, now) {
                return;
            }
            ledger
                .get_account(account_id)
                .and_then(|row| row.usage.as_ref())
                .and_then(|usage| {
                    usage
                        .groups
                        .iter()
                        .find(|g| vapor_providers::antigravity::is_third_party_group(g))
                })
                .map(|group| vapor_proto::UsageSnapshot {
                    five_hour: group.five_hour.clone(),
                    weekly: group.weekly.clone(),
                    ..Default::default()
                })
        };
        let mut mark = vapor_core::quota_history::limit_reached(
            account_id,
            ProviderKind::Antigravity,
            usage.as_ref(),
            now,
        );
        mark.group = Some("3p".into());
        self.record_quota_marks(&[mark]);
    }

    pub(crate) async fn note_manager_limit(
        &self,
        account_id: &AccountId,
        model: vapor_proto::home::Family,
    ) {
        self.note_refusal(account_id, None, Some(model)).await;
    }

    /// A shared limit in the reset tests, without a live wrapper.
    #[cfg(test)]
    pub(crate) async fn note_login_limit(&self, account_id: &AccountId) {
        self.note_refusal(account_id, None, None).await;
    }

    /// Whether this report should enter the quota history.
    async fn note_refusal(
        &self,
        account_id: &AccountId,
        report: Option<(&vapor_proto::SessionId, ProviderKind, &str)>,
        manager_model: Option<vapor_proto::home::Family>,
    ) -> bool {
        use vapor_providers::claude_usage;
        let (updated, model_only) = {
            let mut ledger = self.inner.ledger.write().await;
            let now = Self::now_secs();
            if let Some((session, provider, _)) = report
                && !Self::holds_login(&ledger, session, account_id, provider, now)
            {
                return false;
            }
            let Some(mut row) = ledger.get_account(account_id).cloned() else {
                return false;
            };
            if row.provider == ProviderKind::Codex
                && manager_model.is_none()
                && self.resets().covers_codex_report(
                    &ledger,
                    &row,
                    report.map(|(session, _, _)| session),
                    now,
                )
            {
                return false;
            }
            let named = if let Some(model) = manager_model {
                // A manager runs a specific model, even when another model is already full.
                if !vapor_providers::model_cache::note_refusal(&mut row, model, now) {
                    return true;
                }
                true
            } else {
                row.provider == ProviderKind::Claude
                    && report.is_some_and(|(_, provider, reason)| {
                        provider == ProviderKind::Claude
                            && claude_usage::note_model_refusal(&mut row, reason, now)
                    })
            };
            if named {
                ledger.upsert_account(row.clone());
                (Some(row), true)
            } else {
                if report.is_some() && claude_usage::only_model_limit(&row, now) {
                    // The meter already excludes the refused model.
                    return true;
                }
                let until = vapor_core::ranking::limit_seen_until(&row, now);
                (ledger.note_account_limit(account_id, until, now), false)
            }
        };
        if let Some(stored) = updated {
            self.inner
                .runtime
                .limit_persist_pending
                .store(true, Ordering::Release);
            self.mission_accounts_changed();
            self.emit_event(PoolEvent::AccountUpdated(stored));
            if !model_only {
                self.reset_at_limit(account_id);
            }
        }
        true
    }

    /// Keeps usage resets and reached limits in the harness's quota history, and
    /// records a `harness.limit.reset` event for each reset the history took. A
    /// failed write is logged: the history is for reading later, and routing never
    /// waits on it.
    pub(crate) fn record_quota_marks(&self, marks: &[vapor_proto::HarnessQuotaMark]) {
        if marks.is_empty() {
            return;
        }
        let stored = self
            .vapor_store()
            .map_err(|e| e.to_string())
            .and_then(|db| db.record_quota_marks_at(marks, Self::now_secs()));
        // Log only the resets the history took: a repeat it dropped is already logged.
        match stored {
            Ok(added) => crate::events_v2::record_limit_resets(self, &added),
            Err(err) => eprintln!("vapord: could not keep the quota history: {err}"),
        }
    }

    /// Keeps a usage limit a session reported in the harness's quota history, with
    /// the window that was full in the harness's last usage reading.
    pub(crate) async fn record_limit_reached(
        &self,
        account_id: &AccountId,
        provider: ProviderKind,
    ) {
        let usage = {
            let ledger = self.inner.ledger.read().await;
            ledger
                .get_account(account_id)
                .and_then(|row| row.usage.clone())
        };
        let mark = vapor_core::quota_history::limit_reached(
            account_id,
            provider,
            usage.as_ref(),
            Self::now_secs(),
        );
        self.record_quota_marks(&[mark]);
    }

    /// The harness quota history from `since_secs` on, for one harness or all, with
    /// totals for each harness window.
    pub(crate) fn quota_history(
        &self,
        account_id: Option<&AccountId>,
        since_secs: u64,
    ) -> io::Result<vapor_proto::HarnessQuotaHistory> {
        let db = self.vapor_store()?;
        let now = Self::now_secs();
        let marks = db
            .load_quota_marks(account_id, since_secs)
            .map_err(io::Error::other)?;
        let mut limits = db
            .session_limits(account_id, since_secs, now)
            .map_err(io::Error::other)?;
        for limit in &mut limits.exceptions {
            limit.task_id = self.task_id_for_session(&limit.session_id);
        }
        Ok(vapor_proto::HarnessQuotaHistory {
            generated_at_secs: now,
            session_limits: Some(limits),
            since_secs,
            summaries: vapor_core::quota_history::summarize(&marks),
            marks,
        })
    }

    /// Serializes report acceptance through its routing effect and snapshot write.
    pub(crate) async fn lock_applying_reports(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.runtime.applying_reports.lock().await
    }

    /// Retries a failed snapshot write without replaying the report that cooled a harness.
    pub(crate) async fn persist_reported_limits(&self) -> io::Result<()> {
        let pending = &self.inner.runtime.limit_persist_pending;
        if pending.swap(false, Ordering::AcqRel)
            && let Err(error) = self.persist().await
        {
            pending.store(true, Ordering::Release);
            return Err(error);
        }
        Ok(())
    }

    /// Returns harnesses whose limit seen in a session, or hold until a time, reached its
    /// reset to routing.
    pub async fn expire_limits(&self) -> io::Result<()> {
        let lifted = self
            .inner
            .ledger
            .write()
            .await
            .expire_limits(Self::now_secs());
        if !lifted.is_empty() {
            self.persist().await?;
            self.mission_accounts_changed();
            for stored in lifted {
                self.emit_event(PoolEvent::AccountUpdated(stored));
            }
        }
        Ok(())
    }

    /// Releases an operator hold after checking the current local Claude login.
    pub async fn unhold_account(
        &self,
        account_id: &AccountId,
    ) -> io::Result<Option<AccountRecord>> {
        use vapor_providers::claude_auth;
        let (revision, profile) = {
            let ledger = self.inner.ledger.read().await;
            let Some(row) = ledger.get_account(account_id) else {
                return Ok(None);
            };
            // [usage.actions] Only a saved pause can be resumed. A delayed answer
            // must leave a more recent limit, sign-out, or provider restriction alone.
            if !vapor_core::ranking::operator_hold(&row.readiness) {
                return Ok(Some(row.clone()));
            }
            let held = vapor_providers::interrupted::account_held(row);
            let home = self.effective_home_dir();
            let profile = if held || !crate::trail::local_enrollment(row, self.host_id()) {
                None
            } else if let Some(path) = claude_auth::enrolled_profile(row, &home) {
                Some(Some(path.to_path_buf()))
            } else {
                claude_auth::enrolled_default(row, &home).then_some(None)
            };
            (ledger.account_revision(account_id), profile)
        };
        let verify_usage = profile.is_some();
        let native = match profile {
            Some(path) => {
                let bin = claude_auth::bin();
                let status = async {
                    match path {
                        Some(path) => crate::trail::claude_status(&bin, &path).await,
                        None => crate::trail::claude_default_status(&bin).await,
                    }
                };
                // The person's command waits five seconds for the whole answer.
                let status = tokio::time::timeout(Duration::from_secs(3), status).await;
                Some(claude_auth::readiness(status.ok().flatten().as_ref()))
            }
            None => None,
        };
        let updated = {
            let mut ledger = self.inner.ledger.write().await;
            if ledger.account_revision(account_id) != revision {
                return Ok(ledger.get_account(account_id).cloned());
            }
            let updated = claude_auth::finish_unhold(
                &mut ledger,
                account_id,
                revision,
                native,
                Self::now_secs(),
            );
            if verify_usage {
                self.usage_payers().require_fresh(account_id);
            }
            updated
        };
        if let Some(ref stored) = updated {
            self.persist().await?;
            self.mission_accounts_changed();
            self.emit_event(PoolEvent::AccountUpdated(stored.clone()));
            crate::events_v2::record_harness_changed(
                self,
                "harness.released",
                account_id,
                &crate::tokens::Writer::Person,
            );
            // [limit.switch] A hold can span a change of payer. Ask for a
            // reading after the release and keep the login out of automatic
            // switches until its own meter answers. The command need not wait.
            if verify_usage && stored.readiness == AccountReadiness::Ready && stored.usage.is_none()
            {
                let _ = self.probe_local_usage_shared(Duration::ZERO).await;
            }
        }
        Ok(updated)
    }

    /// Removes an account from the pool ledger (never deleting any profile directory on disk).
    ///
    /// Revokes active leases when `force == true` or returns `Err(RemoveAccountError::ActiveSessions(n))`
    /// if active sessions exist and `force == false`. On success, persists `pool.json`, broadcasts
    /// `PoolEvent::Snapshot`, and returns the number of revoked leases.
    pub async fn remove_account(
        &self,
        account_id: &AccountId,
        force: bool,
    ) -> Result<u32, RemoveAccountStateError> {
        let (login, revoked) = {
            let mut ledger = self.inner.ledger.write().await;
            let login = ledger.accounts().find(|login| login.id == *account_id);
            let login = login.filter(|login| login.shared_with().is_some()).cloned();
            let revoked = ledger.remove_account(account_id, force);
            (login, revoked.map_err(RemoveAccountStateError::Ledger)?)
        };
        if let Some(login) = login {
            self.usage_notes().login_left(login);
        }

        self.forget_resets(account_id);
        self.forget_claude_login(account_id);
        crate::slot_switch::clear_switch_notification(self, account_id);
        self.persist().await.map_err(RemoveAccountStateError::Io)?;
        crate::events_v2::record_harness_removed(self, account_id);
        let snapshot = self.snapshot().await;
        self.emit_event(PoolEvent::Snapshot(snapshot));

        Ok(revoked.len() as u32)
    }

    pub(crate) async fn invalidate_native_login(&self) -> crate::agy_login::LoginCache {
        self.inner.runtime.native_login.write().await.clear()
    }

    // Both a meter pass and a switch can discover the same outside sign-in.
    // Take the file lock before the ledger lock, as for enrollment.
    pub(crate) async fn lock_native_login(
        &self,
        moving: bool,
    ) -> (
        Option<tokio::sync::OwnedMutexGuard<()>>,
        tokio::sync::OwnedRwLockWriteGuard<PoolLedger>,
    ) {
        let writer = if moving && self.inner.state_path.is_some() {
            Some(self.inner.persist_lock.clone().lock_owned().await)
        } else {
            None
        };
        (writer, self.inner.ledger.clone().write_owned().await)
    }

    pub(crate) async fn save_native_login(
        &self,
        writer: tokio::sync::OwnedMutexGuard<()>,
        mut live: tokio::sync::OwnedRwLockWriteGuard<PoolLedger>,
        next: PoolLedger,
    ) -> io::Result<()> {
        let path = self
            .inner
            .state_path
            .clone()
            .expect("file writer has a path");
        let file = self.pool_file(&next)?;
        crate::blocking::run(move || {
            let _writer = writer;
            save_snapshot_atomic(&path, &file)?;
            *live = next;
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn refresh_native_login(
        &self,
        accounts: &[AccountRecord],
        active: Option<(&AccountRecord, u64)>,
        bin: &str,
        home: &Path,
        stamp: Option<crate::agy_login::SignInStamp>,
    ) -> Option<crate::agy_login::Check> {
        use crate::agy_login::{CachedLogin, Check, observe, registered};
        let (row, generation) = active?;
        let cache = self.inner.runtime.native_login.try_read().ok()?;
        if self.switching_antigravity() || cache.generation != generation {
            return None;
        }
        // A display name can wait. A named login needs an address for this meter.
        if registered(row).is_none()
            && let Some(reading) = cache.reading.as_ref()
            && reading.stamp == stamp
            && reading.fresh_for_probe(row)
        {
            return Check::new(accounts, self.host_id(), row, generation, reading.clone());
        }
        drop(cache);
        let login = if stamp.is_some() {
            crate::agy_login::observe_meter(bin, home).await
        } else {
            observe(bin, home).await
        };
        let reading = CachedLogin::new(row, login, stamp);
        Check::new(accounts, self.host_id(), row, generation, reading)
    }

    /// Keep the live task identity fixed through a session-control handoff or settings
    /// transaction. Reattachment uses the write side of this same lock.
    #[track_caller]
    pub(crate) fn with_approval_task<T>(
        &self,
        id: &str,
        operation: impl FnOnce(&TaskRecord) -> T,
    ) -> Option<T> {
        let tasks = self.inner.tasks.read().ok()?;
        Some(operation(tasks.by_id(id)?))
    }

    pub(crate) fn approval_controls(&self) -> &crate::session_approval::Sessions {
        &self.inner.runtime.approval_controls
    }

    pub(crate) fn hook_judge_standby(&self) -> &StdMutex<vapor_providers::judge::JudgeStandby> {
        &self.inner.runtime.hook_judge_standby
    }

    pub(crate) async fn account(&self, id: &AccountId) -> Option<AccountRecord> {
        self.inner.ledger.read().await.get_account(id).cloned()
    }

    pub(crate) async fn accounts(&self) -> Vec<AccountRecord> {
        self.inner
            .ledger
            .read()
            .await
            .accounts_at(Self::now_secs())
            .collect()
    }

    /// Home must not wait for a claim or count its credit while the decision is in flight.
    pub(crate) fn auto_claim_after(&self, id: &AccountId) -> u64 {
        self.inner
            .runtime
            .auto_claims
            .try_lock()
            .map_or(u64::MAX, |claims| claims.get(id).copied().unwrap_or(0))
    }

    /// Records an automatic attempt unless one is already inside the cooldown.
    pub(crate) async fn begin_auto_claim(&self, id: &AccountId, revision: u64, now: u64) -> bool {
        let mut claims = self.inner.runtime.auto_claims.lock().await;
        let ledger = self.inner.ledger.read().await;
        if ledger.account_revision(id) != Some(revision) {
            return false;
        }
        if claims.get(id).is_some_and(|after| now < *after) {
            return false;
        }
        let cooldown = vapor_providers::codex_rpc::AUTO_CLAIM_COOLDOWN_SECS;
        claims.insert(id.clone(), now.saturating_add(cooldown));
        true
    }

    /// Sets when the next automatic attempt may start.
    pub(crate) async fn wait_to_claim(&self, id: &AccountId, after: u64) {
        let mut claims = self.inner.runtime.auto_claims.lock().await;
        claims.insert(id.clone(), after);
    }

    /// Keeps the local login shown for native Codex profiles ahead of its 15-minute expiry.
    async fn refresh_native_codex_display(
        &self,
        rows: &[AccountRecord],
        bin: &str,
        home: &Path,
        now: u64,
    ) {
        // Native helpers consult the OS user's keychain, so another home is not inspected.
        if !cfg!(test) && std::env::var_os("HOME").is_none_or(|own| Path::new(&own) != home) {
            return;
        }
        // An explicit sync captures the same observations.
        let Ok(_import) = self.inner.runtime.account_import_lock.try_lock() else {
            return;
        };
        let displays = &self.inner.runtime.native_codex_displays;
        let mut profiles: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.provider == ProviderKind::Codex
                    && row.readiness != AccountReadiness::SignedOut
                    && row.config_dir.as_deref().is_some_and(|dir| {
                        let path = Path::new(dir);
                        path.is_absolute() && path.join("auth.json").is_file()
                    })
            })
            .cloned()
            .collect();
        let compare = profiles.len() > 1;
        {
            let mut cached = displays.write().await;
            cached.retain(|d| {
                (!compare || d.comparison_attempted())
                    && profiles.iter().any(|row| d.fresh_for_probe(row, now))
            });
            profiles.retain(|row| !cached.iter().any(|d| d.id() == &row.id));
        }
        if profiles.is_empty() {
            return;
        }
        let bin = bin.to_owned();
        let batch = crate::blocking::run(move || {
            vapor_providers::onboarding::codex_displays(&profiles, &bin, now, compare)
        })
        .await
        .unwrap_or_default();
        displays.write().await.extend(batch);
    }

    /// Probes local usage for all enrolled accounts, upserts updated usage into the ledger,
    /// persists `pool.json`, broadcasts `PoolEvent::AccountUpdated` and `PoolEvent::UsageObserved`
    /// for each updated account, and returns the updated [`PoolSnapshot`].
    pub async fn probe_local_usage(&self) -> io::Result<PoolSnapshot> {
        let home_dir = self.effective_home_dir();
        self.probe_local_usage_with_home(&home_dir).await
    }

    /// Asks for a usage pass on behalf of a client, and waits up to `wait` for it. The
    /// pass belongs to the daemon, not the request: it starts at once or follows the one in
    /// flight, and runs to its end if the client stops waiting. A pass run inside the
    /// request is dropped half done when its client gives up, and on a busy machine none
    /// ever finishes.
    /// `Ok(false)` when the wait ended first.
    pub async fn probe_local_usage_shared(&self, wait: Duration) -> io::Result<bool> {
        use crate::shared_pass::Joined;
        self.subscription_access()?;
        let state = self.clone();
        let pass = move || {
            let state = state.clone();
            async move {
                state
                    .probe_local_usage()
                    .await
                    .map(drop)
                    .map_err(|e| e.to_string())
            }
        };
        match self.inner.runtime.usage_pass.join(wait, pass).await {
            Joined::Finished => Ok(true),
            Joined::StillRunning => Ok(false),
            Joined::Failed(why) => Err(io::Error::other(why)),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_read_logins(&self) -> bool {
        self.inner.runtime.usage_pass.has_begun()
    }

    async fn meter_current(
        &self,
        id: &AccountId,
        revision: u64,
        usage: &vapor_proto::UsageSnapshot,
    ) -> bool {
        let ledger = self.inner.ledger.read().await;
        ledger.account_revision(id) == Some(revision)
            && ledger.get_account(id).and_then(|row| row.usage.as_ref()) == Some(usage)
    }

    // Persistence and Trail can yield after the meter is stored. Recheck after
    // each callback and release the ledger before calling any subscriber.
    async fn publish_meter(
        &self,
        captured: &AccountRecord,
        revision: u64,
        source: MeterUpdate,
        mut emit: impl FnMut(PoolEvent),
    ) {
        let stored = {
            let ledger = self.inner.ledger.read().await;
            if ledger.account_revision(&captured.id) != Some(revision) {
                return;
            }
            let row = ledger.get_account(&captured.id).expect("enrolled harness");
            // A reset replaces the captured meter. A probe offers its own sample only.
            if source != MeterUpdate::Reset && row.usage != captured.usage {
                return;
            }
            let mut row = row.clone();
            if source == MeterUpdate::Enrollment {
                // Scoped facets come from the store after persistence. Keep current lease counts.
                row.facets.clone_from(&captured.facets);
            }
            row
        };
        emit(PoolEvent::AccountUpdated(stored.clone()));
        if source == MeterUpdate::Readiness {
            return;
        }
        let Some(usage) = stored.usage else { return };
        if source != MeterUpdate::Enrollment {
            if !self.meter_current(&stored.id, revision, &usage).await {
                return;
            }
            emit(PoolEvent::UsageObserved {
                account_id: stored.id.clone(),
                provider: stored.provider,
                usage: usage.clone(),
            });
            crate::home::usage::keep_reading(self, &stored.id, &usage).await;
        }
        if matches!(source, MeterUpdate::Probe | MeterUpdate::Enrollment)
            && usage.earned_reset_available
            && self.meter_current(&stored.id, revision, &usage).await
        {
            emit(PoolEvent::ResetEligible {
                account_id: stored.id.clone(),
                provider: stored.provider,
                claim_url: None,
            });
            self.spawn_reset_hook(stored.id, stored.provider, None, Some((revision, usage)));
        }
    }

    /// Like [`Self::probe_local_usage`], using an explicit `home_dir`.
    pub async fn probe_local_usage_with_home(&self, home_dir: &Path) -> io::Result<PoolSnapshot> {
        self.probe_with_programs(home_dir, &crate::probe::Programs::installed())
            .await
    }

    /// Like [`Self::probe_local_usage_with_home`], using explicit CLI binary paths (useful for tests).
    #[cfg(test)]
    pub(crate) async fn probe_local_usage_with_home_and_bins(
        &self,
        home_dir: &Path,
        agy_bin: &str,
        claude_bin: &str,
        codex_bin: &str,
    ) -> io::Result<PoolSnapshot> {
        self.probe_with_programs(
            home_dir,
            &crate::probe::programs(agy_bin, claude_bin, codex_bin),
        )
        .await
    }

    pub(crate) async fn probe_with_programs(
        &self,
        home_dir: &Path,
        programs: &crate::probe::Programs,
    ) -> io::Result<PoolSnapshot> {
        let mut guard = self.inner.probe_lock.lock().await;
        *guard = None;
        self.probe_locked(home_dir, programs, readings::Request::All)
            .await
    }

    async fn probe_locked(
        &self,
        home_dir: &Path,
        programs: &crate::probe::Programs,
        request: readings::Request<'_>,
    ) -> io::Result<PoolSnapshot> {
        self.subscription_access()?;
        self.expire_limits().await?;
        let now = Self::now_secs();
        let (mut accounts, mut revisions, generation) = {
            let ledger = self.inner.ledger.read().await;
            // Capture the generation before either command starts. A switch
            // can invalidate the meter without editing either registration.
            let generation = self
                .inner
                .runtime
                .native_login
                .try_read()
                .ok()
                .filter(|_| !self.switching_antigravity())
                .map(|cache| cache.generation);
            (
                ledger.snapshot(now).accounts,
                ledger.account_revisions(),
                generation,
            )
        };
        let (rotation, mut readings) = match request {
            readings::Request::All => (None, None),
            readings::Request::Rotation(chosen) => (Some(chosen), None),
            readings::Request::Refresh {
                provider,
                selected,
                fresh,
            } => {
                selected.extend(
                    accounts
                        .iter()
                        .filter(|row| row.provider == provider && self.local_login(row))
                        .filter_map(|row| Some((row.id.clone(), *revisions.get(&row.id)?))),
                );
                if selected.is_empty() {
                    return Ok(self.snapshot().await);
                }
                (Some(&*selected), Some(fresh))
            }
        };
        // A held or replaced profile must not inherit a native command
        // selected before we acquired the lock or spawned the pass.
        let eligible = rotation.map(|selected| {
            selected
                .iter()
                .filter(|(id, revision)| revisions.get(*id) == Some(*revision))
                .map(|(id, _)| id.clone())
                .collect::<BTreeSet<_>>()
        });
        let rotation = eligible.as_ref();

        // Profile probes run on this machine. Remote pins cannot identify a local login.
        let owner = crate::agy_login::native_index(&accounts, self.host_id())
            .map(|i| accounts[i].id.clone())
            .filter(|id| rotation.is_none_or(|ids| ids.contains(id)))
            .filter(|_| generation.is_some() && !self.switching_antigravity());
        accounts.retain(|row| {
            (row.provider != ProviderKind::Antigravity || row.has_agy_profile() || owner.is_some())
                && crate::trail::local_enrollment(row, self.host_id())
        });
        let active = accounts.iter().find(|row| Some(&row.id) == owner.as_ref());
        let trail = crate::trail::executable();
        let agy_bin = programs.get(ProviderKind::Antigravity);
        let claude_bin = programs.get(ProviderKind::Claude);
        let codex_bin = programs.get(ProviderKind::Codex);
        let meters = crate::probe::probe_observations(
            &accounts,
            home_dir,
            now,
            programs,
            crate::probe::ProbeScope {
                collect_identity: true,
                refresh: readings.is_some(),
                rotation,
                payers: Some(self.usage_payers()),
                plans: Some(&self.usage_notes().plans),
            },
        );
        // The meter and status run separately. If the sign-in changes between
        // them, neither answer tells us who owned the other.
        let stamp = active.and_then(|_| crate::agy_login::SignInStamp::read(home_dir));
        let (mut pass, check, ()) = tokio::join!(
            meters,
            self.refresh_native_login(&accounts, active.zip(generation), agy_bin, home_dir, stamp),
            async {
                if rotation.is_none() {
                    self.refresh_native_codex_display(&accounts, codex_bin, home_dir, now)
                        .await;
                }
            },
        );
        // A client that is signed out, or too slow, names nobody. Its reading then counts for
        // nobody, and the screen has to say why the last one is old.
        let nameless = active
            .filter(|row| check.is_none() && crate::agy_login::registered(row).is_some())
            .map(|_| "Antigravity didn't say who is signed in".to_owned());
        let check = check.filter(|_| stamp == crate::agy_login::SignInStamp::read(home_dir));
        let mut native_trouble = active
            .and_then(|row| pass.trouble.remove(&row.id))
            .or(nameless);
        let (mut updated, logins) = (pass.observations, pass.logins);
        let mut catalogs = Vec::new();
        let mut native_codex = Vec::new();
        let mut codex_plans = BTreeMap::new();
        let mut bindings = HashMap::new();
        let mut changed = BTreeSet::new();
        let mut local_logins = BTreeMap::new();
        let mut needs_seat_comparison = false;
        let mut quota_marks = Vec::new();
        let staging = check.as_ref().is_some_and(crate::agy_login::Check::changed);
        let mut owner_read = false;
        if !updated.is_empty() || check.is_some() {
            let mut saved = false;
            let mut outside_sign_in = None;
            let stored_accounts = {
                let (writing, mut live) = self.lock_native_login(staging).await;
                let mut cache = self.inner.runtime.native_login.write().await;
                let check = check.filter(|c| {
                    !self.switching_antigravity()
                        && c.current(&live, self.host_id(), &revisions, &cache)
                });
                let writing = writing.filter(|_| check.is_some());
                let mut next = writing.as_ref().map(|_| live.clone());
                let ledger = next.as_mut().unwrap_or(&mut live);
                let mut stored = Vec::with_capacity(updated.len());
                if let Some(c) = &check {
                    if let Some(owner) = &c.owner
                        && let Some(why) = native_trouble.take()
                    {
                        pass.trouble.insert(owner.clone(), why);
                    }
                    if c.changed()
                        || updated
                            .iter()
                            .any(|r| r.native && r.account.id == c.previous)
                    {
                        c.apply(ledger, &cache, now);
                        if let Some(owner) = &c.owner {
                            revisions
                                .insert(owner.clone(), ledger.account_revision(owner).unwrap());
                        }
                    }
                    self.note_unmatched_login(c.unmatched_address(), c.reading.stamp);
                }
                crate::agy_login::assign_meter(check.as_ref(), ledger, &mut updated);
                let anonymous_meter = updated.iter().any(|r| r.anonymous_agy);
                for crate::probe::Observation {
                    mut account,
                    catalog,
                    model_usage,
                    identity,
                    anonymous_agy: _,
                    subscription,
                    codex_plan,
                    native,
                    renewed,
                    login,
                    summary_windows,
                    codex_included,
                    payer,
                    banked,
                } in updated
                {
                    // Only a reading from the provider's own client is fresh at `now`.
                    let native_reading = native;
                    let native_claude = native && account.provider == ProviderKind::Claude;
                    let native_agy = native && account.provider == ProviderKind::Antigravity;
                    let private_agy = account.has_agy_profile();
                    let native = native && account.provider == ProviderKind::Codex;
                    if revisions.get(&account.id).copied() != ledger.account_revision(&account.id) {
                        continue;
                    }
                    let Some(current) = ledger.get_account(&account.id) else {
                        continue;
                    };
                    if readings::incomplete(current, &account, Self::now_secs(), readings.is_some())
                    {
                        continue;
                    }
                    let previous_usage = current.usage.clone();
                    // A claim can read a login after this pass did. A clock that was ahead must
                    // not keep every later reading out.
                    if let (Some(last), Some(read)) = (&previous_usage, &account.usage)
                        && last.observed_at_secs > read.observed_at_secs
                        && last.observed_at_secs <= Self::now_secs()
                    {
                        continue;
                    }
                    let before = accounts
                        .iter()
                        .find(|r| r.id == account.id)
                        .expect("probed enrollment");
                    if (matches!(account.provider, ProviderKind::Claude | ProviderKind::Grok)
                        || private_agy)
                        && current.readiness != before.readiness
                    {
                        continue;
                    }
                    catalogs.extend(catalog);
                    let private_sign_in = private_agy && !native_agy;
                    let clear =
                        (matches!(account.provider, ProviderKind::Claude | ProviderKind::Grok)
                            || (private_sign_in
                                && account.readiness == AccountReadiness::SignedOut))
                            && account.usage.is_none()
                            && current.usage.is_some()
                            && current.usage == before.usage;
                    // A cached reading can shorten a meter deadline too.
                    // Only a native observation may authorize a credit claim.
                    let previous_limit = if account.provider == ProviderKind::Codex {
                        vapor_core::lease::account_quota_deadline(current, now)
                    } else {
                        None
                    };
                    // A concurrent claim can replace the meter the probe compared against.
                    let renewed = renewed
                        && current.usage == before.usage
                        && current.readiness == before.readiness;
                    // An unconfirmed refusal lasts until Claude next reports room.
                    let clear_claude_pause = native_claude
                        && current.readiness == before.readiness
                        && crate::probe::claude_session_can_resume(current, &account, now);
                    let clear_agy_third_party_limit = native_agy
                        && current.readiness == before.readiness
                        && crate::probe::antigravity_third_party_only_session_limit(
                            current, &account, now,
                        );
                    let renewed_agy = native_agy
                        && current.readiness == before.readiness
                        && account.usage.as_ref().is_some_and(|usage| {
                            crate::probe::antigravity_windows_renewed(current, usage, now)
                        });
                    // Only a fresh meter for this login can restore it.
                    let agy_restored = native_agy
                        && (vapor_providers::interrupted::account_held(current)
                            || *vapor_core::lease::provider_readiness(current)
                                == AccountReadiness::SignedOut
                            || (private_agy
                                && *vapor_core::lease::provider_readiness(current)
                                    == crate::probe::unverified_agy()))
                        && account.usage.as_ref().is_some_and(|usage| {
                            usage.five_hour.is_some() || usage.weekly.is_some()
                        });
                    let codex_out = vapor_providers::onboarding::signed_out_of_codex();
                    let left = account.provider == ProviderKind::Codex
                        && account.readiness == codex_out
                        && current.readiness == before.readiness;
                    let hold_lifted = native
                        && account.readiness == AccountReadiness::Ready
                        && vapor_providers::interrupted::account_held(current);
                    let came_back = hold_lifted
                        || native && *vapor_core::lease::provider_readiness(current) == codex_out;
                    let update_readiness =
                        matches!(account.provider, ProviderKind::Claude | ProviderKind::Grok)
                            && account.readiness != current.readiness;
                    if left {
                        // Nobody gets the login back by waiting for its limit to end.
                        ledger.confirm_account_quota_reset(&account.id);
                    }
                    let mut updated = (update_readiness || private_sign_in || left)
                        .then(|| {
                            ledger.observe_account_readiness(&account.id, account.readiness.clone())
                        })
                        .flatten();
                    let several = ledger
                        .accounts()
                        .any(|a| a.provider == ProviderKind::Codex && a.id != account.id);
                    if came_back && several && account.provider == ProviderKind::Codex {
                        // Someone may have signed in to the login of another profile.
                        if hold_lifted {
                            updated = ledger.observe_account_readiness(
                                &account.id,
                                vapor_providers::onboarding::checking_codex_seat(),
                            );
                        }
                        needs_seat_comparison = true;
                    } else if came_back || agy_restored {
                        let ready = AccountReadiness::Ready;
                        updated = ledger.observe_account_readiness(&account.id, ready);
                    }
                    if renewed || clear_claude_pause || clear_agy_third_party_limit || renewed_agy {
                        updated = ledger.confirm_account_quota_reset(&account.id);
                        needs_seat_comparison |= native && updated.is_some() && several;
                    }
                    if let Some(ends) = banked {
                        let by_vapor = true;
                        let banked = crate::home::usage::Banked { ends, by_vapor };
                        self.usage_notes().bank(&account.id, banked);
                    }
                    let fresh = account.usage.is_some();
                    if account.provider == ProviderKind::Claude
                        && let Some(usage) = &mut account.usage
                    {
                        let offer = self.usage_notes().offer(&account.id, now);
                        usage.earned_reset_available = offer.is_some();
                    }
                    // [missions.reserve] Verify the same reading we put in the ledger.
                    // A cached profile or paid balance revokes it even with identical usage.
                    self.usage_notes().note_mission_meter(
                        &account,
                        native_reading && (!native || codex_included),
                        summary_windows,
                    );
                    if let Some(usage) = account.usage {
                        // A cached reading can predate the stored one, so a fall in use
                        // between them is no reset. Time a reset by this probe: a
                        // reading can carry an older clock forward.
                        let subscription = if native_agy
                            && !private_agy
                            && identity.as_ref().is_none_or(|seat| seat.plan.is_none())
                        {
                            check
                                .as_ref()
                                .filter(|c| c.owner.as_ref() == Some(&account.id))
                                .and_then(|c| c.reading.subscription())
                                .or(subscription)
                        } else {
                            subscription
                        };
                        let switched = self.usage_payers().note(&account.id, payer);
                        let changed_plan = self.usage_notes().plans.observe(
                            &account.id,
                            account.provider,
                            &usage,
                            subscription,
                            previous_usage.is_some() && !switched,
                        );
                        if let Some(plan) = codex_plan {
                            codex_plans.insert(account.id.clone(), plan);
                        }
                        if native_reading && !changed_plan {
                            quota_marks.extend(vapor_core::quota_history::detect_resets(
                                &account.id,
                                account.provider,
                                previous_usage.as_ref(),
                                &usage,
                                now,
                                vapor_proto::QuotaResetCause::Observed,
                            ));
                        }
                        updated = ledger.update_account_usage(&account.id, usage);
                        // A limit that a session reached belongs to the account it ran on.
                        if switched {
                            updated = ledger.confirm_account_quota_reset(&account.id).or(updated);
                            self.forget_offers(&account.id);
                        }
                    } else if clear {
                        updated = ledger.clear_account_usage(&account.id);
                    }
                    let synced = ledger.sync_meter_readiness(&account.id, now);
                    let recheck = vapor_providers::onboarding::defer_early_recovery(
                        ledger,
                        &account.id,
                        previous_limit,
                        now,
                    );
                    needs_seat_comparison |= recheck;
                    if synced || recheck {
                        updated = ledger.get_account(&account.id).cloned();
                    }
                    if let Some(row) = updated {
                        let version = ledger.account_revision(&row.id).expect("enrolled account");
                        if native_reading
                            && fresh
                            && let Some(readings) = readings.as_deref_mut()
                            && let Some(usage) = &row.usage
                        {
                            readings.insert(row.id.clone(), (version, usage.clone(), model_usage));
                        }
                        if native {
                            native_codex.push((row.id.clone(), version));
                        }
                        if fresh && let Some(login) = login {
                            local_logins.insert(row.id.clone(), (version, login));
                        }
                        stored.push((row, identity, fresh, version, summary_windows));
                    }
                }
                if let Some(c) = check {
                    if c.changed()
                        && ledger.account_revision(&c.previous)
                            != revisions.get(&c.previous).copied()
                    {
                        for id in std::iter::once(&c.previous).chain(&c.owner) {
                            if !stored.iter().any(|(row, ..)| &row.id == id) {
                                let row = ledger.get_account(id).unwrap().clone();
                                let version = ledger.account_revision(id).unwrap();
                                stored.push((row, None, false, version, None));
                            }
                        }
                    }
                    owner_read = stored
                        .iter()
                        .any(|(row, _, fresh, ..)| *fresh && Some(&row.id) == c.owner.as_ref());
                    if !stored.is_empty()
                        && let (Some(writer), Some(next)) = (writing, next)
                    {
                        self.save_native_login(writer, live, next).await?;
                        saved = true;
                    }
                    if let Some(owner) = c.owner {
                        if owner != c.previous {
                            outside_sign_in = Some((c.previous, owner));
                        }
                        cache.reading = Some(c.reading.for_display(anonymous_meter));
                    } else {
                        cache.reading = None;
                    }
                }
                stored
            };

            if !catalogs.is_empty() {
                let home = home_dir.to_owned();
                // Model discovery is best effort. A cache write must never
                // keep a sign-out or a new limit out of the saved pool.
                let _ = crate::blocking::run(move || {
                    vapor_providers::model_cache::ObservedCatalog::record(&home, now, catalogs)
                })
                .await;
            }
            // The history lives in the store, apart from `pool.json`: keep it even
            // when the snapshot write below fails.
            self.record_quota_marks(&quota_marks);
            if !saved && !stored_accounts.is_empty() {
                self.persist().await?;
            }
            if let Some((from, to)) = outside_sign_in {
                self.record_outside_sign_in(&from, &to);
            }
            for (stored, identity, fresh, revision, summary_windows) in stored_accounts {
                if let Some((email, plan)) = codex_plans.remove(&stored.id)
                    && let Some(meter) = &stored.usage
                    && self.meter_current(&stored.id, revision, meter).await
                    && let Some(display) = self
                        .inner
                        .runtime
                        .native_codex_displays
                        .write()
                        .await
                        .iter_mut()
                        .find(|d| d.id() == &stored.id)
                {
                    display.observe_plan(&stored, &email, plan, now);
                }
                if rotation.is_some() {
                    changed.insert(stored.id.clone());
                }
                if let (Some(path), Some(identity)) = (&trail, identity)
                    && crate::trail::record(path, &stored, &identity).await
                    && let Some(mut binding) =
                        crate::trail::Binding::from_meter(&stored, identity.key, revision)
                {
                    binding.plan = identity.plan;
                    binding.summary_windows = summary_windows;
                    bindings.insert(stored.id.clone(), binding);
                }
                let source = if fresh && rotation.is_some() {
                    MeterUpdate::Rotation
                } else if fresh {
                    MeterUpdate::Probe
                } else {
                    MeterUpdate::Readiness
                };
                self.publish_meter(&stored, revision, source, |event| self.emit_event(event))
                    .await;
            }
        }
        if let Some(active) = active {
            if self.has_unmatched_login() {
                pass.trouble.insert(
                    active.id.clone(),
                    crate::slot_switch::UNMATCHED_LOGIN.into(),
                );
            } else if let Some(why) = native_trouble
                && Some(self.inner.runtime.native_login.read().await.generation) == generation
            {
                pass.trouble.insert(active.id.clone(), why);
            }
        }
        self.usage_trouble().note(pass.trouble, rotation);
        if rotation.is_none() {
            self.maybe_auto_switch_exclusive_slot(now, owner_read).await;
        }
        crate::signins::replace(
            &mut *self.inner.runtime.local_logins.write().await,
            local_logins,
            rotation,
        );
        // A usage reading can reach the ledger before the verified plan.
        // Wake Home after the matching login is visible, including on
        // rotations that return without another refresh.
        crate::home::touch(self);
        if !needs_seat_comparison {
            let ledger = self.inner.ledger.read().await;
            needs_seat_comparison = ledger.accounts().any(|row| {
                row.provider == ProviderKind::Codex
                    && rotation.is_none_or(|ids| ids.contains(&row.id))
                    && crate::trail::local_enrollment(row, self.host_id())
                    && vapor_providers::onboarding::rechecking_seat(
                        &vapor_core::lease::provider_readiness(row),
                    )
            });
        }

        if needs_seat_comparison {
            use vapor_providers::onboarding::Reconcile;
            let scope = if rotation.is_some() {
                Reconcile::CodexSeats
            } else {
                Reconcile::Enrolled
            };
            self.reconcile_local_accounts(home_dir, scope).await?;
        }
        // Only a full pass may replace other profiles' Trail bindings,
        // claim reset credits, or schedule login renewal.
        if rotation.is_some() {
            let mut current = self.inner.runtime.trail_bindings.write().await;
            current.retain(|id, _| !changed.contains(id));
            current.extend(bindings);
            drop(current);
            return Ok(self.snapshot().await);
        }
        if let Some(path) = &trail {
            self.usage_notes().plans.refresh(self, path, &bindings, now);
        }
        *self.inner.runtime.trail_bindings.write().await = bindings;
        self.auto_claim_resets(&native_codex, codex_bin).await;
        self.note_claude_logins(logins).await;
        self.look_after_resets(claude_bin);
        crate::home::usage::items::refresh(self);
        Ok(self.snapshot().await)
    }

    /// [`Self::helper_capacity_binding`] as the payer's identity and the time of its reading.
    #[cfg(test)]
    pub(crate) async fn spare_capacity(
        &self,
        id: &AccountId,
        own: Option<LeaseToken>,
    ) -> Option<(String, u64)> {
        self.helper_capacity_binding(id, own)
            .await
            .map(|capacity| (capacity.identity.key, capacity.at))
    }

    pub(crate) async fn helper_capacity_binding(
        &self,
        id: &AccountId,
        own: Option<LeaseToken>,
    ) -> Option<crate::trail::Capacity> {
        let check = async |pending: Option<&mut crate::session_approval::input::PendingPrompts>| {
            let ledger = self.inner.ledger.read().await;
            let bindings = self.inner.runtime.trail_bindings.read().await;
            self.with_helper_capacity(&ledger, &bindings, (id, own), pending, Some)
        };
        let mut pending = crate::session_approval::input::PendingPrompts::default();
        let capacity = check(own.is_none().then_some(&mut pending)).await;
        if capacity.is_some() {
            return capacity;
        }
        pending.ready().await?;
        check(None).await
    }

    fn with_helper_capacity<T>(
        &self,
        ledger: &PoolLedger,
        bindings: &HashMap<AccountId, crate::trail::Binding>,
        (id, own): (&AccountId, Option<LeaseToken>),
        mut pending: Option<&mut crate::session_approval::input::PendingPrompts>,
        use_capacity: impl FnOnce(crate::trail::Capacity) -> Option<T>,
    ) -> Option<T> {
        let account = ledger.get_account(id)?;
        let now = Self::now_secs();
        if let Some(token) = own {
            let lease = ledger.get_lease(token)?;
            if lease.expires_at_secs <= now
                || &lease.account_id != id
                || lease.provider != account.provider
            {
                return None;
            }
        }
        let current = |account: &AccountRecord| {
            let binding = bindings.get(&account.id)?;
            (ledger.account_revision(&account.id) == Some(binding.revision))
                .then_some(binding)?
                .current(account, now)
        };
        let bound = current(account)?;
        let mut shared = Vec::new();
        for lease in ledger.leases().filter(|lease| {
            lease.expires_at_secs > now
                && Some(lease.token) != own
                && lease.provider == account.provider
        }) {
            if lease.account_id == *id {
                if account.provider != ProviderKind::Claude {
                    return None;
                }
                shared.push(lease);
            } else if current(ledger.get_account(&lease.account_id)?)?.key == bound.key {
                return None;
            }
        }
        let mut capacity = bound.capacity();
        // A wrapper keeps its lease between turns. A summary can share that
        // login only while every holder is verifiably idle.
        // Include the holders in the evidence rechecked after each forecast.
        let holders_needed = shared.len();
        let tasks;
        if !shared.is_empty() {
            tasks = self.inner.tasks.read().ok()?;
            for lease in shared {
                if !self.local_leases().same_summary_owner(lease, bound)
                    || ledger.leases().any(|other| {
                        other.expires_at_secs > now
                            && other.token != lease.token
                            && other.session_id == lease.session_id
                    })
                {
                    return None;
                }
                let mut holders = tasks.records().filter(|t| {
                    t.session_id.as_ref() == Some(&lease.session_id)
                        && !matches!(t.state, TaskState::Exited | TaskState::Failed)
                });
                let task = holders.next()?;
                if holders.next().is_some()
                    || task.provider != lease.provider
                    || task.account_id.as_ref() != Some(id)
                    || task.updated_at_secs < lease.acquired_at_secs
                {
                    return None;
                }
                if let Some(prompt) = self.approval_controls().idle_prompt(
                    self,
                    task,
                    lease.token,
                    pending.as_deref_mut(),
                ) {
                    capacity.idle.push(prompt);
                } else if pending.is_none() {
                    return None;
                }
            }
        }
        if capacity.idle.len() != holders_needed {
            return None;
        }
        use_capacity(capacity)
    }

    #[cfg(test)]
    pub(crate) async fn summary_meter_for_test(
        &self,
        account: &AccountRecord,
    ) -> crate::trail::Capacity {
        let mut ledger = self.inner.ledger.write().await;
        ledger.upsert_account(account.clone());
        let revision = ledger.account_revision(&account.id).unwrap();
        let binding =
            crate::trail::Binding::from_meter(account, "fixture".into(), revision).unwrap();
        let meter = binding.capacity();
        self.inner
            .runtime
            .trail_bindings
            .write()
            .await
            .insert(account.id.clone(), binding);
        meter
    }

    pub(crate) async fn prepare_automatic_summary<T: Send + 'static, C: Send + 'static>(
        &self,
        id: &AccountId,
        token: LeaseToken,
        meter: crate::trail::Capacity,
        confirm: impl std::future::Future<Output = Result<C, &'static str>>,
        reserve: impl FnOnce(C, u64) -> Result<T, String> + Send + 'static,
    ) -> Result<crate::prompt_history::chapter_reads::Reservation<T>, &'static str> {
        self.approval_controls()
            .refresh_prompts(&meter.idle)
            .await
            .ok_or("capacity")?;
        // The login or history may change during the prompt wait.
        let confirmed = confirm.await?;
        let state = self.clone();
        let id = id.clone();
        // No await or queue between the final holder check and reservation.
        // A competing writer defers this attempt. Never hold these locks
        // during Trail, native status, an input poll, or the model call.
        let commit = move || {
            state.allow_subscriptions().ok()?;
            let ledger = state.inner.ledger.try_read().ok()?;
            let bindings = state.inner.runtime.trail_bindings.try_read().ok()?;
            state.with_helper_capacity(&ledger, &bindings, (&id, Some(token)), None, |latest| {
                if latest != meter {
                    return None;
                }
                state.approval_controls().while_idle(&latest.idle, || {
                    // The meter can stay the same while a mission resumes
                    // or another login runs out of room.
                    let now = Self::now_secs();
                    let login = ledger.get_account(&id)?;
                    let holders = crate::home::usage::reserve(&state, ledger.accounts(), now);
                    if let Some(holders) = holders
                        && !vapor_core::ranking::leaves_reserve(login, &holders, now)
                    {
                        return None;
                    }
                    Some(reserve(confirmed, now))
                })?
            })
        };
        Ok(Box::new(move || {
            commit().ok_or("capacity")?.map_err(|_| "budget")
        }))
    }

    pub(crate) async fn trail_lease_binding(
        &self,
        token: LeaseToken,
    ) -> Option<vapor_proto::TrailLeaseBinding> {
        let now = Self::now_secs();
        let ledger = self.inner.ledger.read().await;
        let lease = ledger.get_lease(token)?;
        if lease.expires_at_secs <= now
            || (&lease.host_id != self.host_id()
                && lease.host_id.0 != local_hostname()
                && lease.host_id.0 != "local")
        {
            return None;
        }
        let account = ledger.get_account(&lease.account_id)?;
        let bindings = self.inner.runtime.trail_bindings.read().await;
        let bound = bindings
            .get(&account.id)
            .filter(|b| ledger.account_revision(&account.id) == Some(b.revision))?
            .current(account, now)?;
        let key = bound.profile_key.as_ref()?;
        // Anchor a lease to the first profile and payer verified while it is held. A
        // lease acquired between meter refreshes has none yet, and a restarted daemon
        // keeps leases but not payers, which never reach the pool file. Without this,
        // either lease stays unattributed for the rest of its session. A later change
        // of sign-in under the lease still fails the comparison below, and a restored
        // Claude lease anchors only to the profile and payer saved with the pool.
        let mut leases = self.inner.runtime.trail_leases.write().await;
        if let std::collections::hash_map::Entry::Vacant(slot) = leases.entry(token) {
            if self.local_leases().saved_owner_differs(lease, bound) {
                return None;
            }
            slot.insert((key.clone(), bound.key.clone()));
        }
        let (initial_profile, initial_account) = leases.get(&token)?;
        if initial_profile != key || initial_account != &bound.key {
            return None;
        }
        Some(vapor_proto::TrailLeaseBinding {
            daemon_host: self.host_id().clone(),
            profile_key: key.clone(),
            account: bound.key.clone(),
            provider: account.provider,
            session_id: lease.session_id.clone(),
            acquired_at: lease.acquired_at_secs,
            observed_at: bound.at,
        })
    }

    /// Read-only task budget comparison for standard-tier, text-only work on this host.
    pub(crate) async fn trail_advice(
        &self,
        kind: ProviderKind,
        fuel: f64,
        model: Option<&str>,
    ) -> serde_json::Value {
        let now = Self::now_secs();
        let (accounts, bindings) = {
            let ledger = self.inner.ledger.read().await;
            let mut bindings = self.inner.runtime.trail_bindings.read().await.clone();
            bindings.retain(|id, binding| ledger.account_revision(id) == Some(binding.revision));
            (ledger.snapshot(now).accounts, bindings)
        };
        crate::trail::advise(&accounts, &bindings, self.host_id(), kind, now, fuel, model).await
    }

    async fn codex_claim_current(
        &self,
        id: &AccountId,
        revision: u64,
        requester: vapor_providers::codex_rpc::ClaimRequester,
    ) -> bool {
        let hostname = local_hostname();
        let ledger = self.inner.ledger.read().await;
        ledger.account_revision(id) == Some(revision)
            && ledger.get_account(id).is_some_and(|row| {
                row.provider == ProviderKind::Codex
                    && vapor_providers::host_identity::local_enrollment(
                        row,
                        Some(self.host_id()),
                        &hostname,
                    )
                    && !vapor_providers::interrupted::account_held(row)
                    && (requester == vapor_providers::codex_rpc::ClaimRequester::Person
                        || crate::auto_claim::unattended_allowed(row))
            })
    }

    /// The native Codex claim, journaled beside the pool state. It starts no follow-up
    /// probe, so the probe pass can call it.
    pub(crate) async fn claim_codex_reset(
        &self,
        account: AccountRecord,
        revision: u64,
        codex_bin: &str,
        requester: vapor_providers::codex_rpc::ClaimRequester,
    ) -> io::Result<ClaimResetResponse> {
        if requester == vapor_providers::codex_rpc::ClaimRequester::Unattended {
            let state = self.clone();
            let bin = codex_bin.to_owned();
            return self
                .inner
                .runtime
                .reset_checks
                .join((account.id.clone(), revision), async move {
                    state
                        .run_codex_reset(account, revision, &bin, requester)
                        .await
                })
                .await;
        }
        self.run_codex_reset(account, revision, codex_bin, requester)
            .await
    }

    async fn run_codex_reset(
        &self,
        account: AccountRecord,
        revision: u64,
        codex_bin: &str,
        requester: vapor_providers::codex_rpc::ClaimRequester,
    ) -> io::Result<ClaimResetResponse> {
        self.subscription_access()?;
        // A session at a limit asks directly, without going through the probe.
        if requester == vapor_providers::codex_rpc::ClaimRequester::Unattended
            && !self.claims_resets()
        {
            return Ok(ClaimResetResponse {
                account_id: account.id,
                provider: account.provider,
                status: ClaimResetStatus::NotClaimed,
                reason: Some("Automatic claims are off.".into()),
                reason_code: None,
                claim_url: None,
                source: "pool".into(),
            });
        }
        if !self
            .codex_claim_current(&account.id, revision, requester)
            .await
        {
            return Ok(ClaimResetResponse {
                account_id: account.id,
                provider: account.provider,
                status: ClaimResetStatus::Unavailable,
                reason: Some("Check that the harness belongs to this host and is available, then refresh usage.".into()),
                reason_code: None,
                claim_url: None,
                source: "pool".into(),
            });
        }
        if vapor_providers::onboarding::is_retired_managed_codex(&account) {
            return Ok(ClaimResetResponse {
                account_id: account.id.clone(),
                provider: account.provider,
                status: ClaimResetStatus::Unavailable,
                reason: Some(vapor_providers::onboarding::RETIRED_CODEX_NOTICE.into()),
                reason_code: None,
                claim_url: None,
                source: "pool".into(),
            });
        }
        let _claiming = self.claiming(&account.id);
        let codex_bin = codex_bin.to_owned();
        let config_dir = account.config_dir.as_deref().map(PathBuf::from);
        let journal_path = self.state_dir().join("codex-resets.json");
        let account_id_str = account.id.0.clone();

        let outcome = crate::blocking::run(move || {
            let now = Self::now_secs();
            vapor_providers::codex_rpc::claim_codex_reset_sync(
                &codex_bin,
                config_dir.as_deref(),
                &account_id_str,
                &journal_path,
                now,
                CODEX_CLAIM_TIMEOUT,
                requester,
            )
        })
        .await
        .map_err(io::Error::other)?;

        self.finish_codex_reset(account, outcome).await
    }

    async fn finish_codex_reset(
        &self,
        account: AccountRecord,
        outcome: Result<vapor_providers::codex_rpc::CodexClaimOutcome, String>,
    ) -> io::Result<ClaimResetResponse> {
        match outcome {
            Ok(claim) => {
                if claim.status == ClaimResetStatus::Restored {
                    // The provider has confirmed the original reset. Keep its journal entry,
                    // but never let a replacement harness use that confirmation.
                    let reason = "Codex confirmed the reset, but the harness changed. \
                                  Refresh usage without claiming another reset.";
                    let changed = || ClaimResetResponse {
                        account_id: account.id.clone(),
                        provider: account.provider,
                        status: ClaimResetStatus::Unavailable,
                        reason: Some(reason.into()),
                        reason_code: None,
                        claim_url: None,
                        source: "native:codex".into(),
                    };
                    if !self.finish_reset(&account, claim.updated_usage).await? {
                        return Ok(changed());
                    }
                    self.usage_notes().spend(&account.id);
                }

                Ok(ClaimResetResponse {
                    account_id: account.id,
                    provider: account.provider,
                    status: claim.status,
                    reason: claim.reason,
                    reason_code: claim.reason_code,
                    claim_url: None,
                    source: "native:codex".to_string(),
                })
            }
            Err(err) => Ok(ClaimResetResponse {
                account_id: account.id,
                provider: account.provider,
                status: ClaimResetStatus::NotClaimed,
                reason: Some(err),
                reason_code: None,
                claim_url: None,
                source: "native:codex".to_string(),
            }),
        }
    }

    /// Whether the pool still has the login that a claim was for. Its name, its limits, its
    /// numbers, and a hold can change while the provider answers. None of that takes a
    /// confirmed reset back.
    fn same_login(ledger: &PoolLedger, claimed: &AccountRecord) -> bool {
        ledger.get_account(&claimed.id).is_some_and(|current| {
            let emails = current.last_email().zip(claimed.last_email());
            current.provider == claimed.provider
                && current.config_dir == claimed.config_dir
                && current.host_id == claimed.host_id
                && current.pinned_host == claimed.pinned_host
                && emails.is_none_or(|(current, claimed)| current == claimed)
        })
    }

    pub(crate) async fn claim_current(&self, account: &AccountRecord) -> bool {
        let ledger = self.inner.ledger.read().await;
        Self::same_login(&ledger, account)
    }

    /// Records a reset that the provider has confirmed, with the reading that shows it. Returns
    /// `false` when another login has taken its place, which must not get the reset.
    pub(crate) async fn finish_reset(
        &self,
        account: &AccountRecord,
        usage: Option<vapor_proto::UsageSnapshot>,
    ) -> io::Result<bool> {
        let (committed, recheck, claimed) = {
            let mut ledger = self.inner.ledger.write().await;
            if !Self::same_login(&ledger, account) {
                return Ok(false);
            }
            let mut updated = ledger
                .get_account(&account.id)
                .cloned()
                .expect("enrolled harness");
            let now = Self::now_secs();
            let previous_limit = vapor_core::lease::account_quota_deadline(&updated, now);
            let codex_reading = account.provider == ProviderKind::Codex && usage.is_some();
            let mut claimed = Vec::new();
            if let Some(usage) = usage {
                claimed = vapor_core::quota_history::detect_resets(
                    &updated.id,
                    updated.provider,
                    updated.usage.as_ref(),
                    &usage,
                    now,
                    vapor_proto::QuotaResetCause::Claimed,
                );
                updated.usage = Some(usage);
            }
            // A reset only clears the quota. Let the ledger recover the
            // login or hold that was in effect beneath it.
            ledger.upsert_account(updated);
            ledger.confirm_account_quota_reset(&account.id);
            let recheck = vapor_providers::onboarding::defer_early_recovery(
                &mut ledger,
                &account.id,
                previous_limit,
                now,
            );
            let committed = ledger
                .account_revision(&account.id)
                .expect("enrolled harness");
            if codex_reading {
                self.resets()
                    .codex_restored(&ledger, &account.id, committed, now);
            }
            (committed, recheck, claimed)
        };

        self.record_quota_marks(&claimed);
        self.persist().await?;
        self.mission_accounts_changed();
        crate::home::touch(self);
        crate::home::usage::items::refresh(self);
        self.publish_meter(account, committed, MeterUpdate::Reset, |event| {
            self.emit_event(event);
        })
        .await;
        if !self.claim_current(account).await {
            return Ok(false);
        }
        if recheck {
            // The provider has already committed this reset. A failed
            // comparison must not turn success into a second claim.
            let _ = self
                .reconcile_local_accounts(
                    &self.effective_home_dir(),
                    vapor_providers::onboarding::Reconcile::Enrolled,
                )
                .await;
        }
        Ok(true)
    }

    /// Claims an earned reset for `account_id`: over Codex's own interface, or on Claude's
    /// website through Vapor Browser.
    pub async fn claim_reset(
        &self,
        account_id: &AccountId,
        requester: vapor_providers::codex_rpc::ClaimRequester,
    ) -> io::Result<ClaimResetResponse> {
        self.subscription_access()?;
        let (account, revision) = {
            let ledger = self.inner.ledger.read().await;
            (
                ledger.get_account(account_id).cloned(),
                ledger.account_revision(account_id),
            )
        };

        let (Some(account), Some(revision)) = (account, revision) else {
            let inferred_provider = account_id
                .0
                .split_once(':')
                .and_then(|(name, _)| ProviderKind::from_command(name))
                .unwrap_or(ProviderKind::Claude);
            return Ok(ClaimResetResponse {
                account_id: account_id.clone(),
                provider: inferred_provider,
                status: ClaimResetStatus::Unavailable,
                reason: Some(format!("account '{}' not found", account_id.0)),
                reason_code: None,
                claim_url: None,
                source: "none".to_string(),
            });
        };

        let reason = match account.provider {
            ProviderKind::Codex => {
                let bin = crate::probe::resolve_codex_bin();
                return self
                    .claim_codex_reset(account, revision, &bin, requester)
                    .await;
            }
            ProviderKind::Claude => {
                return Ok(self
                    .claim_claude_reset(account, requester, crate::resets::TURN_WITHIN)
                    .await);
            }
            ProviderKind::Antigravity => {
                "Antigravity refreshes usage on its quota schedule. Check `/usage` for the next refresh."
            }
            ProviderKind::Grok => {
                "Grok refreshes usage on its quota schedule. Run `grok usage` to see the next refresh."
            }
        };
        Ok(ClaimResetResponse {
            account_id: account.id,
            provider: account.provider,
            status: ClaimResetStatus::Unavailable,
            reason: Some(reason.into()),
            reason_code: None,
            claim_url: None,
            source: "none".into(),
        })
    }

    pub(crate) fn local_leases(&self) -> &LocalLeases {
        &self.inner.runtime.local_leases
    }

    /// Attempts to acquire a lease for a caller on this host.
    pub async fn acquire_lease(&self, req: AcquireLeaseRequest) -> io::Result<Option<Lease>> {
        self.acquire_from(req, true, false).await
    }

    /// `use_reserve` lets this one session use what is left for mission managers.
    pub(crate) async fn acquire_from(
        &self,
        req: AcquireLeaseRequest,
        local: bool,
        use_reserve: bool,
    ) -> io::Result<Option<Lease>> {
        self.acquire_next(req, local, use_reserve, None).await
    }

    /// For a move. Grants nothing when more than `at_work` sessions work on the login that it
    /// goes to. Another one was faster then, and the session has to look again.
    pub(crate) async fn acquire_next(
        &self,
        req: AcquireLeaseRequest,
        local: bool,
        use_reserve: bool,
        at_work: Option<u32>,
    ) -> io::Result<Option<Lease>> {
        self.acquire_by(
            req,
            LeaseSource::Ordinary { local },
            use_reserve,
            false,
            at_work,
            true,
        )
        .await
    }

    /// For a session that opens again while no login of its client has room.
    pub(crate) async fn acquire_at_limit(
        &self,
        req: AcquireLeaseRequest,
        local: bool,
    ) -> io::Result<Option<Lease>> {
        self.acquire_by(
            req,
            LeaseSource::Ordinary { local },
            false,
            true,
            None,
            true,
        )
        .await
    }

    pub(crate) async fn acquire_by(
        &self,
        mut req: AcquireLeaseRequest,
        source: LeaseSource<'_>,
        use_reserve: bool,
        at_limit: bool,
        at_work: Option<u32>,
        agy_profiles: bool,
    ) -> io::Result<Option<Lease>> {
        self.subscription_access()?;
        let (local, worker) = match source {
            LeaseSource::Ordinary { local } => (local, None),
            LeaseSource::Extra(id) => (true, Some(id)),
        };
        if local {
            let mut asks = req.clone();
            asks.allow_cross_provider &= !self.usage_notes().same_client();
            self.probe_before_lease(&asks).await;
        }
        let switching = crate::settings::is_on(self, vapor_proto::settings::Setting::SwitchLogins);
        use crate::missions::WorkerLogins;
        let extra =
            match crate::missions::closed_to(self, &req.session_id, worker, Self::now_secs()).await
            {
                WorkerLogins::Except(closed) => {
                    req.exclude_accounts.extend(closed);
                    None
                }
                WorkerLogins::One(pass, usage) if !at_limit && !use_reserve => Some((pass, usage)),
                _ => return Ok(None),
            };
        let resting = self.resting();
        let (lease, lifted) = {
            let mut ledger = self.inner.ledger.write().await;
            let now = Self::now_secs();
            // [missions.reserve] The account can change during the probe.
            // Apply the pin under the lease lock, including newly added logins.
            if let Some((pass, usage)) = extra {
                let Some(account) = ledger.get_account(&pass.login) else {
                    return Ok(None);
                };
                let Some(windows) = self.usage_notes().mission_meter(account) else {
                    return Ok(None);
                };
                if req.provider != account.provider || !pass.fits(account, &usage, windows, now) {
                    return Ok(None);
                }
                req.allow_cross_provider = false;
                req.allow_model_fallback = false;
                req.exclude_accounts.extend(
                    ledger
                        .accounts()
                        .filter(|row| row.id != pass.login)
                        .map(|row| row.id.clone()),
                );
            }
            // The policy can change during the probe or while waiting for the pool.
            // Renewal and release of a running session have their own paths.
            self.subscription_access()?;
            // A live lease identifies a move even for wrappers predating the
            // setting. Initial placement can also have exclusions.
            if !switching
                && let Some(own) = ledger
                    .leases()
                    .find(|lease| lease.session_id == req.session_id && lease.expires_at_secs > now)
            {
                if req.provider != own.provider || req.exclude_accounts.contains(&own.account_id) {
                    return Ok(None);
                }
                req.allow_cross_provider = false;
                req.exclude_accounts = ledger
                    .accounts()
                    .filter(|account| account.id != own.account_id)
                    .map(|account| account.id.clone())
                    .collect();
            }
            if self.usage_notes().same_client() {
                // Older wrappers request another provider directly, with fallback off.
                if ledger.leases().any(|lease| {
                    lease.session_id == req.session_id
                        && lease.expires_at_secs > now
                        && lease.provider != req.provider
                }) {
                    return Ok(None);
                }
                req.allow_cross_provider = false;
            }
            let lifted = ledger.expire_limits(now);
            let slot = vapor_providers::antigravity::slot_admission(&ledger, &req, local, || {
                Some(self.host_id().clone())
            });
            // An older wrapper always starts agy on the shared credential.
            let slot = if local && agy_profiles {
                slot
            } else {
                slot.without_profiles()
            };
            let acquired = if at_limit {
                ledger.acquire_at_limit(&req, now, &slot)
            } else {
                let reserve = crate::home::usage::reserve(self, ledger.accounts(), now);
                let reserve = reserve.filter(|_| !use_reserve);
                let selection = vapor_core::lease::LeaseSelection {
                    slot: &slot,
                    reserve: reserve.as_deref(),
                };
                self.lease_in_order(&mut ledger, &req, now, selection, &resting, at_work)
            };
            if let Some(lease) = &acquired {
                self.local_leases().acquired(&ledger, lease, local);
            }
            // Keep attribution anchored to the profile and native payer at lease acquisition.
            if let Some(lease) = &acquired
                && let Some(account) = ledger.get_account(&lease.account_id)
                && let Some(binding) = self
                    .inner
                    .runtime
                    .trail_bindings
                    .read()
                    .await
                    .get(&account.id)
                && Some(binding.revision) == ledger.account_revision(&account.id)
                && binding.current(account, now).is_some()
                && let Some(key) = &binding.profile_key
            {
                self.local_leases().bind_summary_owner(lease, binding);
                self.inner
                    .runtime
                    .trail_leases
                    .write()
                    .await
                    .insert(lease.token, (key.clone(), binding.key.clone()));
            }
            (acquired, lifted)
        };

        if lease.is_some() || !lifted.is_empty() {
            self.persist().await?;
        }
        if !lifted.is_empty() {
            self.mission_accounts_changed();
            for account in lifted {
                self.emit_event(PoolEvent::AccountUpdated(account));
            }
        }
        if let Some(ref lease) = lease {
            self.emit_event(PoolEvent::LeaseAcquired(lease.clone()));
        }

        Ok(lease)
    }

    /// Renews a live, non-expired lease until `now + ttl_secs`.
    pub async fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> io::Result<Renewal> {
        self.renew_lease_with_clock(token, ttl_secs, Self::now_secs)
            .await
    }

    async fn renew_lease_with_clock(
        &self,
        token: LeaseToken,
        ttl_secs: u64,
        clock: impl FnOnce() -> u64,
    ) -> io::Result<Renewal> {
        let renewal = {
            let mut ledger = self.inner.ledger.write().await;
            // A switch ahead of us can already have seen this lease expire.
            let now = clock();
            // A mission cannot spend its reserve while subscriptions are
            // disabled. Don't send a running session looking for another login.
            let reserve = crate::home::usage::reserve(self, ledger.accounts(), now)
                .filter(|_| self.allow_subscriptions().is_ok());
            let renewal = ledger.renew_or_leave(token, now, ttl_secs, reserve.as_deref());
            if renewal != Renewal::Lost
                && let Some(lease) = ledger.get_lease(token)
            {
                self.local_leases().renewed(lease);
            }
            renewal
        };

        if renewal != Renewal::Lost {
            self.persist().await?;
        }

        Ok(renewal)
    }

    /// Releases a live lease by fencing token, persisting and broadcasting on success.
    pub async fn release_lease(&self, token: LeaseToken) -> io::Result<bool> {
        let (released, shares, on_slot) = {
            let mut ledger = self.inner.ledger.write().await;
            self.local_leases().forget(token);
            let released = ledger.release(token);
            let login = released.as_ref();
            let login = login.and_then(|lease| ledger.get_account(&lease.account_id));
            let shares = login
                .is_some_and(|login| login.active_sessions == 0 && login.shared_with().is_some());
            // Only a lease on the shared sign-in can finish draining that slot.
            let on_slot = login.is_some_and(|row| {
                row.provider.concurrency_mode()
                    == vapor_proto::ProviderConcurrency::ExclusiveHostSlot
                    && !row.has_agy_profile()
            });
            (released, shares, on_slot)
        };
        // The change of a login's files can have waited for this session.
        if shares {
            crate::home::usage::items::refresh(self);
        }

        if let Some(lease) = released {
            self.inner.runtime.trail_leases.write().await.remove(&token);
            self.persist().await?;
            self.emit_event(PoolEvent::LeaseReleased {
                token: lease.token,
                session_id: lease.session_id,
            });
            if on_slot {
                self.maybe_auto_switch_exclusive_slot(Self::now_secs(), true)
                    .await;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Records and broadcasts a committed handoff receipt.
    pub fn commit_handoff(&self, receipt: HandoffReceipt) {
        self.emit_event(PoolEvent::HandoffCommitted(receipt));
    }

    /// Expires all leases whose `expires_at_secs <= now_secs`, persisting and broadcasting
    /// `PoolEvent::LeaseReleased` for each expired lease.
    pub async fn reap_expired(&self) -> io::Result<Vec<Lease>> {
        let now = Self::now_secs();
        let expired = {
            let mut ledger = self.inner.ledger.write().await;
            let expired = ledger.expire_stale(now);
            for lease in &expired {
                self.local_leases().forget(lease.token);
            }
            expired
        };

        if !expired.is_empty() {
            {
                let mut active = self.inner.runtime.trail_leases.write().await;
                for lease in &expired {
                    active.remove(&lease.token);
                }
            }
            self.persist().await?;
            for lease in &expired {
                self.emit_event(PoolEvent::LeaseReleased {
                    token: lease.token,
                    session_id: lease.session_id.clone(),
                });
            }
        }

        Ok(expired)
    }

    /// A wrapper report, legacy exit, and dead-process sweep can arrive together.
    /// Take the order before changing history and keep it through the Trail queue,
    /// event log, and live send. Never hold the history or task table across I/O.
    fn approval_order(&self) -> vapor_store::locks::MutexGuard<'_, ()> {
        #[cfg(test)]
        self.event_log().note_wait("approval order");
        self.inner
            .runtime
            .approval_order
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Close requests on connected clients before the session row disappears.
    /// The whole batch shares one append deadline, even if many records were open.
    fn publish_withdrawals(
        &self,
        closed: Vec<crate::approvals::ObservedApproval>,
        exit: vapor_events::Origin,
        session: Option<&str>,
    ) {
        if closed.is_empty() {
            return;
        }
        let deadline = self.event_log().deadline();
        for row in closed {
            // An internal exit cannot upgrade a legacy request, or vice versa.
            let mut origin = exit;
            if origin.trust == vapor_events::Trust::Internal {
                origin.trust = row.trust;
            }
            if tokio::runtime::Handle::try_current().is_ok() {
                self.inner
                    .runtime
                    .approvals
                    .send_to_trail(row.receipt.clone());
            }
            self.broadcast_with(
                PoolEvent::ApprovalUpdated(row.receipt),
                origin,
                session,
                None,
                &deadline,
            );
        }
    }

    /// Settles tasks whose wrapper process is gone without having reported an exit (killed,
    /// crashed, terminal closed), so they never show as working or waiting forever.
    pub async fn reap_dead_tasks(&self) -> io::Result<usize> {
        // A process whose liveness is unknown is never settled on a guess.
        self.settle_tasks_where(true, |_, pid| {
            vapor_os::process::is_alive(pid) == Some(false)
        })
        .await
    }

    /// Settles tasks whose process id now belongs to a process that started after the task
    /// was last heard from. A machine restart ends every session without a word and hands
    /// their numbers to new processes, which the liveness sweep would take for the
    /// sessions still running. Run once when the daemon starts, before it serves.
    pub async fn reap_reused_pids(&self) -> io::Result<usize> {
        let now = Self::now_secs();
        let recorded: std::collections::HashMap<String, (u32, String)> = self
            .vapor_store()
            .and_then(|db| db.stored_wrappers().map_err(io::Error::other))
            .unwrap_or_default()
            .into_iter()
            .map(|(session, pid, birth)| (session, (pid, birth)))
            .collect();
        // After a restart Rex may not have the panes back yet: never call them closed.
        self.settle_tasks_where(false, |task, pid| {
            let birth_reused = task
                .session_id
                .as_ref()
                .and_then(|session| recorded.get(&session.0))
                .is_some_and(|(recorded_pid, birth)| {
                    *recorded_pid == pid
                        && !birth.is_empty()
                        && vapor_os::peer::process_birth(pid)
                            .is_some_and(|current| current != *birth)
                });
            birth_reused
                || vapor_os::process::age_secs(pid)
                    .is_some_and(|age| started_after_task(age, task.updated_at_secs, now))
        })
        .await
    }

    /// Keeps the first title, for tests that compare a session's whole record.
    #[cfg(test)]
    pub(crate) fn skip_auto_name_for_test(&self) {
        self.inner
            .runtime
            .skip_auto_name
            .store(true, Ordering::Relaxed);
    }

    /// Makes a task look as if it was last heard from `secs_ago` seconds ago.
    #[doc(hidden)]
    pub fn backdate_task_for_test(&self, session_id: &vapor_proto::SessionId, secs_ago: u64) {
        let mut store = self.inner.tasks.write().expect("task store lock");
        if let Some(mut task) = store
            .list()
            .into_iter()
            .find(|t| t.session_id.as_ref() == Some(session_id))
        {
            task.updated_at_secs = task.updated_at_secs.saturating_sub(secs_ago);
            store.upsert(task);
        }
    }

    /// The live processes on this host in the same order as the full task list.
    pub(crate) fn watched_tasks(&self) -> io::Result<Vec<TaskRecord>> {
        let tasks = self
            .inner
            .tasks
            .read()
            .map_err(|_| io::Error::other("task store lock poisoned"))?;
        Ok(tasks.list_matching(|task| {
            task.pid.is_some()
                && !matches!(task.state, TaskState::Exited | TaskState::Failed)
                && task.host_id.as_ref().is_none_or(|id| id == self.host_id())
        }))
    }

    /// Settles every unfinished task with a watched process for which `gone` holds. With
    /// `check_panes`, a task whose Rex pane is gone was closed there: it is kept as closed
    /// rather than failed or forgotten.
    async fn settle_tasks_where(
        &self,
        check_panes: bool,
        gone: impl Fn(&TaskRecord, u32) -> bool,
    ) -> io::Result<usize> {
        let now = Self::now_secs();
        // Process checks can block. Keep them outside the task read lock.
        let dead: Vec<TaskRecord> = self
            .watched_tasks()?
            .into_iter()
            .filter(|t| t.pid.is_some_and(|pid| gone(t, pid)))
            .collect();
        if dead.is_empty() {
            return Ok(0);
        }
        let (dead, closed_panes, saved) = self.inspect_lost_sessions(dead, check_panes).await?;
        let home = self.effective_home_dir();
        let check_boot = !closed_panes.is_empty();
        let (dead, booted_at) = crate::blocking::run(move || {
            // A wrapper that couldn't report its exit may have left the code on disk.
            let dead = dead
                .into_iter()
                .map(|task| {
                    let code = task
                        .session_id
                        .as_ref()
                        .zip(task.pid)
                        .and_then(|(session, pid)| {
                            vapor_providers::mission_receipts::exit_code(&home, session, pid)
                        });
                    (task, code)
                })
                .collect::<Vec<_>>();
            // When the machine last started: pid 1 has run since then.
            let booted_at = if check_boot {
                vapor_os::process::age_secs(1).map(|age| now.saturating_sub(age))
            } else {
                None
            };
            (dead, booted_at)
        })
        .await
        .map_err(io::Error::other)?;
        let mut ended_sessions = Vec::new();
        let settled: Vec<PoolEvent> = {
            let mut store = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            dead.into_iter()
                .filter_map(|(t, code)| {
                    // Re-read under the write lock: while Rex was asked, the session may
                    // have ended on its own or registered again with a live process.
                    let current = store.get(&t.id)?;
                    if matches!(current.state, TaskState::Exited | TaskState::Failed)
                        || current.pid != t.pid
                        || current.session_id != t.session_id
                        || !current.pid.is_some_and(|pid| gone(&current, pid))
                    {
                        return None;
                    }
                    let pane_closed = current
                        .rex_block
                        .as_ref()
                        .is_some_and(|b| closed_panes.contains(b))
                        && (saved.contains_key(&current.id)
                            || !lost_in_restart(current.updated_at_secs, booted_at));
                    let pending = saved
                        .get(&t.id)
                        .filter(|item| rex_recovery::eligible(&current, item));
                    let task = if pane_closed {
                        store.close(&t.id, CLOSED_IN_REX, now)?
                    } else if let Some(code) = code {
                        let task = store.session_ended(&t.id, code, now)?;
                        if crate::tasks::leaves_nothing(&task) {
                            store.remove(&t.id);
                        }
                        task
                    } else if let Some(item) = pending {
                        store.lost_with_recovery(&item.session, now, Some(&item.conversation))?
                    } else {
                        store.session_lost(current.session_id.as_ref()?, now)?
                    };
                    if let Some(session) = &current.session_id {
                        ended_sessions.push(session.0.clone());
                    }
                    Some(if store.get(&task.id).is_none() {
                        PoolEvent::TaskRemoved { task_id: task.id }
                    } else {
                        PoolEvent::TaskUpdated(task)
                    })
                })
                .collect()
        };
        for session in &ended_sessions {
            crate::monitors::session_ended(self, session);
            let _order = self.approval_order();
            let closed = self.inner.runtime.approvals.settle_open(
                session,
                Self::now_secs(),
                vapor_events::Trust::Internal,
            );
            self.publish_withdrawals(
                closed,
                vapor_events::Origin::INTERNAL,
                self.event_log().session_record(session).as_deref(),
            );
        }
        if settled.is_empty() {
            return Ok(0);
        }
        crate::reports_v2::end_limits(self, ended_sessions, now).await;
        let count = settled.len();
        for event in settled {
            match event {
                PoolEvent::TaskRemoved { task_id } => {
                    self.publish_removal(&task_id, vapor_events::Origin::INTERNAL);
                }
                PoolEvent::TaskUpdated(task) => {
                    self.publish_if_present(task);
                }
                other => self.publish(other),
            }
        }
        self.persist_tasks().await?;
        self.discard_closed_recoveries(saved, closed_panes).await;
        Ok(count)
    }

    /// Spawns the background lease reaper task that periodically expires stale leases.
    pub fn spawn_reaper(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        spawn_background(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate first tick at t=0.
            ticker.tick().await;
            let mut recovering: Option<tokio::task::JoinHandle<()>> = None;
            loop {
                ticker.tick().await;
                if let Err(err) = state.reap_expired().await {
                    eprintln!("vapord: failed to persist after reaping expired leases: {err}");
                }
                if let Err(err) = state.reap_dead_tasks().await {
                    eprintln!("vapord: failed to settle tasks of dead sessions: {err}");
                }
                crate::reports_v2::expire_limits(&state).await;
                // Slow or unavailable Rex must never hold up lease expiry.
                if recovering.as_ref().is_none_or(|job| job.is_finished()) {
                    recovering = state.recover_lost_sessions();
                }
                crate::home::needs::lost::look(&state).await;
            }
        })
    }

    fn spawn_reset_hook(
        &self,
        account_id: AccountId,
        provider: ProviderKind,
        claim_url: Option<String>,
        observed: Option<(u64, vapor_proto::UsageSnapshot)>,
    ) {
        let Some(cmd) = self.inner.reset_hook.clone() else {
            return;
        };

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }

        let state = self.clone();
        spawn_background(async move {
            if let Some((revision, usage)) = observed
                && !state.meter_current(&account_id, revision, &usage).await
            {
                return;
            }
            drop(state);
            #[cfg(unix)]
            let mut command = {
                let mut c = tokio::process::Command::new("sh");
                c.arg("-c").arg(&cmd);
                c
            };
            #[cfg(not(unix))]
            let mut command = {
                let mut c = tokio::process::Command::new("cmd");
                c.arg("/C").arg(&cmd);
                c
            };

            command
                .env("VAPOR_ACCOUNT_ID", &account_id.0)
                .env("VAPOR_PROVIDER", provider.as_str())
                .env("VAPOR_CLAIM_URL", claim_url.as_deref().unwrap_or(""));

            match command.status().await {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    eprintln!(
                        "vapord: reset hook exited with {status} for account {}",
                        account_id.0
                    );
                }
                Err(err) => {
                    eprintln!(
                        "vapord: failed to execute reset hook for account {}: {err}",
                        account_id.0
                    );
                }
            }
        });
    }

    /// Atomically persists the current `PoolSnapshot` to `state_path` via temp-file + rename.
    pub async fn persist(&self) -> io::Result<()> {
        let Some(path) = self.inner.state_path.clone() else {
            return Ok(());
        };
        let writer = self.inner.persist_lock.clone().lock_owned().await;
        let file = {
            let ledger = self.inner.ledger.read().await;
            self.pool_file(&ledger)?
        };
        crate::blocking::run(move || {
            let _writer = writer;
            save_snapshot_atomic(&path, &file)
        })
        .await
        .map_err(io::Error::other)?
    }

    fn pool_file(&self, ledger: &PoolLedger) -> io::Result<PoolFile> {
        let mut snapshot = ledger.snapshot(Self::now_secs());
        self.local_leases().save(&mut snapshot, self.host_id())?;
        self.usage_payers().save(&mut snapshot);
        self.usage_notes().plans.save(&mut snapshot);
        self.as_saved(&mut snapshot.accounts);
        let mut policy = self.inner.policy.clone();
        policy.allow_cross_provider &= !self.usage_notes().same_client();
        Ok(PoolFile { snapshot, policy })
    }
}

/// What `pool.json` holds. A session reads `policy` from it while no daemon runs.
#[derive(Serialize)]
struct PoolFile {
    #[serde(flatten)]
    snapshot: PoolSnapshot,
    policy: RoutingPolicy,
}

/// Whether the pool file says that a session stays with its client. The file also holds every
/// login, so one without a policy, or with one that can't be read, is still good.
fn saved_same_client(path: &Path) -> bool {
    let read = std::fs::read(path).ok();
    let file = read.and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    file.is_some_and(|file| file["policy"]["allow_cross_provider"] == false)
}

fn invalid_pool(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "Vapor can't read the login data in `{}`. Restore the file from a backup or move it aside and add your logins again.",
            path.display()
        ),
    )
}

/// Older offline clients saved accounts, policy, and handoffs without the daemon's fields.
pub fn load_snapshot(path: &Path) -> io::Result<PoolSnapshot> {
    let bytes = std::fs::read(path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!(
                "Can't read `{}` ({err}). Check the file permissions.",
                path.display()
            ),
        )
    })?;
    let mut file: serde_json::Map<_, _> =
        serde_json::from_slice(&bytes).map_err(|_| invalid_pool(path))?;
    file.entry("generated_at_secs").or_insert(0.into());
    file.entry("leases")
        .or_insert_with(|| serde_json::json!([]));
    file.entry("metadata")
        .or_insert_with(|| serde_json::json!({}));
    serde_json::from_value(file.into()).map_err(|_| invalid_pool(path))
}

/// Writes `snapshot` as pretty JSON to a temporary file in the same directory and atomically renames it.
pub fn save_snapshot_atomic(path: &Path, snapshot: &impl Serialize) -> io::Result<()> {
    // Stage beside the target so the rename leaves the person's link in place.
    let target = path.is_symlink().then(|| path.canonicalize()).transpose()?;
    let path = target.as_deref().unwrap_or(path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let payload = serde_json::to_vec_pretty(snapshot)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let (tmp_path, mut file) =
        vapor_providers::stage::create_private_temp_file(parent, ".vapor-pool")?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(&payload)?;
        file.sync_all()
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

struct ScannedProject {
    info: ProjectInfo,
    mtime: SystemTime,
}

/// Returns the latest modification time across `repo_dir`, `.git/HEAD`, and `.git/index`.
fn repo_latest_mtime(repo_dir: &Path) -> SystemTime {
    let git_dir = repo_dir.join(".git");
    let candidates = [repo_dir, &git_dir.join("HEAD"), &git_dir.join("index")];
    candidates
        .into_iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .max()
        .unwrap_or(UNIX_EPOCH)
}

/// For a linked git worktree (`.git` is a file pointing into `<repo>/.git/worktrees/<name>`),
/// returns the directory name of the repository it belongs to.
fn worktree_parent_name(dir: &Path) -> Option<String> {
    let dot_git = dir.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    let (repo, _) = gitdir.split_once("/.git/worktrees/")?;
    let name = Path::new(repo).file_name()?.to_str()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// Scans immediate git repositories under `<home>/src`, bounded to `MAX_SCANNED_PROJECTS`.
fn scan_src_git_repos(home: &Path, host_id: &HostId) -> Vec<ScannedProject> {
    let src_dir = home.join("src");
    let Ok(entries) = std::fs::read_dir(&src_dir) else {
        return Vec::new();
    };
    let mut projects = Vec::new();
    for entry in entries.flatten().take(MAX_SCANNED_PROJECTS * 2) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if !path.join(".git").exists() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty() && !s.starts_with('.'))
        else {
            continue;
        };
        let mtime = repo_latest_mtime(&path);
        projects.push(ScannedProject {
            info: ProjectInfo {
                facets: Default::default(),
                facet_id: String::new(),
                name: name.to_string(),
                path: path.to_string_lossy().into_owned(),
                active_rex_session: false,
                host_id: Some(host_id.clone()),
                worktree_of: worktree_parent_name(&path),
            },
            mtime,
        });
        if projects.len() >= MAX_SCANNED_PROJECTS {
            break;
        }
    }
    projects
}

/// Merges scanned `~/src` repositories with the folders where sessions run, deduplicating by
/// lowercased name, and sorts by `(active_rex_session desc, repositories before worktrees, mtime
/// desc, name asc)` so short-lived worktrees never crowd real repositories out of the capped list.
fn merge_running(
    scanned: Vec<ScannedProject>,
    running: &[(String, String)],
    host_id: &HostId,
) -> Vec<ProjectInfo> {
    let mut by_name: BTreeMap<String, ScannedProject> = BTreeMap::new();
    for proj in scanned {
        by_name.insert(proj.info.name.to_ascii_lowercase(), proj);
    }

    for (name, folder) in running {
        let key = name.to_ascii_lowercase();
        if let Some(existing) = by_name.get_mut(&key) {
            existing.info.active_rex_session = true;
            continue;
        }
        let path = Path::new(folder);
        let base = path.file_name().and_then(|n| n.to_str());
        if let Some(existing) = base.and_then(|base| by_name.get_mut(&base.to_ascii_lowercase())) {
            existing.info.active_rex_session = true;
            continue;
        }
        if folder.trim().is_empty() {
            continue;
        }
        by_name.insert(
            key,
            ScannedProject {
                mtime: repo_latest_mtime(path),
                info: ProjectInfo {
                    facets: Default::default(),
                    facet_id: String::new(),
                    name: name.clone(),
                    path: folder.clone(),
                    active_rex_session: true,
                    host_id: Some(host_id.clone()),
                    worktree_of: worktree_parent_name(path),
                },
            },
        );
    }

    let mut out: Vec<ScannedProject> = by_name.into_values().collect();
    out.sort_by(|a, b| {
        b.info
            .active_rex_session
            .cmp(&a.info.active_rex_session)
            .then_with(|| {
                a.info
                    .worktree_of
                    .is_some()
                    .cmp(&b.info.worktree_of.is_some())
            })
            .then_with(|| b.mtime.cmp(&a.mtime))
            .then_with(|| {
                a.info
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.info.name.to_ascii_lowercase())
            })
    });
    out.into_iter().map(|p| p.info).collect()
}

/// Caps the listed projects to `MAX_LISTED_PROJECTS`, and keeps each one where a session runs.
fn cap_listed_projects(mut projects: Vec<ProjectInfo>) -> Vec<ProjectInfo> {
    let active_count = projects.iter().filter(|p| p.active_rex_session).count();
    projects.truncate(active_count.max(MAX_LISTED_PROJECTS));
    projects
}

/// Change the meter reading between probes without reinstalling a client
/// whose first launch can outlast the probe.
#[cfg(test)]
fn agy_meter(bin: &Path) -> impl Fn(&str) {
    vapor_test_support::write_ready_script(
        bin,
        r#"#!/bin/sh
[ "$1" = usage ] || exit 2
IFS= read -r report < "$0.reply" || exit 1
printf '%s\n' "$report"
"#,
        0o700,
    );
    let reply = bin.with_added_extension("reply");
    move |report| std::fs::write(&reply, format!("{report}\n")).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_named_once_and_never_after_a_key() {
        let named = |title: &str, prompt: &str, signal: Option<&str>| {
            let task: TaskRecord = serde_json::from_value(serde_json::json!({
                "id":"one", "title":title, "prompt":prompt, "provider":"codex",
                "cwd":"/work/fixture", "project":"example", "rex_session":"",
                "rex_block":"block:one", "session_id":"one", "pid":1, "state":"working",
                "headline":"", "created_at_secs":1, "updated_at_secs":1, "origin":"terminal"
            }))
            .unwrap();
            first_name(&task, signal)
        };
        // The client's own name and the folder say nothing about the work.
        assert_eq!(named("fixture", "", Some("Claude Code")), None);
        assert_eq!(named("fixture", "", Some("fixture")), None);
        let topic = "Improve menu scrolling";
        assert_eq!(named("fixture", "", Some(topic)).as_deref(), Some(topic));
        for later in ["Read handoff and resume", "Recap harness handoff"] {
            assert_eq!(named(topic, "", Some(later)), None);
        }
        let prompt = named("fixture", "Fix the router\nThen test it.", None);
        assert_eq!(prompt.as_deref(), Some("Fix the router"));
        let key = format!("ghp_{}", "a1B2".repeat(9));
        let hidden = named("fixture", &format!("{key} opens the fixture"), None).unwrap();
        assert!(!hidden.contains(&key), "{hidden}");
    }

    async fn metered_account(state: &DaemonState, id: &str, now: u64) -> AccountRecord {
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":id, "provider":"codex", "label":"Fixture", "readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
            "usage":{"observed_at_secs":now,"groups":[],"earned_reset_available":false}
        }))
        .unwrap();
        let mut ledger = state.inner.ledger.write().await;
        ledger.upsert_account(account.clone());
        let revision = ledger.account_revision(&account.id).unwrap();
        let binding = crate::trail::Binding::from_meter(&account, id.into(), revision).unwrap();
        state
            .inner
            .runtime
            .trail_bindings
            .write()
            .await
            .insert(account.id.clone(), binding);
        account
    }

    fn lease_on(state: &DaemonState, account: &AccountRecord, now: u64) -> Lease {
        Lease {
            token: LeaseToken(1),
            session_id: vapor_proto::SessionId("session".into()),
            host_id: state.host_id().clone(),
            account_id: account.id.clone(),
            provider: account.provider,
            tier: vapor_proto::ModelTier::Standard,
            acquired_at_secs: now,
            expires_at_secs: now + 60,
        }
    }

    // [missions.reserve]
    #[tokio::test]
    async fn only_the_local_snapshot_marks_room_held_back_for_a_mission() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};

        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let login = metered_account(&state, "codex:work", now).await;
        for (active, used, reset, expected) in [
            (false, 9_500, 9_000, false),
            (true, 10_000, 9_000, false),
            (true, 9_500, 9_000, true),
            (true, 9_500, 1_800, false),
            (true, 8_000, 9_000, false),
        ] {
            state.mission_memory().note(active, 0);
            let usage = UsageSnapshot {
                observed_at_secs: now,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints(used),
                    resets_at_secs: Some(now + reset),
                    window_secs: 18_000,
                }),
                ..Default::default()
            };
            state
                .inner
                .ledger
                .write()
                .await
                .update_account_usage(&login.id, usage)
                .unwrap();
            let local = state.local_snapshot().await;
            assert_eq!(
                local.accounts[0].facets.get("mission_reserve"),
                expected.then_some(&serde_json::Value::Bool(true))
            );
            assert!(
                !state.snapshot().await.accounts[0]
                    .facets
                    .contains_key("mission_reserve")
            );
        }
    }

    // [prompt.start] [sessions.reopen]
    #[tokio::test]
    async fn connections_only_refuses_new_grants_but_keeps_a_running_subscription() {
        let dir = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(dir.path().to_owned());
        metered_account(&state, "codex:a", DaemonState::now_secs()).await;
        let mut req = AcquireLeaseRequest {
            session_id: vapor_proto::SessionId("active".into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Codex,
            tier: vapor_proto::ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let active = state.acquire_lease(req.clone()).await.unwrap().unwrap();
        state.connections_only_for_test(true);
        let login = state.account(&active.account_id).await.unwrap();
        assert!(state.upsert_account(login).await.is_err());
        assert!(state.import_local_accounts().await.is_err());
        assert!(state.probe_local_usage().await.is_err());
        assert!(
            state
                .renew_claude_sign_in(&active.account_id)
                .await
                .is_err()
        );
        assert!(
            state
                .switch_exclusive_slot(&active.account_id, true)
                .await
                .is_err()
        );
        assert!(
            state
                .claim_reset(
                    &active.account_id,
                    vapor_providers::codex_rpc::ClaimRequester::Person
                )
                .await
                .is_err()
        );
        req.session_id = vapor_proto::SessionId("new".into());
        for result in [
            state.acquire_lease(req.clone()).await,
            state.acquire_at_limit(req.clone(), true).await,
            state.acquire_from(req, true, true).await,
        ] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        assert_ne!(
            state.renew_lease(active.token, 60).await.unwrap(),
            Renewal::Lost
        );
        assert!(state.release_lease(active.token).await.unwrap());
        state.ledger().read().await.verify_invariants().unwrap();
    }

    #[tokio::test]
    async fn switch_logins_off_keeps_old_wrappers_on_their_login_but_allows_new_sessions() {
        use vapor_proto::settings::Setting::SwitchLogins;

        let dir = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(dir.path().to_owned());
        let now = DaemonState::now_secs();
        let own = metered_account(&state, "codex:a", now).await;
        let mut req = AcquireLeaseRequest {
            session_id: vapor_proto::SessionId("existing".into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Codex,
            tier: vapor_proto::ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        state.acquire_lease(req.clone()).await.unwrap().unwrap();
        let spare = metered_account(&state, "codex:b", now).await;
        crate::settings::set(&state, [(SwitchLogins, false)].into(), false)
            .await
            .unwrap();
        req.exclude_accounts.push(own.id);
        assert!(state.acquire_lease(req.clone()).await.unwrap().is_none());
        assert!(
            state
                .acquire_from(req.clone(), true, true)
                .await
                .unwrap()
                .is_none()
        );
        let mut new = req.clone();
        new.session_id = vapor_proto::SessionId("new".into());
        let lease = state.acquire_lease(new).await.unwrap().unwrap();
        assert_eq!(lease.account_id, spare.id);
        state.release_lease(lease.token).await.unwrap();
        crate::settings::set(&state, [(SwitchLogins, true)].into(), false)
            .await
            .unwrap();
        assert_eq!(
            state.acquire_lease(req).await.unwrap().unwrap().account_id,
            spare.id
        );
    }

    #[tokio::test]
    async fn same_client_also_blocks_a_direct_request_for_another_provider() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let mut claude = metered_account(&state, "codex:work", now).await;
        claude.id = AccountId("claude:work".into());
        claude.provider = ProviderKind::Claude;
        state.upsert_account(claude).await.unwrap();
        state.usage_notes().keep_same_client(true);
        let mut req = AcquireLeaseRequest {
            session_id: vapor_proto::SessionId("session".into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: vapor_proto::ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let lease = state.acquire_lease(req.clone()).await.unwrap().unwrap();
        req.provider = ProviderKind::Codex;
        assert!(state.acquire_lease(req.clone()).await.unwrap().is_none());
        state.release_lease(lease.token).await.unwrap();
        assert!(state.acquire_lease(req).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_queued_renewal_cannot_revive_a_lease_that_expired_while_waiting() {
        let state = DaemonState::new(Default::default(), None, None);
        let account = metered_account(&state, "work", 40).await;
        let lease = lease_on(&state, &account, 40);
        let mut ledger = state.ledger().write().await;
        ledger.restore_leases(vec![lease.clone()], 40);
        let now = std::cell::Cell::new(lease.expires_at_secs - 1);
        let mut renewal =
            std::pin::pin!(state.renew_lease_with_clock(lease.token, 60, || now.get()));
        assert!(futures_util::poll!(&mut renewal).is_pending());
        now.set(lease.expires_at_secs);
        drop(ledger);
        assert_eq!(renewal.await.unwrap(), Renewal::Lost);
        assert_eq!(
            state.ledger().read().await.get_lease(lease.token),
            Some(&lease)
        );
    }

    /// A daemon with one harness and one session adopted from wrapper `wrapper`.
    async fn adopted(wrapper: &str) -> (DaemonState, String) {
        let state = DaemonState::new(Default::default(), None, None);
        state
            .upsert_account(AccountRecord {
                facets: Default::default(),
                id: AccountId("claude:work".into()),
                label: "work".into(),
                provider: ProviderKind::Claude,
                host_id: None,
                pinned_host: None,
                config_dir: None,
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: Default::default(),
            })
            .await
            .unwrap();
        let record = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: vapor_proto::SessionId(wrapper.into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                cwd: "/work/project".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id;
        (state, record)
    }

    // [sessions.reopen] The old terminal can report an ID after the person
    // has opened its conversation in a new pane. The row keeps its original name.
    #[tokio::test]
    async fn a_delayed_adoption_cannot_replace_a_reopened_connection() {
        let (state, id) = adopted("original").await;
        let mut opened = state.get_task(&id).unwrap();
        let account = AccountId("connection/work/revision".into());
        opened.account_id = Some(account.clone());
        let original = opened.session_id.take().unwrap();
        for owner in [None, Some(vapor_proto::SessionId("next".into()))] {
            opened.session_id = owner.clone();
            state.inner.tasks.write().unwrap().upsert(opened.clone());
            let late = AdoptSessionRequest {
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: original.clone(),
                account_id: account.clone(),
                provider: opened.provider,
                cwd: opened.cwd.clone(),
                rex_session: None,
                rex_block: None,
                native_session_id: None,
            };
            assert!(state.adopt_session(late).await.is_err());
            assert_eq!(state.get_task(&id).unwrap().session_id, owner);
        }
    }

    /// Removes the record, as a dismissal does, the first time a session change reaches
    /// the window between the table and its publish.
    fn remove_in_the_window(state: &DaemonState) {
        let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *state.event_log().before_publish.lock().unwrap() = Some(crate::events_v2::PublishHook(
            Arc::new(move |state: &DaemonState, id: &str| {
                if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    state.inner.tasks.write().unwrap().remove(id);
                    state.publish_removal(id, vapor_events::Origin::INTERNAL);
                }
            }),
        ));
    }

    // A wrapper report changes its record under the table's lock and publishes after
    // releasing it; the record is removed in between. No update follows the removal,
    // in the broadcasts or the log, and the wrapper map forgets the record.
    #[tokio::test]
    async fn a_report_whose_record_is_removed_before_its_publish_sends_no_update() {
        let (state, record) = adopted("window-1").await;
        let mut rx = state.subscribe();
        remove_in_the_window(&state);
        state.emit_event(PoolEvent::SessionStatus {
            session_id: vapor_proto::SessionId("window-1".into()),
            activity: vapor_proto::SessionActivity::Idle,
            attention: None,
            detail: None,
        });
        let mut heard = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                PoolEvent::TaskUpdated(task) => heard.push(format!("updated {}", task.id)),
                PoolEvent::TaskRemoved { task_id } => heard.push(format!("removed {task_id}")),
                _ => {}
            }
        }
        assert_eq!(heard, vec![format!("removed {record}")]);
        let logged = state
            .vapor_store()
            .unwrap()
            .latest_events_by_subject(&["session.updated", "session.removed"])
            .unwrap();
        assert_eq!(
            logged[&format!("session/{record}")].event_type,
            "session.removed"
        );
        assert_eq!(state.event_log().session_record("window-1"), None);
        assert_eq!(state.event_log().session_count(), 0);
    }

    #[tokio::test]
    async fn spare_capacity_requires_the_run_to_still_hold_its_lease() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let target = metered_account(&state, "target-payer", now).await;
        let lease = lease_on(&state, &target, now);
        let token = lease.token;
        state
            .inner
            .ledger
            .write()
            .await
            .restore_leases(vec![lease], now);
        assert_eq!(
            state.spare_capacity(&target.id, Some(token)).await,
            Some(("target-payer".into(), now))
        );
        state.inner.ledger.write().await.release(token);
        assert_eq!(state.spare_capacity(&target.id, Some(token)).await, None);
    }

    #[tokio::test]
    async fn spare_capacity_requires_the_current_target_enrollment() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let target = metered_account(&state, "target-payer", now).await;
        assert_eq!(
            state.spare_capacity(&target.id, None).await,
            Some(("target-payer".into(), now))
        );
        {
            let mut ledger = state.inner.ledger.write().await;
            ledger.remove_account(&target.id, false).unwrap();
            ledger.upsert_account(target.clone());
        }
        assert_eq!(state.spare_capacity(&target.id, None).await, None);
    }

    #[tokio::test]
    async fn spare_capacity_cannot_exclude_a_competing_payer_from_stale_evidence() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let target = metered_account(&state, "target-payer", now).await;
        let other = metered_account(&state, "other-payer", now).await;
        let lease = lease_on(&state, &other, now);
        state
            .inner
            .ledger
            .write()
            .await
            .restore_leases(vec![lease], now);
        assert_eq!(
            state.spare_capacity(&target.id, None).await,
            Some(("target-payer".into(), now))
        );
        {
            let mut ledger = state.inner.ledger.write().await;
            ledger.set_account_readiness(
                &other.id,
                AccountReadiness::Held {
                    reason: "owner".into(),
                },
            );
            ledger.set_account_readiness(&other.id, AccountReadiness::Ready);
        }
        assert_eq!(state.spare_capacity(&target.id, None).await, None);
    }

    #[test]
    fn a_pane_gone_after_the_machine_restarted_was_lost_not_closed() {
        // Last heard from before the machine started again: lost with it.
        assert!(lost_in_restart(1_000, Some(2_000)));
        // Heard from since the restart: a pane gone now was closed by someone.
        assert!(!lost_in_restart(3_000, Some(2_000)));
        // When the start time is unknown, a gone pane counts as closed, as before.
        assert!(!lost_in_restart(1_000, None));
        // The machine's start, read from pid 1: vapor_os::process tests it.
    }

    #[test]
    fn only_a_process_younger_than_the_tasks_last_word_counts_as_a_newcomer() {
        let now = 1_000_000;
        // Running for an hour, task heard from a minute ago: the wrapper itself.
        assert!(!started_after_task(3600, now - 60, now));
        // Started within the slack of the last report: not enough to say.
        assert!(!started_after_task(30, now - 100, now));
        // Started ten minutes ago, task silent for a day: somebody else's process.
        assert!(started_after_task(600, now - 86_400, now));
        assert!(!started_after_task(u64::MAX, 0, now));
    }

    fn unique_test_dir(label: &str) -> PathBuf {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapord-state-test-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn a_claude_refusal_only_pauses_the_login_while_the_limit_is_unknown() {
        use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};
        let now = DaemonState::now_secs();
        let window = |used, resets| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: Some(now + resets),
            window_secs: 604_800,
        };
        let usage = |observed_at, five_hour_used, weekly_used| UsageSnapshot {
            observed_at_secs: observed_at,
            five_hour: Some(window(five_hour_used, 3_600)),
            weekly: Some(window(weekly_used, 4 * 86_400)),
            groups: vec![QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(window(10_000, 4 * 86_400)),
            }],
            earned_reset_available: false,
        };
        let state = DaemonState::new(Default::default(), None, None);
        let session = vapor_proto::SessionId("s1".into());
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id": "claude:test-1", "provider":"claude", "label":"Test",
            "readiness":"ready", "active_sessions":0, "active_frontier_sessions":0,
            "supports_images":true,
        }))
        .unwrap();
        let id = account.id.clone();
        state.upsert_account(account).await.unwrap();
        let lease = state
            .acquire_lease(vapor_proto::AcquireLeaseRequest {
                session_id: session.clone(),
                host_id: vapor_proto::HostId("local".into()),
                provider: ProviderKind::Claude,
                tier: vapor_proto::ModelTier::Standard,
                exclude_accounts: vec![],
                allow_model_fallback: false,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 60,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, id);

        // Even before the first reading, the menu can name the model.
        state
            .note_limit_seen(
                &session,
                &id,
                ProviderKind::Claude,
                "Claude Opus limit reached",
            )
            .await
            .unwrap();
        let row = state.account(&id).await.unwrap();
        assert_eq!(row.readiness, AccountReadiness::Ready);
        assert!(vapor_providers::claude_usage::model_limit(
            &row,
            Some("opus"),
            DaemonState::now_secs()
        ));
        assert!(!vapor_providers::claude_usage::model_limit(
            &row,
            Some("fable"),
            DaemonState::now_secs()
        ));

        // A recent reading can also single out Fable on its own.
        let report = || {
            state.note_limit_seen(
                &session,
                &id,
                ProviderKind::Claude,
                "Claude usage limit reached",
            )
        };
        state
            .ledger()
            .write()
            .await
            .update_account_usage(&id, usage(now, 1_000, 5_400))
            .unwrap();
        report().await.unwrap();
        assert_eq!(
            state.account(&id).await.unwrap().readiness,
            AccountReadiness::Ready
        );

        // A stale model meter must not set a week-long deadline.
        state
            .ledger()
            .write()
            .await
            .update_account_usage(&id, usage(now - 3_600, 1_000, 5_400))
            .unwrap();
        report().await.unwrap();
        let after_limit = state.account(&id).await.unwrap();
        assert!(
            matches!(
                &after_limit.readiness,
                AccountReadiness::Limited { reason, .. } if reason == vapor_core::ranking::LIMIT_SEEN
            ),
            "{:?}",
            after_limit.readiness
        );

        assert!(
            vapor_core::lease::account_quota_deadline(&after_limit, now).unwrap() <= now + 3_600
        );
        // A pre-limit or same-second meter (`observed_at_secs <= limit_noted_at`) and
        // meters where all-model `five_hour` or `weekly` is full stay `Limited`.
        let current = state
            .inner
            .ledger
            .read()
            .await
            .get_account(&id)
            .unwrap()
            .clone();
        let noted_at = vapor_core::lease::session_limit_noted_at(&current, DaemonState::now_secs())
            .unwrap()
            .unwrap();
        for (obs, fh, wk) in [
            (noted_at, 1_000, 5_400),
            (noted_at - 1, 1_000, 5_400),
            (noted_at + 1, 10_000, 5_400),
            (noted_at + 1, 1_000, 10_000),
        ] {
            let mut fresh = after_limit.clone();
            fresh.usage = Some(usage(obs, fh, wk));
            assert!(
                !crate::probe::claude_session_can_resume(&current, &fresh, noted_at + 1),
                "unexpectedly lifted for obs={obs}, fh={fh}, wk={wk}"
            );
        }

        // A fresh post-limit native meter (`observed_at_secs > limit_noted_at`) with room
        // in both all-model windows lifts `Limited` -> `Ready`.
        let mut fresh_post_limit = after_limit.clone();
        fresh_post_limit.usage = Some(usage(noted_at + 1, 1_000, 5_400));
        {
            let mut ledger = state.inner.ledger.write().await;
            let current = ledger.get_account(&id).unwrap();
            assert!(crate::probe::claude_session_can_resume(
                current,
                &fresh_post_limit,
                noted_at + 1
            ));
            ledger.confirm_account_quota_reset(&id).unwrap();
        }
        assert_eq!(
            state.account(&id).await.unwrap().readiness,
            AccountReadiness::Ready
        );
    }

    #[tokio::test]
    async fn private_agy_enrollment_cannot_be_forged_by_a_general_account_edit() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = metered_account(&state, "codex:source", DaemonState::now_secs()).await;
        row.provider = ProviderKind::Antigravity;
        row.id = AccountId("agy:work".into());
        row.config_dir = Some("/tmp/example/.gemini/antigravity-cli".into());
        row.facets.insert(
            vapor_proto::AGY_PROFILE.into(),
            serde_json::json!({"email":"work@example.org", "version":"1.6.7"}),
        );
        row.facets
            .insert(vapor_proto::AGY_DEFAULT.into(), true.into());
        assert!(state.upsert_account(row.clone()).await.is_err());
        assert!(state.account(&row.id).await.is_none());
        state.ledger().write().await.upsert_account(row.clone());
        let mut stale = row.clone();
        stale.config_dir = None;
        stale.facets.clear();
        assert!(state.upsert_account(stale).await.is_err());
        assert_eq!(state.account(&row.id).await.unwrap(), row);
    }

    #[tokio::test]
    async fn a_renewal_keeps_a_hold_placed_after_the_last_read() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut login = metered_account(&state, "codex:work", DaemonState::now_secs()).await;
        login.label = "New name".into();
        for until in [None, Some(u64::MAX)] {
            let held = state
                .hold_account_until(&login.id, "Review".into(), until)
                .await
                .unwrap()
                .unwrap();
            let saved = state.upsert_account(login.clone()).await.unwrap();
            assert_eq!(saved.label, login.label);
            assert_eq!(saved.readiness, held.readiness);
            assert_eq!(
                state.account(&login.id).await.unwrap().readiness,
                held.readiness
            );
        }
    }

    // [usage.actions] A stale Resume must not sign a login in or undo a usage limit.
    #[tokio::test]
    async fn a_stale_resume_keeps_the_providers_latest_reading() {
        let now = DaemonState::now_secs();
        for readiness in [
            AccountReadiness::SignedOut,
            AccountReadiness::Limited {
                resets_at_secs: Some(now + 60),
                reason: "usage limit".into(),
            },
        ] {
            let state = DaemonState::new(Default::default(), None, None);
            let login = metered_account(&state, "codex:work", now).await;
            let row = state
                .inner
                .ledger
                .write()
                .await
                .set_account_readiness(&login.id, readiness)
                .unwrap();
            let events = state.subscribe();
            assert_eq!(
                state.unhold_account(&login.id).await.unwrap(),
                Some(row.clone())
            );
            assert_eq!(state.account(&login.id).await, Some(row));
            assert!(events.is_empty());
        }
    }

    #[tokio::test]
    async fn lifting_a_timed_hold_preserves_a_reported_quota_limit() {
        let state = DaemonState::new(Default::default(), None, None);
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"codex:test", "provider":"codex", "label":"Test", "readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
        }))
        .unwrap();
        let id = account.id.clone();
        state.upsert_account(account).await.unwrap();
        let now = DaemonState::now_secs();
        let mut paused = state
            .hold_account_until(&id, "maintenance".into(), Some(now + 120))
            .await
            .unwrap()
            .unwrap();
        state
            .inner
            .ledger
            .write()
            .await
            .note_account_limit(&id, now + 240, now)
            .unwrap();

        let unheld = state.unhold_account(&id).await.unwrap().unwrap();
        assert_eq!(
            unheld.readiness,
            AccountReadiness::Limited {
                resets_at_secs: Some(now + 240),
                reason: vapor_core::ranking::LIMIT_SEEN.into(),
            }
        );
        // The same cooldown can already be visible if the timed hold expired first.
        assert_eq!(
            state.unhold_account(&id).await.unwrap().unwrap().readiness,
            unheld.readiness
        );
        // [usage.actions] A renewal begun before Resume can update the name,
        // but the session still has to wait for its own reset.
        paused.label = "New name".into();
        let updated = state
            .save_login(paused, LoginEdit::Details)
            .await
            .unwrap()
            .0;
        assert_eq!(updated.label, "New name");
        assert_eq!(updated.readiness, unheld.readiness);
        let ledger = state.inner.ledger.read().await;
        assert_eq!(
            vapor_core::lease::session_limit_noted_at(ledger.get_account(&id).unwrap(), now),
            Some(Some(now))
        );
    }

    #[tokio::test]
    async fn a_timed_hold_restores_signed_out_readiness_after_daemon_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pool.json");
        let state = DaemonState::new(Default::default(), Some(path.clone()), None);
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"claude:test", "provider":"claude", "label":"Test", "readiness":"signed_out",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
        }))
        .unwrap();
        let id = account.id.clone();
        state.upsert_account(account).await.unwrap();
        let until = DaemonState::now_secs() + 120;
        state
            .hold_account_until(&id, "maintenance".into(), Some(until))
            .await
            .unwrap();
        assert!(state.snapshot().await.accounts[0].facets.is_empty());
        drop(state);

        let reopened = DaemonState::load_or_new(Default::default(), Some(path), None).unwrap();
        let ledger = reopened.inner.ledger.read().await;
        assert!(vapor_core::ranking::timed_hold(
            &ledger.snapshot(until - 1).accounts[0].readiness
        ));
        assert_eq!(
            ledger.snapshot(until).accounts[0].readiness,
            AccountReadiness::SignedOut
        );
    }

    // [usage.actions]
    #[tokio::test]
    async fn unavailable_resets_identify_the_subscription_even_after_removal() {
        use vapor_providers::codex_rpc::ClaimRequester;
        let state = DaemonState::new(Default::default(), None, None);
        for kind in ProviderKind::ALL {
            for prefix in [kind.as_str(), kind.command()] {
                let id = AccountId(format!("{prefix}:missing"));
                let reply = state
                    .claim_reset(&id, ClaimRequester::Person)
                    .await
                    .unwrap();
                assert_eq!(reply.provider, kind);
                assert_eq!(reply.status, ClaimResetStatus::Unavailable);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let row = vapor_providers::import::signed_in(
            ProviderKind::Grok,
            Some(dir.path()),
            "dev@example.com",
            Some(&"a".repeat(64)),
        );
        let id = row.id.clone();
        state.upsert_account(row).await.unwrap();
        let reply = state
            .claim_reset(&id, ClaimRequester::Person)
            .await
            .unwrap();
        assert_eq!(reply.provider, ProviderKind::Grok);
        assert_eq!(reply.status, ClaimResetStatus::Unavailable);
        assert!(reply.reason.unwrap().contains("grok usage"));
    }

    #[tokio::test]
    async fn a_grok_login_identifies_the_subscription_only_on_the_local_machine() {
        use vapor_providers::{grok, import};
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None);
        let key = "a".repeat(64);
        let row = import::signed_in(
            ProviderKind::Grok,
            Some(dir.path()),
            "dev@example.com",
            Some(&key),
        );
        state.upsert_account(row).await.unwrap();
        assert_eq!(grok::binding(&state.snapshot().await.accounts[0]), None);
        let mut local = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(grok::binding(&local), Some(key.as_str()));
        grok::bind(&mut local, &"b".repeat(64));
        assert!(state.upsert_account(local).await.is_err());
        assert_eq!(
            grok::binding(&state.local_snapshot().await.accounts[0]),
            Some(key.as_str())
        );
    }

    #[tokio::test]
    async fn a_login_stays_separate_through_a_new_sign_in_and_a_restart() {
        use vapor_proto::Sharing;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pool.json");
        let state = DaemonState::new(Default::default(), Some(path.clone()), None);
        let mut login: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"claude:b", "provider":"claude", "label":"Claude B", "readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
        }))
        .unwrap();
        login.set_sharing(Sharing::With("/home/dev/.claude"));
        let before = state.upsert_account(login).await.unwrap();
        assert_eq!(before.sharing(), Sharing::With("/home/dev/.claude"));

        let mut events = state.subscribe();
        let separate = state.set_sharing(&before.id, Sharing::Separate).await;
        assert_eq!(separate.unwrap().unwrap().sharing(), Sharing::Separate);
        let mut told = events.try_recv().unwrap();
        state.present_event(&mut told);
        assert!(
            matches!(&told, PoolEvent::AccountUpdated(row) if row.sharing() == Sharing::Separate)
        );

        // A sign-in that began before the choice saves the login as it was then.
        let again = state.upsert_account(before).await.unwrap();
        assert_eq!(again.sharing(), Sharing::Separate);
        assert_eq!(state.snapshot().await.accounts, [again]);
        drop(state);
        let reopened = DaemonState::load_or_new(Default::default(), Some(path), None).unwrap();
        let saved = reopened.snapshot().await.accounts.remove(0);
        assert_eq!(saved.sharing(), Sharing::Separate);

        let gone = AccountId("claude:gone".into());
        let nobody = reopened.set_sharing(&gone, Sharing::Kept).await.unwrap();
        assert_eq!(nobody, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn two_screens_adding_one_folder_get_the_same_saved_login() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("profile");
        let alias = home.path().join("alias");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&folder, &alias).unwrap();
        let row: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"claude:first", "provider":"claude", "label":"First", "readiness":"ready",
            "config_dir":folder, "active_sessions":0, "active_frontier_sessions":0, "supports_images":true
        })).unwrap();
        let mut other = row.clone();
        other.config_dir = Some(alias.to_string_lossy().into_owned());
        for path in [None, Some(home.path().join("pool.json"))] {
            let open = || {
                let host = HostId("local".into());
                let policy = RoutingPolicy::default();
                match path.clone() {
                    None => DaemonState::new(policy, None, None).with_host_id(host),
                    Some(path) => {
                        DaemonState::load_for_host(policy, Some(path), None, host).unwrap()
                    }
                }
                .with_home_dir(home.path().to_owned())
            };
            let state = open();
            assert_eq!(
                state.database_path(),
                path.as_ref().map(|_| home.path().join("vapor.db"))
            );
            let (a, b) = tokio::join!(
                state.save_account(row.clone(), true),
                state.save_account(other.clone(), true)
            );
            let (a, b) = (a.unwrap(), b.unwrap());
            assert_eq!(a.0, b.0);
            assert_ne!(a.1, b.1, "only one request added the login");
            let held = state
                .hold_account(&row.id, "Review".into())
                .await
                .unwrap()
                .unwrap();
            let before = state.ledger().read().await.account_revisions();
            let mut events = state.subscribe();
            let mut stale = row.clone();
            stale.id = AccountId("claude:other".into());
            stale.label = "Other".into();
            let saved = state.save_account(stale, true).await.unwrap();
            assert_eq!(saved, (held.clone(), false));
            assert_eq!(state.ledger().read().await.account_revisions(), before);
            assert!(matches!(
                events.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ));
            assert_eq!(state.snapshot().await.accounts, std::slice::from_ref(&held));
            if path.is_some() {
                assert_eq!(open().snapshot().await.accounts, [held]);
            }
        }
    }

    #[tokio::test]
    async fn a_failed_login_save_keeps_the_previous_pool_and_reuses_the_id() {
        use vapor_proto::{ExclusiveSlotMeta, ExclusiveSlotState};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pool.json");
        let open = || {
            DaemonState::load_for_host(
                RoutingPolicy::default(),
                Some(path.clone()),
                None,
                HostId("local".into()),
            )
            .unwrap()
        };
        let state = open();
        let owner: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"agy:local", "provider":"antigravity", "label":"Original", "readiness":"ready",
            "active_sessions":0, "active_frontier_sessions":0, "supports_images":false
        }))
        .unwrap();
        state.upsert_account(owner.clone()).await.unwrap();
        let mut next = owner.clone();
        next.id = AccountId("agy:next".into());
        next.label = "Next".into();
        ExclusiveSlotMeta {
            state: ExclusiveSlotState::Active,
            email: None,
            browser_profile: None,
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut next);

        let before = state.ledger().read().await.account_revisions();
        {
            // The caller goes away while another write is ahead of it.
            let _writer = state.inner.persist_lock.lock().await;
            let interrupted = state.save_account(next.clone(), true);
            tokio::pin!(interrupted);
            assert!(futures_util::poll!(&mut interrupted).is_pending());
        }
        assert_eq!(state.ledger().read().await.account_revisions(), before);

        // Fail the rename after writing the temporary file, even as root.
        let backup = dir.path().join("backup");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut events = state.subscribe();
        assert!(state.save_account(next.clone(), true).await.is_err());
        assert_eq!(state.snapshot().await.accounts, [owner]);
        assert_eq!(state.ledger().read().await.account_revisions(), before);
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        let (saved, changed) = state.save_account(next.clone(), true).await.unwrap();
        assert!(changed);
        assert_eq!(saved.id, next.id);
        assert_eq!(
            ExclusiveSlotMeta::from_record(&saved).unwrap().state,
            ExclusiveSlotState::Parked
        );
        let accounts = state.snapshot().await.accounts;
        assert_eq!(accounts.len(), 2);
        drop(state);
        assert_eq!(open().snapshot().await.accounts, accounts);
    }

    #[tokio::test]
    async fn daemon_reopens_an_older_offline_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pool.json");
        let legacy = serde_json::json!({
            "accounts":[{
                "id":"claude:test", "provider":"claude", "label":"Test", "readiness":"ready",
                "active_sessions":0, "active_frontier_sessions":0, "supports_images":true
            }],
            "policy": RoutingPolicy::default(), "handoffs":[]
        });
        save_snapshot_atomic(&path, &legacy).unwrap();
        let state = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(path.clone()),
            None,
            HostId("local".into()),
        )
        .unwrap();
        assert_eq!(state.snapshot().await.accounts[0].id.0, "claude:test");
        state.persist().await.unwrap();
        let saved: PoolSnapshot = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.accounts[0].id.0, "claude:test");
        assert!(saved.leases.is_empty());
    }

    #[test]
    fn broken_pool_names_the_file_and_how_to_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pool.json");
        for broken in [
            "",
            "{",
            "{}",
            r#"{"accounts":[],"leases":null}"#,
            r#"{"accounts":[],"metadata":{"lease_token_watermark":"bad"}}"#,
        ] {
            std::fs::write(&path, broken).unwrap();
            let error = DaemonState::load_for_host(
                RoutingPolicy::default(),
                Some(path.clone()),
                None,
                HostId("local".into()),
            )
            .err()
            .expect("must not discard the broken pool");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains(&path.display().to_string()));
            assert!(error.to_string().contains("backup"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        }
    }

    #[cfg(unix)]
    #[test]
    fn pool_snapshot_is_private_on_creation_and_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_test_dir("pool-permissions");
        let path = dir.join("pool.json");
        let snapshot = PoolSnapshot::default();
        save_snapshot_atomic(&path, &snapshot).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let update = PoolSnapshot {
            generated_at_secs: 42,
            ..snapshot
        };
        save_snapshot_atomic(&path, &update).unwrap();
        assert_eq!(load_snapshot(&path).unwrap(), update);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn create_git_repo_with_mtime(
        src_dir: &Path,
        name: &str,
        git_file: &str,
        mtime: SystemTime,
    ) -> PathBuf {
        let repo = src_dir.join(name);
        let git_dir = repo.join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let file = std::fs::File::create(git_dir.join(git_file)).unwrap();
        file.set_modified(mtime).unwrap();
        repo
    }

    #[test]
    fn projects_sort_where_a_session_runs_first_then_mtime_desc_then_name_asc() {
        let home = unique_test_dir("recent-projects-sort");
        let src_dir = home.join("src");
        let base = SystemTime::now() + Duration::from_secs(60);

        create_git_repo_with_mtime(
            &src_dir,
            "aaa-stale",
            "HEAD",
            base + Duration::from_secs(10),
        );
        create_git_repo_with_mtime(&src_dir, "mmm-mid", "index", base + Duration::from_secs(20));
        create_git_repo_with_mtime(
            &src_dir,
            "zzz-newest",
            "HEAD",
            base + Duration::from_secs(30),
        );
        let active_repo = create_git_repo_with_mtime(
            &src_dir,
            "bbb-active-old",
            "HEAD",
            base + Duration::from_secs(5),
        );

        let folder = active_repo.to_string_lossy().into_owned();
        let running = vec![("bbb-active-old".to_string(), folder)];

        let host = HostId("test-host".to_string());
        let scanned = scan_src_git_repos(&home, &host);
        let sorted = cap_listed_projects(merge_running(scanned, &running, &host));
        let names: Vec<&str> = sorted.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["bbb-active-old", "zzz-newest", "mmm-mid", "aaa-stale"]
        );
        assert!(sorted[0].active_rex_session);
        assert!(!sorted[1].active_rex_session);

        let _ = std::fs::remove_dir_all(&home);
    }

    /// Regression: the project picker listed dozens of short-lived worktrees as if they
    /// were projects, with nothing to tell them apart and real repositories cut off.
    #[test]
    fn worktrees_name_their_repository_and_sort_after_real_repositories() {
        let home = unique_test_dir("projects-worktrees");
        let src_dir = home.join("src");
        let base = SystemTime::now() + Duration::from_secs(60);

        let repo = create_git_repo_with_mtime(&src_dir, "acme-api", "HEAD", base);
        create_git_repo_with_mtime(
            &src_dir,
            "older-repo",
            "HEAD",
            base - Duration::from_secs(30),
        );
        // A linked worktree: `.git` is a file pointing into the repository, and it is the
        // most recently touched directory of all.
        let worktree = src_dir.join("acme-api-fix-login-1203");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}/.git/worktrees/acme-api-fix-login-1203\n",
                repo.display()
            ),
        )
        .unwrap();

        let host = HostId("test-host".to_string());
        let listed = merge_running(scan_src_git_repos(&home, &host), &[], &host);
        let names: Vec<&str> = listed.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["acme-api", "older-repo", "acme-api-fix-login-1203"]
        );
        assert_eq!(listed[0].worktree_of, None);
        assert_eq!(listed[2].worktree_of.as_deref(), Some("acme-api"));

        // A plain `.git` file that is not a worktree link (for example a submodule) is not one.
        let submodule = src_dir.join("vendored");
        std::fs::create_dir_all(&submodule).unwrap();
        std::fs::write(
            submodule.join(".git"),
            "gitdir: ../acme-api/.git/modules/vendored\n",
        )
        .unwrap();
        assert_eq!(worktree_parent_name(&submodule), None);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn projects_cap_at_25_but_keep_every_one_where_a_session_runs() {
        let home = unique_test_dir("recent-projects-cap");
        let src_dir = home.join("src");
        let base = SystemTime::now() + Duration::from_secs(60);

        for i in 0..30u64 {
            create_git_repo_with_mtime(
                &src_dir,
                &format!("repo-{i:02}"),
                "HEAD",
                base + Duration::from_secs(i * 10),
            );
        }

        let host = HostId("test-host".to_string());
        let scanned = scan_src_git_repos(&home, &host);
        let capped = cap_listed_projects(merge_running(scanned, &[], &host));
        assert_eq!(capped.len(), MAX_LISTED_PROJECTS);
        assert_eq!(capped[0].name, "repo-29");
        assert_eq!(capped[24].name, "repo-05");

        // Sessions run in more projects than that, and none of them is left out.
        let running: Vec<(String, String)> = (0..27)
            .map(|i| format!("repo-{i:02}"))
            .map(|name| {
                (
                    name.clone(),
                    src_dir.join(name).to_string_lossy().into_owned(),
                )
            })
            .collect();
        let scanned = scan_src_git_repos(&home, &host);
        let capped_active = cap_listed_projects(merge_running(scanned, &running, &host));
        assert_eq!(capped_active.len(), 27);
        assert!(capped_active.iter().all(|p| p.active_rex_session));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn state_load_syncs_meter_readiness_without_clobbering_holds() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};

        let dir = unique_test_dir("meter-readiness-load");
        let state_path = dir.join("pool.json");
        let now = DaemonState::now_secs();

        let full_usage = UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(now + 3_600),
                window_secs: 604_800,
            }),
            groups: vec![],
            earned_reset_available: false,
        };

        let codex_ready_but_full = AccountRecord {
            facets: Default::default(),
            id: AccountId("codex:full".into()),
            label: "Codex Full".into(),
            provider: ProviderKind::Codex,
            host_id: Some(HostId("local".into())),
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(full_usage.clone()),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let claude_held_and_full = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:held".into()),
            label: "Claude Held".into(),
            provider: ProviderKind::Claude,
            host_id: Some(HostId("local".into())),
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Held {
                reason: "manual pause".into(),
            },
            usage: Some(full_usage),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };

        let seeded = PoolSnapshot {
            generated_at_secs: now,
            accounts: vec![codex_ready_but_full, claude_held_and_full.clone()],
            leases: vec![],
            metadata: Default::default(),
        };
        std::fs::write(&state_path, serde_json::to_vec(&seeded).unwrap()).unwrap();

        let state = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(state_path),
            None,
            HostId("local".into()),
        )
        .unwrap();

        let loaded = state.snapshot().await;
        let codex = loaded
            .accounts
            .iter()
            .find(|a| a.id.0 == "codex:full")
            .unwrap();
        assert_eq!(
            codex.readiness,
            AccountReadiness::Limited {
                resets_at_secs: Some(now + 3_600),
                reason: vapor_core::ranking::METER_LIMIT.into(),
            }
        );
        let held = loaded
            .accounts
            .iter()
            .find(|a| a.id.0 == "claude:held")
            .unwrap();
        assert_eq!(held.readiness, claude_held_and_full.readiness);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts a mock agy script (scripts/long-tests.sh)"]
    async fn usage_probes_sync_meter_readiness_across_exhaustion_and_recovery() {
        let dir = unique_test_dir("meter-readiness-probe");
        let state_path = dir.join("pool.json");
        let home = dir.join("home");
        let agy_profile = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&agy_profile).unwrap();
        let now = DaemonState::now_secs();

        let agy_ready = AccountRecord {
            facets: Default::default(),
            id: AccountId("antigravity:local".into()),
            label: "AGY Local".into(),
            provider: ProviderKind::Antigravity,
            host_id: Some(HostId("local".into())),
            pinned_host: None,
            config_dir: Some(agy_profile.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };

        let seeded = PoolSnapshot {
            generated_at_secs: now,
            accounts: vec![agy_ready],
            leases: vec![],
            metadata: Default::default(),
        };
        std::fs::write(&state_path, serde_json::to_vec(&seeded).unwrap()).unwrap();

        let state = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(state_path),
            None,
            HostId("local".into()),
        )
        .unwrap()
        .with_home_dir(home.clone());

        // Probe reporting 100% transitions `antigravity:local` Ready -> Limited, and a
        // subsequent probe reporting 20% restores Ready.
        let mock_agy = dir.join("mock-agy");
        let reading = agy_meter(&mock_agy);
        let gemini = |remaining: f64| {
            reading(
                &serde_json::json!({"buckets":[
                    {"id":"gemini-5h","remaining_fraction":remaining,"reset_time":now + 7_200}
                ]})
                .to_string(),
            );
        };
        gemini(0.0);
        let after_full_probe = state
            .probe_local_usage_with_home_and_bins(
                &home,
                mock_agy.to_str().unwrap(),
                "/nonexistent/claude",
                "/nonexistent/codex",
            )
            .await
            .unwrap();
        let agy_limited = after_full_probe
            .accounts
            .iter()
            .find(|a| a.id.0 == "antigravity:local")
            .unwrap();
        assert_eq!(
            agy_limited.readiness,
            AccountReadiness::Limited {
                resets_at_secs: Some(now + 7_200),
                reason: vapor_core::ranking::METER_LIMIT.into(),
            }
        );

        gemini(0.80);
        let after_room_probe = state
            .probe_local_usage_with_home_and_bins(
                &home,
                mock_agy.to_str().unwrap(),
                "/nonexistent/claude",
                "/nonexistent/codex",
            )
            .await
            .unwrap();
        let agy_restored = after_room_probe
            .accounts
            .iter()
            .find(|a| a.id.0 == "antigravity:local")
            .unwrap();
        assert_eq!(agy_restored.readiness, AccountReadiness::Ready);

        // A session saw a refusal, then both model families moved to new
        // five-hour and weekly windows before the old weekly deadline.
        let id = &agy_restored.id;
        let end = now + 44 * 3600;
        state
            .inner
            .ledger
            .write()
            .await
            .note_account_limit(id, end, now - 22 * 3600)
            .unwrap();
        for (third_party_week, ready) in [(end, false), (now + 6 * 86400 + 19 * 3600, true)] {
            let report = serde_json::json!({"buckets":[
                {"id":"gemini-5h","remaining_fraction":1.0,"reset_time":now + 4 * 3600},
                {"id":"gemini-weekly","remaining_fraction":0.75,"reset_time":now + 6 * 86400 + 19 * 3600},
                {"id":"3p-5h","remaining_fraction":0.25,"reset_time":now + 900},
                {"id":"3p-weekly","remaining_fraction":0.16,"reset_time":third_party_week},
            ]});
            reading(&report.to_string());
            let snapshot = state
                .probe_local_usage_with_home_and_bins(
                    &home,
                    mock_agy.to_str().unwrap(),
                    "/nonexistent/claude",
                    "/nonexistent/codex",
                )
                .await
                .unwrap();
            let row = snapshot.accounts.iter().find(|a| a.id == *id).unwrap();
            assert_eq!(
                row.readiness == AccountReadiness::Ready,
                ready,
                "{:?}",
                row.readiness
            );
        }

        // A session saw a refusal, then a fresh post-limit native reading puts the
        // limit on Antigravity's third-party (`3p`) group alone while Gemini has room.
        state
            .inner
            .ledger
            .write()
            .await
            .note_account_limit(id, end, now - 22 * 3600)
            .unwrap();
        let third_party_only = serde_json::json!({"buckets":[
            {"id":"gemini-5h","remaining_fraction":0.92,"reset_time":now + 4 * 3600},
            {"id":"gemini-weekly","remaining_fraction":0.71,"reset_time":now + 6 * 86400},
            {"id":"3p-5h","disabled":true,"remaining_fraction":1.0},
            {"id":"3p-weekly","remaining_fraction":0.0,"reset_time":end},
        ]});
        reading(&third_party_only.to_string());
        let snapshot = state
            .probe_local_usage_with_home_and_bins(
                &home,
                mock_agy.to_str().unwrap(),
                "/nonexistent/claude",
                "/nonexistent/codex",
            )
            .await
            .unwrap();
        let row = snapshot.accounts.iter().find(|a| a.id == *id).unwrap();
        assert_eq!(row.readiness, AccountReadiness::Ready);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn load_retires_legacy_managed_codex_rows_without_falling_back_to_default_home() {
        let dir = tempfile::tempdir().unwrap();
        let pool_path = dir.path().join("pool.json");
        let now = DaemonState::now_secs();
        let unleased_ready = AccountId(format!("codex:managed:{}", "1".repeat(64)));
        let unleased_limited = AccountId(format!("codex:managed:{}", "2".repeat(64)));
        let leased_id = AccountId(format!("codex:managed:{}", "3".repeat(64)));
        let native_id = AccountId("codex:default".into());
        let native_dir = dir.path().join(".codex");
        std::fs::create_dir_all(&native_dir).unwrap();

        let make_codex = |id: &AccountId, config_dir: Option<String>, readiness| AccountRecord {
            id: id.clone(),
            label: id.0.clone(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir,
            readiness,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            facets: Default::default(),
        };

        let mut seed = PoolLedger::new();
        seed.upsert_account(make_codex(&unleased_ready, None, AccountReadiness::Ready));
        seed.upsert_account(make_codex(
            &unleased_limited,
            None,
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: "Managed profile: unavailable".into(),
            },
        ));
        seed.upsert_account(make_codex(&leased_id, None, AccountReadiness::Ready));
        seed.upsert_account(make_codex(
            &native_id,
            Some(native_dir.to_string_lossy().into_owned()),
            AccountReadiness::Ready,
        ));
        let mut snap = seed.snapshot(now);
        snap.leases.push(vapor_proto::Lease {
            token: LeaseToken(1),
            session_id: vapor_proto::SessionId("sess-old".into()),
            host_id: vapor_proto::HostId("test-host".into()),
            account_id: leased_id.clone(),
            provider: ProviderKind::Codex,
            tier: vapor_proto::ModelTier::Standard,
            acquired_at_secs: now,
            expires_at_secs: now + 3_600,
        });
        std::fs::write(&pool_path, serde_json::to_string(&snap).unwrap()).unwrap();

        let state = DaemonState::load_for_host(
            Default::default(),
            Some(pool_path),
            None,
            vapor_proto::HostId("test-host".into()),
        )
        .unwrap()
        .with_home_dir(dir.path().to_path_buf());

        assert!(state.account(&unleased_ready).await.is_none());
        assert!(state.account(&unleased_limited).await.is_none());
        assert_eq!(
            state.account(&leased_id).await.unwrap().readiness,
            AccountReadiness::SignedOut
        );
        assert_eq!(
            state.account(&native_id).await.unwrap().readiness,
            AccountReadiness::Ready
        );

        // Also exercise the defense-in-depth guard directly on a live Ready retired row
        // using its actual revision (without relying on load-time SignedOut retirement).
        let live_retired_id = AccountId(format!("codex:managed:{}", "4".repeat(64)));
        let live_retired = make_codex(&live_retired_id, None, AccountReadiness::Ready);
        state.upsert_account(live_retired.clone()).await.unwrap();
        let live_rev = state
            .inner
            .ledger
            .read()
            .await
            .account_revision(&live_retired_id)
            .unwrap();
        let claim = state
            .claim_codex_reset(
                live_retired,
                live_rev,
                "/nonexistent/codex",
                vapor_providers::codex_rpc::ClaimRequester::Person,
            )
            .await
            .unwrap();
        assert_eq!(claim.status, ClaimResetStatus::Unavailable);
        assert!(
            claim
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("retired") && r.contains("after its sessions finish"))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn persist_tasks_does_not_hold_tasks_lock_during_store_write() {
        struct RollbackOnDrop(Option<rusqlite::Connection>);
        impl Drop for RollbackOnDrop {
            fn drop(&mut self) {
                if let Some(conn) = self.0.take() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
            }
        }

        let dir = crate::TempDir::new("vapord-persist-lock-free");
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
                .unwrap();
        let make_task = |id: &str, headline: &str| TaskRecord {
            id: id.into(),
            prompt: "p".into(),
            title: id.into(),
            provider: ProviderKind::Claude,
            cwd: "/tmp/vapor".into(),
            project: "vapor".into(),
            rex_session: "s".into(),
            rex_window: None,
            rex_block: None,
            account_id: None,
            session_id: None,
            pid: None,
            state: TaskState::Working,
            headline: headline.into(),
            created_at_secs: 1,
            updated_at_secs: 1,
            host_id: Some(state.host_id().clone()),
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: std::collections::BTreeMap::new(),
        };

        // Seed three persisted tasks, then mark all three dirty (two updates, one removal).
        {
            let mut tasks = state.inner.tasks.write().unwrap();
            for id in ["t1", "t2", "t3"] {
                tasks.upsert(make_task(id, "Initial"));
            }
        }
        state.persist_tasks().await.unwrap();
        {
            let mut tasks = state.inner.tasks.write().unwrap();
            tasks.upsert(make_task("t1", "Updated 1"));
            tasks.upsert(make_task("t2", "Updated 2"));
            assert!(tasks.remove("t3"));
        }

        // Hold SQLite's write lock externally and block a writer thread on `store.inner`.
        let db = state.vapor_store().unwrap();
        let db_path = state.database_path().unwrap();
        let other = vapor_store::sqlite_ffi::open_raw_for_tests(&db_path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut external_lock = RollbackOnDrop(Some(other));
        let blocker = {
            let db = db.clone();
            let row = make_task("blocker", "Holding store lock");
            std::thread::spawn(move || db.upsert_task(&row))
        };
        let spent = vapor_store::Deadline::system(Duration::ZERO);
        while db.get_task_until("probe", &spent).is_ok() {
            std::thread::yield_now();
        }

        let commits_before = db.commit_count();
        state.event_log().waits.lock().unwrap().clear();
        let persist = {
            let state = state.clone();
            tokio::spawn(async move { state.persist_tasks().await })
        };
        while !state
            .event_log()
            .waits
            .lock()
            .unwrap()
            .contains(&"persist_tasks_write")
        {
            std::thread::yield_now();
        }

        // The tasks lock must stay readable and writable while SQLite I/O waits.
        assert!(
            state.tasks_can_be_read(),
            "persist_tasks must not hold tasks.write() while waiting on VaporStore"
        );
        assert!(!persist.is_finished());

        // A concurrent update during the store write must remain dirty after the flush.
        {
            let mut tasks = state.inner.tasks.write().unwrap();
            tasks.upsert(make_task("t2", "Concurrent update"));
        }

        // Release the external SQLite lock and let blocker + persist finish.
        drop(external_lock.0.take().inspect(|conn| {
            let _ = conn.execute_batch("ROLLBACK");
        }));
        blocker.join().unwrap().unwrap();
        persist.await.unwrap().unwrap();

        // One commit for blocker plus one single batched commit for t1, t2, and t3.
        assert_eq!(
            db.commit_count(),
            commits_before + 2,
            "all dirty tasks must commit in one transaction"
        );
        assert_eq!(db.get_task("t1").unwrap().unwrap().headline, "Updated 1");
        assert_eq!(db.get_task("t2").unwrap().unwrap().headline, "Updated 2");
        assert!(db.get_task("t3").unwrap().is_none());

        // The concurrent edit to t2 stayed dirty and commits on the next flush.
        let commits_mid = db.commit_count();
        state.persist_tasks().await.unwrap();
        assert_eq!(db.commit_count(), commits_mid + 1);
        assert_eq!(
            db.get_task("t2").unwrap().unwrap().headline,
            "Concurrent update"
        );

        // No dirty tasks remain after the second flush.
        state.persist_tasks().await.unwrap();
        assert_eq!(db.commit_count(), commits_mid + 1);
    }

    #[tokio::test]
    async fn persist_tasks_serializes_with_save_opening_and_claim_rex_restore() {
        use vapor_providers::rex_recovery::{Checkpoint, Claim, Recovery, View, reference};

        struct RecoveryRex(serde_json::Value);
        impl RexClient for RecoveryRex {
            fn recovery_view(&self, block: &str) -> Option<View> {
                assert_eq!(block, "b-restore");
                serde_json::from_value(self.0.clone()).ok()
            }
        }

        let dir = crate::TempDir::new("vapord-persist-serialize");
        let pid = std::process::id();
        let pane_json = serde_json::json!({
            "server": {"host_id": "local", "instance_id": "second"},
            "started": "1970-01-01T00:01:40.001Z",
            "missing": false,
            "pane": {"session": "project", "idle_shell": false, "foreground": pid},
        });
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
                .unwrap()
                .with_home_dir(dir.to_path_buf())
                .with_host_id(HostId("local".into()))
                .with_rex_client(Arc::new(RecoveryRex(pane_json)));
        let db = state.vapor_store().unwrap();

        let make_task = |id: &str, task_state: TaskState, headline: &str| TaskRecord {
            id: id.into(),
            prompt: "p".into(),
            title: id.into(),
            provider: ProviderKind::Claude,
            cwd: "/".into(),
            project: "vapor".into(),
            rex_session: "s".into(),
            rex_window: None,
            rex_block: None,
            account_id: Some(AccountId("claude:a".into())),
            session_id: None,
            pid: None,
            state: task_state,
            headline: headline.into(),
            created_at_secs: 2,
            updated_at_secs: 10,
            host_id: Some(HostId("local".into())),
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: std::collections::BTreeMap::new(),
        };

        let pause_persist = |state: &DaemonState| {
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let entered_tx = StdMutex::new(Some(entered_tx));
            let release_rx = StdMutex::new(Some(release_rx));
            *state.inner.runtime.before_persist_write.lock().unwrap() = Some(Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    let _ = rx.recv();
                }
            }));
            (entered_rx, release_tx)
        };

        // Case 1: save_opening must serialize on tasks_persist_lock so an in-flight
        // persist_tasks cannot overwrite the newly saved opening with stale data.
        let v1_opening = make_task("t-open", TaskState::Exited, "Stale v1");
        let mut v2_opening = v1_opening.clone();
        v2_opening.state = TaskState::Launching;
        v2_opening.headline = "Fresh opening v2".into();
        v2_opening.updated_at_secs = 20;
        {
            let mut tasks = state.inner.tasks.write().unwrap();
            tasks.upsert(v1_opening.clone());
        }
        let (entered_rx, release_tx) = pause_persist(&state);
        let persist = {
            let state = state.clone();
            tokio::spawn(async move { state.persist_tasks().await })
        };
        entered_rx.await.unwrap();

        let save = state.save_opening(v1_opening, v2_opening.clone());
        tokio::pin!(save);
        tokio::select! {
            biased;
            res = &mut save => panic!("save_opening bypassed tasks_persist_lock: {res:?}"),
            () = std::future::ready(()) => {}
        }
        let probe = state.inner.tasks_persist_lock.lock();
        tokio::pin!(probe);
        tokio::select! {
            biased;
            _ = &mut probe => panic!("probe bypassed active persist_tasks"),
            () = std::future::ready(()) => {}
        }

        release_tx.send(()).unwrap();
        *state.inner.runtime.before_persist_write.lock().unwrap() = None;
        persist.await.unwrap().unwrap();
        tokio::select! {
            biased;
            _ = &mut probe => panic!("save_opening did not queue on tasks_persist_lock"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(save.await.unwrap(), v2_opening);
        drop(probe.await);
        assert_eq!(
            db.get_task("t-open").unwrap().unwrap().headline,
            "Fresh opening v2"
        );

        // Case 2: task_launch_failed must serialize on tasks_persist_lock.
        let launching = make_task("t-launch", TaskState::Launching, "Starting");
        {
            let mut tasks = state.inner.tasks.write().unwrap();
            tasks.upsert(launching);
        }
        let (entered_rx, release_tx) = pause_persist(&state);
        let persist = {
            let state = state.clone();
            tokio::spawn(async move { state.persist_tasks().await })
        };
        entered_rx.await.unwrap();

        let launch_failed = state.task_launch_failed("t-launch".into());
        tokio::pin!(launch_failed);
        tokio::select! {
            biased;
            res = &mut launch_failed => panic!("task_launch_failed bypassed tasks_persist_lock: {res:?}"),
            () = std::future::ready(()) => {}
        }
        let probe = state.inner.tasks_persist_lock.lock();
        tokio::pin!(probe);
        tokio::select! {
            biased;
            _ = &mut probe => panic!("probe bypassed active persist_tasks"),
            () = std::future::ready(()) => {}
        }

        release_tx.send(()).unwrap();
        *state.inner.runtime.before_persist_write.lock().unwrap() = None;
        persist.await.unwrap().unwrap();
        tokio::select! {
            biased;
            _ = &mut probe => panic!("task_launch_failed did not queue on tasks_persist_lock"),
            () = std::future::ready(()) => {}
        }
        launch_failed.await.unwrap();
        drop(probe.await);
        assert_eq!(
            db.get_task("t-launch").unwrap().unwrap().state,
            TaskState::Failed
        );

        // Case 3: claim_rex_restore must acquire tasks_persist_lock after
        // conversation_resume_lock so persist_tasks cannot overwrite the restored state.
        let files = Recovery::new(&state.effective_home_dir());
        files.configure(Some(true)).unwrap();
        let generation = files.settings().unwrap().generation;
        let run: Checkpoint = serde_json::from_value(serde_json::json!({
            "generation": generation,
            "host": "local",
            "session": "before",
            "block": "b-restore",
            "server": {"host_id": "local", "instance_id": "first"},
            "wrapper": i32::MAX,
            "wrapper_birth": "1",
            "child": i32::MAX,
            "child_birth": "1",
            "saved": 1,
            "cwd": "/",
            "cwd_key": "",
            "account": "claude:a",
            "provider": "claude",
            "profile_key": "",
            "conversation": "11111111-2222-4333-8444-555555555555",
            "relative_file": "",
            "working": false,
            "options": {
                "mode": "plan",
                "permissions": "off",
                "native_review": false,
                "launch_questions": false,
                "retries": true,
                "followup": true,
                "primer": true,
            },
        }))
        .unwrap();
        files.save(&run).unwrap();

        let mut lost_task = make_task("t-restore", TaskState::Working, "Stale before restore");
        lost_task.session_id = Some(vapor_proto::SessionId("before".into()));
        lost_task.pid = Some(run.wrapper);
        lost_task.rex_block = Some("b-restore".into());
        {
            let mut tasks = state.inner.tasks.write().unwrap();
            tasks.upsert(lost_task);
        }
        let (entered_rx, release_tx) = pause_persist(&state);
        let persist = {
            let state = state.clone();
            tokio::spawn(async move { state.persist_tasks().await })
        };
        entered_rx.await.unwrap();

        let claim = Claim {
            reference: reference(&run.session),
            session: vapor_proto::SessionId("after".into()),
            block: "b-restore".into(),
            pid,
            digest: run.digest(),
        };
        let restore = state.claim_rex_restore(claim);
        tokio::pin!(restore);
        tokio::select! {
            biased;
            res = &mut restore => panic!("claim_rex_restore bypassed tasks_persist_lock: {res:?}"),
            () = std::future::ready(()) => {}
        }
        assert!(
            state
                .inner
                .runtime
                .conversation_resume_lock
                .try_lock()
                .is_err(),
            "claim_rex_restore must hold conversation_resume_lock before tasks_persist_lock"
        );
        let probe = state.inner.tasks_persist_lock.lock();
        tokio::pin!(probe);
        tokio::select! {
            biased;
            _ = &mut probe => panic!("probe bypassed active persist_tasks"),
            () = std::future::ready(()) => {}
        }

        release_tx.send(()).unwrap();
        *state.inner.runtime.before_persist_write.lock().unwrap() = None;
        persist.await.unwrap().unwrap();
        tokio::select! {
            biased;
            _ = &mut probe => panic!("claim_rex_restore did not queue on tasks_persist_lock"),
            () = std::future::ready(()) => {}
        }
        restore.await.unwrap();
        drop(probe.await);

        let stored = db.get_task("t-restore").unwrap().unwrap();
        assert_eq!(
            stored.session_id,
            Some(vapor_proto::SessionId("after".into()))
        );
        assert_eq!(stored.state, TaskState::Launching);
    }
}
