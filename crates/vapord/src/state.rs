// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Shared daemon state, atomic JSON persistence, lease reaper, and reset-hook dispatch.

pub(crate) mod archive;
mod browser_needs;
#[cfg(test)]
mod codex_reset_tests;
mod confirmed_focus;
pub(crate) use confirmed_focus::ConfirmedFocus;
mod health;
mod lease_origins;
pub(crate) use lease_origins::LocalLeases;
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

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, broadcast};
use vapor_core::dispatch::panel;
use vapor_core::{
    DEFAULT_MAX_PANES_PER_WINDOW, NameSignals, PoolLedger, RemoveAccountError, RexSessionInfo,
    RouteOverride, RoutePlacement, RoutePlan, RoutingConfig, RoutingPolicy, apply_route_override,
    builtin_session_name, extract_at_project, make_pane_slug, resolve_dispatch_with_config,
    tidy_title,
};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, AdoptSessionRequest,
    AttachTaskRequest, ClaimResetResponse, ClaimResetStatus, DispatchRequest, DispatchResponse,
    FocusTaskResponse, HandoffReceipt, HostId, ImportAccountsResponse, Lease, LeaseToken,
    NameTaskOutput, PluginActionRequest, PluginInfo, PoolEvent, PoolSnapshot, ProjectInfo,
    ProviderKind, TaskOrigin, TaskRecord, TaskState,
};

use crate::plugins::{PluginRegistry, default_plugins_dir, name_answer_text, task_env, wire_word};
use crate::rex_client::{BlockProcess, CliRexClient, RexClient, block_missing_error};
use crate::tasks::TaskStore;
use vapor_store::VaporStore;
use vapor_store::landings::{LandingReaders, LandingRow};

use crate::spawn_background;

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

/// Lives inside the blocking Rex worker even if the HTTP caller disconnects.
struct PaneControl {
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
fn started_after_task(age_secs: u64, task_updated_at_secs: u64, now_secs: u64) -> bool {
    let started_at = now_secs.saturating_sub(age_secs);
    started_at > task_updated_at_secs.saturating_add(PID_REUSE_SLACK_SECS)
}

const EVENT_CHANNEL_CAPACITY: usize = 256;
const CODEX_CLAIM_TIMEOUT: Duration = Duration::from_secs(15);
const ROUTE_DISPATCH_PLUGIN_TIMEOUT: Duration = Duration::from_millis(1500);
const SELECT_ACCOUNT_PLUGIN_TIMEOUT: Duration = Duration::from_millis(1000);
/// How long a `name_task` plugin may take. Naming never holds anything up, so this is
/// generous enough for a plugin that asks a model. A timeout preserves an established name.
const NAME_TASK_PLUGIN_TIMEOUT: Duration = Duration::from_secs(10);
/// The least time between two automatic renames of one task. A title that changes sooner
/// waits, and the newest one is applied when the time is up.
const AUTO_RENAME_INTERVAL: Duration = Duration::from_secs(5);
/// A task first heard of this long after it was created was not just created (it was loaded
/// from disk after a restart).
const CREATED_WINDOW_SECS: u64 = 10;
/// The most finished panes checked for reuse on one dispatch.
const MAX_REUSE_CHECKS: usize = 8;
const MAX_SCANNED_PROJECTS: usize = 200;
/// How old a listing of Rex's sessions may be for the project list and host summary.
pub(crate) const REX_SESSIONS_FRESH: Duration = Duration::from_secs(1);
/// How long `POST /v1/probe` waits for the usage pass before it answers with what the pool
/// holds. Shorter than the 45 seconds the apps give the request, so a slow pass is an
/// answer and not a timeout; the pass goes on, and its readings reach clients as events.
pub(crate) const PROBE_REPLY_WAIT: Duration = Duration::from_secs(30);
const MAX_LISTED_PROJECTS: usize = 25;
#[cfg(test)]
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Runtime summary returned by `GET /v1/routing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingStatus {
    pub config_path: Option<String>,
    pub rule_count: usize,
    pub bucket_count: usize,
    pub route_dispatch_plugin: Option<String>,
    pub select_account_plugin: Option<String>,
}

#[derive(Serialize)]
struct RouteDispatchPluginRequest<'a> {
    action: &'static str,
    prompt: &'a str,
    explicit_project: Option<&'a str>,
    explicit_cwd: Option<&'a str>,
    provider: ProviderKind,
    known_projects: &'a [ProjectInfo],
    rex_sessions: &'a [RexSessionInfo],
    accounts: &'a [AccountRecord],
    default_plan: &'a RoutePlan,
}

#[derive(Serialize)]
struct SelectAccountPluginRequest<'a> {
    action: &'static str,
    request: &'a AcquireLeaseRequest,
    accounts: &'a [AccountRecord],
}

#[derive(Deserialize)]
struct SelectAccountPluginResponse {
    #[serde(default)]
    account_id: Option<String>,
}

/// Loads declarative routing configuration from `<home>/.config/vapor/routing.toml`
/// (falling back to `routing.json`). Fails open to `RoutingConfig::default()` if absent or malformed.
pub fn load_routing_config(home_dir: &Path) -> (Option<PathBuf>, RoutingConfig) {
    let config_dir = home_dir.join(".config").join("vapor");
    let toml_path = config_dir.join("routing.toml");
    let json_path = config_dir.join("routing.json");

    let (path, is_toml) = if toml_path.is_file() {
        (toml_path, true)
    } else if json_path.is_file() {
        (json_path, false)
    } else {
        return (None, RoutingConfig::default());
    };

    let read_config = || -> io::Result<String> {
        let file = std::fs::File::open(&path)?;
        let mut raw = String::new();
        file.take((vapor_core::routing_config::MAX_ROUTING_CONFIG_BYTES + 1) as u64)
            .read_to_string(&mut raw)?;
        Ok(raw)
    };
    let raw = match read_config() {
        Ok(raw) => raw,
        Err(err) => {
            eprintln!(
                "vapord: routing: failed reading {} (failing open to defaults): {err}",
                path.display()
            );
            return (Some(path), RoutingConfig::default());
        }
    };

    let parsed = if is_toml {
        RoutingConfig::parse_toml(&raw)
    } else {
        RoutingConfig::parse_json(&raw)
    };

    match parsed {
        Ok(cfg) => (Some(path), cfg),
        Err(err) => {
            eprintln!(
                "vapord: routing: malformed config {} (failing open to defaults): {err}",
                path.display()
            );
            (Some(path), RoutingConfig::default())
        }
    }
}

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

fn default_plugin_registry() -> Arc<PluginRegistry> {
    let dir = default_plugins_dir(&default_home_dir());
    Arc::new(PluginRegistry::load_from_dir(&dir))
}

/// Error returned by [`DaemonState::remove_account`].
#[derive(Debug)]
pub enum RemoveAccountStateError {
    Ledger(RemoveAccountError),
    Io(io::Error),
}

/// Writes a keyed dispatch's session record durably, answering `false` when a
/// record already holds the key.
pub(crate) type RecordKeyed =
    Arc<dyn Fn(&TaskRecord, &[ProjectInfo]) -> Result<bool, String> + Send + Sync>;

/// A dispatch whose session record carries a caller's key: its id derives from the
/// key, and `record` writes it durably, with the key, before the launch, on the
/// blocking pool. Once it is written, a launch Rex does not acknowledge leaves the
/// record as it is, launching: whether the pane opened is not known, and the
/// caller settles it.
pub(crate) struct Keyed {
    pub(crate) id: String,
    pub(crate) facets: BTreeMap<String, serde_json::Value>,
    pub(crate) record: RecordKeyed,
    /// Launch exactly where the request says (its cwd and provider): no routing rule or
    /// `route_dispatch` plugin may move it. A resumed conversation lives in one folder
    /// and runs on one client.
    pub(crate) fixed_route: bool,
}

pub(crate) const DISPATCH_KEY_CONFLICT: &str =
    "This request ID belongs to another launch. Check the session list.";
pub(crate) const REX_PREFLIGHT_FAILED: &str =
    "Vapor could not read the Rex session list. Check Rex and retry.";

enum LaunchSource<'a> {
    Direct,
    Forum(&'a vapor_proto::ForumDispatchRequest),
    Panel(&'a str),
}

struct RoutedLaunch {
    choice: vapor_proto::dispatch::ModelChoice,
    receipt: Option<(
        vapor_store::session_views::DispatchKey,
        vapor_proto::dispatch::ReceiptAction,
    )>,
    attached_file: Option<vapor_files::FileId>,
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
    Confirmed(Box<ConfirmedFocus>),
}

/// Thread-safe, cheaply cloneable coordinator state shared across HTTP/WS handlers and background tasks.
#[derive(Clone)]
pub struct DaemonState {
    inner: Arc<DaemonStateInner>,
}

/// What the daemon remembers about a task's name while it runs. Not persisted: after a
/// restart the wrapper's next title report fills it in again.
#[derive(Debug, Clone, Default)]
struct NamingNote {
    /// The window title the client last set, as the wrapper reported it.
    terminal_title: Option<String>,
    last_auto_rename: Option<Instant>,
    /// A rename is already waiting for [`AUTO_RENAME_INTERVAL`] to pass.
    flush_scheduled: bool,
    /// Most recent automatic evaluation, including a newer terminal-title signal.
    auto_generation: u64,
    art_generation: u64,
    /// At most one delayed redaction retry for this task. New signals update its work.
    name_retry: Option<PendingNameRetry>,
}

#[derive(Debug, Clone)]
struct PendingNameRetry {
    timer: Arc<()>,
    epoch: u64,
    reason: &'static str,
}

impl NamingNote {
    /// Return a new timer only if no existing timer can run this evaluation.
    fn queue_retry(&mut self, epoch: u64, reason: &'static str) -> Option<Arc<()>> {
        if self.auto_generation != epoch {
            return None;
        }
        if let Some(pending) = &mut self.name_retry {
            pending.epoch = epoch;
            pending.reason = reason;
            return None;
        }
        let timer = Arc::new(());
        self.name_retry = Some(PendingNameRetry {
            timer: timer.clone(),
            epoch,
            reason,
        });
        Some(timer)
    }

    fn take_retry(&mut self, timer: &Arc<()>) -> Option<&'static str> {
        // Removing a task drops its note. An older timer cannot take a new task's work.
        let pending = self
            .name_retry
            .take_if(|pending| Arc::ptr_eq(&pending.timer, timer))?;
        (pending.epoch == self.auto_generation).then_some(pending.reason)
    }
}

/// How a task last looked to plugins, to tell what changed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenTask {
    state: TaskState,
    needs_you: bool,
    title: String,
}

impl SeenTask {
    fn of(task: &TaskRecord) -> Self {
        Self {
            state: task.state,
            needs_you: task.attention.is_some(),
            title: task.title.clone(),
        }
    }
}

/// The `task_lifecycle` transitions between how a task last looked and how it looks now.
/// `previous` is `None` for a task not seen before; it counts as created only when
/// `just_created` (a task loaded from disk is not new).
fn lifecycle_transitions(
    previous: Option<&SeenTask>,
    task: &TaskRecord,
    just_created: bool,
) -> Vec<&'static str> {
    let Some(previous) = previous else {
        return if just_created {
            vec!["created"]
        } else {
            Vec::new()
        };
    };
    let mut transitions = Vec::new();
    if previous.title != task.title {
        transitions.push("renamed");
    }
    if previous.state != task.state {
        transitions.push("state_changed");
        match task.state {
            TaskState::Idle => transitions.push("idle"),
            TaskState::Exited | TaskState::Failed
                if !matches!(previous.state, TaskState::Exited | TaskState::Failed) =>
            {
                transitions.push("exited");
            }
            _ => {}
        }
    }
    if task.attention.is_some() && !previous.needs_you {
        transitions.push("needs_you");
    }
    transitions
}

struct RuntimeNotes {
    health: health::Health,
    file_upload_slots: Arc<tokio::sync::Semaphore>,
    chapter_reads: crate::prompt_history::chapter_reads::ChapterReads,
    summary_checks: crate::prompt_history::summary_policy::automatic::check::Checks,
    writing_choices: crate::writing_links::Choices,
    account_import_lock: Mutex<()>,
    conversation_resume_lock: Mutex<()>,
    limit_persist_pending: std::sync::atomic::AtomicBool,
    applying_reports: tokio::sync::Mutex<()>,
    native_codex_displays: RwLock<Vec<vapor_providers::native_codex_display::NativeCodexDisplay>>,
    native_login: RwLock<crate::agy_login::LoginCache>,
    local_logins: RwLock<crate::signins::Logins>,
    /// Each local Claude harness's sign-in expiry, and its renewals.
    claude_logins: crate::claude_login::LoginNotes,
    trouble: crate::probe::Trouble,
    usage_payers: crate::probe::Payers,
    /// Host-exclusive login slot switch state (e.g., Antigravity).
    slot_switches: crate::slot_switch::SlotSwitchNotes,
    local_leases: LocalLeases,
    trail_leases: RwLock<HashMap<LeaseToken, (String, String)>>,
    trail_bindings: RwLock<HashMap<AccountId, crate::trail::Binding>>,
    sync_wake: tokio::sync::Notify,
    sync_activity: StdMutex<crate::sync::Activity>,
    mission_wake: tokio::sync::Notify,
    mission_meter: tokio::sync::Notify,
    database: StdMutex<Option<VaporStore>>,
    /// `search.db` beside `vapor.db`, opened on first use.
    search: std::sync::OnceLock<Arc<vapor_search::SearchHandle>>,
    naming: StdMutex<HashMap<String, NamingNote>>,
    seen: StdMutex<HashMap<String, SeenTask>>,
    /// The least time between two automatic renames of one task, in milliseconds.
    auto_rename_interval_ms: AtomicU64,
    #[cfg(test)]
    skip_auto_name: std::sync::atomic::AtomicBool,
    panes: rex_panes::Presentation,
    auto_claim_reset: std::sync::atomic::AtomicBool,
    /// `forum.wake_by_event`, read from `VAPOR_FORUM_WAKE_BY_EVENT` at start.
    forum_wake_by_event: std::sync::atomic::AtomicBool,
    /// An extra Mission turn requires an explicit host choice at startup.
    mission_checkpoint_reminders: bool,
    /// When each account was last claimed for automatically.
    auto_claims: Mutex<BTreeMap<AccountId, u64>>,
    reset_checks: Arc<reset_checks::Checks>,
    browser_reset_lock: Mutex<()>,
    event_log: crate::events_v2::EventLogNotes,
    triggers: crate::triggers_v2::TriggerNotes,
    tokens: crate::tokens::TokenNotes,
    notifications: crate::notifications_v2::NotificationNotes,
    presence: crate::presence::PresenceNotes,
    attention: crate::attention::AttentionNotes,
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
    /// The usage pass `POST /v1/probe` starts or joins.
    usage_pass: crate::shared_pass::SharedPass,
    /// Rex's sessions as last listed, for reads that can be a moment old.
    rex_sessions: Mutex<Option<RecentRexSessions>>,
    /// Counts the panes vapord opened. A listing taken before the latest one is old.
    rex_launches: AtomicU64,
    /// Held while one session is shown in Rex, with the last one shown.
    focus_turn: Mutex<Option<RecentFocus>>,
    /// Counts the requests to show a session in Rex.
    focus_requests: AtomicU64,
    /// The `routing.scoped` switch and what it last read.
    scoped: crate::scoped_settings::ScopedNotes,
    /// The `connections` switch and the secret store once it is opened.
    connections: crate::connections::ConnectionNotes,
}

/// The session Rex was last asked to show, and what it answered.
struct RecentFocus {
    task: String,
    at: tokio::time::Instant,
    response: FocusTaskResponse,
}

struct RecentRexSessions {
    at: tokio::time::Instant,
    /// `rex_launches` when the listing started.
    launches: u64,
    sessions: Vec<RexSessionInfo>,
}

impl Default for RuntimeNotes {
    fn default() -> Self {
        Self {
            health: health::Health::default(),
            native_login: RwLock::default(),
            local_logins: RwLock::default(),
            claude_logins: crate::claude_login::LoginNotes::default(),
            trouble: crate::probe::Trouble::default(),
            usage_payers: crate::probe::Payers::default(),
            slot_switches: crate::slot_switch::SlotSwitchNotes::default(),
            native_codex_displays: RwLock::default(),
            account_import_lock: Mutex::default(),
            conversation_resume_lock: Mutex::default(),
            file_upload_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            chapter_reads: Default::default(),
            summary_checks: Default::default(),
            writing_choices: Default::default(),
            limit_persist_pending: std::sync::atomic::AtomicBool::new(false),
            applying_reports: tokio::sync::Mutex::new(()),
            local_leases: LocalLeases::default(),
            trail_leases: RwLock::default(),
            trail_bindings: RwLock::default(),
            database: StdMutex::default(),
            search: std::sync::OnceLock::new(),
            sync_wake: tokio::sync::Notify::new(),
            sync_activity: StdMutex::default(),
            mission_wake: tokio::sync::Notify::new(),
            mission_meter: tokio::sync::Notify::new(),
            naming: StdMutex::default(),
            seen: StdMutex::default(),
            auto_rename_interval_ms: AtomicU64::new(AUTO_RENAME_INTERVAL.as_millis() as u64),
            #[cfg(test)]
            skip_auto_name: false.into(),
            panes: Default::default(),
            auto_claim_reset: crate::auto_claim::enabled(
                std::env::var("VAPOR_AUTO_CLAIM_RESET").ok().as_deref(),
            )
            .into(),
            forum_wake_by_event: crate::missions::forum_wake::enabled(
                std::env::var("VAPOR_FORUM_WAKE_BY_EVENT").ok().as_deref(),
            )
            .into(),
            mission_checkpoint_reminders: std::env::var_os("VAPOR_MISSION_CHECKPOINT_REMINDERS")
                .is_some_and(|value| value == "1"),
            auto_claims: Mutex::default(),
            reset_checks: Arc::default(),
            browser_reset_lock: Mutex::default(),
            event_log: crate::events_v2::EventLogNotes::default(),
            triggers: crate::triggers_v2::TriggerNotes::default(),
            tokens: crate::tokens::TokenNotes::default(),
            notifications: crate::notifications_v2::NotificationNotes::default(),
            presence: crate::presence::PresenceNotes::default(),
            attention: crate::attention::AttentionNotes::default(),
            browser: browser_needs::BrowserNeeds::default(),
            reports: StdMutex::default(),
            approval_order: StdMutex::default(),
            approvals: crate::approvals::ApprovalHistory::default(),
            approval_controls: crate::session_approval::Sessions::default(),
            hook_judge_standby: StdMutex::new(vapor_providers::judge::JudgeStandby::default()),
            landing: crate::landing::LandingNotes::default(),
            usage_pass: crate::shared_pass::SharedPass::default(),
            rex_sessions: Mutex::default(),
            rex_launches: AtomicU64::new(0),
            focus_turn: Mutex::default(),
            focus_requests: AtomicU64::new(0),
            scoped: crate::scoped_settings::ScopedNotes::from_env(),
            connections: crate::connections::ConnectionNotes::from_env(),
        }
    }
}

/// Input of the `name_task` capability.
#[derive(Serialize, Deserialize)]
struct NameTaskPluginRequest<'a> {
    action: Cow<'a, str>,
    /// A session starts, reports a terminal title, or finishes a turn.
    reason: Cow<'a, str>,
    task: Cow<'a, TaskRecord>,
    signals: Cow<'a, NameSignals>,
}

/// The name a task falls back to when nothing better is known: its prompt's slug, or its
/// folder for a session started by hand.
fn base_title(task: &TaskRecord) -> String {
    if task.origin == TaskOrigin::Terminal || task.prompt.trim().is_empty() {
        let folder = Path::new(task.cwd.trim_end_matches('/'))
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty());
        return folder.unwrap_or_else(|| task.cwd.clone());
    }
    make_pane_slug(extract_at_project(&task.prompt).1)
}

/// Check one project against its canonical directory without listing any others.
pub(crate) fn matches_source_project(src: &Path, project: &str, path: &Path) -> bool {
    Path::new(project).file_name().and_then(|s| s.to_str()) == Some(project)
        && !project.starts_with('.')
        && src.join(project).canonicalize().ok().as_deref() == Some(path)
        && path.join(".git").exists()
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
    plugins: Arc<PluginRegistry>,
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
    // One confirmed overflow tab per open terminal panel. Forget these on restart.
    dispatch_lock: Arc<Mutex<HashMap<String, String>>>,
    tasks_persist_lock: Arc<Mutex<()>>,
    ledger: Arc<RwLock<PoolLedger>>,
    rex_client: Arc<dyn RexClient>,
    host_id: HostId,
    events: broadcast::Sender<PoolEvent>,
    state_path: Option<PathBuf>,
}

/// Whether `task` is a Claude session, launching or running, of conversation `id`: the
/// one its client reported, or the one it was opened to resume.
fn runs_conversation(task: &TaskRecord, id: &str) -> bool {
    let names = |facet: &str, field: &str| {
        task.facets
            .get(facet)
            .and_then(|f| f.get(field))
            .and_then(serde_json::Value::as_str)
            == Some(id)
    };
    task.provider == ProviderKind::Claude
        && !matches!(task.state, TaskState::Exited | TaskState::Failed)
        && (names(vapor_proto::NATIVE_SESSION_FACET, "id")
            || names(vapor_proto::RESUME_FACET, "id")
            || names(vapor_proto::RESUME_FACET, "from"))
}

fn derive_tasks_path(state_path: Option<&Path>) -> Option<PathBuf> {
    state_path.map(|p| p.with_file_name("tasks.json"))
}

fn sanitize_bucket_label(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for c in input.chars() {
        if out.len() >= 64 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(c, '-' | '_' | '.' | ' ') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

fn window_in_bucket_family(window: &vapor_core::RexWindowInfo, base_window: &str) -> bool {
    let Some(label) = window.label.as_deref() else {
        return false;
    };
    let base_lower = base_window.trim().to_ascii_lowercase();
    let label_lower = label.trim().to_ascii_lowercase();
    if label_lower == base_lower {
        return true;
    }
    let prefix = format!("{base_lower}-");
    label_lower
        .strip_prefix(&prefix)
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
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
        let state = Self {
            inner: Arc::new(DaemonStateInner {
                runtime: Arc::default(),
                ledger: Arc::new(RwLock::new(PoolLedger::new())),
                tasks: Arc::new(StdRwLock::new(TaskStore::new())),
                policy,
                events,
                state_path,
                tasks_path,
                reset_hook,
                plugins: default_plugin_registry(),
                rex_client: Arc::new(CliRexClient::new()),
                home_dir: None,
                host_id: local_host_id(),
                persist_lock: Arc::new(Mutex::new(())),
                tasks_persist_lock: Arc::new(Mutex::new(())),
                dispatch_lock: Arc::new(Mutex::default()),
                probe_lock: Arc::default(),
            }),
        };
        state.wake_on_freed_sessions();
        state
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

    pub(crate) fn rex_available(&self) -> bool {
        self.inner.rex_client.check_launch_available().is_ok()
    }

    pub(crate) async fn mission_process_exited(&self, id: &str) -> bool {
        let Some((session, block)) =
            vapor_providers::mission_receipts::rex_identity(&self.effective_home_dir(), id)
        else {
            return false;
        };
        let rex = self.inner.rex_client.clone();
        crate::blocking::run(move || {
            matches!(
                rex.block_process(&session, &block),
                Ok(Some(BlockProcess::Exited))
            )
        })
        .await
        .unwrap_or(false)
    }

    fn mission_accounts_changed(&self) {
        if let Ok(db) = self.vapor_store()
            && db.mission_retry_launches(&self.host_id().0).is_ok()
        {
            self.mission_wake().notify_one();
        }
    }

    pub(crate) fn mission_wake(&self) -> &tokio::sync::Notify {
        &self.inner.runtime.mission_wake
    }

    pub(crate) fn mission_meter(&self) -> &tokio::sync::Notify {
        &self.inner.runtime.mission_meter
    }

    pub(crate) fn sync_wake(&self) -> &tokio::sync::Notify {
        &self.inner.runtime.sync_wake
    }

    pub(crate) fn sync_activity(&self) -> std::sync::MutexGuard<'_, crate::sync::Activity> {
        self.inner
            .runtime
            .sync_activity
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Makes the choice of the `--relay-content` launch option: the relay
    /// connection may carry prompts, paths, and other content until a signed
    /// cutover withdraws it. Without this call the relay reads status only.
    pub fn with_relay_content(self) -> Self {
        {
            let mut activity = self.sync_activity();
            activity.relay_enabled = true;
            activity.relay_content = true;
        }
        self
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

    /// The search index derived from `vapor.db`. A daemon without a state file keeps
    /// both in memory.
    pub fn search(&self) -> Arc<vapor_search::SearchHandle> {
        self.inner
            .runtime
            .search
            .get_or_init(|| {
                let path = self
                    .inner
                    .tasks_path
                    .as_ref()
                    .and_then(|_| self.database_path())
                    .map(|db| db.with_file_name("search.db"));
                Arc::new(vapor_search::SearchHandle::new(path))
            })
            .clone()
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
            None => VaporStore::open_in_memory_with_search_log(&self.inner.host_id.0),
            Some(legacy) => {
                let path = self
                    .database_path()
                    .ok_or_else(|| io::Error::other("missing database path"))?;
                if std::fs::symlink_metadata(legacy).is_ok() {
                    VaporStore::open(&path, &self.inner.host_id.0).and_then(|db| {
                        db.import_legacy_tasks_json_once(legacy)?;
                        Ok(db)
                    })
                } else {
                    VaporStore::open_with_search_log(&path, &self.inner.host_id.0)
                }
            }
        }
        .map_err(io::Error::other)?;
        // The daemon follows the search log; a store without it still serves everything
        // but search.
        if let Err(err) = db.enable_search_log() {
            eprintln!("vapord: search is unavailable: the search log could not be made: {err}");
        }
        self.follow_forum_switch(&db);
        *slot = Some(db.clone());
        Ok(db)
    }

    /// Reads the session table from the database, as a daemon does when it starts.
    #[cfg(test)]
    pub(crate) fn reload_tasks(&self) {
        let db = self.vapor_store().unwrap();
        *self.inner.tasks.write().unwrap() = TaskStore::from_database(&db).unwrap();
        self.wake_on_freed_sessions();
    }

    /// Has the session table wake the trigger evaluator when a session a trigger
    /// started stops running.
    fn wake_on_freed_sessions(&self) {
        if let Ok(mut tasks) = self.inner.tasks.write() {
            tasks.set_wake(Arc::clone(&self.triggers().runs.freed));
        }
    }

    /// A new daemon in this test process that opens the same database as `self`,
    /// as a daemon started after `self` crashed would, without a file to reopen.
    #[cfg(test)]
    pub(crate) fn restarted(&self) -> Self {
        let next = Self::new(RoutingPolicy::default(), None, None);
        *next.inner.runtime.database.lock().unwrap() = Some(self.vapor_store().unwrap());
        next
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
        let usage_payers = crate::probe::Payers::default();
        if let Some(ref path) = state_path {
            match load_snapshot(path) {
                Ok(snapshot) => {
                    local_leases.restore(&snapshot, &host_id);
                    usage_payers.restore(&snapshot);
                    if let Some(raw) = snapshot.metadata.get("lease_token_watermark") {
                        let watermark = raw.parse::<u64>().map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                "invalid lease token watermark",
                            )
                        })?;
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
                plugins: default_plugin_registry(),
                rex_client: Arc::new(CliRexClient::new()),
                home_dir: None,
                host_id,
                persist_lock: Arc::new(Mutex::new(())),
                tasks_persist_lock: Arc::new(Mutex::new(())),
                dispatch_lock: Arc::new(Mutex::default()),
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
        state.wake_on_freed_sessions();
        Ok(state)
    }

    /// Replaces the active `PluginRegistry` on this `DaemonState`.
    pub fn with_plugins(self, plugins: PluginRegistry) -> Self {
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
                plugins: Arc::new(plugins),
                rex_client: Arc::clone(&self.inner.rex_client),
                home_dir: self.inner.home_dir.clone(),
                host_id: self.inner.host_id.clone(),
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                dispatch_lock: Arc::clone(&self.inner.dispatch_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        }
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
                plugins: Arc::clone(&self.inner.plugins),
                rex_client,
                home_dir: self.inner.home_dir.clone(),
                host_id: self.inner.host_id.clone(),
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                dispatch_lock: Arc::clone(&self.inner.dispatch_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        }
    }

    /// Overrides the home directory used for local account discovery and probing (useful in tests).
    pub fn with_home_dir(self, home_dir: PathBuf) -> Self {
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
                plugins: Arc::clone(&self.inner.plugins),
                rex_client: Arc::clone(&self.inner.rex_client),
                home_dir: Some(home_dir),
                host_id: self.inner.host_id.clone(),
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                dispatch_lock: Arc::clone(&self.inner.dispatch_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        }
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
                plugins: Arc::clone(&self.inner.plugins),
                rex_client: Arc::clone(&self.inner.rex_client),
                home_dir: self.inner.home_dir.clone(),
                host_id,
                persist_lock: Arc::clone(&self.inner.persist_lock),
                tasks_persist_lock: Arc::clone(&self.inner.tasks_persist_lock),
                dispatch_lock: Arc::clone(&self.inner.dispatch_lock),
                probe_lock: Arc::clone(&self.inner.probe_lock),
            }),
        }
    }

    pub(crate) fn writing_choices(&self) -> &crate::writing_links::Choices {
        &self.inner.runtime.writing_choices
    }

    /// Returns this daemon's local `HostId`.
    pub fn host_id(&self) -> &HostId {
        &self.inner.host_id
    }

    pub(crate) fn effective_home_dir(&self) -> PathBuf {
        self.inner.home_dir.clone().unwrap_or_else(default_home_dir)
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

    pub(crate) fn summary_checks(
        &self,
    ) -> &crate::prompt_history::summary_policy::automatic::check::Checks {
        &self.inner.runtime.summary_checks
    }

    pub(crate) fn chapter_reads(&self) -> &crate::prompt_history::chapter_reads::ChapterReads {
        &self.inner.runtime.chapter_reads
    }

    /// All listeners for this daemon share one bound on concurrent blocking file writers.
    pub(crate) fn file_upload_slots(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.inner.runtime.file_upload_slots)
    }

    /// The landing supervisor's in-memory notes.
    pub(crate) fn landing_notes(&self) -> &crate::landing::LandingNotes {
        &self.inner.runtime.landing
    }

    /// A recovered session can have a new wrapper on the same record. Capture
    /// the wrapper that owns each notice before publishing it. Lock tasks
    /// before the store, in the same order as session recovery.
    // spec[impl session.commands.durable+2]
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

    /// The trigger evaluator's in-memory notes.
    pub(crate) fn triggers(&self) -> &crate::triggers_v2::TriggerNotes {
        &self.inner.runtime.triggers
    }

    /// The wrapper and session tokens this daemon issued.
    pub(crate) fn tokens(&self) -> &crate::tokens::TokenNotes {
        &self.inner.runtime.tokens
    }

    /// Each local Claude harness's sign-in expiry, and its renewals.
    pub(crate) fn claude_logins(&self) -> &crate::claude_login::LoginNotes {
        &self.inner.runtime.claude_logins
    }

    /// Host-exclusive login slot switch state (e.g., Antigravity).
    pub(crate) fn slot_switches(&self) -> &crate::slot_switch::SlotSwitchNotes {
        &self.inner.runtime.slot_switches
    }

    /// What the notification records remember of each session's reported need.
    pub(crate) fn notifications(&self) -> &crate::notifications_v2::NotificationNotes {
        &self.inner.runtime.notifications
    }

    /// The latest presence reading of the person at this host.
    pub(crate) fn presence(&self) -> &crate::presence::PresenceNotes {
        &self.inner.runtime.presence
    }

    /// The line of programs that want the person's attention at this host.
    pub(crate) fn attention(&self) -> &crate::attention::AttentionNotes {
        &self.inner.runtime.attention
    }

    /// The lock one wrapper report holds while it is checked and applied.
    pub(crate) fn report_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .runtime
            .reports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Broadcasts `event` on the live event channel, updates any linked task record,
    /// and fans it out to subscribed plugins.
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
            true,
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
                ..
            } => {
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
                // spec[impl summary.turn.automatic]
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
                let task = store.apply_pool_event(&event, Self::now_secs())?;
                if matches!(event, PoolEvent::HandoffCommitted(_)) {
                    self.inner.runtime.browser.switching(&task);
                }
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
        // One deadline for the lookup and the append together. It starts after the
        // wait on the session table above for the same reason.
        let deadline = self.event_log().deadline();
        // The origin the event is recorded with, which the change it causes follows:
        // a started session's events lead back to the firing that started it.
        let origin =
            crate::events_v2::effective_origin(self, &event, origin, record.as_deref(), &deadline);
        let seq = if host_local {
            crate::events_v2::record_with(
                self,
                &event,
                origin,
                record.as_deref(),
                id,
                false,
                &deadline,
            )
        } else {
            // The origin is resolved, so the log does not look it up a second time.
            self.broadcast_with(event, origin, record.as_deref(), id, false, &deadline)
        };
        drop(order);
        let caused = seq.map_or(origin, |seq| origin.caused_by(seq));
        self.publish_withdrawals(closed, caused, record.as_deref());
        drop(approval_order);

        if let Some(task) = updated_task {
            // A session someone started in their own terminal leaves no history: once it
            // ends its row is gone, instead of piling up under "Done".
            let ended = matches!(task.state, TaskState::Exited | TaskState::Failed);
            if ended
                && task.id.starts_with("mission-")
                && let Ok(db) = self.vapor_store()
                && db.mission_retry_run(&self.host_id().0, &task.id).is_ok()
            {
                self.mission_wake().notify_one();
            }
            // The session's need is a record before any reader hears of the change.
            crate::notifications_v2::session_changed(self, &task);
            self.before_session_publish(&task.id);
            if ended && task.origin == TaskOrigin::Terminal {
                if let Ok(mut store) = self.inner.tasks.write() {
                    store.remove(&task.id);
                }
                // The row goes away, but plugins still hear that the session ended.
                self.note_lifecycle(&task);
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

    /// Sends an event to plugins and live subscribers, and tells `task_lifecycle` plugins
    /// what changed about a task.
    fn publish(&self, event: PoolEvent) {
        self.publish_as(event, vapor_events::Origin::INTERNAL, None, None);
    }

    /// [`Self::publish`], recording the event in the log first, so the log holds it
    /// before any reader is told. Returns its position in the log, if it has one.
    /// The broadcast itself is unchanged: v1 subscribers and plugins receive the same
    /// `PoolEvent` they always have. Never call it holding the session table's lock.
    ///
    /// A session update or removal is published under the publish order lock (see
    /// [`crate::events_v2::EventLogNotes`]). The daemon's own session changes go through
    /// [`Self::publish_session`] or [`Self::publish_removal`]; a session event that
    /// reaches here as it is, from the v1 emit route, is only ordered.
    // spec[impl event.compat.released-readers]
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

    /// Holds the session table's write lock, as a persist of it does. For tests.
    #[cfg(test)]
    pub(crate) fn hold_tasks(&self) -> std::sync::RwLockWriteGuard<'_, TaskStore> {
        self.inner.tasks.write().unwrap()
    }

    fn publish_order(&self) -> std::sync::MutexGuard<'_, ()> {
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
        self.broadcast_with(event, origin, session, id, true, &deadline)
    }

    fn broadcast_with(
        &self,
        event: PoolEvent,
        origin: vapor_events::Origin,
        session: Option<&str>,
        id: Option<&str>,
        resolve: bool,
        deadline: &vapor_store::Deadline,
    ) -> Option<u64> {
        let seq =
            crate::events_v2::record_with(self, &event, origin, session, id, resolve, deadline);
        match &event {
            PoolEvent::TaskUpdated(task) => self.note_lifecycle(task),
            PoolEvent::TaskRemoved { task_id } => {
                if let Ok(mut seen) = self.inner.runtime.seen.lock() {
                    seen.remove(task_id);
                }
                if let Ok(mut naming) = self.inner.runtime.naming.lock() {
                    naming.remove(task_id);
                }
            }
            _ => {}
        }
        self.inner.plugins.dispatch_event(&event);
        let _ = self.inner.events.send(event);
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

    /// Works out what changed about `task` since plugins last saw it and sends each change
    /// as a `task_lifecycle` event. Fire and forget: nothing waits on a plugin.
    fn note_lifecycle(&self, task: &TaskRecord) {
        let previous = match self.inner.runtime.seen.lock() {
            Ok(mut seen) => seen.insert(task.id.clone(), SeenTask::of(task)),
            Err(_) => return,
        };
        let just_created =
            Self::now_secs().saturating_sub(task.created_at_secs) <= CREATED_WINDOW_SECS;
        let transitions = lifecycle_transitions(previous.as_ref(), task, just_created);
        if transitions.is_empty() {
            return;
        }
        // Ask on creation and turn completion. Restoration and remote updates never schedule
        // model work for another host's session.
        if transitions.iter().any(|t| matches!(*t, "created" | "idle"))
            && task.host_id.as_ref().is_none_or(|id| id == self.host_id())
            && (!task.prompt.trim().is_empty()
                || self
                    .inner
                    .plugins
                    .active_capability_plugin("name_task")
                    .is_some())
        {
            let reason = if transitions.contains(&"created") {
                "created"
            } else {
                "idle"
            };
            self.schedule_auto_name(task.id.clone(), reason, Duration::ZERO);
        }
        if !self.inner.plugins.has_subscriber("task_lifecycle") {
            return;
        }
        let terminal_title = self.terminal_title_of(&task.id);
        for transition in transitions {
            let payload = serde_json::json!({
                "event": "task_lifecycle",
                "transition": transition,
                "task": task,
                "previous_state": previous.as_ref().map(|seen| seen.state),
                "previous_title": previous.as_ref().map(|seen| seen.title.as_str()),
                "terminal_title": terminal_title,
            });
            let mut env = task_env(task);
            env.push(("VAPOR_TRANSITION".to_string(), transition.to_string()));
            env.push((
                "VAPOR_TERMINAL_TITLE".to_string(),
                terminal_title.clone().unwrap_or_default(),
            ));
            self.inner
                .plugins
                .dispatch_payload("task_lifecycle", payload.to_string(), env);
        }
    }

    pub(crate) fn terminal_title_of(&self, task_id: &str) -> Option<String> {
        self.inner
            .runtime
            .naming
            .lock()
            .ok()?
            .get(task_id)?
            .terminal_title
            .clone()
    }

    /// Keep reporting the live window title to extensions. The built-in
    /// namer can replace the launch placeholder only once.
    fn observe_terminal_title(&self, session_id: &vapor_proto::SessionId, title: &str) {
        let Some(task) = self.newest_wrapper_task(&session_id.0, |_| true) else {
            return;
        };
        let title = title.trim();
        let changed = match self.inner.runtime.naming.lock() {
            Ok(mut naming) => {
                let note = naming.entry(task.id.clone()).or_default();
                let new = (!title.is_empty()).then(|| title.to_string());
                let changed = note.terminal_title != new;
                note.terminal_title = new;
                changed
            }
            Err(_) => false,
        };
        if changed {
            self.schedule_auto_name(task.id, "terminal_title", Duration::ZERO);
        }
    }

    /// Names `task_id` automatically after `delay`, off the caller's path.
    fn schedule_auto_name(&self, task_id: String, reason: &'static str, delay: Duration) {
        #[cfg(test)]
        if self.inner.runtime.skip_auto_name.load(Ordering::Relaxed) {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let state = self.clone();
        spawn_background(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
                if let Ok(mut naming) = state.inner.runtime.naming.lock()
                    && let Some(note) = naming.get_mut(&task_id)
                {
                    note.flush_scheduled = false;
                }
            }
            state.auto_name_task(&task_id, reason, None).await;
        });
    }

    /// Give the helper a checked copy. Keep the underlying session and its identity
    /// intact. Check the answer against the current registrations after the await.
    async fn propose_task_name(
        &self,
        task: &TaskRecord,
        reason: &str,
        established: bool,
    ) -> io::Result<NameTaskOutput> {
        let signals = NameSignals {
            terminal_title: self.terminal_title_of(&task.id),
            prompt: task.prompt.clone(),
            cwd: task.cwd.clone(),
            headline: task.headline.clone(),
            state: wire_word(&task.state),
        };
        let mut request = NameTaskPluginRequest {
            action: Cow::Borrowed("name_task"),
            reason: Cow::Borrowed(reason),
            task: Cow::Borrowed(task),
            signals: Cow::Borrowed(&signals),
        };
        let context = if self.connections_on() {
            let checked = self
                .checked_name_data(serde_json::to_value(&request)?)
                .await?;
            request = serde_json::from_value(checked.clone()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The name request could not be checked.",
                )
            })?;
            Some(checked)
        } else {
            None
        };
        let answer = self
            .name_from_helpers(&request, context, established)
            .await?;
        if self.connections_on() {
            let data = self
                .checked_name_data(serde_json::to_value(answer)?)
                .await?;
            return Ok(serde_json::from_value(data)?);
        }
        Ok(answer)
    }

    async fn checked_tidy_name(&self, raw: String) -> io::Result<Option<String>> {
        let raw = self.checked_name_text(raw).await?;
        match tidy_title(&raw) {
            Some(clean) if clean != raw => self.checked_name_text(clean).await.map(Some),
            other => Ok(other),
        }
    }

    async fn name_from_helpers(
        &self,
        request: &NameTaskPluginRequest<'_>,
        checked_context: Option<serde_json::Value>,
        established: bool,
    ) -> io::Result<NameTaskOutput> {
        let task = request.task.as_ref();
        let signals = request.signals.as_ref();
        let reason = request.reason.as_ref();
        let normalized = task.title.is_empty() || task.title == base_title(task);
        let native = signals
            .terminal_title
            .as_deref()
            .and_then(|title| vapor_core::clean_terminal_title(title, &signals.cwd));
        // A failed or empty hook never opts a named session back into
        // automatic naming. Decide this from the original task, before
        // redaction can turn two different titles into the same text.
        let fallback = || {
            if established {
                None
            } else if normalized {
                builtin_session_name(signals)
            } else {
                native.clone()
            }
        };
        // Preserve the checked field order in the actual hook input.
        let payload = match &checked_context {
            Some(context) => serde_json::to_string(context),
            None => serde_json::to_string(request),
        };
        if let Ok(payload) = payload {
            let mut env = task_env(task);
            env.push((
                "VAPOR_TERMINAL_TITLE".to_string(),
                signals.terminal_title.clone().unwrap_or_default(),
            ));
            env.push(("VAPOR_NAME_REASON".to_string(), reason.to_string()));
            if self.connections_on() {
                // Environment conversion removes NULs and limits byte length.
                // Check the actual strings that will be given to the hook.
                let fields: BTreeMap<_, _> = env.into_iter().collect();
                let checked = self
                    .checked_name_data(serde_json::to_value(fields)?)
                    .await?;
                env = serde_json::from_value::<BTreeMap<String, String>>(checked)?
                    .into_iter()
                    .collect();
            }
            match self
                .inner
                .plugins
                .invoke_raw_action("name_task", payload, env, Some(NAME_TASK_PLUGIN_TIMEOUT))
                .await
            {
                Some(Ok((plugin, stdout))) => match name_answer_text(&stdout) {
                    Ok(raw) => {
                        let title = match raw {
                            Some(raw) => self.checked_tidy_name(raw).await?,
                            None => None,
                        };
                        return Ok(NameTaskOutput {
                            title,
                            ..Default::default()
                        });
                    }
                    Err(err) => {
                        let err = format!("plugin '{plugin}' gave an unusable name: {err}");
                        self.inner.plugins.record_failure(&plugin, &err);
                        eprintln!(
                            "vapord: {err}. {}",
                            crate::plugin_host::name_fallback_message(established)
                        );
                    }
                },
                Some(Err(err)) => {
                    eprintln!(
                        "vapord: name_task plugin failed ({err}). {}",
                        crate::plugin_host::name_fallback_message(established)
                    );
                }
                None => {}
            }
        }
        if let Ok(db) = self.vapor_store()
            && let Some(context) = checked_context.or_else(|| serde_json::to_value(request).ok())
        {
            let result = crate::blocking::run(move || {
                let mut answer =
                    crate::plugin_host::plugin_name(&db, context, established)?.unwrap_or_default();
                // The generator persists its own bytes before publishing metadata. For an
                // existing plugin-supplied reference, accept only an available PNG.
                if answer.use_local_icon
                    || answer
                        .facets
                        .get("session-art")
                        .and_then(|art| art["icon_sha256"].as_str())
                        .is_some_and(|sha| {
                            !db.get_blob(sha)
                                .ok()
                                .flatten()
                                .is_some_and(|b| b.mime == "image/png")
                        })
                {
                    answer.facets.remove("session-art");
                }
                Ok::<_, String>(answer)
            })
            .await;
            let result = result.map_err(|e| e.to_string()).and_then(|r| r);
            if let Err(cause) = &result {
                crate::plugin_host::warn_name_fallback(cause, established);
            }
            if let Ok(mut answer) = result {
                if answer.use_local_title
                    && !established
                    && !signals.prompt.trim().is_empty()
                    && native.is_none()
                    && normalized
                {
                    let socket = self.effective_home_dir().join(".local/state/vapor/ml.sock");
                    if let Some(raw) =
                        crate::workspace_http::ml_title_text(self, &socket, &signals.prompt).await?
                    {
                        let checked = self.checked_name_text(raw).await?;
                        let unquoted = checked.trim().trim_matches('"');
                        if !unquoted.chars().any(char::is_control)
                            && let Some(title) = self.checked_tidy_name(unquoted.to_owned()).await?
                        {
                            answer.title = Some(title);
                        }
                    }
                }
                answer.title = answer.title.or_else(fallback);
                return Ok(answer);
            }
        }
        Ok(NameTaskOutput {
            title: fallback(),
            ..Default::default()
        })
    }

    fn defer_auto_name(&self, task_id: &str, reason: &'static str, epoch: u64, delay: Duration) {
        let timer = {
            let mut notes = self
                .inner
                .runtime
                .naming
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(note) = notes.get_mut(task_id) else {
                return;
            };
            let Some(timer) = note.queue_retry(epoch, reason) else {
                return;
            };
            timer
        };

        let state = self.clone();
        let task_id = task_id.to_owned();
        spawn_background(async move {
            tokio::time::sleep(delay).await;
            let next_delay = (delay * 2).min(Duration::from_secs(60));
            state
                .auto_name_task(&task_id, reason, Some((timer, next_delay)))
                .await;
        });
    }

    /// A task starts with the launch slug or the adopted terminal's folder.
    /// Once named, the task itself records the choice across restarts. A
    /// person-installed naming hook still receives its documented events.
    async fn auto_name_task(
        &self,
        task_id: &str,
        mut reason: &'static str,
        retry: Option<(Arc<()>, Duration)>,
    ) {
        let Some(task) = self.get_task(task_id) else {
            return;
        };
        let epoch = {
            let Ok(mut notes) = self.inner.runtime.naming.lock() else {
                return;
            };
            let note = notes.entry(task_id.to_owned()).or_default();
            if let Some((timer, _)) = &retry {
                let Some(latest_reason) = note.take_retry(timer) else {
                    return;
                };
                reason = latest_reason;
            }
            if retry.is_none()
                && let Some(last) = note.last_auto_rename
            {
                let interval = Duration::from_millis(
                    self.inner
                        .runtime
                        .auto_rename_interval_ms
                        .load(Ordering::Relaxed),
                );
                let wait = interval.saturating_sub(last.elapsed());
                if !wait.is_zero() {
                    if !note.flush_scheduled {
                        note.flush_scheduled = true;
                        self.schedule_auto_name(task_id.to_owned(), reason, wait);
                    }
                    return;
                }
            }
            note.auto_generation = note.auto_generation.wrapping_add(1);
            note.auto_generation
        };
        let established = !task.title.trim().is_empty() && task.title != base_title(&task);
        if established
            && task.facets.contains_key("session-art")
            && self
                .inner
                .plugins
                .active_capability_plugin("name_task")
                .is_none()
            && {
                let state = self.clone();
                !crate::blocking::run(move || {
                    state
                        .vapor_store()
                        .is_ok_and(|db| crate::plugin_host::has_name_extension(&db))
                })
                .await
                .unwrap_or(false)
            }
        {
            return;
        }
        let answer = match self.propose_task_name(&task, reason, established).await {
            Ok(answer) => answer,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let delay = retry.map_or(Duration::from_secs(1), |(_, delay)| delay);
                self.defer_auto_name(task_id, reason, epoch, delay);
                return;
            }
            Err(_) => return,
        };
        let renamed = {
            let Ok(mut store) = self.inner.tasks.write() else {
                return;
            };
            let Some(mut current) = store.get(task_id) else {
                return;
            };
            let Ok(mut notes) = self.inner.runtime.naming.lock() else {
                return;
            };
            let Some(note) = notes.get_mut(task_id) else {
                return;
            };
            if note.auto_generation != epoch || current.title != task.title {
                return;
            }
            let changed_title = answer
                .title
                .as_ref()
                .is_some_and(|title| title != &current.title);
            let changed_facets = answer
                .facets
                .iter()
                .any(|(key, value)| current.facets.get(key) != Some(value));
            let owns_art = answer.facets.contains_key("session-art");
            let generate_art = !owns_art && !current.facets.contains_key("session-art");
            if !changed_title && !changed_facets && !generate_art {
                return;
            }
            if let Some(title) = answer.title {
                current.title = title;
            }
            current.facets.extend(answer.facets);
            current.updated_at_secs = Self::now_secs();
            note.last_auto_rename = Some(Instant::now());
            drop(notes);
            let changed = changed_title || changed_facets;
            if changed {
                store.upsert(current.clone());
            }
            (current, generate_art, changed_title, changed)
        };
        let (renamed, generate_art, title_changed, changed) = renamed;
        if changed && !self.publish_if_present(renamed.clone()) {
            return;
        }
        self.after_rename(renamed, generate_art, title_changed)
            .await;
    }

    /// Persists a renamed task, relabels its Rex pane and refreshes requested art.
    async fn after_rename(&self, task: TaskRecord, generate_art: bool, title_changed: bool) {
        let generation = generate_art.then(|| {
            let mut notes = self
                .inner
                .runtime
                .naming
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let note = notes.entry(task.id.clone()).or_default();
            note.art_generation = note.art_generation.wrapping_add(1);
            note.art_generation
        });
        if let Err(err) = self.persist_tasks().await {
            eprintln!("vapord: failed to persist vapor.db after a rename: {err}");
        }
        if title_changed {
            self.inner.runtime.panes.wake.notify_one();
        }
        if let Some(generation) = generation {
            let state = self.clone();
            spawn_background(async move {
                state.update_art(task, generation).await;
            });
        }
    }

    async fn update_art(&self, task: TaskRecord, generation: u64) {
        let Ok(db) = self.vapor_store() else { return };
        let render_db = db.clone();
        let id = task.id.clone();
        let Ok(Ok(art)) = crate::blocking::run(move || {
            crate::plugin_host::generate_procedural_art(&render_db, id, 128, None)
        })
        .await
        else {
            return;
        };
        let state = self.clone();
        let committed =
            crate::blocking::run(move || state.commit_art(&db, &task, generation, art)).await;
        if matches!(committed, Ok(Some(())))
            && let Err(error) = self.persist_tasks().await
        {
            eprintln!("vapord: session art persistence failed: {error}");
        }
    }

    fn commit_art(
        &self,
        db: &vapor_store::VaporStore,
        task: &TaskRecord,
        generation: u64,
        art: crate::plugin_host::GeneratedArt,
    ) -> Option<()> {
        // Use the cache-before-SQLite lock order of persist_tasks and merge_remote_tasks.
        let mut tasks = self.inner.tasks.write().ok()?;
        let mut current = tasks.get(&task.id)?;
        let notes = self.inner.runtime.naming.lock().ok()?;
        if notes.get(&task.id)?.art_generation != generation
            || current.facets.get("session-art") != task.facets.get("session-art")
        {
            return None;
        }
        let facet = art.store(db, current.facets.get("session-art")).ok()?;
        current.facets.insert("session-art".into(), facet);
        tasks.upsert(current.clone());
        drop(notes);
        drop(tasks);
        self.publish_if_present(current);
        Some(())
    }

    /// A regular launch may draw from its bucket family. A panel may draw
    /// only from its exact tab, and never from a shell or a moved pane.
    async fn mark_reusable_slots(
        &self,
        sessions: &mut [RexSessionInfo],
        session_id: &str,
        window_key: &str,
        panel: Option<&str>,
        owners_before_split: &mut HashMap<String, TaskRecord>,
    ) -> bool {
        let tasks = self.list_tasks();
        let mut candidates = Vec::new();
        for (si, session) in sessions.iter().enumerate() {
            if session.id != session_id {
                continue;
            }
            for (wi, window) in session.windows.iter().enumerate() {
                let matches = if panel.is_some() {
                    window.id == window_key && panel::valid_layout(window)
                } else {
                    window_in_bucket_family(window, window_key)
                };
                if !matches {
                    continue;
                }
                for (bi, slot) in window.slots.iter().enumerate() {
                    if slot.reusable
                        || panel == Some(&slot.block_id)
                        || (panel.is_none() && candidates.len() >= MAX_REUSE_CHECKS)
                    {
                        continue;
                    }
                    let mut owners = tasks
                        .iter()
                        .filter(|task| task.rex_block.as_ref() == Some(&slot.block_id));
                    let Some(task) = owners.next() else { continue };
                    if owners.next().is_some()
                        || task.state != TaskState::Exited
                        || task.origin != TaskOrigin::Dispatch
                        || task.host_id.as_ref().is_some_and(|h| h != self.host_id())
                        || (panel.is_some()
                            && (task.host_id.as_ref() != Some(self.host_id())
                                || task.rex_session != session.id
                                || task.rex_window.as_ref() != Some(&window.id)))
                    {
                        continue;
                    }
                    candidates.push((
                        si,
                        wi,
                        bi,
                        session.id.clone(),
                        slot.block_id.clone(),
                        task.clone(),
                    ));
                }
            }
        }
        if candidates.is_empty() {
            return false;
        }
        let rex = Arc::clone(&self.inner.rex_client);
        let one = panel.is_some();
        let ended = crate::blocking::run(move || {
            candidates
                .into_iter()
                .filter(|(_, _, _, session, block, _)| {
                    matches!(
                        rex.block_process(session, block),
                        Ok(Some(BlockProcess::Exited))
                    )
                })
                .take(if one { 1 } else { MAX_REUSE_CHECKS })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let available = !ended.is_empty();
        for (si, wi, bi, _, block, task) in ended {
            sessions[si].windows[wi].slots[bi].reusable = true;
            owners_before_split.insert(block, task);
        }
        available
    }

    // spec[impl session.archive.close-owned-pane]
    // The split may have raced a new registration, a restart, or a second
    // control request. Keep both panes if any of those checks is uncertain.
    fn retire_replaced_pane(&self, plan: &RoutePlan, owners: &HashMap<String, TaskRecord>) {
        let RoutePlacement::SplitBlock {
            session_id,
            anchor_block_id,
            replaces_anchor: true,
            ..
        } = &plan.placement
        else {
            return;
        };
        let Some(owner) = owners.get(anchor_block_id) else {
            return;
        };
        let Ok(_guard) = self.reserve_pane_control(owner, false, |t| t.state == TaskState::Exited)
        else {
            return;
        };
        let rex = &self.inner.rex_client;
        if matches!(
            rex.block_process(session_id, anchor_block_id),
            Ok(Some(BlockProcess::Exited))
        ) {
            let _ = rex.close_block(session_id, anchor_block_id);
        }
    }

    /// Scans the plugins folder again and returns the plugins now loaded.
    pub fn reload_plugins(&self) -> Vec<PluginInfo> {
        self.inner.plugins.reload();
        self.inner.plugins.list_info()
    }

    /// Resolve one project without scanning the catalog, reading plugin facets, or
    /// applying the capped display list to a background Mission.
    pub(crate) async fn mission_project_directory(
        &self,
        project: &str,
        cwd: &str,
    ) -> Result<PathBuf, String> {
        let project = project.to_owned();
        let candidate = PathBuf::from(cwd);
        let src = self.effective_home_dir().join("src");
        let rex = self.inner.rex_client.clone();
        crate::blocking::run(move || {
            if !candidate.is_absolute() || project.is_empty() {
                return Err("Choose an absolute project directory.".into());
            }
            let path = candidate
                .canonicalize()
                .map_err(|_| "The project directory is unavailable.")?;
            if !path.is_dir() {
                return Err("Choose a project directory.".into());
            }
            if matches_source_project(&src, &project, &path) {
                return Ok(path);
            }
            let matches = rex.list_sessions().unwrap_or_default().iter().any(|s| {
                s.cwd.as_ref().is_some_and(|cwd| {
                    (s.label == project
                        || Path::new(cwd).file_name().and_then(|s| s.to_str())
                            == Some(project.as_str()))
                        && Path::new(cwd).canonicalize().ok().as_deref() == Some(path.as_path())
                })
            });
            if matches {
                Ok(path)
            } else {
                Err("Select a project and its matching directory on this host.".into())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// Rex's sessions for a read that can be a moment old: the project list and the host
    /// summary, which the apps ask for often and several at a time. Callers that arrive
    /// together wait for one listing and share it; each listing starts a `rex` process
    /// per session. A dispatch never reads this: it places a pane by what Rex has open
    /// at that moment.
    async fn recent_rex_sessions(&self) -> Vec<RexSessionInfo> {
        let mut recent = self.inner.runtime.rex_sessions.lock().await;
        let launches = self.inner.runtime.rex_launches.load(Ordering::SeqCst);
        if let Some(listed) = recent.as_ref()
            && listed.launches == launches
            && listed.at.elapsed() < REX_SESSIONS_FRESH
        {
            return listed.sessions.clone();
        }
        let rex = Arc::clone(&self.inner.rex_client);
        let listed = crate::blocking::run(move || rex.list_sessions())
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        let sessions = match listed {
            Ok(sessions) => sessions,
            // `rex` ran out of time. What Rex had a moment ago is closer to the truth
            // than an empty list, which would read as every session having closed.
            Err(why) if crate::rex_client::rex_no_answer_error(&why) => recent
                .take()
                .map(|listed| listed.sessions)
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        *recent = Some(RecentRexSessions {
            at: tokio::time::Instant::now(),
            launches,
            sessions: sessions.clone(),
        });
        sessions
    }

    /// Marks the recent listing old after vapord itself changed what Rex has open. A
    /// dispatch calls this between opening a pane and recording it, so it must not wait
    /// for a listing in flight: that one is stored under the count it started with, and
    /// the next read lists again.
    pub(crate) fn forget_recent_rex_sessions(&self) {
        self.inner
            .runtime
            .rex_launches
            .fetch_add(1, Ordering::SeqCst);
    }

    /// Lists known local git repositories under `~/src` merged with active Rex sessions.
    pub async fn list_projects(&self) -> Vec<ProjectInfo> {
        let home = self.effective_home_dir();
        let host_id = self.inner.host_id.clone();
        let sessions = self.recent_rex_sessions().await;
        let host_for_scan = host_id.clone();
        let scanned = crate::blocking::run(move || scan_src_git_repos(&home, &host_for_scan))
            .await
            .unwrap_or_default();
        let mut projects =
            cap_listed_projects(merge_projects_with_rex(scanned, &sessions, &host_id));
        let home = self.effective_home_dir();
        for project in &mut projects {
            project.facet_id = vapor_store::facets::project_id(Path::new(&project.path), &home);
        }
        let mut bags = self
            .entity_facets(
                "project",
                projects.iter().map(|p| p.facet_id.clone()).collect(),
            )
            .await;
        for project in &mut projects {
            project.facets = bags.remove(&project.facet_id).unwrap_or_default();
        }
        projects
    }

    /// Routes `req` into Rex via `route_dispatch`, spawns the Rex session/window/block,
    /// stores the `TaskRecord`, persists `vapor.db`, and broadcasts `PoolEvent::TaskUpdated`.
    pub async fn dispatch_task(
        &self,
        req: DispatchRequest,
    ) -> Result<DispatchResponse, DispatchError> {
        self.dispatch_with_run(req, None).await
    }

    pub(crate) async fn dispatch_beside(
        &self,
        req: DispatchRequest,
        block: &str,
    ) -> Result<DispatchResponse, DispatchError> {
        self.dispatch_checked(req, None, None, LaunchSource::Panel(block), None)
            .await
            .map(|(response, _)| response)
    }

    pub(crate) async fn dispatch_routed(
        &self,
        req: vapor_proto::dispatch::RoutedDispatchRequest,
        attached_file: Option<vapor_files::FileId>,
    ) -> Result<(DispatchResponse, bool), DispatchError> {
        let key = vapor_store::session_views::DispatchKey::for_request(&req)
            .map_err(DispatchError::Failed)?;
        let route = RoutedLaunch {
            choice: req.route.choice,
            receipt: key.clone().zip(req.receipt.map(|r| r.action)),
            attached_file,
        };
        let dispatch = DispatchRequest {
            prompt: req.prompt,
            project: req.project,
            host_id: req.host_id,
            cwd: req.cwd,
            provider: req.provider,
        };
        let (response, fresh) = self
            .dispatch_checked(dispatch, None, None, LaunchSource::Direct, Some(route))
            .await?;
        // A wrapper can attach while Rex loses its reply. Before reporting success,
        // require the same durable local receipt that a reconnecting client would see.
        let Some(key) = key else {
            return Ok((response, fresh));
        };
        match self.lookup_launch(key).await? {
            vapor_store::session_views::DispatchLookup::Confirmed(task)
                if task.id == response.task.id && task.prompt == response.task.prompt =>
            {
                Ok((DispatchResponse { task: *task }, fresh))
            }
            _ => Err(DispatchError::Failed("No confirmed launch receipt.".into())),
        }
    }

    async fn lookup_launch(
        &self,
        key: vapor_store::session_views::DispatchKey,
    ) -> Result<vapor_store::session_views::DispatchLookup, DispatchError> {
        let db = self
            .vapor_store()
            .map_err(|e| DispatchError::Failed(e.to_string()))?;
        let host = self.host_id().0.clone();
        crate::blocking::run(move || db.local_dispatch(&host, &key))
            .await
            .map_err(|e| DispatchError::Failed(e.to_string()))?
            .map_err(DispatchError::Failed)
    }

    pub(crate) async fn dispatch_forum(
        &self,
        id: &str,
        confirmed: vapor_proto::ForumDispatchRequest,
    ) -> Result<DispatchResponse, DispatchError> {
        let req = DispatchRequest {
            prompt: format!("The person asked for this in Forum: run `vapor forum show post/{id}`"),
            host_id: Some(confirmed.host_id.clone()),
            cwd: Some(confirmed.cwd.clone()),
            project: Some(confirmed.project.clone()),
            provider: None,
        };
        self.dispatch_checked(req, None, None, LaunchSource::Forum(&confirmed), None)
            .await
            .map(|(response, _)| response)
    }

    pub(crate) async fn dispatch_with_run(
        &self,
        req: DispatchRequest,
        mission: Option<(
            &vapor_proto::missions::MissionRun,
            vapor_proto::missions::WorkClass,
            Option<&crate::scoped_settings::Snapshot>,
        )>,
    ) -> Result<DispatchResponse, DispatchError> {
        self.dispatch_keyed(req, mission, None).await
    }

    /// [`Self::dispatch_with_run`] for a caller that gives the session record its
    /// id and has `keyed.record` write it durably, with the caller's key, before the
    /// launch. A record that already holds the key launches nothing.
    pub(crate) async fn dispatch_keyed(
        &self,
        req: DispatchRequest,
        mission: Option<(
            &vapor_proto::missions::MissionRun,
            vapor_proto::missions::WorkClass,
            Option<&crate::scoped_settings::Snapshot>,
        )>,
        keyed: Option<&Keyed>,
    ) -> Result<DispatchResponse, DispatchError> {
        self.dispatch_checked(req, mission, keyed, LaunchSource::Direct, None)
            .await
            .map(|(response, _)| response)
    }

    async fn dispatch_checked(
        &self,
        req: DispatchRequest,
        mission: Option<(
            &vapor_proto::missions::MissionRun,
            vapor_proto::missions::WorkClass,
            Option<&crate::scoped_settings::Snapshot>,
        )>,
        keyed: Option<&Keyed>,
        source: LaunchSource<'_>,
        route: Option<RoutedLaunch>,
    ) -> Result<(DispatchResponse, bool), DispatchError> {
        let start = !matches!(
            route
                .as_ref()
                .and_then(|r| r.receipt.as_ref())
                .map(|(_, action)| action),
            Some(vapor_proto::dispatch::ReceiptAction::Check)
        );
        let mut observe = self
            .inner
            .runtime
            .health
            .dispatch(mission.map(|(run, _, _)| run.mission_id.as_str()), start)
            .await;
        let result = self
            .dispatch_observed(req, mission, keyed, source, route, &mut observe)
            .await;
        observe.returned(result.as_ref().err()).await;
        result
    }

    async fn dispatch_observed(
        &self,
        req: DispatchRequest,
        mission: Option<(
            &vapor_proto::missions::MissionRun,
            vapor_proto::missions::WorkClass,
            Option<&crate::scoped_settings::Snapshot>,
        )>,
        keyed: Option<&Keyed>,
        source: LaunchSource<'_>,
        route: Option<RoutedLaunch>,
        observe: &mut health::Dispatch<'_>,
    ) -> Result<(DispatchResponse, bool), DispatchError> {
        if req
            .host_id
            .as_ref()
            .is_some_and(|host| host != &self.inner.host_id)
        {
            return Err(DispatchError::BadRequest(
                "dispatch targets a different host".to_string(),
            ));
        }
        vapor_core::dispatch::check_direct_prompt(&req.prompt)
            .map_err(DispatchError::BadRequest)?;
        let prompt = req.prompt.trim();
        let (_at_project, prompt_body) = extract_at_project(prompt);
        if prompt.is_empty() || prompt_body.trim().is_empty() {
            return Err(DispatchError::BadRequest(
                "prompt must not be empty".to_string(),
            ));
        }

        let (forum, mut beside) = match source {
            LaunchSource::Direct => (None, None),
            LaunchSource::Forum(request) => (Some(request), None),
            LaunchSource::Panel(block) => (None, Some(block)),
        };

        let from_panel = beside.is_some();

        // Serialize the receipt check, first reservation, and launch with pane placement.
        // spec[ref writing.send.once-per-request]
        let mut overflow_tabs = self.inner.dispatch_lock.lock().await;
        let (selection, receipt, attached_file) = match route {
            Some(r) => (
                (r.choice != vapor_proto::dispatch::ModelChoice::Auto).then_some(r.choice),
                r.receipt,
                r.attached_file,
            ),
            None => (None, None, None),
        };
        if let Some((key, action)) = &receipt {
            use vapor_store::session_views::DispatchLookup;
            match self.lookup_launch(key.clone()).await? {
                DispatchLookup::Missing
                    if *action == vapor_proto::dispatch::ReceiptAction::Start => {}
                DispatchLookup::Different => {
                    return Err(DispatchError::BadRequest(DISPATCH_KEY_CONFLICT.into()));
                }
                DispatchLookup::Confirmed(task) if task.prompt == req.prompt => {
                    observe.replay();
                    // Reading a receipt (including a repeated start) is never a new writing.
                    return Ok((DispatchResponse { task: *task }, false));
                }
                DispatchLookup::Unconfirmed
                | DispatchLookup::Confirmed(_)
                | DispatchLookup::Missing => {
                    // A retry of a reservation is not a second launch.
                    // A missing receipt can reach here only on a lookup.
                    observe.replay();
                    return Err(DispatchError::Failed("No confirmed launch receipt.".into()));
                }
            }
        }
        let validated_cwd = match req.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(cwd) => {
                if !Path::new(cwd).is_dir() {
                    return Err(DispatchError::BadRequest(format!(
                        "cwd `{cwd}` does not exist or is not a directory"
                    )));
                }
                Some(cwd)
            }
            None => None,
        };

        let home = self.effective_home_dir();
        let default_cwd = home.to_string_lossy().into_owned();
        let rex_for_list = Arc::clone(&self.inner.rex_client);
        // A durable record waits on a launch that can happen: check Rex first.
        let receipted = receipt.is_some();
        let needs_claim = mission.is_some() || keyed.is_some() || receipted;
        let mut rex_sessions = crate::blocking::run(move || {
            if needs_claim {
                rex_for_list.check_launch_available()?;
            }
            match rex_for_list.list_sessions() {
                Err(why) if crate::rex_client::rex_not_running_error(&why) => Ok(Vec::new()),
                Err(_) if receipted || from_panel => Err(REX_PREFLIGHT_FAILED.into()),
                // Without the list, a project that has a session would get a second one.
                Err(why) if crate::rex_client::rex_no_answer_error(&why) => Err(
                    "Rex did not answer in time, so nothing was opened. Send the prompt again."
                        .to_string(),
                ),
                listed => Ok(listed.unwrap_or_default()),
            }
        })
        .await
        .map_err(|error| DispatchError::Failed(error.to_string()))?
        .map_err(|error| {
            if receipted {
                DispatchError::BadRequest(REX_PREFLIGHT_FAILED.into())
            } else {
                DispatchError::Failed(error)
            }
        })?;
        let home_for_scan = home.clone();
        let host_id = self.inner.host_id.clone();
        let host_for_scan = host_id.clone();
        let scanned =
            crate::blocking::run(move || scan_src_git_repos(&home_for_scan, &host_for_scan))
                .await
                .unwrap_or_default();
        if let Some(confirmed) = forum {
            // The menu catalogue deduplicates names. Reject two places with the
            // same name before that projection can discard one of them.
            let name = &confirmed.project;
            let ambiguous_scan = scanned.iter().any(|p| {
                p.info.name.eq_ignore_ascii_case(name)
                    && (p.info.name != *name || p.info.path != confirmed.cwd)
            });
            let ambiguous_session = rex_sessions.iter().any(|s| {
                s.label.eq_ignore_ascii_case(name)
                    && s.cwd.as_deref().is_some_and(|cwd| cwd != confirmed.cwd)
            });
            if ambiguous_scan || ambiguous_session {
                return Err(DispatchError::BadRequest(
                    "The project name resolves to more than one folder.".into(),
                ));
            }
        }
        let known_projects = merge_projects_with_rex(scanned, &rex_sessions, &host_id);

        let fixed_route = keyed.is_some_and(|k| k.fixed_route);
        // With `routing.scoped` on, placement reads the global definition's resolved
        // settings; off, or when they cannot be seeded, it reads the file.
        // A mission's provider is chosen already, from the version its launch read.
        let scoped = if fixed_route || mission.is_some() {
            None
        } else {
            self.scoped_snapshot().await
        };
        let mut routing_config = if mission.is_some() || fixed_route {
            RoutingConfig::default()
        } else if let Some(scoped) = &scoped {
            scoped.placement.clone()
        } else {
            load_routing_config(&home).1
        };
        for rule in &mut routing_config.rules {
            if rule
                .set_cwd
                .as_deref()
                .is_some_and(|cwd| !Path::new(cwd.trim()).is_dir())
            {
                eprintln!(
                    "vapord: routing rule returned an unavailable cwd; ignoring cwd override"
                );
                rule.set_cwd = None;
            }
        }
        let mut resolved = resolve_dispatch_with_config(
            prompt,
            req.project.as_deref(),
            validated_cwd,
            req.provider,
            &known_projects,
            &rex_sessions,
            &default_cwd,
            DEFAULT_MAX_PANES_PER_WINDOW,
            &routing_config,
        );
        let mut owners_before_split = HashMap::new();
        beside = beside
            .filter(|id| !resolved.placement_pinned && panel::locate(&rex_sessions, id).is_some());
        // Every group is full. Before opening another, see whether a finished task's pane
        // can give up its place.
        if beside.is_none()
            && let RoutePlacement::NewWindow { ref session_id } = resolved.plan.placement.clone()
            && self
                .mark_reusable_slots(
                    &mut rex_sessions,
                    session_id,
                    resolved.intent.window_label(),
                    None,
                    &mut owners_before_split,
                )
                .await
        {
            resolved = resolve_dispatch_with_config(
                prompt,
                req.project.as_deref(),
                validated_cwd,
                req.provider,
                &known_projects,
                &rex_sessions,
                &default_cwd,
                DEFAULT_MAX_PANES_PER_WINDOW,
                &routing_config,
            );
        }

        if self.connections_on() {
            let source = resolved.intent.pane_label_input(prompt_body).to_owned();
            let checked = self
                .checked_name_text(source)
                .await
                .map_err(|error| DispatchError::Failed(error.to_string()))?;
            resolved.plan.pane_label = resolved.intent.set_checked_pane_input(&checked).to_owned();
        }
        let mut plan = resolved.plan;
        let mut provider = req.provider.unwrap_or(resolved.provider);
        let mut provider_pinned = resolved.provider_pinned;

        if mission.is_none()
            && !fixed_route
            && self
                .inner
                .plugins
                .active_capability_plugin("route_dispatch")
                .is_some()
        {
            let accounts = self.snapshot().await.accounts;
            let plugin_req = RouteDispatchPluginRequest {
                action: "route_dispatch",
                prompt,
                explicit_project: req.project.as_deref(),
                explicit_cwd: validated_cwd,
                provider,
                known_projects: &known_projects,
                rex_sessions: &rex_sessions,
                accounts: &accounts,
                default_plan: &plan,
            };
            match self
                .inner
                .plugins
                .invoke_json_action::<_, RouteOverride>(
                    "route_dispatch",
                    &plugin_req,
                    Some(ROUTE_DISPATCH_PLUGIN_TIMEOUT),
                )
                .await
            {
                Some(Ok((plugin_name, mut resp))) => {
                    if let Some(ref override_cwd) = resp.cwd
                        && !Path::new(override_cwd.trim()).is_dir()
                    {
                        eprintln!(
                            "vapord: route_dispatch plugin '{plugin_name}' returned unavailable cwd; ignoring cwd override"
                        );
                        resp.cwd = None;
                    }
                    if let Some(label) = resp.pane_label.take() {
                        resp.pane_label = Some(
                            self.checked_name_text(label)
                                .await
                                .map_err(|error| DispatchError::Failed(error.to_string()))?,
                        );
                    }
                    if resp.pins_placement() {
                        beside = None;
                    }
                    let base_intent = resolved.intent.clone();
                    let target_bucket = resp
                        .window_label
                        .as_deref()
                        .map(sanitize_bucket_label)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| base_intent.window_label().to_string());
                    plan = apply_route_override(
                        base_intent.clone(),
                        &resp,
                        &rex_sessions,
                        resolved.max_panes_per_window,
                    );
                    if beside.is_none()
                        && let RoutePlacement::NewWindow { ref session_id } = plan.placement.clone()
                        && self
                            .mark_reusable_slots(
                                &mut rex_sessions,
                                session_id,
                                &target_bucket,
                                None,
                                &mut owners_before_split,
                            )
                            .await
                    {
                        plan = apply_route_override(
                            base_intent,
                            &resp,
                            &rex_sessions,
                            resolved.max_panes_per_window,
                        );
                    }
                    if req.provider.is_none()
                        && let Some(override_provider) = resp.provider
                    {
                        provider = override_provider;
                        provider_pinned = true;
                    }
                }
                Some(Err(err)) => {
                    eprintln!(
                        "vapord: route_dispatch plugin failed (failing open to default_plan): {err}"
                    );
                }
                None => {}
            }
        }
        let overflow = beside.and_then(|block| overflow_tabs.get(block).map(String::as_str));
        if let Some(block) = beside
            && let Some((session, window)) = panel::place(&mut plan, &rex_sessions, block, overflow)
        {
            // Try the panel's tab first. Only probe its confirmed overflow tab
            // if there is no room there either and we would open another tab.
            let full_overflow = overflow.filter(|id| {
                *id != window && matches!(plan.placement, RoutePlacement::NewWindow { .. })
            });
            for tab in std::iter::once(window.as_str()).chain(full_overflow) {
                if self
                    .mark_reusable_slots(
                        &mut rex_sessions,
                        &session,
                        tab,
                        Some(block),
                        &mut owners_before_split,
                    )
                    .await
                {
                    let _ = panel::place(&mut plan, &rex_sessions, block, overflow);
                    break;
                }
            }
        }
        if let Some(confirmed) = forum {
            let matches = known_projects.iter().any(|p| {
                p.host_id.as_ref() == Some(&confirmed.host_id)
                    && p.name == confirmed.project
                    && p.path == confirmed.cwd
            });
            if !matches
                || !Path::new(&confirmed.cwd).is_absolute()
                || plan.project != confirmed.project
                || plan.cwd != confirmed.cwd
            {
                return Err(DispatchError::BadRequest(
                    "The project folder or its routing has changed.".into(),
                ));
            }
        }
        // Formatting or an override can assemble a fresh match across punctuation.
        plan.pane_label = self
            .checked_name_text(plan.pane_label)
            .await
            .map_err(|error| DispatchError::Failed(error.to_string()))?;
        let now = Self::now_secs();
        let task_id = match (mission, keyed) {
            (Some((run, _, _)), _) => run.id.clone(),
            (None, Some(keyed)) => keyed.id.clone(),
            (None, None) => self.new_session_record_id("task", now)?,
        };
        let mut facets = keyed.map(|k| k.facets.clone()).unwrap_or_default();
        if mission.is_none() && keyed.is_none() && forum.is_none() {
            facets.insert(
                "vapor.native_auto_review".into(),
                serde_json::Value::Bool(true),
            );
        }
        if provider_pinned && mission.is_none() {
            facets.insert(
                "vapor.initial_provider".into(),
                serde_json::Value::Bool(true),
            );
        }
        if let Some((run, work_class, _)) = mission {
            facets.insert(
                "vapor.mission".into(),
                serde_json::json!({
                    "mission_id": run.mission_id, "run_id": run.id, "work_class": work_class
                }),
            );
        }

        // A classified dispatch uses the same version for placement and the wrapper's
        // model order. An explicitly pinned provider uses placement alone.
        let settings_record = match (mission, &scoped) {
            (Some((_, _, Some(read))), _) => {
                Some(read.record(&[vapor_core::settings::CLASS_ORDERS_KEY]))
            }
            (None, Some(read)) => {
                let mut keys = vapor_core::settings::PLACEMENT_KEYS.to_vec();
                if !provider_pinned || selection.is_some() {
                    keys.push(vapor_core::settings::CLASS_ORDERS_KEY);
                }
                Some(read.record(&keys))
            }
            _ => None,
        };
        if let Some(record) = settings_record {
            facets.insert(crate::scoped_settings::SETTINGS_FACET.into(), record);
        }

        if mission.is_none() && (!provider_pinned || selection.is_some()) {
            let work_class = vapor_core::mission_routing::classify(prompt);
            let mut routing = serde_json::json!({"work_class":work_class});
            if let Some(choice) = selection {
                let (order, initial_provider) = crate::model_dispatch::admit(
                    self,
                    PathBuf::from(&plan.cwd),
                    work_class,
                    choice,
                    provider_pinned.then_some(provider),
                    scoped.as_deref(),
                )
                .await?;
                provider = initial_provider;
                routing["choice"] = serde_json::json!(choice);
                routing["family_order"] = serde_json::json!(order);
            }
            facets.insert("vapor.routing".into(), routing);
        }

        let rex_for_spawn = Arc::clone(&self.inner.rex_client);
        let rex_for_spawn = if selection.is_some() {
            crate::blocking::run(move || rex_for_spawn.for_selected_model())
                .await
                .map_err(|_| DispatchError::Failed("Could not check the session wrapper.".into()))?
                .map_err(DispatchError::BadRequest)?
        } else {
            rex_for_spawn
        };
        let initial_record = TaskRecord {
            id: task_id.clone(),
            prompt: req.prompt,
            title: plan.pane_label.clone(),
            provider,
            cwd: plan.cwd.clone(),
            project: plan.project.clone(),
            rex_session: plan.session_label.clone(),
            rex_window: Some(plan.window_label.clone()),
            rex_block: None,
            account_id: None,
            session_id: None,
            pid: None,
            state: TaskState::Launching,
            headline: format!("Launching in {}/{}", plan.session_label, plan.window_label),
            created_at_secs: now,
            updated_at_secs: now,
            host_id: Some(host_id),
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets,
        };

        if let Some(file_id) = attached_file {
            crate::files::capture::grant_to_session(self.clone(), file_id, task_id.clone())
                .await
                .map_err(|(_, body)| {
                    DispatchError::Failed(
                        body["error"]
                            .as_str()
                            .unwrap_or("could not grant attached file to session")
                            .to_owned(),
                    )
                })?;
        }

        if let Some((run, _, _)) = mission {
            let claimed = self
                .vapor_store()
                .map_err(|e| DispatchError::Failed(e.to_string()))?
                .mission_claim_launch_with_task(&self.host_id().0, &run.id, &initial_record)
                .map_err(DispatchError::Failed)?;
            if !claimed {
                return Err(DispatchError::Failed(
                    "Mission pass already has a launch claim".into(),
                ));
            }
            // Wake the meter at the durable claim, before waiting for Rex.
            self.mission_meter().notify_one();
            self.inner
                .tasks
                .write()
                .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?
                .refresh_synced(&task_id, Some(initial_record.clone()));
        } else if let Some(keyed) = keyed {
            // The store's transaction runs on the blocking pool, never on this
            // worker.
            let (record, initial) = (Arc::clone(&keyed.record), initial_record.clone());
            let written = crate::blocking::run(move || record(&initial, &known_projects))
                .await
                .map_err(|e| DispatchError::Failed(format!("writing the record failed: {e}")))?;
            if !written.map_err(DispatchError::Failed)? {
                return Err(DispatchError::Failed(
                    "a session record already holds this key".into(),
                ));
            }
            self.inner
                .tasks
                .write()
                .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?
                .refresh_synced(&task_id, Some(initial_record.clone()));
        } else {
            let db = self
                .vapor_store()
                .map_err(|error| DispatchError::Failed(error.to_string()))?;
            let host = self.host_id().0.clone();
            let initial = initial_record.clone();
            crate::blocking::run(move || {
                db.create_local_dispatch(&host, &initial, receipt.as_ref().map(|(key, _)| key))
            })
            .await
            .map_err(|error| DispatchError::Failed(error.to_string()))?
            .map_err(DispatchError::Failed)?;
            self.inner
                .tasks
                .write()
                .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?
                .refresh_synced(&task_id, Some(initial_record.clone()));
        }
        observe.spawning(&task_id);
        let plan_for_spawn = plan.clone();
        let task_id_for_spawn = task_id.clone();
        let native_resume = initial_record.resumes_native_conversation();
        if beside.is_some() && matches!(plan.placement, RoutePlacement::NewWindow { .. }) {
            overflow_tabs.retain(|id, _| panel::locate(&rex_sessions, id).is_some());
        }
        let owner = self.clone();
        let spawn_result = crate::blocking::run(move || {
            let launched = if native_resume {
                rex_for_spawn.spawn_resumed_task(&plan_for_spawn, &task_id_for_spawn)
            } else if receipted || from_panel {
                rex_for_spawn.spawn_receipted_task(&plan_for_spawn, &task_id_for_spawn, provider)
            } else {
                crate::rex_client::spawn_task(
                    &*rex_for_spawn,
                    &plan_for_spawn,
                    &task_id_for_spawn,
                    provider,
                )
            }?;
            let replacing = matches!(
                plan_for_spawn.placement,
                RoutePlacement::SplitBlock {
                    replaces_anchor: true,
                    ..
                }
            );
            if (from_panel || replacing)
                && !launched.confirms_new_pane(&plan_for_spawn, &rex_sessions)
                || (receipted && !launched.confirms(&plan_for_spawn))
            {
                return Err(
                    "Rex did not confirm the launch. Check Sessions before sending again.".into(),
                );
            }
            if replacing {
                owner.retire_replaced_pane(&plan_for_spawn, &owners_before_split);
            }
            Ok::<_, String>(launched)
        })
        .await
        .map_err(|e| DispatchError::Failed(format!("rex dispatch task panicked: {e}")))?;
        self.forget_recent_rex_sessions();

        if let Some(block) = beside
            && matches!(plan.placement, RoutePlacement::NewWindow { .. })
            && let Ok(spawned) = &spawn_result
            && spawned.confirms(&plan)
            && let Some(window) = spawned.window_id.as_deref().filter(|id| !id.is_empty())
        {
            overflow_tabs.insert(block.into(), window.into());
        }
        observe.rex_reply(&spawn_result, &plan, needs_claim);
        match spawn_result {
            Ok(spawned) => {
                if let Some((run, _, _)) = mission
                    && let Some(block) = &spawned.block_id
                {
                    vapor_providers::mission_receipts::record_rex(
                        &self.effective_home_dir(),
                        &run.id,
                        &spawned.session_id,
                        block,
                    )
                    .map_err(|e| DispatchError::Failed(e.to_string()))?;
                }
                let updated = {
                    let mut store = self.inner.tasks.write().map_err(|_| {
                        DispatchError::Failed("task store lock poisoned".to_string())
                    })?;
                    store
                        .allow_pane_registration(spawned.block_id.as_deref(), Some(&task_id))
                        .map_err(|e| DispatchError::Failed(e.to_string()))?;
                    let mut rec = store.get(&task_id).unwrap_or(initial_record);
                    rec.rex_session = spawned.session_id;
                    if spawned.window_id.is_some() {
                        rec.rex_window = spawned.window_id;
                    }
                    if spawned.block_id.is_some() {
                        rec.rex_block = spawned.block_id;
                    }
                    rec.updated_at_secs = Self::now_secs();
                    store.upsert(rec.clone());
                    rec
                };
                match self.persist_tasks().await {
                    Ok(()) => self.inner.runtime.panes.wake.notify_one(),
                    Err(err) => {
                        eprintln!("vapord: failed to persist vapor.db after dispatch: {err}")
                    }
                }
                self.publish_if_present(updated.clone());
                Ok((DispatchResponse { task: updated }, true))
            }
            Err(err) if mission.is_some() || keyed.is_some() => Err(DispatchError::Failed(
                format!("Rex launch acknowledgement unavailable: {err}"),
            )),
            Err(err) => {
                let failed = {
                    let mut store = self.inner.tasks.write().map_err(|_| {
                        DispatchError::Failed("task store lock poisoned".to_string())
                    })?;
                    let mut rec = store.get(&task_id).unwrap_or(initial_record);
                    // The wrapper can attach before the Rex client loses its reply.
                    // Do not overwrite that session or open another one.
                    if rec.session_id.is_some() && rec.has_launch_evidence() {
                        return Ok((DispatchResponse { task: rec }, true));
                    }
                    rec.state = TaskState::Failed;
                    rec.headline = if receipted {
                        "Rex did not confirm the launch. Check the session list.".into()
                    } else {
                        format!("Dispatch failed: {err}")
                    };
                    rec.updated_at_secs = Self::now_secs();
                    store.upsert(rec.clone());
                    rec
                };
                let _ = self.persist_tasks().await;
                self.publish_if_present(failed);
                Err(DispatchError::Failed(err))
            }
        }
    }

    /// The sessions on this host that triggers started and that still run (listed,
    /// and neither exited nor failed), as the firing that started each, by trigger.
    pub(crate) fn trigger_sessions(&self) -> std::collections::HashMap<String, Vec<String>> {
        self.inner
            .tasks
            .read()
            .map(|store| store.started_by_triggers(&self.inner.host_id))
            .unwrap_or_default()
    }

    /// Marks failed each session a trigger started on this host whose record has
    /// been launching, with no session attached, for `deadline_secs` since it was
    /// written or since this daemon started at `born_secs`, whichever is later, so
    /// it stops holding its trigger. Returns when the next such record falls due,
    /// in seconds. A late attach makes a failed record work again.
    pub(crate) fn expire_trigger_launches(
        &self,
        now_secs: u64,
        born_secs: u64,
        deadline_secs: u64,
    ) -> Option<u64> {
        let db = self.vapor_store().ok()?;
        let mut next: Option<u64> = None;
        let mut expired = Vec::new();
        {
            let mut tasks = self.inner.tasks.write().ok()?;
            for mut task in tasks.started_launching(&self.inner.host_id) {
                let due = task
                    .created_at_secs
                    .max(born_secs)
                    .saturating_add(deadline_secs);
                if due > now_secs {
                    next = Some(next.map_or(due, |n| n.min(due)));
                    continue;
                }
                task.state = TaskState::Failed;
                task.headline = crate::trigger_runs::LAUNCH_EXPIRED.into();
                task.updated_at_secs = now_secs;
                if let Err(err) = db.upsert_task(&task) {
                    eprintln!("vapord: could not mark session {} failed: {err}", task.id);
                    next = Some(now_secs.saturating_add(1));
                    continue;
                }
                tasks.refresh_synced(&task.id.clone(), Some(task.clone()));
                expired.push(task);
            }
        }
        for task in expired {
            self.publish_if_present(task);
        }
        next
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

    fn new_session_record_id(&self, base: &str, now: u64) -> Result<String, DispatchError> {
        // The first dispatch on two hosts or across a restart can share a
        // second. Keep the decimal wire shape without a process-local counter.
        let mut bytes = [0; 8];
        vapor_os::secrets::fill_random(&mut bytes)
            .map_err(|error| DispatchError::Failed(error.to_string()))?;
        let tasks = self
            .inner
            .tasks
            .read()
            .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?;
        Ok(tasks.available_id(&format!("{base}-{now}"), u64::from_le_bytes(bytes)))
    }

    /// Records an ordinary local dispatch whose wrapper exited before attaching.
    pub async fn task_launch_failed(&self, id: String) -> io::Result<()> {
        let state = self.clone();
        crate::blocking::run(move || {
            let db = state.vapor_store()?;
            let mut tasks = state
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            let Some(mut task) = tasks.get(&id) else {
                return Ok(());
            };
            if task.host_id.as_ref() != Some(state.host_id())
                || task.origin != TaskOrigin::Dispatch
                || task.state != TaskState::Launching
                || task.session_id.is_some()
                || task.id.starts_with("mission-")
                || task.facets.contains_key("vapor.mission")
            {
                return Ok(());
            }
            task.state = TaskState::Failed;
            task.headline = "Could not start the session. Open its terminal for details.".into();
            task.updated_at_secs = Self::now_secs();
            // A resume that never started leaves its conversation untouched: it can be
            // resumed again.
            if let Some(resume) = task.facets.get(vapor_proto::RESUME_FACET) {
                let native = resume["from"]
                    .as_str()
                    .filter(|from| resume["id"].as_str() == Some(*from))
                    .map(str::to_owned);
                // A failed adoption may have taken its staged copy back. A retry
                // must discover the native source again instead of this record.
                // A rejected launch never took over the original session.
                // Leave one retry target, even after a host restart.
                let parent = resume["from"].as_str().filter(|from| {
                    task.resumes_native_conversation()
                        && !task.has_launch_evidence()
                        && tasks.get(from).is_some_and(|lost| {
                            lost.resumable_conversation().is_some()
                                && lost.resumable_conversation() == resume["id"].as_str()
                        })
                });
                let retry = if let Some(native) = native {
                    native
                } else if let Some(parent) = parent {
                    parent.to_owned()
                } else {
                    task.facets.insert(
                        vapor_proto::LOST_FACET.to_owned(),
                        serde_json::json!({"at": task.updated_at_secs}),
                    );
                    task.id.clone()
                };
                task.headline = format!(
                    "Could not resume. Open its terminal for details, or try again with \
                     `vapor sessions resume {retry}`"
                );
            }
            db.upsert_task(&task).map_err(io::Error::other)?;
            tasks.refresh_synced(&id, Some(task.clone()));
            drop(tasks);
            state.inner.runtime.health.failed(&id);
            state.publish_if_present(task);
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }

    // spec[impl session.switch.same-session]
    // A switch can leave two live leases for one session during registration.
    // Use the one for the client the wrapper actually registered.
    async fn registration_route(
        &self,
        session: &vapor_proto::SessionId,
        account: &AccountId,
        now: u64,
    ) -> Option<(ProviderKind, vapor_proto::ModelTier)> {
        self.inner
            .ledger
            .read()
            .await
            .leases()
            .filter(|lease| {
                &lease.session_id == session
                    && &lease.account_id == account
                    && lease.expires_at_secs > now
            })
            .max_by_key(|lease| lease.token.0)
            .map(|lease| (lease.provider, lease.tier))
    }

    /// Attaches a live `vapor` PTY process and session to a dispatched task.
    pub async fn attach_task(
        &self,
        id: &str,
        req: AttachTaskRequest,
    ) -> io::Result<Option<TaskRecord>> {
        let now = Self::now_secs();
        let route = self
            .registration_route(&req.session_id, &req.account_id, now)
            .await;
        let state = self.clone();
        let id = id.to_owned();
        let updated = crate::blocking::run(move || -> io::Result<Option<TaskRecord>> {
            let db = state.vapor_store()?;
            let mut store = state
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            let local_wrapper = req.host_id.as_ref() == Some(state.host_id())
                && req.pid != 0
                && vapor_proto::dispatch::usable_launch_id(&req.session_id.0);
            if !local_wrapper
                && db
                    .requires_local_attachment(&id)
                    .map_err(io::Error::other)?
            {
                return Ok(None);
            }
            if req.host_id.as_ref().is_none_or(|h| h == state.host_id()) {
                store.allow_pane_registration(req.rex_block.as_deref(), Some(&id))?;
            }
            let attached = store.attach_registered(&id, &req, Some(state.host_id()), route, now);
            let invalidated = attached.as_ref().is_some_and(|task| {
                state
                    .inner
                    .runtime
                    .browser
                    .registration(task, state.host_id())
            });
            drop(store);
            if invalidated {
                crate::notifications_v2::browser_changed(&state, &id);
            }
            // Older launches allow remote registration. It does not prove a
            // local wrapper started on this host.
            if local_wrapper && let Some(task) = &attached {
                state.inner.runtime.health.attached(task);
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
        let now = Self::now_secs();
        let active_tier = self
            .registration_route(&req.session_id, &req.account_id, now)
            .await
            .filter(|(provider, _)| *provider == req.provider)
            .map(|(_, tier)| tier);
        let (task, invalidated) = loop {
            let title = self
                .inner
                .tasks
                .read()
                .map_err(|_| io::Error::other("task store lock poisoned"))?
                .adoption_title(&req);
            let checked = self.checked_name_text(title.clone()).await?;
            let mut store = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            // A rename or re-adoption while checking must keep its current title.
            if store.adoption_title(&req) == title {
                if req.host_id.as_ref().is_none_or(|h| h == self.host_id())
                    && !store.controlling_panes.is_empty()
                {
                    let prior = store.id_for_session(&req.session_id.0);
                    store.allow_pane_registration(req.rex_block.as_deref(), prior.as_deref())?;
                }
                let task = store.adopt_with_title(
                    &req,
                    Some(self.inner.host_id.clone()),
                    active_tier,
                    now,
                    checked,
                );
                let invalidated = self
                    .inner
                    .runtime
                    .browser
                    .registration(&task, self.host_id());
                break (task, invalidated);
            }
        };
        if invalidated {
            let state = self.clone();
            let id = task.id.clone();
            crate::blocking::run(move || crate::notifications_v2::browser_changed(&state, &id))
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
        self.queue_focus(task, selection).await.map(Some)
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
        let guarded = !matches!(selection, FocusSelection::Session);
        if matches!(selection, FocusSelection::Pane) {
            let store = self.inner.tasks.read().map_err(|_| FocusError::Changed)?;
            if store
                .current_pane_owner(&task, self.host_id())
                .is_none_or(|row| matches!(row.state, TaskState::Exited | TaskState::Failed))
            {
                return Err(FocusError::Changed);
            }
        }
        if !matches!(selection, FocusSelection::Confirmed(_))
            && let Some(shown) = recent.as_ref()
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

    /// Opens a new session, in its own Rex pane, that resumes the Claude conversation lost
    /// session `id` was running, in the same folder, on whichever Claude account leases (its
    /// wrapper copies the conversation over when that is not the one it last ran on). The
    /// lost record then says which session took over. Asking again, or twice at once, for
    /// the same lost session returns the one session opened for it.
    ///
    /// An `id` that names no session but is a Claude conversation id opens that
    /// conversation instead ([`Self::resume_conversation`]).
    pub async fn resume_task(&self, id: &str) -> Result<Option<TaskRecord>, DispatchError> {
        // Both the conversation ID and a lost session ID can name one launch.
        // Keep the lookup, any transcript staging, Rex call, and settlement
        // together so another caller cannot retire a launch in progress.
        let _resume = self.inner.runtime.conversation_resume_lock.lock().await;
        match self.get_task(id) {
            Some(lost) => self.resume_lost(lost).await.map(Some),
            None if vapor_proto::is_conversation_id(id) => self.resume_conversation(id).await,
            None => Ok(None),
        }
    }

    async fn resume_lost(&self, mut lost: TaskRecord) -> Result<TaskRecord, DispatchError> {
        if lost.host_id.as_ref().is_some_and(|h| h != self.host_id()) {
            return Err(DispatchError::BadRequest(
                "resume this session on its owning host".into(),
            ));
        }
        // Follow replacements that never reached Claude. A pane can exit
        // between Rex acknowledging it and the wrapper registering.
        let mut replacements = self.resume_successors();
        let first = lost.id.clone();
        while let Some(resumed) = replacements.remove(&lost.id) {
            if resumed.id == first {
                return Err(DispatchError::Failed(
                    "The saved session links form a cycle.".into(),
                ));
            }
            // Only a wrapper which registers first can be fenced out after
            // Rex reports a missing pane. An older attempt may yet attach.
            if resumed.resumes_native_conversation() {
                if resumed.session_id.is_none() && resumed.state == TaskState::Launching {
                    if let Some(found) = self.reconcile_native_resume(&resumed).await? {
                        return self.settle_resumed(&lost, found).await;
                    }
                    if let Some(failed) = self
                        .get_task(&resumed.id)
                        .filter(|t| t.resumable_conversation().is_some())
                    {
                        lost = failed;
                    }
                    break;
                }
                // A claimed wrapper can disappear before its first child
                // starts. Follow it only after liveness confirms the loss or
                // the same record has already been resumed. A live claim and
                // a reported client exit both remain terminal for this lookup.
                if resumed.resumable_conversation().is_some()
                    || replacements.contains_key(&resumed.id)
                {
                    lost = resumed;
                    continue;
                }
            }
            return self.settle_resumed(&lost, resumed).await;
        }
        let (Some(conversation), Some(account)) =
            (lost.resumable_conversation(), lost.conversation_account())
        else {
            return Err(DispatchError::BadRequest(
                "only a Claude session lost to a crash or reboot, whose conversation Vapor \
                 recorded, can be resumed by its session id; open any other Claude \
                 conversation with `vapor sessions resume <conversation-id>`, or with \
                 `vapor claude --resume <conversation-id>` from its folder"
                    .into(),
            ));
        };
        let base = lost.id.split("-resume-").next().unwrap_or(&lost.id);
        // A failed resume can have the same timestamp as its parent.
        let new_id = self
            .inner
            .tasks
            .read()
            .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?
            .available_id(&format!("{base}-resume"), lost.updated_at_secs);
        let native = serde_json::json!({
            "provider": ProviderKind::Claude, "id": conversation, "account_id": account,
        });
        let resume = serde_json::json!({
            "from": lost.id, "id": conversation, "account_id": account,
            "register_before_start": true,
        });
        let record: RecordKeyed = {
            let (state, cwd) = (self.clone(), lost.cwd.clone());
            Arc::new(move |task: &TaskRecord, _| {
                // The conversation lives under its folder and runs on Claude: a launch
                // anywhere else could not find it.
                if task.cwd != cwd || task.provider != ProviderKind::Claude {
                    return Err(format!(
                        "the resumed session would open in {} on {}, not {cwd} on Claude",
                        task.cwd,
                        task.provider.as_str()
                    ));
                }
                let db = state.vapor_store().map_err(|e| e.to_string())?;
                db.create_local_session_task(&state.host_id().0, task)?;
                Ok(true)
            })
        };
        let keyed = Keyed {
            id: new_id.clone(),
            // The conversation goes with the new record, so a resume that never starts
            // can itself be resumed.
            facets: [
                (vapor_proto::RESUME_FACET.to_owned(), resume),
                (vapor_proto::NATIVE_SESSION_FACET.to_owned(), native),
            ]
            .into(),
            record,
            fixed_route: true,
        };
        let request = DispatchRequest {
            prompt: format!("Resume {}", lost.title),
            project: None,
            cwd: Some(lost.cwd.clone()),
            provider: Some(ProviderKind::Claude),
            host_id: None,
        };
        let resumed = match self.dispatch_keyed(request, None, Some(&keyed)).await {
            Ok(response) => response.task,
            Err(err) => {
                let Some(attempt) = self
                    .get_task(&new_id)
                    .filter(|t| self.resumes_record(t, &lost.id))
                else {
                    return Err(err);
                };
                // The wrapper can register before Rex loses the reply.
                if !attempt.has_launch_evidence() {
                    if matches!(&err, DispatchError::Failed(reason) if !crate::rex_client::rex_no_answer_error(reason))
                    {
                        self.task_launch_failed(new_id)
                            .await
                            .map_err(|e| DispatchError::Failed(e.to_string()))?;
                    }
                    return Err(err);
                }
                attempt
            }
        };
        self.settle_resumed(&lost, resumed).await
    }

    /// Checks Rex for a native resume whose launch reply was lost. The wrapper
    /// registers before starting Claude, so retiring a missing launch also
    /// fences off a wrapper that starts after this lookup.
    async fn reconcile_native_resume(
        &self,
        pending: &TaskRecord,
    ) -> Result<Option<TaskRecord>, DispatchError> {
        let rex = Arc::clone(&self.inner.rex_client);
        let id = pending.id.clone();
        let old_pane = pending
            .rex_block
            .clone()
            .map(|block| crate::RexSpawnResult {
                session_id: pending.rex_session.clone(),
                window_id: pending.rex_window.clone(),
                block_id: Some(block),
            });
        let receipt = crate::blocking::run(move || -> Result<_, String> {
            let pane = match old_pane {
                Some(pane) => Some(pane),
                None => rex.find_unconfirmed_resume(&id)?,
            };
            if let Some(pane) = &pane
                && let Some(block) = &pane.block_id
                && (rex.block_exists(block)? == Some(false)
                    || rex.block_process(&pane.session_id, block)?
                        == Some(crate::rex_client::BlockProcess::Exited))
            {
                return Ok(None);
            }
            Ok(pane)
        })
        .await
        .map_err(|error| DispatchError::Failed(error.to_string()))?
        .map_err(DispatchError::Failed)?;
        let Some(receipt) = receipt else {
            self.task_launch_failed(pending.id.clone())
                .await
                .map_err(|error| DispatchError::Failed(error.to_string()))?;
            return Ok(self
                .get_task(&pending.id)
                .filter(|task| task.state != TaskState::Failed));
        };
        let saved = {
            let mut tasks = self
                .inner
                .tasks
                .write()
                .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?;
            let Some(mut current) = tasks.get(&pending.id) else {
                return Ok(None);
            };
            if current.state != TaskState::Launching
                || current.session_id.is_some()
                || current.rex_block.is_some()
            {
                return Ok((current.state != TaskState::Failed).then_some(current));
            }
            current.rex_session = receipt.session_id;
            current.rex_window = receipt.window_id;
            current.rex_block = receipt.block_id;
            current.updated_at_secs = Self::now_secs();
            tasks.upsert(current.clone());
            current
        };
        self.persist_tasks()
            .await
            .map_err(|error| DispatchError::Failed(error.to_string()))?;
        self.publish_if_present(saved.clone());
        self.inner.runtime.panes.wake.notify_one();
        Ok(Some(saved))
    }

    /// Opens a new session, in its own Rex pane, that resumes Claude conversation `id`
    /// started outside Vapor: the newest copy any Claude profile keeps, in the folder its
    /// transcript last recorded, on whichever Claude harness leases. `Ok(None)` when no
    /// profile keeps it. A session lost while running the conversation is resumed as that
    /// session, and one running it already is the answer, so asking again, or twice at
    /// once, opens one session.
    async fn resume_conversation(&self, id: &str) -> Result<Option<TaskRecord>, DispatchError> {
        let tasks = self.list_tasks();
        if let Some(open) = tasks.iter().find(|t| runs_conversation(t, id)) {
            if let Some(lost) = open
                .facets
                .get(vapor_proto::RESUME_FACET)
                .and_then(|r| r["from"].as_str())
                .and_then(|from| self.get_task(from))
                .filter(|lost| {
                    self.resumes_record(open, &lost.id)
                        && (lost.resumable_conversation() == Some(id)
                            || lost.state == TaskState::Exited)
                })
            {
                return self.resume_lost(lost).await.map(Some);
            }
            if open.state == TaskState::Launching && open.session_id.is_none() {
                if open.resumes_native_conversation() {
                    if let Some(reconciled) = self.reconcile_native_resume(open).await? {
                        return Ok(Some(reconciled));
                    }
                } else if open.rex_block.is_none() {
                    return Err(DispatchError::BadRequest(
                        "Rex has not confirmed the earlier launch of this conversation".into(),
                    ));
                } else {
                    return Ok(Some(open.clone()));
                }
            } else {
                return Ok(Some(open.clone()));
            }
        }
        if let Some(lost) = tasks
            .iter()
            .find(|t| t.resumable_conversation() == Some(id))
        {
            return self.resume_lost(lost.clone()).await.map(Some);
        }
        let (home, conversation) = (self.effective_home_dir(), id.to_owned());
        let hostname = vapor_providers::host_identity::local_hostname();
        let mut accounts = self.accounts().await;
        accounts.retain(|account| {
            vapor_providers::host_identity::local_enrollment(
                account,
                Some(self.host_id()),
                &hostname,
            )
        });
        let now = Self::now_secs();
        let found = crate::blocking::run(move || {
            crate::untracked::locate(&home, &accounts, &conversation, now)
        })
        .await
        .map_err(|e| DispatchError::Failed(format!("finding the conversation panicked: {e}")))?
        .map_err(DispatchError::BadRequest)?;
        let Some(found) = found else {
            return Ok(None);
        };
        // Requests for the same unchanged transcript derive the same id, so only one opens.
        // A session that ran it under this id and ended leaves the id to a later one.
        let mut new_id = format!("resume-{id}-{}", found.modified_secs);
        if self
            .get_task(&new_id)
            .is_some_and(|t| !runs_conversation(&t, id))
        {
            new_id = self.new_session_record_id(&new_id, now)?;
        }
        let native = serde_json::json!({
            "provider": ProviderKind::Claude, "id": id, "account_id": found.account.0,
        });
        let resume = serde_json::json!({
            "from": id, "id": id, "account_id": found.account.0,
        });
        let record: RecordKeyed = {
            let (state, cwd) = (self.clone(), found.cwd.clone());
            Arc::new(move |task: &TaskRecord, _| {
                if task.cwd != cwd || task.provider != ProviderKind::Claude {
                    return Err(format!(
                        "the resumed session would open in {} on {}, not {cwd} on Claude",
                        task.cwd,
                        task.provider.as_str()
                    ));
                }
                let db = state.vapor_store().map_err(|e| e.to_string())?;
                if db.get_task(&task.id)?.is_some() {
                    return Ok(false);
                }
                db.upsert_task(task)?;
                Ok(true)
            })
        };
        let keyed = Keyed {
            id: new_id.clone(),
            facets: [
                (vapor_proto::RESUME_FACET.to_owned(), resume),
                (vapor_proto::NATIVE_SESSION_FACET.to_owned(), native),
            ]
            .into(),
            record,
            fixed_route: true,
        };
        let short = id.split('-').next().unwrap_or(id);
        let request = DispatchRequest {
            prompt: format!("Resume Claude conversation {short}"),
            project: None,
            cwd: Some(found.cwd),
            provider: Some(ProviderKind::Claude),
            host_id: None,
        };
        let mut launch_uncertain = false;
        let adopted = match self.dispatch_keyed(request, None, Some(&keyed)).await {
            Ok(response) => Ok(Some(response.task)),
            Err(err) => match self.get_task(&new_id) {
                Some(resumed)
                    if runs_conversation(&resumed, id)
                        && (resumed.rex_block.is_some() || resumed.session_id.is_some()) =>
                {
                    Ok(Some(resumed))
                }
                Some(resumed) if resumed.state == TaskState::Launching => {
                    launch_uncertain = matches!(
                        &err,
                        DispatchError::Failed(reason) if crate::rex_client::rex_no_answer_error(reason)
                    );
                    if !launch_uncertain {
                        self.task_launch_failed(new_id).await.map_err(|failure| {
                            DispatchError::Failed(format!(
                                "could not record failed resume: {failure}"
                            ))
                        })?;
                    }
                    Err(err)
                }
                _ => Err(err),
            },
        };
        if let Some(adoption) = found.adoption {
            if adopted.is_ok() || launch_uncertain {
                adoption.keep();
            } else {
                let _ = crate::blocking::run(move || drop(adoption)).await;
            }
        }
        adopted
    }

    /// Index the newest local successor once, even when several wrappers failed.
    fn resume_successors(&self) -> HashMap<String, TaskRecord> {
        let mut successors = HashMap::new();
        for task in self.list_tasks() {
            if let Some(from) = task
                .facets
                .get(vapor_proto::RESUME_FACET)
                .and_then(|f| f["from"].as_str())
                && self.resumes_record(&task, from)
                && (task.state != TaskState::Failed || task.has_launch_evidence())
            {
                successors.entry(from.to_owned()).or_insert(task);
            }
        }
        successors
    }

    fn resumes_record(&self, task: &TaskRecord, lost_id: &str) -> bool {
        task.id != lost_id
            && task.host_id.as_ref() == Some(self.host_id())
            && task
                .facets
                .get(vapor_proto::RESUME_FACET)
                .and_then(|resume| resume.get("from"))
                .and_then(|from| from.as_str())
                == Some(lost_id)
    }

    /// Lists `lost` as taken over by `resumed`, and returns `resumed`.
    async fn settle_resumed(
        &self,
        lost: &TaskRecord,
        resumed: TaskRecord,
    ) -> Result<TaskRecord, DispatchError> {
        if !resumed.has_launch_evidence() || !self.resumes_record(&resumed, &lost.id) {
            return Err(DispatchError::Failed(
                "Rex did not confirm a resumed session".into(),
            ));
        }
        let note = format!("Resumed as {}", resumed.id);
        let closed = self
            .inner
            .tasks
            .write()
            .map_err(|_| DispatchError::Failed("task store lock poisoned".into()))?
            .close(&lost.id, &note, Self::now_secs());
        if let Some(closed) = closed {
            self.publish_if_present(closed);
        }
        self.persist_tasks()
            .await
            .map_err(|e| DispatchError::Failed(e.to_string()))?;
        Ok(resumed)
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
        self.close_selected(task, expected_updated_at, false).await
    }

    async fn close_selected(
        &self,
        task: TaskRecord,
        expected_updated_at: Option<u64>,
        verify_archive: bool,
    ) -> Result<Option<TaskRecord>, TaskControlError> {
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
        let state = self.clone();
        let expected = task.clone();
        let _control = crate::blocking::run(move || {
            let control = state.reserve_pane_control(&expected, verify_archive, |now| {
                now.updated_at_secs == expected.updated_at_secs
                    && matches!(now.state, TaskState::Idle | TaskState::Waiting)
            })?;
            if verify_archive {
                state.check_archive_questions(&expected)?;
                // A previous close may have reached Rex before the wire broke.
                // A definite absence is enough to finish without a second close.
                if state.archive_pane_gone(&block)? {
                    return Ok(control);
                }
                state.check_archive_owner(&expected, &block, |now| {
                    matches!(now.state, TaskState::Idle | TaskState::Waiting)
                        && now.updated_at_secs == expected.updated_at_secs
                        && now.attention.is_none()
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
            tasks
                .close(id, CLOSED_FROM_VAPOR, Self::now_secs())
                .ok_or_else(changed_pane)?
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
        let removed = {
            let mut store = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            store.remove(id)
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
            state
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store poisoned"))?
                .flush(&db, Self::now_secs())
        })
        .await
        .map_err(io::Error::other)?
    }

    pub fn merge_remote_tasks(
        &self,
        db: &VaporStore,
        changes: &[vapor_proto::SyncChange],
    ) -> Result<(), String> {
        let mut tasks = self
            .inner
            .tasks
            .write()
            .map_err(|_| "task cache poisoned")?;
        tasks
            .flush(db, Self::now_secs())
            .map_err(|e| e.to_string())?;
        let report = db.apply_remote_changes(changes, Self::now_secs().saturating_mul(1000))?;
        for id in &report.rebuild_failed {
            eprintln!("vapord sync: facet bag rebuild failed for session {id}; queued again");
        }
        let mut events = Vec::new();
        // Records synced in, and this host's records whose facet bag arriving rows rebuilt.
        let ids: BTreeSet<&String> = changes
            .iter()
            .filter(|ch| ch.namespace == "core" && ch.table == "core_tasks")
            .map(|ch| &ch.pk)
            .chain(&report.rebuilt)
            .collect();
        for id in ids {
            let row = db.get_task(id)?;
            if row == tasks.get(id) {
                continue;
            }
            tasks.refresh_synced(id, row.clone());
            events.push(match row {
                Some(row) => PoolEvent::TaskUpdated(row),
                None => PoolEvent::TaskRemoved {
                    task_id: id.clone(),
                },
            });
        }
        drop(tasks);
        // Records synced from another host belong to its log, so these are only sent,
        // but under the same rule as every session publish: the table's current record,
        // or the removal while it is gone, in order.
        let _order = self.publish_order();
        for event in events {
            let event = match event {
                PoolEvent::TaskUpdated(task) => match self.current_task(&task.id) {
                    Some(task) => PoolEvent::TaskUpdated(task),
                    None => continue,
                },
                PoolEvent::TaskRemoved { task_id } => match self.current_task(&task_id) {
                    Some(task) => PoolEvent::TaskUpdated(task),
                    None => {
                        self.event_log().note_session(&task_id, None);
                        PoolEvent::TaskRemoved { task_id }
                    }
                },
                other => other,
            };
            let _ = self.inner.events.send(event);
        }
        Ok(())
    }

    /// Returns the active plugin registry.
    pub fn plugins(&self) -> &Arc<PluginRegistry> {
        &self.inner.plugins
    }

    /// Lists all discovered plugins as public `PluginInfo` summaries.
    pub fn list_plugins(&self) -> Vec<PluginInfo> {
        self.inner.plugins.list_info()
    }

    /// Returns active declarative routing config summary and routing capability plugins.
    pub fn routing_status(&self) -> RoutingStatus {
        let home = self.effective_home_dir();
        let (config_path, config) = load_routing_config(&home);
        RoutingStatus {
            config_path: config_path.map(|p| p.display().to_string()),
            rule_count: config.rules.len(),
            bucket_count: config.buckets.len(),
            route_dispatch_plugin: self
                .inner
                .plugins
                .active_capability_plugin("route_dispatch"),
            select_account_plugin: self
                .inner
                .plugins
                .active_capability_plugin("select_account"),
        }
    }

    /// Invokes a named hook plugin once with a sample `PoolEvent::Snapshot` payload.
    pub async fn test_plugin(&self, name: &str) -> Result<String, String> {
        let sample = PoolEvent::Snapshot(self.snapshot().await);
        self.inner.plugins.test_plugin(name, &sample).await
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
        let snapshot = self.inner.ledger.read().await.snapshot(Self::now_secs());
        self.snapshot_with_facets(snapshot).await
    }

    async fn snapshot_with_facets(&self, mut snapshot: PoolSnapshot) -> PoolSnapshot {
        let mut bags = self
            .entity_facets(
                "account",
                snapshot.accounts.iter().map(|a| a.id.0.clone()).collect(),
            )
            .await;
        for account in &mut snapshot.accounts {
            let slot_facet = account
                .facets
                .get(vapor_proto::EXCLUSIVE_SLOT_FACET)
                .cloned();
            account.facets = bags.remove(&account.id.0).unwrap_or_default();
            // Plugins cannot supply a provider's sign-in.
            account.facets.remove(vapor_proto::NATIVE_LOGIN);
            if let Some(slot) = slot_facet {
                account
                    .facets
                    .insert(vapor_proto::EXCLUSIVE_SLOT_FACET.into(), slot);
            }
        }
        snapshot
    }

    /// Local presentation only; the relay, plugin, persistence and ranking snapshots retain their own scope.
    pub(crate) async fn local_snapshot(&self) -> PoolSnapshot {
        let (snapshot, revisions) = {
            let ledger = self.inner.ledger.read().await;
            (
                ledger.snapshot(Self::now_secs()),
                ledger.account_revisions(),
            )
        };
        let mut snapshot = self.snapshot_with_facets(snapshot).await;
        snapshot
            .metadata
            .insert(panel::SNAPSHOT_KEY.into(), "1".into());
        for account in &mut snapshot.accounts {
            self.claude_logins().present(account);
        }
        if let Some(idx) = crate::agy_login::native_index(&snapshot.accounts, self.host_id())
            && let Some(cached) = self
                .inner
                .runtime
                .native_login
                .read()
                .await
                .reading
                .as_ref()
        {
            cached.present(&mut snapshot.accounts[idx]);
        }
        crate::signins::present(
            &*self.inner.runtime.local_logins.read().await,
            &self.inner.runtime.native_codex_displays.read().await,
            &mut snapshot.accounts,
            &revisions,
            self.host_id(),
            snapshot.generated_at_secs,
        );
        let bindings = self.inner.runtime.trail_bindings.read().await;
        for account in &mut snapshot.accounts {
            account.facets.remove("vapor-trail-runway");
            if let Some(row) = bindings
                .get(&account.id)
                .filter(|b| revisions.get(&account.id) == Some(&b.revision))
                .and_then(|b| b.current(account, snapshot.generated_at_secs))
                .and_then(|b| b.runway.as_ref())
                && row["resets_at"]
                    .as_u64()
                    .is_some_and(|reset| reset > snapshot.generated_at_secs)
            {
                account
                    .facets
                    .insert("vapor-trail-runway".into(), row.clone());
            }
        }
        snapshot
    }

    async fn populate_account_facets(&self, account: &mut AccountRecord) {
        let slot_facet = account
            .facets
            .get(vapor_proto::EXCLUSIVE_SLOT_FACET)
            .cloned();
        let mut facets = self
            .entity_facets("account", vec![account.id.0.clone()])
            .await;
        account.facets = facets.remove(&account.id.0).unwrap_or_default();
        if let Some(slot) = slot_facet {
            account
                .facets
                .insert(vapor_proto::EXCLUSIVE_SLOT_FACET.into(), slot);
        }
    }

    pub(crate) async fn populate_event_facets(&self, event: &mut PoolEvent) {
        match event {
            PoolEvent::AccountUpdated(account) => self.populate_account_facets(account).await,
            PoolEvent::TaskUpdated(task) => self.present_browser(task),
            _ => {}
        }
    }

    async fn entity_facets(
        &self,
        kind: &'static str,
        ids: Vec<String>,
    ) -> std::collections::BTreeMap<String, vapor_store::facets::FacetBag> {
        if ids.is_empty() {
            return Default::default();
        }
        let state = self.clone();
        crate::blocking::run(move || {
            let db = state.vapor_store().map_err(|e| e.to_string())?;
            db.record_facets(kind, ids.iter())
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
    }

    /// Inserts or updates an account, persists state, and broadcasts `PoolEvent::AccountUpdated`.
    ///
    /// A current enrollment with a reset offer also emits `PoolEvent::ResetEligible`
    /// and starts the configured reset hook.
    pub async fn upsert_account(&self, account: AccountRecord) -> io::Result<AccountRecord> {
        self.save_account(account, false).await
    }

    pub(crate) async fn save_account(
        &self,
        mut account: AccountRecord,
        allocate: bool,
    ) -> io::Result<AccountRecord> {
        // Full account edits may contain a stale view; only the scoped facet endpoint owns
        // general facets, while daemon-validated exclusive-slot metadata stays on the record.
        let slot_meta = vapor_proto::ExclusiveSlotMeta::from_record(&account);
        account.facets.clear();
        if let Some(meta) = slot_meta {
            meta.apply_to_record(&mut account);
        }
        let (mut stored, revision, promoted) = {
            let mut ledger = self.inner.ledger.write().await;
            let promoted = if allocate {
                vapor_providers::onboarding::prepare_add(
                    &mut ledger,
                    &mut account,
                    Some(self.host_id()),
                )
            } else {
                None
            };
            let account_id = account.id.clone();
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
            (stored, revision, promoted)
        };

        self.persist().await?;
        if let Some(mut owner) = promoted {
            self.populate_account_facets(&mut owner).await;
            self.emit_event(PoolEvent::AccountUpdated(owner));
        }
        self.populate_account_facets(&mut stored).await;
        self.publish_meter(&stored, revision, MeterUpdate::Enrollment, |event| {
            self.emit_event(event)
        })
        .await;
        self.mission_accounts_changed();

        Ok(stored)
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
        let (response, changed) = self
            .reconcile_local_accounts(home_dir, vapor_providers::onboarding::Reconcile::Import)
            .await?;
        self.invalidate_native_login().await;
        if (changed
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
            let mut applied = discovered.reconcile(&mut ledger, scope, Self::now_secs(), |row| {
                crate::trail::local_enrollment(row, self.host_id())
            });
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
                if acc.provider == ProviderKind::Claude && acc.usage.is_none() {
                    crate::probe::invalidate_claude_reset_cache(&acc.id.0);
                }
                self.emit_event(PoolEvent::AccountUpdated(acc.clone()));
            }
        }
        Ok((applied.response, !applied.changed.is_empty()))
    }

    /// Marks an account as `AccountReadiness::Held { reason }` without clobbering `usage` or
    /// racing with background probes.
    pub async fn hold_account(
        &self,
        account_id: &AccountId,
        reason: String,
    ) -> io::Result<Option<AccountRecord>> {
        self.hold_account_until(account_id, reason, None).await
    }

    /// Holds a harness, until `until` (Unix seconds) when given: then the hold lifts by
    /// itself at that time.
    pub async fn hold_account_until(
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

    /// Keeps a harness whose session showed a usage limit out of routing until the reset
    /// its meters name. A provider limit never lifts an operator hold or restores a login.
    pub(crate) async fn note_limit_seen(
        &self,
        session_id: &vapor_proto::SessionId,
        account_id: &AccountId,
        provider: ProviderKind,
    ) -> io::Result<()> {
        use vapor_core::ranking::limit_seen_until;
        let now = Self::now_secs();
        let updated = {
            let mut ledger = self.inner.ledger.write().await;
            if !ledger.leases().any(|lease| {
                &lease.session_id == session_id
                    && &lease.account_id == account_id
                    && lease.provider == provider
                    && lease.expires_at_secs > now
            }) {
                return Ok(());
            }
            let until = ledger
                .get_account(account_id)
                .map(|row| limit_seen_until(row, now));
            until.and_then(|until| ledger.note_account_limit(account_id, until, now))
        };
        if let Some(stored) = updated {
            self.inner
                .runtime
                .limit_persist_pending
                .store(true, Ordering::Release);
            self.mission_accounts_changed();
            self.emit_event(PoolEvent::AccountUpdated(stored));
        }
        Ok(())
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
        let marks = self
            .vapor_store()?
            .load_quota_marks(account_id, since_secs)
            .map_err(io::Error::other)?;
        Ok(vapor_proto::HarnessQuotaHistory {
            generated_at_secs: Self::now_secs(),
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
            let profile = crate::trail::local_enrollment(row, self.host_id())
                .then(|| claude_auth::enrolled_profile(row, &self.effective_home_dir()))
                .flatten()
                .map(Path::to_path_buf);
            (ledger.account_revision(account_id), profile)
        };
        let native = match profile {
            Some(path) => Some(claude_auth::readiness(
                crate::trail::claude_status(&claude_auth::bin(), &path)
                    .await
                    .as_ref(),
            )),
            None => None,
        };
        let updated = {
            let mut ledger = self.inner.ledger.write().await;
            if ledger.account_revision(account_id) != revision {
                return Ok(ledger.get_account(account_id).cloned());
            }
            if native.is_some() {
                crate::probe::invalidate_claude_reset_cache(&account_id.0);
            }
            claude_auth::finish_unhold(&mut ledger, account_id, revision, native, Self::now_secs())
        };
        if let Some(ref stored) = updated {
            self.persist().await?;
            self.mission_accounts_changed();
            self.emit_event(PoolEvent::AccountUpdated(stored.clone()));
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
        let revoked = {
            let mut ledger = self.inner.ledger.write().await;
            ledger
                .remove_account(account_id, force)
                .map_err(RemoveAccountStateError::Ledger)?
        };

        crate::probe::invalidate_claude_reset_cache(&account_id.0);
        self.forget_claude_login(account_id);
        self.persist().await.map_err(RemoveAccountStateError::Io)?;
        crate::events_v2::record_harness_removed(self, account_id);
        let snapshot = self.snapshot().await;
        self.emit_event(PoolEvent::Snapshot(snapshot));

        Ok(revoked.len() as u32)
    }

    pub(crate) async fn invalidate_native_login(&self) {
        self.inner.runtime.native_login.write().await.clear();
    }

    async fn refresh_native_login(&self, accounts: &[AccountRecord], bin: &str, home: &Path) {
        let Some(index) = crate::agy_login::native_index(accounts, self.host_id()) else {
            self.invalidate_native_login().await;
            return;
        };
        let row = &accounts[index];
        let generation = {
            let cache = self.inner.runtime.native_login.read().await;
            if cache
                .reading
                .as_ref()
                .is_some_and(|c| c.fresh_for_probe(row))
            {
                return;
            }
            cache.generation
        };
        let login = crate::agy_login::observe(bin, home).await;
        let mut cache = self.inner.runtime.native_login.write().await;
        if cache.generation == generation {
            cache.reading = Some(crate::agy_login::CachedLogin::new(row, login));
        }
    }

    pub(crate) fn runtime_scoped(&self) -> &crate::scoped_settings::ScopedNotes {
        &self.inner.runtime.scoped
    }

    /// Keep the live task identity fixed through a session-control handoff or settings
    /// transaction. Reattachment uses the write side of this same lock.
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

    pub(crate) fn mission_checkpoint_reminders(&self) -> bool {
        self.inner.runtime.mission_checkpoint_reminders
    }

    pub(crate) fn runtime_connections(&self) -> &crate::connections::ConnectionNotes {
        &self.inner.runtime.connections
    }

    pub(crate) fn auto_claim_flag(&self) -> &std::sync::atomic::AtomicBool {
        &self.inner.runtime.auto_claim_reset
    }

    pub(crate) fn forum_wake_flag(&self) -> &std::sync::atomic::AtomicBool {
        &self.inner.runtime.forum_wake_by_event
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

    /// Records an automatic attempt unless one is already inside the cooldown.
    pub(crate) async fn begin_auto_claim(&self, id: &AccountId, revision: u64, now: u64) -> bool {
        let mut claims = self.inner.runtime.auto_claims.lock().await;
        let ledger = self.inner.ledger.read().await;
        if ledger.account_revision(id) != Some(revision) {
            return false;
        }
        let cooldown = vapor_providers::codex_rpc::AUTO_CLAIM_COOLDOWN_SECS;
        if claims
            .get(id)
            .is_some_and(|at| now.saturating_sub(*at) < cooldown)
        {
            return false;
        }
        claims.insert(id.clone(), now);
        true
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

    // spec[impl harness.identity.not-fungible]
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
        let agy_bin = crate::probe::resolve_agy_bin();
        let claude_bin = crate::probe::resolve_claude_bin();
        let codex_bin = crate::probe::resolve_codex_bin();
        self.probe_local_usage_with_home_and_bins(home_dir, &agy_bin, &claude_bin, &codex_bin)
            .await
    }

    /// Like [`Self::probe_local_usage_with_home`], using explicit CLI binary paths (useful for tests).
    pub(crate) async fn probe_local_usage_with_home_and_bins(
        &self,
        home_dir: &Path,
        agy_bin: &str,
        claude_bin: &str,
        codex_bin: &str,
    ) -> io::Result<PoolSnapshot> {
        let mut guard = self.inner.probe_lock.lock().await;
        *guard = None;
        self.probe_locked(home_dir, agy_bin, claude_bin, codex_bin, None)
            .await
    }

    async fn probe_locked(
        &self,
        home_dir: &Path,
        agy_bin: &str,
        claude_bin: &str,
        codex_bin: &str,
        rotation: Option<&rotation_probe::Candidates>,
    ) -> io::Result<PoolSnapshot> {
        self.expire_limits().await?;
        let now = Self::now_secs();
        let (accounts, revisions) = {
            let ledger = self.inner.ledger.read().await;
            (ledger.snapshot(now).accounts, ledger.account_revisions())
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
        let hostname = local_hostname();
        let owner = vapor_providers::antigravity::local_owner(
            accounts.iter(),
            Some(self.host_id()),
            &hostname,
        )
        .map(|a| a.id.clone());
        let accounts: Vec<_> = accounts
            .into_iter()
            .filter(|account| {
                if account.provider == ProviderKind::Antigravity {
                    owner.as_ref() == Some(&account.id)
                } else {
                    crate::trail::local_enrollment(account, self.host_id())
                }
            })
            .collect();
        let trail = crate::trail::executable();
        let meters = crate::probe::probe_observations(
            &accounts,
            home_dir,
            now,
            agy_bin,
            claude_bin,
            codex_bin,
            crate::probe::ProbeScope {
                collect_identity: true,
                rotation,
                payers: Some(&self.inner.runtime.usage_payers),
            },
        );
        let pass = if rotation.is_some() {
            meters.await
        } else {
            tokio::join!(
                meters,
                self.refresh_native_login(&accounts, agy_bin, home_dir),
                self.refresh_native_codex_display(&accounts, codex_bin, home_dir, now),
            )
            .0
        };
        self.inner.runtime.trouble.note(pass.trouble, rotation);
        let (updated, logins) = (pass.observations, pass.logins);
        let mut native_codex = Vec::new();
        let mut bindings = HashMap::new();
        let mut changed = BTreeSet::new();
        let mut local_logins = BTreeMap::new();
        let mut needs_seat_comparison = false;
        let mut quota_marks = Vec::new();
        if !updated.is_empty() {
            let stored_accounts = {
                let mut ledger = self.inner.ledger.write().await;
                let mut stored = Vec::with_capacity(updated.len());
                for crate::probe::Observation {
                    account,
                    identity,
                    native,
                    login,
                    summary_windows,
                    payer,
                } in updated
                {
                    // Only a reading from the provider's own client is fresh at `now`.
                    let native_reading = native;
                    let native_claude = native && account.provider == ProviderKind::Claude;
                    let native_agy = native && account.provider == ProviderKind::Antigravity;
                    let native = native && account.provider == ProviderKind::Codex;
                    if revisions.get(&account.id).copied() != ledger.account_revision(&account.id) {
                        continue;
                    }
                    if native_agy
                        && vapor_providers::antigravity::local_owner(
                            ledger.accounts(),
                            Some(self.host_id()),
                            &hostname,
                        )
                        .map(|row| &row.id)
                            != Some(&account.id)
                    {
                        continue;
                    }
                    let Some(current) = ledger.get_account(&account.id) else {
                        continue;
                    };
                    let previous_usage = current.usage.clone();
                    let before = accounts
                        .iter()
                        .find(|r| r.id == account.id)
                        .expect("probed enrollment");
                    if account.provider == ProviderKind::Claude
                        && current.readiness != before.readiness
                    {
                        continue;
                    }
                    let clear = account.provider == ProviderKind::Claude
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
                    let clear_stale_codex_limit = native
                        && account.readiness == AccountReadiness::Ready
                        && current.readiness != AccountReadiness::Ready
                        && current.readiness == before.readiness
                        && matches!(
                            &current.readiness,
                            AccountReadiness::Limited { reason, .. }
                                if reason == vapor_core::ranking::LIMIT_SEEN
                        );
                    // A limit seen in a Claude session that this pass's native meter puts
                    // on some models alone returns the harness to routing.
                    let clear_claude_model_limit = native_claude
                        && current.readiness == before.readiness
                        && crate::probe::claude_model_only_session_limit(
                            current,
                            &account,
                            now,
                            summary_windows,
                        );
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
                    let update_claude_readiness = account.provider == ProviderKind::Claude
                        && account.readiness != current.readiness;
                    let mut updated = update_claude_readiness
                        .then(|| ledger.observe_account_readiness(&account.id, account.readiness))
                        .flatten();
                    if clear_claude_model_limit || clear_agy_third_party_limit || renewed_agy {
                        updated = ledger.confirm_account_quota_reset(&account.id);
                    }
                    if clear_stale_codex_limit {
                        updated = ledger.confirm_account_quota_reset(&account.id).or_else(|| {
                            ledger.set_account_readiness(&account.id, AccountReadiness::Ready)
                        });
                        if updated.is_some()
                            && ledger
                                .accounts()
                                .any(|a| a.provider == ProviderKind::Codex && a.id != account.id)
                        {
                            needs_seat_comparison = true;
                        }
                    }
                    let fresh = account.usage.is_some();
                    if let Some(usage) = account.usage {
                        // A cached reading can predate the stored one, so a fall in use
                        // between them is no reset. Time a reset by this probe: a
                        // reading can carry an older clock forward.
                        if native_reading {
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
                        self.inner.runtime.usage_payers.note(&account.id, payer);
                    } else if clear {
                        updated = ledger.clear_account_usage(&account.id);
                    }
                    let synced = ledger.sync_meter_readiness(&account.id, now);
                    let recheck = vapor_providers::onboarding::defer_early_recovery(
                        &mut ledger,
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
                        if native {
                            native_codex.push((row.id.clone(), version));
                        }
                        if fresh && let Some(login) = login {
                            local_logins.insert(row.id.clone(), (version, login));
                        }
                        stored.push((row, identity, fresh, version, summary_windows));
                    }
                }
                stored
            };

            // The history lives in the store, apart from `pool.json`: keep it even
            // when the snapshot write below fails.
            self.record_quota_marks(&quota_marks);
            self.persist().await?;
            for (stored, identity, fresh, revision, summary_windows) in stored_accounts {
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
            if rotation.is_none() {
                self.maybe_auto_switch_exclusive_slot(now).await;
            }
        }

        crate::signins::replace(
            &mut *self.inner.runtime.local_logins.write().await,
            local_logins,
            rotation,
        );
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
        // The ledger orders the accounts. Follow it, independent of the
        // order in which the probes completed or the meter index was built.
        let pending: Vec<_> = accounts
            .iter()
            .filter_map(|account| {
                let b = bindings.get(&account.id)?;
                Some((account.id.clone(), b.key.clone(), b.at))
            })
            .collect();
        *self.inner.runtime.trail_bindings.write().await = bindings;
        if let Some(path) = trail
            && !pending.is_empty()
        {
            use futures_util::{StreamExt, stream};
            let state = self.clone();
            spawn_background(async move {
                stream::iter(pending)
                    .for_each_concurrent(2, |(id, key, at)| {
                        let state = &state;
                        let path = &path;
                        async move {
                            let summary = crate::trail::forecast(path, &key, None, None)
                                .await
                                .as_ref()
                                .and_then(crate::trail::runway);
                            if let Some(current) = state
                                .inner
                                .runtime
                                .trail_bindings
                                .write()
                                .await
                                .get_mut(&id)
                                && current.at == at
                                && current.key == key
                            {
                                current.runway = summary;
                            }
                        }
                    })
                    .await;
            });
        }
        self.auto_claim_resets(&native_codex, codex_bin).await;
        self.note_claude_logins(logins).await;
        Ok(self.snapshot().await)
    }

    /// A fresh provider-confirmed subscription identity and a quiet lease pool for that seat.
    pub(crate) async fn mission_capacity_binding(
        &self,
        id: &AccountId,
        own: Option<LeaseToken>,
    ) -> Option<(String, u64)> {
        self.helper_capacity_binding(id, own, false)
            .await
            .map(|capacity| (capacity.identity.key, capacity.at))
    }

    pub(crate) async fn helper_capacity_binding(
        &self,
        id: &AccountId,
        own: Option<LeaseToken>,
        automatic: bool,
    ) -> Option<crate::trail::Capacity> {
        let check = async |pending: Option<&mut crate::session_approval::input::PendingPrompts>| {
            let ledger = self.inner.ledger.read().await;
            let bindings = self.inner.runtime.trail_bindings.read().await;
            self.with_helper_capacity(&ledger, &bindings, (id, own), automatic, pending, Some)
        };
        let mut pending = crate::session_approval::input::PendingPrompts::default();
        let capacity = check((automatic && own.is_none()).then_some(&mut pending)).await;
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
        automatic: bool,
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
                if !automatic || account.provider != ProviderKind::Claude {
                    return None;
                }
                shared.push(lease);
            } else if current(ledger.get_account(&lease.account_id)?)?.key == bound.key {
                return None;
            }
        }
        let mut capacity = bound.capacity();
        // spec[impl summary.turn.automatic] spec[impl helper.headroom]
        // A wrapper keeps its lease between turns. Only automatic summaries
        // can share that login, and only while every holder is verifiably idle.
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
        // spec[impl summary.turn.automatic] spec[impl helper.headroom]
        // No await or queue between the final holder check and reservation.
        // A competing writer defers this attempt. Never hold these locks
        // during Trail, native status, an input poll, or the model call.
        let commit = move || {
            let ledger = state.inner.ledger.try_read().ok()?;
            let bindings = state.inner.runtime.trail_bindings.try_read().ok()?;
            state.with_helper_capacity(
                &ledger,
                &bindings,
                (&id, Some(token)),
                true,
                None,
                |latest| {
                    if latest != meter {
                        return None;
                    }
                    state
                        .approval_controls()
                        .while_idle(&latest.idle, || reserve(confirmed, Self::now_secs()))
                },
            )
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

    // spec[impl harness.identity.not-fungible]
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
        // spec[impl session.rotation.at-limit]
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
        let codex_bin = codex_bin.to_owned();
        let config_dir = account.config_dir.as_deref().map(PathBuf::from);
        let state_dir = self
            .inner
            .state_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| default_home_dir().join(".config").join("vapor"));
        let journal_path = state_dir.join("codex-resets.json");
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

        self.finish_codex_reset(account, revision, outcome).await
    }

    async fn finish_codex_reset(
        &self,
        account: AccountRecord,
        revision: u64,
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
                    let (committed, recheck, claimed) = {
                        let mut ledger = self.inner.ledger.write().await;
                        if ledger.account_revision(&account.id) != Some(revision) {
                            return Ok(changed());
                        }
                        let mut updated = ledger
                            .get_account(&account.id)
                            .cloned()
                            .expect("enrolled harness");
                        let now = Self::now_secs();
                        let previous_limit =
                            vapor_core::lease::account_quota_deadline(&updated, now);
                        let mut claimed = Vec::new();
                        if let Some(usage) = claim.updated_usage {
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
                        (
                            ledger
                                .account_revision(&account.id)
                                .expect("enrolled harness"),
                            recheck,
                            claimed,
                        )
                    };

                    self.record_quota_marks(&claimed);
                    self.persist().await?;
                    self.publish_meter(&account, committed, MeterUpdate::Reset, |event| {
                        self.emit_event(event);
                    })
                    .await;
                    if self.inner.ledger.read().await.account_revision(&account.id)
                        != Some(committed)
                    {
                        return Ok(changed());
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

    // spec[impl harness.identity.not-fungible]
    async fn claude_reset_reading(
        &self,
        account: &AccountRecord,
    ) -> Option<(crate::probe::ClaudeResetPayer, vapor_proto::UsageSnapshot)> {
        let home = self.effective_home_dir();
        let profile = match account.config_dir.as_deref() {
            Some(profile) => PathBuf::from(profile),
            None if vapor_providers::claude_auth::enrolled_default(account, &home) => {
                vapor_providers::claude_auth::inherited_profile()
                    .unwrap_or_else(|| home.join(".claude"))
            }
            None => return None,
        };
        if !profile.is_absolute()
            || !profile.is_dir()
            || !crate::trail::local_enrollment(account, self.host_id())
        {
            return None;
        }
        let unique_local = self
            .inner
            .ledger
            .read()
            .await
            .accounts()
            .filter(|other| {
                other.provider == ProviderKind::Claude
                    && other.config_dir == account.config_dir
                    && crate::trail::local_enrollment(other, self.host_id())
            })
            .count()
            == 1;
        if !unique_local {
            return None;
        }
        let bin = vapor_providers::claude_auth::bin();
        let payer = |status: serde_json::Value| crate::probe::claude_reset_payer(&status, &profile);
        let before = crate::trail::claude_status(&bin, &profile)
            .await
            .and_then(payer)?;
        let reading = crate::probe::probe_claude_usage_native(
            &bin,
            account.config_dir.as_deref(),
            Self::now_secs(),
        )
        .await?;
        let after = crate::trail::claude_status(&bin, &profile)
            .await
            .and_then(payer)?;
        (before == after && reading.reset_meter_verified).then_some((before, reading.snapshot))
    }

    async fn plugin_reset_usage(
        &self,
        account: &AccountRecord,
    ) -> Option<vapor_proto::UsageSnapshot> {
        if account.provider == ProviderKind::Claude {
            return self
                .claude_reset_reading(account)
                .await
                .map(|(_, usage)| usage);
        }
        let accounts: Vec<_> = self
            .inner
            .ledger
            .read()
            .await
            .accounts()
            .filter(|row| crate::trail::local_enrollment(row, self.host_id()))
            .cloned()
            .collect();
        let targets = BTreeSet::from([account.id.clone()]);
        let pass = crate::probe::probe_observations(
            &accounts,
            &self.effective_home_dir(),
            Self::now_secs(),
            &crate::probe::resolve_agy_bin(),
            "claude",
            "codex",
            crate::probe::ProbeScope {
                collect_identity: true,
                rotation: Some(&targets),
                payers: None,
            },
        )
        .await;
        pass.observations
            .into_iter()
            .find(|reading| reading.native && reading.identity.is_some())?
            .account
            .usage
    }

    /// Attempts to claim an earned reset for `account_id` via native Codex RPC or a
    /// configured capability plugin (`claim_reset:<provider>`).
    pub async fn claim_reset(
        &self,
        account_id: &AccountId,
        requester: vapor_providers::codex_rpc::ClaimRequester,
    ) -> io::Result<ClaimResetResponse> {
        let (account, revision) = {
            let ledger = self.inner.ledger.read().await;
            (
                ledger.get_account(account_id).cloned(),
                ledger.account_revision(account_id),
            )
        };

        let (Some(account), Some(revision)) = (account, revision) else {
            let inferred_provider = if account_id.0.starts_with("codex:") {
                ProviderKind::Codex
            } else if account_id.0.starts_with("antigravity:") || account_id.0.starts_with("agy:") {
                ProviderKind::Antigravity
            } else {
                ProviderKind::Claude
            };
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

        if account.provider == ProviderKind::Codex {
            let bin = crate::probe::resolve_codex_bin();
            return self
                .claim_codex_reset(account, revision, &bin, requester)
                .await;
        }

        let Ok(_claim) = self.inner.runtime.browser_reset_lock.try_lock() else {
            return Ok(ClaimResetResponse {
                account_id: account.id,
                provider: account.provider,
                status: ClaimResetStatus::NotClaimed,
                reason: Some(
                    "Another reset check is in progress. Refresh usage before asking again.".into(),
                ),
                reason_code: None,
                claim_url: None,
                source: "pool".into(),
            });
        };
        let capability = format!("claim_reset:{}", account.provider.as_str());
        let has_runnable_plugin = self
            .inner
            .plugins
            .capability_provider(&capability)
            .is_some_and(|manifest| {
                manifest
                    .command
                    .first()
                    .is_some_and(|bin| !bin.starts_with('/') || Path::new(bin).exists())
            });

        if has_runnable_plugin
            && let Some(manifest) = self.inner.plugins.capability_provider(&capability)
        {
            use vapor_providers::reset_eligibility::{KEEP_RESET_REASON, ResetEligibility};
            let plugin_name = manifest.name.clone();
            let usage = self.plugin_reset_usage(&account).await;
            let now = Self::now_secs();
            let deadline = usage.as_ref().map_or(0, |usage| {
                ResetEligibility::from_native(usage, now).both_base_windows_until()
            });
            if self.inner.ledger.read().await.account_revision(account_id) != Some(revision)
                || deadline <= Self::now_secs()
            {
                return Ok(ClaimResetResponse {
                    account_id: account.id,
                    provider: account.provider,
                    status: ClaimResetStatus::NotClaimed,
                    reason: Some(KEEP_RESET_REASON.into()),
                    reason_code: None,
                    claim_url: None,
                    source: format!("plugin:{plugin_name}"),
                });
            }
            let windows = usage.as_ref().expect("verified usage");
            let reset_at = |window: Option<&vapor_proto::QuotaWindow>| {
                window
                    .and_then(|window| window.resets_at_secs)
                    .expect("verified quota window")
            };
            let five_hour = reset_at(windows.five_hour.as_ref());
            let weekly = reset_at(windows.weekly.as_ref());
            let request = PluginActionRequest::ClaimReset {
                idempotency_key: format!("claim-{}-{five_hour}-{weekly}", account.id.0),
                account: AccountRecord {
                    usage,
                    ..account.clone()
                },
                claim_url: None,
            };

            let max_wait = Duration::from_secs(deadline.saturating_sub(Self::now_secs()));
            let result = tokio::time::timeout(
                max_wait,
                self.inner.plugins.invoke_action(&capability, &request),
            )
            .await
            .unwrap_or_else(|_| {
                Err("Reset outcome is uncertain. Refresh usage before asking again.".into())
            });
            match result {
                Ok((resolved_name, resp)) => {
                    if resp.status == ClaimResetStatus::Submitted {
                        crate::probe::invalidate_claude_reset_cache(&account.id.0);
                        let state = self.clone();
                        spawn_background(async move {
                            if let Err(err) = state.probe_local_usage().await {
                                eprintln!(
                                    "vapord: follow-up probe after claim_reset failed: {err}"
                                );
                            }
                        });
                    }
                    return Ok(ClaimResetResponse {
                        account_id: account.id,
                        provider: account.provider,
                        status: resp.status,
                        reason: resp.reason,
                        reason_code: None,
                        claim_url: resp.claim_url,
                        source: format!("plugin:{resolved_name}"),
                    });
                }
                Err(err) => {
                    return Ok(ClaimResetResponse {
                        account_id: account.id,
                        provider: account.provider,
                        status: ClaimResetStatus::NotClaimed,
                        reason: Some(err),
                        reason_code: None,
                        claim_url: None,
                        source: format!("plugin:{plugin_name}"),
                    });
                }
            }
        }

        if account.provider == ProviderKind::Claude {
            let browser_url = vapor_providers::claude_reset::resolve_browser_url();
            let browser_token = vapor_providers::claude_reset::resolve_browser_token();
            let state_dir = self
                .inner
                .state_path
                .as_deref()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| default_home_dir().join(".config").join("vapor"));
            let journal_path = state_dir.join("claude-resets.json");
            let account_id_str = account.id.0.clone();
            let Some((payer, usage)) = self.claude_reset_reading(&account).await else {
                return Ok(ClaimResetResponse {
                    account_id: account.id,
                    provider: account.provider,
                    status: ClaimResetStatus::Unavailable,
                    reason: Some(
                        "Verify this profile’s Claude sign-in and usage before claiming its reset."
                            .into(),
                    ),
                    reason_code: None,
                    claim_url: None,
                    source: "native:claude-browser".into(),
                });
            };
            let Some(personal_plan) = payer.personal_plan else {
                return Ok(ClaimResetResponse {
                    account_id: account.id,
                    provider: account.provider,
                    status: ClaimResetStatus::Unavailable,
                    reason: Some("Vapor Browser must verify the same personal Claude plan to redeem a reset.".into()),
                    reason_code: None,
                    claim_url: None,
                    source: "native:claude-browser".into(),
                });
            };
            if self.inner.ledger.read().await.account_revision(account_id) != Some(revision) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Account changed during reset verification",
                ));
            }
            let window_key = usage
                .weekly
                .as_ref()
                .and_then(|window| window.resets_at_secs)
                .map_or_else(String::new, |at| at.to_string());
            let outcome = crate::blocking::run(move || {
                let now = Self::now_secs();
                let eligibility =
                    vapor_providers::reset_eligibility::ResetEligibility::from_native(&usage, now);
                vapor_providers::claude_reset::claim_claude_reset_via_browser(
                    &browser_url,
                    browser_token.as_deref(),
                    &account_id_str,
                    Some(&payer.email),
                    &window_key,
                    &journal_path,
                    now,
                    Duration::from_secs(30),
                    requester,
                    eligibility,
                    personal_plan,
                )
            })
            .await
            .map_err(io::Error::other)?;

            crate::probe::invalidate_claude_reset_cache(&account.id.0);
            if outcome.status == ClaimResetStatus::Submitted {
                let state = self.clone();
                spawn_background(async move {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Err(err) = state.probe_local_usage().await {
                        eprintln!(
                            "vapord: follow-up probe after claude browser claim_reset failed: {err}"
                        );
                    }
                });
            }

            return Ok(ClaimResetResponse {
                account_id: account.id,
                provider: account.provider,
                status: outcome.status,
                reason: outcome.reason,
                reason_code: None,
                claim_url: outcome.claim_url,
                source: "native:claude-browser".to_string(),
            });
        }

        if account.provider == ProviderKind::Antigravity {
            return Ok(ClaimResetResponse {
                account_id: account.id,
                provider: account.provider,
                status: ClaimResetStatus::Unavailable,
                reason: Some("Antigravity refreshes usage on its quota schedule. Check `/usage` for the next refresh.".into()),
                reason_code: None,
                claim_url: None,
                source: "none".into(),
            });
        }

        Ok(ClaimResetResponse {
            account_id: account.id,
            provider: account.provider,
            status: ClaimResetStatus::Unavailable,
            reason: Some(format!(
                "no claim_reset handler configured for provider '{}'",
                account.provider.as_str()
            )),
            reason_code: None,
            claim_url: None,
            source: "none".to_string(),
        })
    }

    pub(crate) fn local_leases(&self) -> &LocalLeases {
        &self.inner.runtime.local_leases
    }

    /// Attempts to acquire a lease for a caller on this host.
    pub async fn acquire_lease(&self, req: AcquireLeaseRequest) -> io::Result<Option<Lease>> {
        self.acquire_from(req, true).await
    }

    pub(crate) async fn acquire_from(
        &self,
        req: AcquireLeaseRequest,
        local: bool,
    ) -> io::Result<Option<Lease>> {
        if local
            && req.allow_cross_provider
            && self.inner.policy.allow_cross_provider
            && !req.exclude_accounts.is_empty()
        {
            self.probe_before_cross_provider(&req).await;
        }
        let preferred_account = if self
            .inner
            .plugins
            .active_capability_plugin("select_account")
            .is_some()
        {
            let accounts = self.snapshot().await.accounts;
            let plugin_req = SelectAccountPluginRequest {
                action: "select_account",
                request: &req,
                accounts: &accounts,
            };
            match self
                .inner
                .plugins
                .invoke_json_action::<_, SelectAccountPluginResponse>(
                    "select_account",
                    &plugin_req,
                    Some(SELECT_ACCOUNT_PLUGIN_TIMEOUT),
                )
                .await
            {
                Some(Ok((_, resp))) => resp
                    .account_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(AccountId),
                Some(Err(err)) => {
                    eprintln!(
                        "vapord: select_account plugin failed (failing open to default ranking): {err}"
                    );
                    None
                }
                None => None,
            }
        } else {
            None
        };

        let now = Self::now_secs();
        let horizon = self.pool_fuel_horizon(Some(req.provider)).await;
        let strategy = self.drain_strategy();
        let accounts_for_health: Vec<AccountRecord> = {
            let ledger = self.inner.ledger.read().await;
            ledger.accounts().cloned().collect()
        };
        let state_for_health = self.clone();
        let health = crate::blocking::run(move || {
            state_for_health.load_health_summaries(&accounts_for_health, now)
        })
        .await
        .unwrap_or_default();
        let (lease, lifted) = {
            let mut ledger = self.inner.ledger.write().await;
            let lifted = ledger.expire_limits(now);
            let slot = vapor_providers::antigravity::slot_admission(&ledger, &req, local, || {
                Some(self.host_id().clone())
            });
            let acquired = ledger.acquire_with_selection(
                &req,
                now,
                &self.inner.policy,
                vapor_core::lease::LeaseSelection {
                    slot: &slot,
                    preferred_account: preferred_account.as_ref(),
                    health: &health,
                    strategy,
                    pressure: horizon.pressure,
                },
            );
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
    pub async fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> io::Result<bool> {
        self.renew_lease_with_clock(token, ttl_secs, Self::now_secs)
            .await
    }

    async fn renew_lease_with_clock(
        &self,
        token: LeaseToken,
        ttl_secs: u64,
        clock: impl FnOnce() -> u64,
    ) -> io::Result<bool> {
        let renewed = {
            let mut ledger = self.inner.ledger.write().await;
            // A switch ahead of us can already have seen this lease expire.
            let renewed = ledger.renew(token, clock(), ttl_secs);
            if renewed && let Some(lease) = ledger.get_lease(token) {
                self.local_leases().renewed(lease);
            }
            renewed
        };

        if renewed {
            self.persist().await?;
        }

        Ok(renewed)
    }

    /// Releases a live lease by fencing token, persisting and broadcasting on success.
    pub async fn release_lease(&self, token: LeaseToken) -> io::Result<bool> {
        let released = {
            let mut ledger = self.inner.ledger.write().await;
            self.local_leases().forget(token);
            ledger.release(token)
        };

        if let Some(lease) = released {
            self.inner.runtime.trail_leases.write().await.remove(&token);
            self.persist().await?;
            self.emit_event(PoolEvent::LeaseReleased {
                token: lease.token,
                session_id: lease.session_id,
            });
            if lease.provider.concurrency_mode()
                == vapor_proto::ProviderConcurrency::ExclusiveHostSlot
            {
                self.maybe_auto_switch_exclusive_slot(Self::now_secs())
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
    fn approval_order(&self) -> std::sync::MutexGuard<'_, ()> {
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
    // spec[impl timeline.approval.shown]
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
                true,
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
        // After a restart Rex may not have the panes back yet: never call them closed.
        self.settle_tasks_where(false, |task, pid| {
            vapor_os::process::age_secs(pid)
                .is_some_and(|age| started_after_task(age, task.updated_at_secs, now))
        })
        .await
    }

    /// Keep short-lived launch fixtures from starting a detached naming helper.
    #[cfg(test)]
    pub(crate) fn skip_auto_name_for_test(&self) {
        self.inner
            .runtime
            .skip_auto_name
            .store(true, Ordering::Relaxed);
    }

    /// Shortens the pause between automatic renames, so tests need not wait for it.
    #[doc(hidden)]
    pub fn set_auto_rename_interval_for_test(&self, interval: Duration) {
        self.inner
            .runtime
            .auto_rename_interval_ms
            .store(interval.as_millis() as u64, Ordering::Relaxed);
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
        // When the machine last started: pid 1 has run since then.
        let booted_at = if closed_panes.is_empty() {
            None
        } else {
            crate::blocking::run(|| vapor_os::process::age_secs(1))
                .await
                .ok()
                .flatten()
                .map(|age| now.saturating_sub(age))
        };
        let mut ended_sessions = Vec::new();
        let settled: Vec<PoolEvent> = {
            let mut store = self
                .inner
                .tasks
                .write()
                .map_err(|_| io::Error::other("task store lock poisoned"))?;
            dead.iter()
                .filter_map(|t| {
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
                // Slow or unavailable Rex must never hold up lease expiry.
                if recovering.as_ref().is_none_or(|job| job.is_finished()) {
                    recovering = state.recover_lost_tabs();
                }
            }
        })
    }

    /// Spawns the background usage prober task that periodically probes local accounts.
    pub fn spawn_prober(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        spawn_background(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate first tick at t=0.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if let Err(err) = state.probe_local_usage().await {
                    eprintln!("vapord: background usage probe failed: {err}");
                }
            }
        })
    }

    /// Broadcasts `PoolEvent::ResetEligible` and, if `reset_hook` is configured, spawns it
    /// asynchronously with `VAPOR_ACCOUNT_ID`, `VAPOR_PROVIDER`, and `VAPOR_CLAIM_URL`.
    pub fn trigger_reset_hook(
        &self,
        account_id: AccountId,
        provider: ProviderKind,
        claim_url: Option<String>,
    ) {
        self.emit_event(PoolEvent::ResetEligible {
            account_id: account_id.clone(),
            provider,
            claim_url: claim_url.clone(),
        });

        self.spawn_reset_hook(account_id, provider, claim_url, None);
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
        let _guard = self.inner.persist_lock.lock().await;
        // The ledger carries readiness saved under timed restrictions. Plugin facets
        // are saved by their own store and only applied to presentation snapshots.
        let snapshot = {
            let ledger = self.inner.ledger.read().await;
            let mut snapshot = ledger.snapshot(Self::now_secs());
            self.local_leases().save(&mut snapshot, self.host_id())?;
            self.inner.runtime.usage_payers.save(&mut snapshot);
            snapshot
        };
        crate::blocking::run(move || save_snapshot_atomic(&path, &snapshot))
            .await
            .map_err(io::Error::other)?
    }
}

/// Loads a `PoolSnapshot` from a JSON file on disk.
pub fn load_snapshot(path: &Path) -> io::Result<PoolSnapshot> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Writes `snapshot` as pretty JSON to a temporary file in the same directory and atomically renames it.
pub fn save_snapshot_atomic(path: &Path, snapshot: &PoolSnapshot) -> io::Result<()> {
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

/// Merges scanned `~/src` repositories with open Rex sessions, deduplicating by lowercased name,
/// and sorts by `(active_rex_session desc, repositories before worktrees, mtime desc, name asc)`
/// so short-lived worktrees never crowd real repositories out of the capped list.
fn merge_projects_with_rex(
    scanned: Vec<ScannedProject>,
    sessions: &[RexSessionInfo],
    host_id: &HostId,
) -> Vec<ProjectInfo> {
    let mut by_name: BTreeMap<String, ScannedProject> = BTreeMap::new();
    for proj in scanned {
        by_name.insert(proj.info.name.to_ascii_lowercase(), proj);
    }

    for sess in sessions {
        let label_key = sess.label.to_ascii_lowercase();
        let cwd_base_key = sess
            .cwd
            .as_deref()
            .and_then(|c| Path::new(c).file_name().and_then(|n| n.to_str()))
            .map(str::to_ascii_lowercase);

        if let Some(existing) = by_name.get_mut(&label_key) {
            existing.info.active_rex_session = true;
            continue;
        }
        if let Some(ref base_key) = cwd_base_key
            && let Some(existing) = by_name.get_mut(base_key)
        {
            existing.info.active_rex_session = true;
            continue;
        }

        if let Some(cwd) = sess.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
            let mtime = repo_latest_mtime(Path::new(cwd));
            by_name.insert(
                label_key,
                ScannedProject {
                    info: ProjectInfo {
                        facets: Default::default(),
                        facet_id: String::new(),
                        name: sess.label.clone(),
                        path: cwd.to_string(),
                        active_rex_session: true,
                        host_id: Some(host_id.clone()),
                        worktree_of: worktree_parent_name(Path::new(cwd)),
                    },
                    mtime,
                },
            );
        }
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

/// Caps the listed projects to `MAX_LISTED_PROJECTS`, always retaining all active Rex sessions.
fn cap_listed_projects(mut projects: Vec<ProjectInfo>) -> Vec<ProjectInfo> {
    let active_count = projects.iter().filter(|p| p.active_rex_session).count();
    projects.truncate(active_count.max(MAX_LISTED_PROJECTS));
    projects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_retry_coalesces_new_signals_and_cannot_outlive_a_newer_signal_or_task() {
        let mut note = NamingNote::default();
        let timer = note.queue_retry(0, "created").unwrap();
        note.auto_generation = 1;
        assert!(note.queue_retry(1, "terminal_title").is_none());
        // A late failure from the first request must not replace the newer reason.
        assert!(note.queue_retry(0, "created").is_none());
        assert_eq!(note.take_retry(&timer), Some("terminal_title"));

        let old = note.queue_retry(1, "idle").unwrap();
        note.auto_generation = 2;
        assert_eq!(note.take_retry(&old), None);

        let mut replacement = NamingNote::default();
        let current = replacement.queue_retry(0, "created").unwrap();
        assert_eq!(replacement.take_retry(&old), None);
        assert_eq!(replacement.take_retry(&current), Some("created"));
    }

    async fn metered_mission_account(state: &DaemonState, id: &str, now: u64) -> AccountRecord {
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

    fn mission_lease(state: &DaemonState, account: &AccountRecord, now: u64) -> Lease {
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

    #[tokio::test]
    async fn a_queued_renewal_cannot_revive_a_lease_that_expired_while_waiting() {
        let state = DaemonState::new(Default::default(), None, None);
        let account = metered_mission_account(&state, "work", 40).await;
        let lease = mission_lease(&state, &account, 40);
        let mut ledger = state.ledger().write().await;
        ledger.restore_leases(vec![lease.clone()], 40);
        let now = std::cell::Cell::new(lease.expires_at_secs - 1);
        let mut renewal =
            std::pin::pin!(state.renew_lease_with_clock(lease.token, 60, || now.get()));
        assert!(futures_util::poll!(&mut renewal).is_pending());
        now.set(lease.expires_at_secs);
        drop(ledger);
        assert!(!renewal.await.unwrap());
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

    #[tokio::test]
    async fn a_resume_cannot_be_its_own_successor_or_claim_an_unrelated_session() {
        // spec[ref writing.send.once-per-request]
        for occupied in ["self", "unrelated", "another-host"] {
            let (state, base) = adopted("collision").await;
            let mut lost = state.get_task(&base).unwrap();
            lost.state = TaskState::Failed;
            lost.updated_at_secs = 100;
            let mut other = lost.clone();
            other.id = format!("{base}-resume-100");
            match occupied {
                "self" => lost.id.clone_from(&other.id),
                "unrelated" => {
                    other.facets.insert(
                        vapor_proto::RESUME_FACET.to_owned(),
                        serde_json::json!({"from":"elsewhere"}),
                    );
                }
                _ => {
                    other.host_id = Some(HostId("another-host".into()));
                    other.facets.insert(
                        vapor_proto::RESUME_FACET.to_owned(),
                        serde_json::json!({"from":base}),
                    );
                }
            }
            {
                let mut store = state.inner.tasks.write().unwrap();
                store.upsert(other);
                store.upsert(lost.clone());
            }
            // There is no saved conversation to launch. An ID collision alone
            // cannot authorize closing this record as successfully resumed.
            assert!(
                matches!(
                    state.resume_task(&lost.id).await,
                    Err(DispatchError::BadRequest(_))
                ),
                "{occupied}"
            );
            assert_eq!(state.get_task(&lost.id), Some(lost));
        }
    }

    #[tokio::test]
    async fn asking_again_for_a_resumed_session_finds_it_after_the_second_has_passed() {
        let (state, id) = adopted("wrapper-lost").await;
        let mut lost = state.get_task(&id).unwrap();
        // The session was lost at 100 and resumed at 200, which is when its record last
        // changed: the id of the session that took over carries 100.
        let mut resumed = lost.clone();
        resumed.id = format!("{id}-resume-100");
        resumed.facets.insert(
            vapor_proto::RESUME_FACET.to_owned(),
            serde_json::json!({"from": id}),
        );
        lost.state = TaskState::Exited;
        lost.headline = format!("Resumed as {}", resumed.id);
        lost.updated_at_secs = 200;
        {
            let mut store = state.inner.tasks.write().unwrap();
            store.upsert(lost);
            store.upsert(resumed.clone());
        }

        let again = state.resume_task(&id).await.unwrap().unwrap();
        assert_eq!(again.id, resumed.id);
        assert_eq!(
            state
                .list_tasks()
                .iter()
                .filter(|task| task.id.contains("-resume-"))
                .count(),
            1,
            "asking again opens no second session"
        );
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
    async fn mission_spare_capacity_requires_the_run_to_still_hold_its_lease() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let target = metered_mission_account(&state, "target-payer", now).await;
        let lease = mission_lease(&state, &target, now);
        let token = lease.token;
        state
            .inner
            .ledger
            .write()
            .await
            .restore_leases(vec![lease], now);
        assert_eq!(
            state
                .mission_capacity_binding(&target.id, Some(token))
                .await,
            Some(("target-payer".into(), now))
        );
        state.inner.ledger.write().await.release(token);
        assert_eq!(
            state
                .mission_capacity_binding(&target.id, Some(token))
                .await,
            None
        );
    }

    #[tokio::test]
    async fn mission_spare_capacity_requires_the_current_target_enrollment() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let target = metered_mission_account(&state, "target-payer", now).await;
        assert_eq!(
            state.mission_capacity_binding(&target.id, None).await,
            Some(("target-payer".into(), now))
        );
        {
            let mut ledger = state.inner.ledger.write().await;
            ledger.remove_account(&target.id, false).unwrap();
            ledger.upsert_account(target.clone());
        }
        assert_eq!(state.mission_capacity_binding(&target.id, None).await, None);
    }

    #[tokio::test]
    async fn mission_spare_capacity_cannot_exclude_a_competing_payer_from_stale_evidence() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let target = metered_mission_account(&state, "target-payer", now).await;
        let other = metered_mission_account(&state, "other-payer", now).await;
        let lease = mission_lease(&state, &other, now);
        state
            .inner
            .ledger
            .write()
            .await
            .restore_leases(vec![lease], now);
        assert_eq!(
            state.mission_capacity_binding(&target.id, None).await,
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
        assert_eq!(state.mission_capacity_binding(&target.id, None).await, None);
    }

    #[tokio::test]
    async fn measured_runway_is_visible_only_in_direct_local_snapshots() {
        use axum::{
            body::{Body, to_bytes},
            http::Request,
        };
        use tower::ServiceExt;
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"fixture", "provider":"codex", "label":"Test", "readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
            "usage":{"observed_at_secs":now,"groups":[],"earned_reset_available":false}
        }))
        .unwrap();
        state.upsert_account(account.clone()).await.unwrap();
        let measured = serde_json::json!({"bucket":"primary","resets_at":now+3600,"samples":4,"status":"reset_first"});
        let revision = state
            .inner
            .ledger
            .read()
            .await
            .account_revision(&account.id)
            .unwrap();
        // Serialized profiles can report different sample times within one pass.
        for sample in [now - 5, now] {
            let mut captured = account.clone();
            captured.usage.as_mut().unwrap().observed_at_secs = sample;
            let binding =
                crate::trail::Binding::from_meter(&captured, "fixture".into(), revision).unwrap();
            assert_eq!(binding.current(&captured, now).unwrap().at, sample);
        }
        let mut binding =
            crate::trail::Binding::from_meter(&account, "fixture".into(), revision).unwrap();
        binding.runway = Some(measured.clone());
        state
            .inner
            .runtime
            .trail_bindings
            .write()
            .await
            .insert(account.id.clone(), binding);
        for (router, local) in [
            (crate::http::router(state.clone()), true),
            (crate::http::relay_router(state.clone()), false),
        ] {
            for path in ["/v1/snapshot", "/v1/pool/snapshot"] {
                let response = router
                    .clone()
                    .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200);
                let snapshot: PoolSnapshot =
                    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                        .unwrap();
                assert_eq!(
                    snapshot.accounts[0].facets.get("vapor-trail-runway"),
                    local.then_some(&measured)
                );
            }
        }
        state.remove_account(&account.id, false).await.unwrap();
        state.upsert_account(account).await.unwrap();
        assert!(
            !state.local_snapshot().await.accounts[0]
                .facets
                .contains_key("vapor-trail-runway")
        );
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

    #[test]
    fn delayed_icon_preserves_a_newer_session_facet_without_storing_stale_bytes() {
        let state = DaemonState::new(Default::default(), None, None);
        let task: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"art","prompt":"fixture","title":"Example","provider":"codex","cwd":"project",
            "project":"project","rex_session":"test","state":"working","headline":"Test",
            "created_at_secs":1,"updated_at_secs":1
        }))
        .unwrap();
        let replacement = serde_json::json!({"fallback_glyph":"X","accent_hex":"#123456"});
        let mut updated = task.clone();
        updated
            .facets
            .insert("session-art".into(), replacement.clone());
        state.inner.tasks.write().unwrap().upsert(updated);
        state
            .inner
            .runtime
            .naming
            .lock()
            .unwrap()
            .entry(task.id.clone())
            .or_default()
            .art_generation = 1;
        let image = vapor_app_core::generate_procedural_icon_png(&task.id, None, 128).unwrap();
        let db = state.vapor_store().unwrap();
        let art = crate::plugin_host::GeneratedArt {
            data: image.png_bytes,
            facet: serde_json::json!({"generator":"procedural"}),
        };
        assert!(state.commit_art(&db, &task, 1, art).is_none());
        assert_eq!(
            state.get_task(&task.id).unwrap().facets["session-art"],
            replacement
        );
        assert!(db.get_blob(&image.sha256).unwrap().is_none());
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

    // Regression: a session that hit Claude's Fable limit puts the harness in `Limited` on
    // the limit report (never trusting a pre-limit meter), and lifts on the next native
    // probe strictly after `limit_noted_at` when all-model windows have room and only some
    // models are full.
    #[tokio::test]
    async fn a_claude_session_limit_with_only_one_model_full_lifts_on_a_post_limit_probe() {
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

        // 1. Even with a pre-limit meter showing only Fable full, `note_limit_seen` puts
        // the harness in `Limited` (`LIMIT_SEEN`).
        state
            .inner
            .ledger
            .write()
            .await
            .update_account_usage(&id, usage(now, 1_000, 5_400))
            .unwrap();
        state
            .note_limit_seen(&session, &id, ProviderKind::Claude)
            .await
            .unwrap();
        let after_limit = state.account(&id).await.unwrap();
        assert!(
            matches!(
                &after_limit.readiness,
                AccountReadiness::Limited { reason, .. } if reason == vapor_core::ranking::LIMIT_SEEN
            ),
            "{:?}",
            after_limit.readiness
        );

        // 2. A pre-limit or same-second meter (`observed_at_secs <= limit_noted_at`) and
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
                !crate::probe::claude_model_only_session_limit(
                    &current,
                    &fresh,
                    noted_at + 1,
                    None
                ),
                "unexpectedly lifted for obs={obs}, fh={fh}, wk={wk}"
            );
        }

        // 3. A fresh post-limit native meter (`observed_at_secs > limit_noted_at`) with room
        // in both all-model windows lifts `Limited` -> `Ready`.
        let mut fresh_post_limit = after_limit.clone();
        fresh_post_limit.usage = Some(usage(noted_at + 1, 1_000, 5_400));
        {
            let mut ledger = state.inner.ledger.write().await;
            let current = ledger.get_account(&id).unwrap();
            assert!(crate::probe::claude_model_only_session_limit(
                current,
                &fresh_post_limit,
                noted_at + 1,
                None,
            ));
            ledger.confirm_account_quota_reset(&id).unwrap();
        }
        assert_eq!(
            state.account(&id).await.unwrap().readiness,
            AccountReadiness::Ready
        );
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
        state
            .hold_account_until(&id, "maintenance".into(), Some(now + 120))
            .await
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
    fn projects_sort_active_rex_first_then_mtime_desc_then_name_asc() {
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

        let sessions = vec![RexSessionInfo {
            id: "sess-1".to_string(),
            label: "bbb-active-old".to_string(),
            cwd: Some(active_repo.to_string_lossy().into_owned()),
            windows: Vec::new(),
        }];

        let host = HostId("test-host".to_string());
        let scanned = scan_src_git_repos(&home, &host);
        let sorted = cap_listed_projects(merge_projects_with_rex(scanned, &sessions, &host));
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
        let listed = merge_projects_with_rex(scan_src_git_repos(&home, &host), &[], &host);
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
    fn projects_cap_at_25_but_preserve_all_active_rex_sessions() {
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
        let capped = cap_listed_projects(merge_projects_with_rex(scanned, &[], &host));
        assert_eq!(capped.len(), MAX_LISTED_PROJECTS);
        assert_eq!(capped[0].name, "repo-29");
        assert_eq!(capped[24].name, "repo-05");

        // When more than MAX_LISTED_PROJECTS Rex sessions are active, all active ones are kept.
        let sessions: Vec<RexSessionInfo> = (0..27)
            .map(|i| RexSessionInfo {
                id: format!("sess-{i}"),
                label: format!("repo-{i:02}"),
                cwd: Some(
                    src_dir
                        .join(format!("repo-{i:02}"))
                        .to_string_lossy()
                        .into_owned(),
                ),
                windows: Vec::new(),
            })
            .collect();
        let scanned = scan_src_git_repos(&home, &host);
        let capped_active = cap_listed_projects(merge_projects_with_rex(scanned, &sessions, &host));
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
        .with_home_dir(home.clone())
        .with_plugins(PluginRegistry::from_manifests(Vec::new()));

        // Probe reporting 100% transitions `antigravity:local` Ready -> Limited, and a
        // subsequent probe reporting 20% restores Ready.
        let mock_agy = dir.join("mock-agy");
        vapor_test_support::write_executable(
            &mock_agy,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"usage\" ]; then\n  printf '{{\"buckets\":[{{\"id\":\"gemini-5h\",\"remaining_fraction\":0.0,\"reset_time\":{}}}]}}\\n'\n  exit 0\nfi\nexit 1\n",
                now + 7_200
            ),
            0o755,
        );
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

        vapor_test_support::write_executable(
            &mock_agy,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"usage\" ]; then\n  printf '{{\"buckets\":[{{\"id\":\"gemini-5h\",\"remaining_fraction\":0.80,\"reset_time\":{}}}]}}\\n'\n  exit 0\nfi\nexit 1\n",
                now + 7_200
            ),
            0o755,
        );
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

        // spec[verify session.rotation.at-limit]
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
            vapor_test_support::write_executable(
                &mock_agy,
                format!("#!/bin/sh\nprintf '%s\\n' '{report}'\n"),
                0o755,
            );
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

        // spec[verify session.rotation.at-limit]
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
        vapor_test_support::write_executable(
            &mock_agy,
            format!("#!/bin/sh\nprintf '%s\\n' '{third_party_only}'\n"),
            0o755,
        );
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
}
