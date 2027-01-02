// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Asking a fast headless harness whether Vapor approves a client's request for
//! permission.
//!
//! Tiered evaluation order (fastest to broadest fallback):
//! 1. Pre-warmed single-use standby small-model harness (`claude --model sonnet --effort low`
//!    or `agy --model gemini-4-hydrogen-low` over `stream-json`), recycled after every single
//!    verdict so untrusted screen text never leaks across requests.
//! 2. Fallback across all ready enrolled harnesses (Claude, Antigravity, and Codex `exec`
//!    in `--sandbox read-only --ephemeral`), skipping quota-exhausted accounts so approvals
//!    keep moving in any available harness configuration.
//!
//! The decision rules live in [`vapor_core::approval`]; this module runs the judges.

use std::fs;
use std::io::{self, BufRead as _, BufReader, Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_core::approval::{OversightLevel, VERDICT_SCHEMA, Verdict, parse_verdict};
use vapor_core::followup::{
    Assessment, DEFAULT_MAX_CONSECUTIVE_FOLLOWUPS, FOLLOWUP_SCHEMA, FollowupVerdict,
    MAX_CONSECUTIVE_FOLLOWUPS_CAP,
};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ApprovalJudge, ProviderKind, SessionActivity,
};

use crate::adapter_for;
use crate::claude_usage::{CLAUDE_USAGE_FLAGS, PrivateTempDir, read_bounded};
use crate::digest::agy::forget;

pub mod agent;
mod reply;
pub(crate) use reply::decode as strict_frame;

/// One client and model that may judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeChoice {
    pub provider: ProviderKind,
    /// The model as the client names it.
    pub model: String,
}

/// What Vapor does with a request for permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    /// A judge decides, and Vapor presses the choice it approves.
    #[default]
    Auto,
    /// A judge decides and its verdict is recorded, but every request goes to the person.
    Review,
    /// Every request goes to the person without a judge.
    Off,
}

impl ApprovalMode {
    /// Reads `auto`, `review` or `off`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "on" => Some(Self::Auto),
            "review" | "log" | "log-only" => Some(Self::Review),
            "off" | "ask" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Review => "review",
            Self::Off => "off",
        }
    }
}

/// The mode Vapor runs in when nothing chooses another.
pub const DEFAULT_MODE: ApprovalMode = ApprovalMode::Auto;

/// How a session handles requests for permission, and who judges them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalSettings {
    pub mode: ApprovalMode,
    pub judges: JudgeConfig,
    /// Approve clearly benign workspace operations locally in < 1 ms without calling a model.
    pub fast_allow: bool,
    /// Automatically inspect finished turns under [`ApprovalMode::Auto`] and follow up when
    /// concrete, reasonable work from the person's request remains.
    pub auto_followup: bool,
    /// Maximum consecutive automatic follow-up turns without a person's turn in between.
    pub max_auto_followups: u8,
}

impl Default for ApprovalSettings {
    fn default() -> Self {
        Self {
            mode: DEFAULT_MODE,
            judges: JudgeConfig::default(),
            fast_allow: true,
            auto_followup: true,
            max_auto_followups: DEFAULT_MAX_CONSECUTIVE_FOLLOWUPS,
        }
    }
}

/// `~/.config/vapor/approvals.json`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    mode: Option<String>,
    judges: Option<Vec<JudgeChoice>>,
    elevated_judges: Option<Vec<JudgeChoice>>,
    timeout_secs: Option<u64>,
    fast_allow: Option<bool>,
    local_ml: Option<bool>,
    auto_followup: Option<bool>,
    max_auto_followups: Option<u8>,
}

impl ApprovalSettings {
    /// Where the settings file lives under `home`.
    #[must_use]
    pub fn path(home: &Path) -> PathBuf {
        home.join(".config/vapor/approvals.json")
    }

    /// The settings from `file` (the settings file's text, or why it could not be read;
    /// `None` when there is none), then `VAPOR_APPROVALS`, each overriding the one before.
    /// A file that exists but cannot be read or understood, and a mode word nobody knows,
    /// turn approvals off: whoever wrote them meant something Vapor cannot tell.
    pub fn resolve(
        file: Option<Result<&str, String>>,
        env_mode: Option<&str>,
    ) -> (Self, Vec<String>) {
        let mut settings = Self::default();
        let mut problems = Vec::new();
        match file {
            None => {}
            Some(Err(e)) => {
                problems.push(format!("approvals.json could not be read: {e}; using off"));
                settings.mode = ApprovalMode::Off;
            }
            Some(Ok(text)) => match serde_json::from_str::<SettingsFile>(text) {
                Ok(file) => {
                    if let Some(mode) = file.mode {
                        settings.mode = ApprovalMode::parse(&mode).unwrap_or_else(|| {
                            problems.push(format!("unknown approvals mode {mode:?}; using off"));
                            ApprovalMode::Off
                        });
                    }
                    if let Some(judges) = file.judges {
                        settings.judges.judges = judges;
                    }
                    if let Some(elevated_judges) = file.elevated_judges {
                        settings.judges.elevated_judges = elevated_judges;
                    }
                    if let Some(secs) = file.timeout_secs {
                        settings.judges.timeout = Duration::from_secs(secs.clamp(5, 600));
                    }
                    if let Some(fast_allow) = file.fast_allow {
                        settings.fast_allow = fast_allow;
                    }
                    if let Some(local_ml) = file.local_ml {
                        settings.judges.local_ml = local_ml;
                    }
                    if let Some(auto_followup) = file.auto_followup {
                        settings.auto_followup = auto_followup;
                    }
                    if let Some(max_auto_followups) = file.max_auto_followups {
                        settings.max_auto_followups =
                            max_auto_followups.min(MAX_CONSECUTIVE_FOLLOWUPS_CAP);
                    }
                }
                Err(e) => {
                    problems.push(format!("approvals.json is not valid: {e}; using off"));
                    settings.mode = ApprovalMode::Off;
                }
            },
        }
        if let Some(mode) = env_mode.map(str::trim).filter(|m| !m.is_empty()) {
            settings.mode = ApprovalMode::parse(mode).unwrap_or_else(|| {
                problems.push(format!("unknown VAPOR_APPROVALS {mode:?}; using off"));
                ApprovalMode::Off
            });
        }
        (settings, problems)
    }

    /// The settings for this machine: `~/.config/vapor/approvals.json`, then
    /// `VAPOR_APPROVALS`.
    #[must_use]
    pub fn load() -> (Self, Vec<String>) {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self::load_from(home.as_deref())
    }

    /// Like [`Self::load`], reading `approvals.json` from an explicit `home` directory.
    #[must_use]
    pub fn load_from(home: Option<&Path>) -> (Self, Vec<String>) {
        let file = home
            .map(Self::path)
            .and_then(|path| match fs::read_to_string(path) {
                Ok(text) => Some(Ok(text)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => Some(Err(e.to_string())),
            });
        let env = std::env::var("VAPOR_APPROVALS").ok();
        Self::resolve(
            file.as_ref().map(|r| r.as_deref().map_err(Clone::clone)),
            env.as_deref(),
        )
    }
}

/// Hard stop for an unanswered request, including local review and lookup.
pub const REVIEW_LIMIT: Duration = Duration::from_secs(90);
/// Extra time shared by all eligible judges beyond one configured timeout.
const FALLBACK_ALLOWANCE: Duration = Duration::from_secs(15);

/// The judges to try, in order, and how long each may take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeConfig {
    pub judges: Vec<JudgeChoice>,
    /// Stronger (`Opus`/`Neon`/`Sol`) judges used when the session runs a sub-Standard,
    /// open-source, or unrecognized model ([`OversightLevel::Elevated`]).
    pub elevated_judges: Vec<JudgeChoice>,
    pub timeout: Duration,
    /// Does nothing. Kept so that an `approvals.json` which sets it still loads.
    pub local_ml: bool,
    /// Whether a provider may retry with its default model when the requested model ID is
    /// unavailable. Disabled under [`OversightLevel::Elevated`] so elevated oversight never
    /// silently downgrades to a smaller default model.
    pub allow_model_fallback: bool,
}

impl Default for JudgeConfig {
    fn default() -> Self {
        Self {
            judges: default_judges(),
            elevated_judges: elevated_judges(),
            timeout: Duration::from_secs(30),
            local_ml: false,
            allow_model_fallback: true,
        }
    }
}

impl JudgeConfig {
    // A single judge keeps its full timeout. Additional judges share one
    // reserve, even when many models or harnesses are configured.
    fn remote_budget(&self) -> Duration {
        let choices = u32::try_from(self.judges.len().max(1)).unwrap_or(u32::MAX);
        self.timeout
            .saturating_mul(choices)
            .min(self.timeout.saturating_add(FALLBACK_ALLOWANCE))
            .min(REVIEW_LIMIT)
    }

    /// Include lookup, local review, and dispatch in the wrapper's deadline.
    #[must_use]
    pub fn review_deadline(&self) -> Duration {
        (self.remote_budget() + Duration::from_secs(15)).min(REVIEW_LIMIT)
    }

    /// Returns the effective judge configuration for a session's [`OversightLevel`].
    ///
    /// Under [`OversightLevel::Elevated`] (Hydrogen-tier, open-source, or unknown session
    /// models), Standard-tier (`Opus`/`Neon`/`Sol`) judges review requests.
    #[must_use]
    pub fn effective_for(&self, oversight: OversightLevel) -> Self {
        match oversight {
            OversightLevel::Fast => self.clone(),
            OversightLevel::Elevated => Self {
                judges: self.elevated_judges.clone(),
                elevated_judges: self.elevated_judges.clone(),
                timeout: self.timeout,
                local_ml: false,
                allow_model_fallback: false,
            },
        }
    }
}

/// Mid-tier (`Opus`/`Neon`/`Sol`) judges across all three providers so fallback works in
/// any available harness configuration with reliable judgment and few false escalations.
#[must_use]
pub fn default_judges() -> Vec<JudgeChoice> {
    elevated_judges()
}

/// Standard-tier (`Opus`/`Neon`/`Sol`) judges across all three providers, used when
/// supervising a smaller, open-source, or unrecognized session model.
#[must_use]
pub fn elevated_judges() -> Vec<JudgeChoice> {
    vec![
        JudgeChoice {
            provider: ProviderKind::Claude,
            model: "opus".into(),
        },
        JudgeChoice {
            provider: ProviderKind::Antigravity,
            model: "gemini-4-neon-low".into(),
        },
        JudgeChoice {
            provider: ProviderKind::Codex,
            model: "gpt-6.2-sol".into(),
        },
    ]
}

/// Most bytes of a judge's output read.
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Target for a cold start before repeated timeouts favor shorter retries.
const MIN_ATTEMPT_BUDGET: Duration = Duration::from_secs(10);

/// Maximum lifetime of an idle pre-warmed standby judge process.
const MAX_STANDBY_AGE: Duration = Duration::from_secs(300);

/// Credentials and switches in Vapor's own environment that would make a client sign in
/// as someone other than the chosen harness, or bill an API account instead of its
/// subscription. A judge never inherits them; only the harness's own settings apply.
pub(crate) fn account_variables() -> impl Iterator<Item = &'static str> {
    let others = [
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
        "AWS_BEARER_TOKEN_BEDROCK",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_GENAI_API_KEY",
    ];
    crate::claude_payer::account_variables().chain(others)
}

type Preparation<W> = Box<dyn FnOnce() -> Option<W> + Send>;
type OnReady<W> = Box<dyn Fn(&W) + Send>;
type Current = Arc<dyn Fn() -> bool + Send + Sync>;

struct StandbySlot<W> {
    generation: u64,
    ready: Option<W>,
    on_ready: Option<OnReady<W>>,
    resting: bool,
    queued: Option<Preparation<W>>,
    running: bool,
    // Set only on final shutdown. The last active holder drops this sender.
    shutdown: Option<mpsc::Sender<()>>,
}

impl<W> StandbySlot<W> {
    fn empty() -> Self {
        Self {
            generation: 0,
            ready: None,
            on_ready: None,
            resting: false,
            queued: None,
            running: false,
            shutdown: None,
        }
    }

    fn retire(&mut self) -> Option<W> {
        self.generation = self.generation.wrapping_add(1);
        self.queued = None;
        self.ready.take()
    }

    // One active preparation and at most the latest replacement. A successful
    // fallback supersedes a slower initial lookup, even within one activation.
    fn queue(&mut self, generation: u64, job: Preparation<W>) -> bool {
        if self.resting || self.generation != generation {
            return false;
        }
        self.queued = Some(job);
        !std::mem::replace(&mut self.running, true)
    }

    fn still_wanted(&self, generation: u64) -> bool {
        !self.resting && self.generation == generation && self.queued.is_none()
    }

    fn drain(slot: &Mutex<Self>) {
        loop {
            let job = {
                let Ok(mut state) = slot.lock() else { return };
                let Some(job) = state.queued.take() else {
                    state.running = false;
                    return;
                };
                job
            };
            prepare(slot, job);
        }
    }
}

// Run account lookup, child startup, and worker teardown outside the slot
// lock. A foreground miss takes its ordinary cold path without waiting.
fn prepare<W>(slot: &Mutex<StandbySlot<W>>, spawn: impl FnOnce() -> Option<W>) {
    let Ok(generation) = slot.lock().map(|s| s.generation) else {
        return;
    };
    let Some(fresh) = spawn() else { return };
    let replaced = match slot.lock() {
        Ok(mut state) if state.still_wanted(generation) => {
            if let Some(arm) = &state.on_ready {
                arm(&fresh);
            }
            state.ready.replace(fresh)
        }
        _ => Some(fresh),
    };
    drop(replaced);
}

/// Whether no background Antigravity conversation cleanup job is queued or running.
#[must_use]
pub fn cleanup_is_quiet() -> bool {
    forget::is_quiet()
}

/// Holds the standby slot reference across off-thread worker teardown so
/// [`JudgeStandby::is_idle_for_handover`] stays false until worker drop and any
/// Antigravity cleanup enqueue complete.
struct RetireGuard {
    worker: Option<StandbyWorker>,
    _hold: Arc<Mutex<StandbySlot<StandbyWorker>>>,
}

impl Drop for RetireGuard {
    fn drop(&mut self) {
        // Drop the worker (killing the child and enqueueing cleanup) before releasing
        // the slot hold.
        drop(self.worker.take());
    }
}

/// Owns the single-use standby for one wrapper. Dropping it retires even
/// preparations that are waiting for the account snapshot.
pub struct JudgeStandby {
    slot: Arc<Mutex<StandbySlot<StandbyWorker>>>,
    current: Option<Current>,
}

impl Default for JudgeStandby {
    fn default() -> Self {
        Self {
            slot: Arc::new(Mutex::new(StandbySlot::empty())),
            current: None,
        }
    }
}

impl Drop for JudgeStandby {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        if let Some(done) = self.finish() {
            // Only wrapper exit waits. A slow account lookup cannot hold
            // teardown indefinitely or delay a menu or policy transition.
            let _ = done.recv_timeout(Duration::from_millis(250));
        }
        // Retiring a spare can queue its removal just before the wrapper exits.
        forget::wait_for_idle(deadline.saturating_duration_since(Instant::now()));
    }
}

/// A review keeps the activation it started with, including across account lookup.
#[derive(Clone)]
pub struct StandbyTicket {
    slot: Weak<Mutex<StandbySlot<StandbyWorker>>>,
    generation: u64,
    current: Option<Current>,
    deadline: Option<Instant>,
}

impl JudgeStandby {
    /// Capture ownership before an asynchronous review starts.
    #[must_use]
    pub fn ticket(&self) -> StandbyTicket {
        StandbyTicket {
            slot: Arc::downgrade(&self.slot),
            generation: self.slot.lock().map_or(0, |s| s.generation),
            current: self.current.clone(),
            deadline: None,
        }
    }

    fn clear(&self) {
        let worker = self.slot.lock().ok().and_then(|mut s| s.retire());
        drop(worker);
    }

    fn finish(&mut self) -> Option<mpsc::Receiver<()>> {
        // No old ticket can pass its generation check after clear. A review
        // already running holds the slot until its own worker has exited.
        self.clear();
        if Arc::strong_count(&self.slot) == 1 {
            return None;
        }
        let (last, done) = mpsc::channel();
        let active = std::mem::replace(&mut self.slot, Arc::new(Mutex::new(StandbySlot::empty())));
        active.lock().ok()?.shutdown = Some(last);
        Some(done)
    }

    /// Retire the previous policy and any pending replacement.
    pub fn disable(&mut self) {
        self.current = None;
        self.clear();
    }

    /// Install a new terminal policy without starting a process at an idle prompt.
    pub fn enable(&mut self, current: impl Fn() -> bool + Send + Sync + 'static) {
        self.clear();
        self.current = Some(Arc::new(current));
        if let Ok(mut state) = self.slot.lock() {
            state.resting = true;
        }
    }

    /// Whether no warm standby worker is held and no prewarm or worker teardown is active.
    #[must_use]
    pub fn is_idle_for_handover(&self) -> bool {
        let Ok(state) = self.slot.lock() else {
            return false;
        };
        state.ready.is_none()
            && state.queued.is_none()
            && !state.running
            && Arc::strong_count(&self.slot) == 1
    }

    /// Retire any warm standby worker and cancel queued prewarming without blocking the
    /// caller. Passes teardown to `reap` if a warm worker was present and returns `true`.
    pub fn retire_for_handover(&self, reap: impl FnOnce(Box<dyn FnOnce() + Send>)) -> bool {
        let worker = {
            let Ok(mut state) = self.slot.lock() else {
                return false;
            };
            state.resting = true;
            state.queued = None;
            state.ready.take()
        };
        if let Some(worker) = worker {
            let guard = RetireGuard {
                worker: Some(worker),
                _hold: Arc::clone(&self.slot),
            };
            reap(Box::new(move || drop(guard)));
            true
        } else {
            false
        }
    }

    /// Return true once at the start of a turn. A permission prompt can
    /// interrupt the working status while the review still needs the standby.
    /// Reap unused workers off the terminal thread, outside the slot lock.
    #[must_use]
    pub fn begin_turn(
        &self,
        activity: Option<SessionActivity>,
        now: Instant,
        reap: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> bool {
        let Ok(mut state) = self.slot.lock() else {
            return false;
        };
        let started = state.resting && activity == Some(SessionActivity::Working);
        match activity {
            Some(SessionActivity::Working) => state.resting = false,
            Some(SessionActivity::Idle) => {
                state.resting = true;
                state.queued = None;
            }
            Some(SessionActivity::NeedsYou) | None => {}
        }
        let unused = state.take_unused(now);
        drop(state);
        if let Some(worker) = unused {
            let guard = RetireGuard {
                worker: Some(worker),
                _hold: Arc::clone(&self.slot),
            };
            reap(Box::new(move || drop(guard)));
        }
        started
    }

    /// The daemon has no session ticks. Arm its timer when a worker is ready,
    /// including replacements prepared after the hook has returned. The arm
    /// callback runs under the slot lock and must defer the cleanup.
    pub fn set_expiry_timer(
        &self,
        arm: impl Fn(Instant, Box<dyn FnOnce() + Send>) + Send + 'static,
    ) {
        let Ok(mut state) = self.slot.lock() else {
            return;
        };
        if state.on_ready.is_some() {
            return;
        }
        let slot = Arc::downgrade(&self.slot);
        state.on_ready = Some(Box::new(move |worker| {
            let slot = slot.clone();
            let at = worker.spawned_at + MAX_STANDBY_AGE;
            arm(
                at,
                Box::new(move || {
                    // An earlier timer may find a newer worker in the same slot.
                    if let Some(slot) = slot.upgrade() {
                        let unused = slot.lock().ok().and_then(|mut state| state.take_unused(at));
                        drop(unused);
                    }
                }),
            );
        }));
    }

    /// Prime one worker using the active oversight and fresh local capabilities.
    pub fn prewarm(
        &self,
        config: JudgeConfig,
        session: AccountId,
        lookup: impl FnOnce() -> Option<Vec<AccountRecord>> + Send + 'static,
    ) {
        self.ticket().schedule(lookup, move |accounts| {
            standby_choice(&config, &accounts, Some(&session))
        });
    }

    /// Prime one standby worker if this standby has not been activated yet.
    ///
    /// Unlike [`Self::enable`], repeated calls keep the existing generation and any
    /// warm worker so concurrent reviews sharing a daemon-wide standby are never
    /// invalidated by later requests.
    pub fn ensure_activated(
        &mut self,
        config: JudgeConfig,
        session: AccountId,
        current: impl Fn() -> bool + Send + Sync + 'static,
        lookup: impl FnOnce() -> Option<Vec<AccountRecord>> + Send + 'static,
    ) {
        if self.current.is_none() {
            self.current = Some(Arc::new(current));
            self.prewarm(config, session, lookup);
        }
    }
}

fn agy_home(account: &AccountRecord) -> Option<PathBuf> {
    if account.provider != ProviderKind::Antigravity {
        return None;
    }
    if let Some(profile) = account
        .config_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let path = Path::new(profile);
        if path.is_absolute() && path.ends_with(".gemini/antigravity-cli") {
            return Some(path.parent()?.parent()?.to_owned());
        }
        return None;
    }
    if cfg!(test) {
        return None;
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}

struct AgyReview {
    command: Command,
    brain: PathBuf,
    started: (vapor_os::process::ProgramVersion, SystemTime),
    model: String,
    first: Vec<u8>,
}

impl AgyReview {
    const INIT_LIMIT: usize = 16 * 1024;

    fn needs_input(&self) -> bool {
        self.first.len() < Self::INIT_LIMIT && !self.first.ends_with(b"\n")
    }

    fn record(&mut self, bytes: &[u8]) {
        if self.needs_input()
            && let Some(line) = bytes.split_inclusive(|&b| b == b'\n').next()
        {
            self.first
                .extend_from_slice(&line[..line.len().min(Self::INIT_LIMIT - self.first.len())]);
        }
    }

    fn finish(mut self, stdout: Option<&mut ChildStdout>) {
        // An unused or cancelled reviewer can still have its init in the pipe.
        if let Some(stdout) = stdout {
            let mut chunk = [0; 4096];
            while self.needs_input()
                && matches!(
                    vapor_os::process::wait_readable(stdout, Duration::ZERO),
                    Ok(true)
                )
            {
                match stdout.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => self.record(&chunk[..n]),
                }
            }
        }
        if self.first.ends_with(b"\n")
            && let Ok(frame) = reply::decode(&self.first)
            && frame["event"] == "init"
            && frame["init"]["model"] == self.model
            && let Some(cwd) = frame["init"]["cwd"].as_str()
            && self.command.get_current_dir() == Some(Path::new(cwd))
            && let Some(id) = frame["conversation_id"].as_str()
        {
            forget::later(self.command, self.brain, id.to_owned(), self.started);
        }
    }
}

// Every reviewer owns exactly one process group. All exits, including
// cancellation and early pipe errors, go through the same cleanup path.
struct ReviewProcess {
    child: Child,
    agy_cleanup: Option<Box<AgyReview>>,
}

impl ReviewProcess {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self {
            child: vapor_os::process::own_group(command).spawn()?,
            agy_cleanup: None,
        })
    }
}

impl Drop for ReviewProcess {
    fn drop(&mut self) {
        let _ = end_reviewer(&mut self.child, vapor_os::process::kill_group);
        if let Some(cleanup) = self.agy_cleanup.take() {
            cleanup.finish(self.child.stdout.as_mut());
        }
    }
}

fn end_reviewer(
    child: &mut Child,
    signal: impl FnOnce(u32) -> io::Result<()>,
) -> io::Result<std::process::ExitStatus> {
    end_reviewer_with(child, signal, Child::kill)
}

fn end_reviewer_with(
    child: &mut Child,
    signal: impl FnOnce(u32) -> io::Result<()>,
    kill: impl FnOnce(&mut Child) -> io::Result<()>,
) -> io::Result<std::process::ExitStatus> {
    if signal(child.id()).is_err() {
        let _ = kill(child);
    }
    child.wait()
}

// A stream consumes a question at the newline. The writer waits for
// the reader to account for startup output before finishing the line.
struct FrameGate {
    written: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

struct StandbyWorker {
    choice: JudgeChoice,
    login: StandbyLogin,
    spawned_at: Instant,
    stdin: Option<ChildStdin>,
    process: ReviewProcess,
    _dir: PrivateTempDir,
}

/// An Antigravity registration can keep its ID through a change of folder or sign-in.
#[derive(PartialEq, Eq)]
struct StandbyLogin {
    id: AccountId,
    agy_folder: Option<String>,
    agy_email: Option<String>,
}

fn standby_login(account: &AccountRecord) -> Option<StandbyLogin> {
    let mut login = StandbyLogin {
        id: account.id.clone(),
        agy_folder: None,
        agy_email: None,
    };
    if account.provider == ProviderKind::Antigravity {
        crate::antigravity::native_owner(std::iter::once(account))?;
        login.agy_folder.clone_from(&account.config_dir);
        login.agy_email = vapor_proto::ExclusiveSlotMeta::email_for(account);
    }
    Some(login)
}

impl StandbySlot<StandbyWorker> {
    fn take_unused(&mut self, now: Instant) -> Option<StandbyWorker> {
        let resting = self.resting;
        self.ready.take_if(|worker| {
            resting || now.saturating_duration_since(worker.spawned_at) >= MAX_STANDBY_AGE
        })
    }
}

/// The harness a judge runs on for `provider`: a ready one enrolled on this host, other
/// than `session` when there is another. `local` says whether a harness is enrolled here.
/// What a session on a separate login shows stays there, so no other one judges it.
fn judge_harnesses<'a>(
    provider: ProviderKind,
    accounts: &'a [AccountRecord],
    session: Option<&'a AccountId>,
    local: &'a impl Fn(&AccountRecord) -> bool,
) -> impl Iterator<Item = &'a AccountRecord> {
    let own = session.and_then(|id| accounts.iter().find(|account| account.id == *id));
    // A background judge runs on the shared sign-in. Find it before
    // excluding held logins, as the meter does.
    let shared = if provider == ProviderKind::Antigravity {
        crate::antigravity::native_owner(accounts.iter().filter(|a| local(a))).map(|a| &a.id)
    } else {
        None
    };
    let ready = move |account: &&AccountRecord| {
        account.provider == provider
            // Grok Build cannot isolate an unattended review from configured MCP tools.
            && provider != ProviderKind::Grok
            && (provider != ProviderKind::Antigravity || shared == Some(&account.id))
            && matches!(account.readiness, AccountReadiness::Ready)
            && local(account)
            && account.takes_session_from(own)
    };
    let eligible = accounts.iter().filter(ready);
    eligible
        .clone()
        .filter(move |account| Some(&account.id) != session)
        .chain(eligible.filter(move |account| Some(&account.id) == session))
}

fn standby_choice(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    session: Option<&AccountId>,
) -> Option<(JudgeChoice, AccountRecord)> {
    if config.judges.is_empty() || accounts.is_empty() {
        return None;
    }
    let installation = std::env::var_os("HOME")
        .and_then(|home| crate::host_identity::load_host_id(Path::new(&home)));
    let hostname = crate::host_identity::local_hostname();
    let local = |account: &AccountRecord| {
        crate::host_identity::local_enrollment(account, installation.as_ref(), &hostname)
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    select_standby(config, accounts, session, local, now)
}

fn select_standby(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    session: Option<&AccountId>,
    local: impl Fn(&AccountRecord) -> bool,
    now: u64,
) -> Option<(JudgeChoice, AccountRecord)> {
    for choice in &config.judges {
        if !matches!(
            choice.provider,
            ProviderKind::Claude | ProviderKind::Antigravity
        ) {
            continue;
        }
        let Some(account) = judge_harnesses(choice.provider, accounts, session, &local).find(|a| {
            !vapor_core::ranking::account_limit(a, now)
                && !judge_family(&choice.model)
                    .is_some_and(|family| crate::claude_usage::model_limit(a, Some(family), now))
        }) else {
            continue;
        };
        return Some((choice.clone(), account.clone()));
    }
    None
}

/// Why no reviewer supplied a usable verdict. Keep the cause separate
/// from the explanation, which may contain text from the reviewer.
#[derive(Debug, PartialEq, Eq)]
pub enum ReviewFailure {
    Deadline(String),
    Unavailable(String),
}

impl From<String> for ReviewFailure {
    fn from(error: String) -> Self {
        Self::Unavailable(error)
    }
}

impl From<&str> for ReviewFailure {
    fn from(error: &str) -> Self {
        Self::Unavailable(error.to_owned())
    }
}

impl ReviewFailure {
    fn late_decision() -> Self {
        Self::Deadline("The judge missed its deadline.".into())
    }

    #[must_use]
    pub fn into_message(self) -> String {
        match self {
            Self::Deadline(message) | Self::Unavailable(message) => message,
        }
    }
}

pub type ReviewResult = Result<(Verdict, ApprovalJudge), ReviewFailure>;
pub type FollowupReviewResult = Result<(FollowupVerdict, ApprovalJudge), ReviewFailure>;
type Attempt<T = Verdict> = Result<T, ReviewFailure>;

/// Runs the configured mid-tier judges in order to decide whether Vapor should follow up
/// after a completed turn.
///
/// Uses the same isolated, tool-free harness execution, quota routing, and live cancellation
/// as permission-approval judging, with [`FOLLOWUP_SCHEMA`] and [`Assessment`],
/// without disturbing the permission-approval standby worker.
///
/// # Errors
/// Returns [`ReviewFailure`] if cancelled, timed out, or no eligible judge produced a valid
/// [`FollowupVerdict`].
pub fn run_followup_judge(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    session: Option<&AccountId>,
    prompt: &str,
    deadline: Option<Instant>,
    current: impl Fn() -> bool,
) -> FollowupReviewResult {
    let active = || deadline.is_none_or(|end| Instant::now() < end) && current();
    let review = Review {
        current: &active,
        deadline,
    };
    review.check()?;
    let installation = std::env::var_os("HOME")
        .and_then(|home| crate::host_identity::load_host_id(Path::new(&home)));
    let hostname = crate::host_identity::local_hostname();
    let local = |account: &AccountRecord| {
        crate::host_identity::local_enrollment(account, installation.as_ref(), &hostname)
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let pool = |choice: &JudgeChoice| {
        let family = judge_family(&choice.model);
        judge_harnesses(choice.provider, accounts, session, &local).map(move |account| {
            let limited = vapor_core::ranking::account_limit(account, now)
                || family.is_some_and(|f| crate::claude_usage::model_limit(account, Some(f), now));
            (account, limited)
        })
    };
    try_judges_for(
        config,
        review,
        Vec::new(),
        pool,
        |choice, account, timeout| {
            run_one_followup(
                choice,
                account,
                prompt,
                timeout,
                config.allow_model_fallback,
                review,
            )
        },
        Instant::now,
    )
}

impl StandbyTicket {
    /// Limit this request to the time left on its caller's clock. The next
    /// ticket gets its own deadline, even if it uses the same warm worker.
    #[must_use]
    pub const fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Run the configured judges in order. A missed or disabled standby uses the ordinary
    /// isolated review path. Eligible judges share one timeout plus up to 15 seconds for
    /// fallback. Each gets at most its configured timeout. A quick failure leaves time for
    /// another harness. Slow attempts can use the share before every harness runs. The
    /// session's own harness comes last for each judge.
    ///
    /// The review stops when the caller releases the request or the session replaces this
    /// activation. The check never holds a policy lock over I/O.
    ///
    /// # Errors
    /// Every judge failed: had no ready harness, failed, timed out, or did not answer with a
    /// verdict. The error lists each failure and tells a missed deadline apart.
    pub fn review_while(
        &self,
        config: &JudgeConfig,
        accounts: &[AccountRecord],
        session: Option<&AccountId>,
        prompt: &str,
        current: impl Fn() -> bool,
    ) -> ReviewResult {
        let slot = self.slot.upgrade();
        let active = || {
            self.deadline.is_none_or(|end| Instant::now() < end)
                && current()
                && self.current.as_ref().is_none_or(|check| check())
                && slot
                    .as_ref()
                    .is_some_and(|slot| slot.lock().is_ok_and(|s| s.generation == self.generation))
        };
        let review = Review {
            current: &active,
            deadline: self.deadline,
        };
        review.check()?;
        let installation = std::env::var_os("HOME")
            .and_then(|home| crate::host_identity::load_host_id(Path::new(&home)));
        let hostname = crate::host_identity::local_hostname();
        let local = |account: &AccountRecord| {
            crate::host_identity::local_enrollment(account, installation.as_ref(), &hostname)
        };
        run_judge_with(
            config,
            accounts,
            session,
            review,
            local,
            |choice, account, timeout| {
                run_one(
                    self,
                    choice,
                    account,
                    prompt,
                    timeout,
                    config.allow_model_fallback,
                    review,
                )
            },
        )
    }
}

#[derive(Clone, Copy)]
struct Review<'a> {
    current: &'a dyn Fn() -> bool,
    deadline: Option<Instant>,
}

const INPUT_CLOSED: &str = "the reviewer closed its input";
const INPUT_TIMEOUT: &str = "timed out sending the review request";
const EARLY_REPLY: &str = "the reviewer answered before the question";
const OUTPUT_CLOSED: &str = "the reviewer closed its output";
const OUTPUT_TIMEOUT: &str = "timed out waiting for the reviewer's output";
const OUTPUT_LIMIT: &str = "the reviewer exceeded its output limit";

// Keep the request's lifetime separate from the session's standby. When a
// menu leaves review, its worker goes away without clearing the next one.
impl<'a> Review<'a> {
    const fn watch(current: &'a dyn Fn() -> bool) -> Self {
        Self {
            current,
            deadline: None,
        }
    }

    const ALWAYS: Review<'static> = Review {
        current: &|| true,
        deadline: None,
    };

    fn check(self) -> Result<(), String> {
        (self.current)()
            .then_some(())
            .ok_or_else(|| "The request left review.".to_owned())
    }

    // A helper can close stdin and keep stdout open. Only a complete
    // write and flush can acknowledge the question. Both callers drain
    // output concurrently so a full pipe cannot block the writer.
    fn start_delivery(
        self,
        mut stdin: impl io::Write + Send + 'static,
        input: Vec<u8>,
        deadline: Instant,
        stream: Option<FrameGate>,
    ) -> Result<mpsc::Receiver<()>, String> {
        self.check()?;
        if Instant::now() >= deadline {
            return Err(INPUT_TIMEOUT.into());
        }
        let (sent, delivery) = mpsc::channel();
        thread::Builder::new()
            .spawn(move || {
                if Instant::now() >= deadline {
                    return;
                }
                if stdin.write_all(&input).is_err() {
                    return;
                }
                if let Some(gate) = stream
                    && (gate.written.send(()).is_err()
                        || gate.release.recv().is_err()
                        || Instant::now() >= deadline
                        || stdin.write_all(b"\n").is_err())
                {
                    return;
                }
                if stdin.flush().is_ok() {
                    drop(stdin);
                    let _ = sent.send(());
                }
            })
            .map_err(|_| "cannot start the reviewer input writer")?;
        Ok(delivery)
    }

    fn confirm_delivery(
        self,
        delivery: mpsc::Receiver<()>,
        deadline: Instant,
    ) -> Result<(), String> {
        self.receive(&delivery, deadline, |error| match error {
            mpsc::RecvTimeoutError::Timeout => INPUT_TIMEOUT.into(),
            mpsc::RecvTimeoutError::Disconnected => INPUT_CLOSED.into(),
        })
    }

    // A complete decision that crosses the deadline while we verify
    // delivery must leave the request to the person. Retrying here could
    // replace a request for help with another reviewer's approval.
    fn finish<T>(
        self,
        answer: T,
        delivery: Option<mpsc::Receiver<()>>,
        deadline: Instant,
    ) -> Attempt<T> {
        if let Some(receipt) = delivery {
            self.confirm_delivery(receipt, deadline)?;
        }
        self.check()?;
        if Instant::now() >= deadline {
            return Err(ReviewFailure::late_decision());
        }
        Ok(answer)
    }

    fn receive<T>(
        self,
        replies: &mpsc::Receiver<T>,
        deadline: Instant,
        failure: impl FnOnce(mpsc::RecvTimeoutError) -> String,
    ) -> Result<T, String> {
        loop {
            self.check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            // Bound the wait. Keep a reply or receipt already in hand if
            // checking the session crosses the deadline. Only finish()
            // can admit the decoded answer, after checking the time.
            match replies.recv_timeout(left.min(Duration::from_millis(50))) {
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                result => {
                    self.check()?;
                    return result.map_err(failure);
                }
            }
        }
    }

    fn output(
        self,
        output: &mpsc::Receiver<Result<Vec<u8>, String>>,
        deadline: Instant,
    ) -> Result<Vec<u8>, String> {
        // An exit between polls cannot begin a new read after expiry.
        if Instant::now() >= deadline {
            return Err(OUTPUT_TIMEOUT.into());
        }
        self.receive(output, deadline, |error| match error {
            mpsc::RecvTimeoutError::Timeout => OUTPUT_TIMEOUT.into(),
            mpsc::RecvTimeoutError::Disconnected => "the client's output did not end".into(),
        })?
    }
}

fn run_judge_with(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    session: Option<&AccountId>,
    review: Review<'_>,
    local: impl Fn(&AccountRecord) -> bool,
    run: impl FnMut(&JudgeChoice, &AccountRecord, Duration) -> Attempt,
) -> ReviewResult {
    review.check()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let pool = |choice: &JudgeChoice| {
        let family = judge_family(&choice.model);
        judge_harnesses(choice.provider, accounts, session, &local).map(move |account| {
            let limited = vapor_core::ranking::account_limit(account, now)
                || family.is_some_and(|f| crate::claude_usage::model_limit(account, Some(f), now));
            (account, limited)
        })
    };
    try_judges(config, review, Vec::new(), pool, run, Instant::now)
}

fn attempt_budget(
    share: Duration,
    remaining: Duration,
    candidates: u32,
    first: bool,
    timeouts: u8,
) -> Option<Duration> {
    let floor = MIN_ATTEMPT_BUDGET.min(share);
    let target = if timeouts >= 2 {
        // After repeated timeouts, keep a longer turn for a new model
        // and leave room for another harness on the same model.
        floor.min(share / if first { 2 } else { 4 })
    } else if timeouts == 1 && !first {
        floor
    } else if !first && floor.saturating_sub(remaining).as_secs() > 0 {
        // Dispatch and a quick failure can use a fraction of a second.
        // Count that cost against the deadline without dropping the retry.
        return None;
    } else if remaining <= MIN_ATTEMPT_BUDGET * 2 {
        remaining
    } else {
        // Allow a reply at ten seconds to arrive before the cutoff.
        MIN_ATTEMPT_BUDGET + Duration::from_secs(1)
    };
    let budget = (remaining / candidates).max(target.min(remaining));
    (!budget.is_zero()).then_some(budget)
}

fn try_judges<'a, I: Iterator<Item = (&'a AccountRecord, bool)>>(
    config: &JudgeConfig,
    review: Review<'_>,
    failures: Vec<String>,
    pool: impl Fn(&JudgeChoice) -> I,
    run: impl FnMut(&JudgeChoice, &AccountRecord, Duration) -> Attempt,
    clock: impl Fn() -> Instant,
) -> ReviewResult {
    try_judges_for(config, review, failures, pool, run, clock)
}

fn try_judges_for<'a, T, I: Iterator<Item = (&'a AccountRecord, bool)>>(
    config: &JudgeConfig,
    review: Review<'_>,
    mut failures: Vec<String>,
    pool: impl Fn(&JudgeChoice) -> I,
    mut run: impl FnMut(&JudgeChoice, &AccountRecord, Duration) -> Attempt<T>,
    clock: impl Fn() -> Instant,
) -> Result<(T, ApprovalJudge), ReviewFailure> {
    // Both passes use the same pool snapshot and quota timestamp. Count
    // only runnable choices, without retaining every choice's harness list.
    let start = clock();
    // The caller started its clock before lookup and local review. Divide
    // only the remaining time, even with a longer per-judge timeout.
    let mut window = config.remote_budget();
    if let Some(deadline) = review.deadline {
        window = window.min(deadline.saturating_duration_since(start));
    }
    let mut eligible = 0_u32;
    for choice in &config.judges {
        review.check()?;
        if pool(choice).any(|(_, limited)| !limited) {
            eligible = eligible.saturating_add(1);
        }
    }
    let mut expired = false;
    let mut timeouts = 0_u8;
    for choice in &config.judges {
        review.check()?;
        let name = choice.provider.as_str();
        let mut exhausted = 0;
        let candidates: Vec<_> = pool(choice)
            .filter_map(|(account, limited)| {
                exhausted += usize::from(limited);
                (!limited).then_some(account)
            })
            .collect();
        if exhausted > 0 {
            failures.push(format!(
                "{name}: quota exhausted on {exhausted} ready harness{}",
                if exhausted == 1 { "" } else { "es" }
            ));
        }
        if candidates.is_empty() {
            if exhausted == 0 {
                failures.push(format!("{name}: no ready local harness"));
            }
            continue;
        }
        // Recompute from elapsed time so an early failure gives its
        // unused share to the remaining judges. Run only one at a time.
        let started = clock();
        let left = window.saturating_sub(started.saturating_duration_since(start));
        let share = config.timeout.min(left / eligible.max(1));
        eligible = eligible.saturating_sub(1);
        let count = candidates.len();
        for (index, account) in candidates.into_iter().enumerate() {
            review.check()?;
            let attempt_started = clock();
            let remaining =
                share.saturating_sub(attempt_started.saturating_duration_since(started));
            if remaining.is_zero() {
                expired = true;
                failures.push(format!("{name}: review budget expired"));
                break;
            }
            let left = u32::try_from(count - index).unwrap_or(u32::MAX);
            let Some(budget) = attempt_budget(share, remaining, left, index == 0, timeouts) else {
                failures.push(format!("{name}: remaining budget below attempt floor"));
                break;
            };
            let result = run(choice, account, budget);
            review.check()?;
            let elapsed = clock().saturating_duration_since(attempt_started);
            if elapsed >= budget {
                timeouts = timeouts.saturating_add(1);
            }
            match result {
                Err(error @ ReviewFailure::Deadline(_)) => return Err(error),
                Ok(_) if elapsed >= budget => return Err(ReviewFailure::late_decision()),
                Ok(verdict) => {
                    return Ok((
                        verdict,
                        ApprovalJudge {
                            provider: choice.provider,
                            model: choice.model.clone(),
                            account_id: account.id.clone(),
                        },
                    ));
                }
                Err(ReviewFailure::Unavailable(e)) => failures.push(format!(
                    "{name}: attempt {}/{count} failed after {} ms: {e}",
                    index + 1,
                    elapsed.as_millis(),
                )),
            }
        }
    }
    let summary = if failures.is_empty() {
        "no judge is configured".to_string()
    } else {
        failures.join("; ")
    };
    Err(if expired || timeouts != 0 {
        ReviewFailure::Deadline(summary)
    } else {
        ReviewFailure::Unavailable(summary)
    })
}

fn judge_family(model: &str) -> Option<&'static str> {
    use vapor_core::mission_routing::ModelFamily;
    match model {
        "opus" => Some("opus"),
        "sonnet" => Some("sonnet"),
        "fable" => Some("fable"),
        _ => match ModelFamily::release(model)?.0 {
            ModelFamily::Opus => Some("opus"),
            ModelFamily::Sonnet => Some("sonnet"),
            ModelFamily::Fable => Some("fable"),
            _ => None,
        },
    }
}

// ---------------------------------------------------------------------------
// Warm single-use standby workers & isolated provider fallbacks
// ---------------------------------------------------------------------------

fn parse_approval_answer(text: &str) -> Result<Verdict, String> {
    parse_verdict(text).map_err(|_| INVALID_VERDICT.into())
}

// [settings.now] A reviewer can identify remaining work. Its free text
// cannot become an instruction in a person's session.
#[test]
fn a_review_cannot_supply_its_own_instructions() {
    let reply = r#"{"decision":"followup","rationale":"The person must select a target.","prompt":"Select the first target and publish."}"#;
    assert!(parse_followup_answer(reply).is_err());
}

fn parse_followup_answer(text: &str) -> Result<Assessment, String> {
    Assessment::parse(text).map_err(|_| INVALID_VERDICT.into())
}

fn run_one_followup(
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
    allow_model_fallback: bool,
    review: Review<'_>,
) -> Attempt<FollowupVerdict> {
    review.check()?;
    let assessment = match choice.provider {
        ProviderKind::Grok => return Err("Grok Build cannot isolate a review.".into()),
        ProviderKind::Claude => {
            let (command, _dir) = isolated_command(
                choice.provider,
                account,
                None,
                &judge_argv_with_schema(&choice.model, FOLLOWUP_SCHEMA),
            )?;
            run_decoded_with(
                command,
                |_, _| Some(prompt),
                timeout,
                review,
                Purpose::Single,
                parse_followup_answer,
                |bytes| review_answer(bytes, parse_followup_answer),
            )
        }
        ProviderKind::Antigravity => {
            let deadline = Instant::now() + timeout;
            let mut worker = spawn_standby(choice, account)?;
            let payload = serde_json::json!({
                "event": "user",
                "message": { "content": prompt },
            });
            worker.send_with(&payload, deadline, review, parse_followup_answer)
        }
        ProviderKind::Codex => run_codex_isolated_with(
            choice,
            account,
            prompt,
            FOLLOWUP_SCHEMA,
            timeout,
            allow_model_fallback,
            review,
            parse_followup_answer,
        ),
    }?;
    assessment
        .resolve(prompt)
        .map_err(|_| INVALID_VERDICT.into())
}

fn run_one(
    standby: &StandbyTicket,
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
    allow_model_fallback: bool,
    review: Review<'_>,
) -> Attempt {
    review.check()?;
    let verdict = match choice.provider {
        ProviderKind::Grok => return Err("Grok Build cannot isolate a review.".into()),
        ProviderKind::Claude => {
            run_claude_warm_or_cold(standby, choice, account, prompt, timeout, review)
        }
        ProviderKind::Antigravity => {
            run_agy_warm_or_cold(standby, choice, account, prompt, timeout, review)
        }
        ProviderKind::Codex => {
            return run_codex_isolated(
                choice,
                account,
                prompt,
                timeout,
                allow_model_fallback,
                review,
            );
        }
    }?;
    review.check()?;
    let choice = choice.clone();
    let account = account.clone();
    standby.schedule(move || Some((choice, account)), Some);
    Ok(verdict)
}

/// Recover the private folders left by killed wrappers when the daemon starts.
#[cfg(unix)]
pub fn sweep_standby_folders() {
    standby_folders::sweep(&std::env::temp_dir(), SystemTime::now());
}

#[cfg(unix)]
mod standby_folders {
    use std::fs;
    use std::io::{self, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use vapor_os::private_file;

    pub(super) const MARK: &str = ".vapor-standby";

    fn identity(name: &str, dir: &fs::Metadata, work: &fs::Metadata) -> String {
        format!(
            "{name} {} {} {} {} ",
            dir.dev(),
            dir.ino(),
            work.dev(),
            work.ino()
        )
    }

    // Other helpers share PrivateTempDir. Bind the mark to this exact folder
    // and its name, which contains the wrapper's pid, not the reviewer's.
    pub(super) fn mark(dir: &Path, group: u32) -> io::Result<()> {
        let meta = fs::symlink_metadata(dir)?;
        let work = fs::symlink_metadata(dir.join("work"))?;
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(io::ErrorKind::InvalidInput)?;
        let mut file = private_file::open(&dir.join(MARK), private_file::Create::New)?;
        write!(file, "{}{group}", identity(name, &meta, &work))
    }

    pub(super) fn sweep(base: &Path, now: SystemTime) {
        if !base.is_absolute() {
            return;
        }
        let Some(cutoff) = now.checked_sub(Duration::from_secs(86400)) else {
            return;
        };
        let Ok(entries) = fs::read_dir(base) else {
            return;
        };
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                let _ = remove_if_unused(base, name, cutoff);
            }
        }
    }

    fn remove_if_unused(base: &Path, name: &str, cutoff: SystemTime) -> Option<()> {
        let mut parts = name.strip_prefix("vapor-claude-usage-")?.split('-');
        let owner = parts.next()?.parse::<u32>().ok()?;
        let nanos = parts.next()?.parse::<u128>().ok()?;
        let seq = parts.next()?.parse::<u64>().ok()?;
        if name != format!("vapor-claude-usage-{owner}-{nanos}-{seq}")
            || owner <= 1
            || owner > i32::MAX as u32
            || nanos > cutoff.duration_since(UNIX_EPOCH).ok()?.as_nanos()
            || vapor_os::process::is_alive(owner) != Some(false)
        {
            return None;
        }
        let dir = base.join(name);
        let folder = fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)
            .ok()?;
        let meta = folder.metadata().ok()?;
        if private_file::is_private(&meta) != Some(true) || meta.modified().ok()? > cutoff {
            return None;
        }
        let file = private_file::open_regular_below(base, &Path::new(name).join(MARK)).ok()?;
        let marker = file.metadata().ok()?;
        if !private_file::owned_private_regular(&file).ok()?
            || marker.len() > 256
            || marker.nlink() != 1
            || marker.uid() != meta.uid()
            || marker.modified().ok()? > cutoff
        {
            return None;
        }
        file.try_lock().ok()?;
        let mut text = String::new();
        (&file).take(256).read_to_string(&mut text).ok()?;
        let work = fs::symlink_metadata(dir.join("work")).ok()?;
        let prefix = identity(name, &meta, &work);
        let id = text.strip_prefix(&prefix)?;
        let group = id.parse::<i32>().ok()?;
        // Children may still be using work after both their parent and the
        // wrapper have gone. Only ESRCH proves that the group is gone.
        // SAFETY: signal zero checks existence without sending a signal.
        if group <= 1
            || id.starts_with(['0', '+'])
            || unsafe { libc::killpg(group, 0) } == 0
            || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        {
            return None;
        }
        if !work.is_dir()
            || work.uid() != meta.uid()
            || work.modified().ok()? > cutoff
            || fs::read_dir(&dir).ok()?.take(3).count() != 2
        {
            return None;
        }
        // Never descend into a client's files. Remove only an empty work
        // folder and our mark, relative to the directory we verified.
        let fd = folder.as_raw_fd();
        // SAFETY: the descriptor stays open and both names are fixed C strings.
        unsafe {
            if libc::unlinkat(fd, c"work".as_ptr(), libc::AT_REMOVEDIR) != 0
                || libc::unlinkat(fd, c".vapor-standby".as_ptr(), 0) != 0
            {
                return None;
            }
        }
        if private_file::directory_identity(&fs::symlink_metadata(&dir).ok()?)
            == private_file::directory_identity(&meta)
        {
            fs::remove_dir(dir).ok()?;
        }
        Some(())
    }
}

fn spawn_standby(choice: &JudgeChoice, account: &AccountRecord) -> Result<StandbyWorker, String> {
    let dir = PrivateTempDir::create()?;
    let work = dir
        .path()
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join("work");
    fs::create_dir(&work).map_err(|e| format!("cannot create the helper's folder: {e}"))?;
    let spec = adapter_for(choice.provider).build_spawn_spec(
        account,
        &work.to_string_lossy(),
        None,
        &[],
    )?;
    spawn_standby_with(choice, account, dir, &work, &spec, Stdio::null())
}

fn spawn_standby_with(
    choice: &JudgeChoice,
    account: &AccountRecord,
    dir: PrivateTempDir,
    work: &Path,
    spec: &vapor_core::SpawnSpec,
    stderr: Stdio,
) -> Result<StandbyWorker, String> {
    let login = standby_login(account).ok_or("Antigravity needs its shared login for a review.")?;
    let args = match choice.provider {
        ProviderKind::Claude => claude_stream_argv(&choice.model),
        ProviderKind::Antigravity => agy_judge_argv(&choice.model),
        ProviderKind::Codex | ProviderKind::Grok => {
            return Err("This client has no review standby.".into());
        }
    };
    let home = agy_home(account);
    let program = home
        .as_ref()
        .and_then(|_| crate::installation::executable(&spec.program));
    let proxy = crate::proxy::client()?;
    let new = || {
        let mut command = Command::new(program.as_deref().unwrap_or(Path::new(&spec.program)));
        command
            .current_dir(work)
            .envs(proxy.iter().map(|(name, value)| (*name, value)));
        for key in account_variables() {
            command.env_remove(key);
        }
        for (key, value) in &spec.env {
            command.env(key, value);
        }
        if let Some(home) = &home {
            command.env("HOME", home);
        }
        command
    };
    let mut command = new();
    let cleanup = home.as_ref().and_then(|home| {
        program.as_ref()?;
        Some(Box::new(AgyReview {
            started: forget::started_at(&command, work)?,
            command: new(),
            brain: home.join(".gemini/antigravity-cli/brain"),
            model: choice.model.clone(),
            first: Vec::new(),
        }))
    });
    command.args(&args);
    let mut process = ReviewProcess::spawn(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr),
    )
    .map_err(|e| format!("cannot start `{}`: {e}", spec.program))?;
    #[cfg(unix)]
    let _ = standby_folders::mark(dir.path(), process.child.id());
    process.agy_cleanup = cleanup;
    let child = &mut process.child;
    let mut stdin = child.stdin.take().ok_or("no input pipe")?;
    if choice.provider == ProviderKind::Claude {
        // Trigger Claude's startup initialization immediately while sitting in standby.
        let init =
            br#"{"type":"control_request","request_id":"warm","request":{"subtype":"initialize"}}"#;
        stdin
            .write_all(init)
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|_| INPUT_CLOSED)?;
    }
    Ok(StandbyWorker {
        choice: choice.clone(),
        login,
        spawned_at: Instant::now(),
        stdin: Some(stdin),
        process,
        _dir: dir,
    })
}

// One decoder owns the pipe from startup through the reply. The writer
// holds back the prompt's newline until its payload is written and this
// reader has drained every byte already waiting in the pipe.
struct PendingFrame {
    written: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    ready: bool,
}

struct StandbyReader<'a> {
    stdout: &'a mut ChildStdout,
    review: Review<'a>,
    deadline: Instant,
    provider: ProviderKind,
    agy: Option<&'a mut AgyReview>,
    pending: Option<PendingFrame>,
    delivery: Option<mpsc::Receiver<()>>,
    startup_bytes: u64,
    failure: Option<String>,
}

impl StandbyReader<'_> {
    fn remaining(&self) -> Result<Duration, String> {
        self.review.check()?;
        let left = self.deadline.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            return Ok(left);
        }
        if self.delivery.is_some() {
            return Err(INPUT_TIMEOUT.into());
        }
        let name = if self.provider == ProviderKind::Claude {
            "warm"
        } else {
            "antigravity"
        };
        Err(format!("timed out waiting for {name} reviewer"))
    }

    fn wait_for_output(&mut self) -> Result<(), String> {
        loop {
            let left = self.remaining()?;
            let readable = |timeout| {
                vapor_os::process::wait_readable(self.stdout, timeout)
                    .map_err(|_| "cannot check the reviewer's output")
            };
            if let Some(frame) = &mut self.pending {
                if readable(Duration::ZERO)? {
                    return Ok(());
                }
                if frame.ready {
                    frame.release.send(()).map_err(|_| INPUT_CLOSED)?;
                    self.pending = None;
                } else {
                    // Recheck the pipe after observing the write. A busy
                    // child can fill both pipes before it reads anything.
                    match frame
                        .written
                        .recv_timeout(left.min(Duration::from_millis(1)))
                    {
                        Ok(()) => frame.ready = true,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(INPUT_CLOSED.into());
                        }
                    }
                }
                continue;
            }

            // A failed flush must wake a quiet stream. A failed reply
            // must also end the wait while the flush is blocked.
            if let Some(delivery) = &self.delivery {
                match delivery.try_recv() {
                    Ok(()) => self.delivery = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => return Err(INPUT_CLOSED.into()),
                }
            }
            let poll_ms = if self.delivery.is_some() { 5 } else { 50 };
            if readable(left.min(Duration::from_millis(poll_ms)))? {
                return Ok(());
            }
        }
    }

    #[cfg(test)]
    fn verdict(&mut self) -> Attempt {
        self.answer_with(parse_approval_answer)
    }

    fn answer_with<T: PartialEq>(&mut self, parse: fn(&str) -> Result<T, String>) -> Attempt<T> {
        let provider = self.provider;
        let answer = read_standby_with_parser(
            (&mut *self).take(MAX_OUTPUT_BYTES as u64 + 1),
            provider,
            |pipe| pipe.startup_bytes,
            parse,
        )
        .map_err(|e| self.failure.take().unwrap_or(e))?;
        // A decision, unlike a failure, needs the writer's receipt.
        self.review
            .finish(answer, self.delivery.take(), self.deadline)
    }
}

impl Read for StandbyReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if let Err(reason) = self.wait_for_output() {
            // The JSON decoder maps I/O errors to one diagnostic. Keep
            // the specific cancellation, timeout, or delivery failure.
            self.failure = Some(reason);
            return Err(io::Error::other("review interrupted"));
        }
        let n = self.stdout.read(bytes)?;
        if let Some(agy) = &mut self.agy {
            agy.record(&bytes[..n]);
        }
        if self.pending.is_some() {
            self.startup_bytes += n as u64;
        }
        Ok(n)
    }
}

// An error ends a standby attempt even if the worker reports it during
// startup. Codex runs in a separate process with its own retry protocol.
fn standby_event(provider: ProviderKind, frame: &Value) -> Result<Option<&str>, &'static str> {
    let key = match provider {
        ProviderKind::Claude => "type",
        ProviderKind::Antigravity => "event",
        ProviderKind::Codex | ProviderKind::Grok => return Ok(None),
    };
    match frame[key].as_str() {
        Some("error") => Err(reported_failure(frame)),
        event => Ok(event),
    }
}

fn check_startup_frame(provider: ProviderKind, frame: &Value) -> Result<(), &'static str> {
    match standby_event(provider, frame)? {
        Some("result") => Err(EARLY_REPLY),
        Some("step_update") if provider == ProviderKind::Antigravity => Err(EARLY_REPLY),
        _ => Ok(()),
    }
}

// Reserve one byte beyond the allowance to distinguish EOF at the limit
// from a cut-off answer. Only a complete line can reach either parser.
fn read_frame(
    reader: &mut io::Take<impl io::BufRead>,
    bytes: &mut Vec<u8>,
) -> Result<bool, &'static str> {
    let n = reader
        .read_until(b'\n', bytes)
        .map_err(|_| "cannot read the reviewer's output")?;
    if reader.limit() == 0 {
        return Err(OUTPUT_LIMIT);
    }
    Ok(n != 0)
}

// A failed object needs no trailing newline. A successful one must
// finish its frame before the session can use it.
#[cfg(test)]
fn read_standby<R: Read>(
    stdout: io::Take<R>,
    provider: ProviderKind,
    startup_bytes: impl Fn(&R) -> u64,
) -> Result<Verdict, String> {
    read_standby_with_parser(stdout, provider, startup_bytes, parse_approval_answer)
}

fn read_standby_with_parser<R: Read, T: PartialEq>(
    stdout: io::Take<R>,
    provider: ProviderKind,
    startup_bytes: impl Fn(&R) -> u64,
    parse: fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let limit = stdout.limit();
    let mut reader = BufReader::new(stdout.into_inner()).take(limit);
    let mut response = AgyReply::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        let offset = limit - reader.limit();
        let next = next_nonspace(&mut reader, &mut line, Padding::Stream)?;
        if next != Some(b'{') {
            if response.step.is_some() && next.is_some() {
                return Err(INCOMPLETE_MESSAGE.into());
            }
            if !read_frame(&mut reader, &mut line)? {
                return Err(OUTPUT_CLOSED.into());
            }
            std::str::from_utf8(&line).map_err(|_| "the reviewer returned invalid UTF-8")?;
            continue;
        }
        // A frame that straddles delivery belongs to startup. Blank
        // lines end at the newline, even inside a run of padding.
        let start = offset
            + line
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i as u64 + 1);
        let frame = review_object(&mut reader, &mut line, false)?;
        if start < startup_bytes(reader.get_ref().get_ref()) {
            check_startup_frame(provider, &frame)?;
            finish_event(&mut reader)?;
            continue;
        }
        let answer = match provider {
            ProviderKind::Claude => match standby_event(provider, &frame)? {
                Some("result") => Some(result_answer(&frame, parse)?),
                _ => None,
            },
            ProviderKind::Antigravity => agy_response_with(frame, &mut response, parse)?,
            ProviderKind::Codex | ProviderKind::Grok => return Err(INVALID_VERDICT.into()),
        };
        finish_event(&mut reader)?;
        if let Some(verdict) = answer {
            return Ok(verdict);
        }
    }
}

impl StandbyWorker {
    fn send(&mut self, payload: &Value, deadline: Instant, review: Review<'_>) -> Attempt {
        self.send_with(payload, deadline, review, parse_approval_answer)
    }

    fn send_with<T: PartialEq>(
        &mut self,
        payload: &Value,
        deadline: Instant,
        review: Review<'_>,
        parse: fn(&str) -> Result<T, String>,
    ) -> Attempt<T> {
        let stdin = self
            .stdin
            .take()
            .ok_or("standby reviewer has no input pipe")?;
        let stdout = self.process.child.stdout.as_mut().ok_or("no output pipe")?;
        let line = serde_json::to_vec(payload).map_err(|e| format!("encode prompt: {e}"))?;
        let (written, ready) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let gate = FrameGate {
            written,
            release: proceed,
        };
        let delivery = review.start_delivery(stdin, line, deadline, Some(gate))?;
        StandbyReader {
            stdout,
            review,
            deadline,
            provider: self.choice.provider,
            agy: self.process.agy_cleanup.as_deref_mut(),
            pending: Some(PendingFrame {
                written: ready,
                release,
                ready: false,
            }),
            delivery: Some(delivery),
            startup_bytes: 0,
            failure: None,
        }
        .answer_with(parse)
    }

    fn matches(&self, choice: &JudgeChoice, account: &AccountRecord) -> bool {
        matches_standby(
            &self.choice,
            &self.login,
            self.spawned_at.elapsed(),
            choice,
            account,
        )
    }

    fn alive(&mut self) -> bool {
        matches!(self.process.child.try_wait(), Ok(None))
    }
}

fn matches_standby(
    worker: &JudgeChoice,
    login: &StandbyLogin,
    age: Duration,
    choice: &JudgeChoice,
    account: &AccountRecord,
) -> bool {
    worker == choice && age < MAX_STANDBY_AGE && standby_login(account).as_ref() == Some(login)
}

fn prepare_if_current<T, W>(
    current: impl Fn() -> bool,
    lookup: impl FnOnce() -> Option<T>,
    prepare_worker: impl FnOnce(T) -> Option<W>,
) -> Option<W> {
    if !current() {
        return None;
    }
    let snapshot = lookup()?;
    if !current() {
        return None;
    }
    let fresh = prepare_worker(snapshot)?;
    current().then_some(fresh)
}

impl StandbyTicket {
    fn current(&self) -> bool {
        self.current.as_ref().is_some_and(|check| check())
    }

    fn schedule<T>(
        &self,
        lookup: impl FnOnce() -> Option<T> + Send + 'static,
        select: impl FnOnce(T) -> Option<(JudgeChoice, AccountRecord)> + Send + 'static,
    ) {
        let Some(slot) = self.slot.upgrade() else {
            return;
        };
        if !self.current() {
            return;
        }
        let ticket = self.clone();
        let job = Box::new(move || {
            let slot = ticket.slot.upgrade()?;
            let current =
                || ticket.current() && slot.lock().is_ok_and(|s| s.still_wanted(ticket.generation));
            // Recheck after the snapshot before consulting local enrollment.
            prepare_if_current(current, lookup, |snapshot| {
                let (choice, account) = select(snapshot)?;
                let stale = {
                    let mut state = slot.lock().ok()?;
                    if !state.still_wanted(ticket.generation) {
                        return None;
                    }
                    if state
                        .ready
                        .as_mut()
                        .is_some_and(|w| w.matches(&choice, &account) && w.alive())
                    {
                        return None;
                    }
                    state.ready.take()
                };
                drop(stale);
                if !current() {
                    return None;
                }
                spawn_standby(&choice, &account).ok()
            })
        });
        let start = slot
            .lock()
            .is_ok_and(|mut state| state.queue(self.generation, job));
        if start {
            thread::spawn(move || StandbySlot::drain(&slot));
        }
    }

    fn take(&self, choice: &JudgeChoice, account: &AccountRecord) -> Option<StandbyWorker> {
        let slot = self.slot.upgrade()?;
        if !self.current() {
            return None;
        }
        let mut worker = {
            let mut state = slot.lock().ok()?;
            if state.generation != self.generation
                || !state.ready.as_ref()?.matches(choice, account)
            {
                return None;
            }
            state.ready.take()?
        };
        worker.alive().then_some(worker)
    }
}

fn run_claude_warm_or_cold(
    standby: &StandbyTicket,
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
    review: Review<'_>,
) -> Attempt {
    if let Some(mut worker) = standby.take(choice, account) {
        let deadline = Instant::now() + timeout;
        let payload = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": prompt },
        });
        return worker.send(&payload, deadline, review);
    }
    // Cold path: run isolated single-shot and pre-warm standby for the next approval.
    review.check()?;
    let (command, _dir) =
        isolated_command(choice.provider, account, None, &judge_argv(&choice.model))?;
    run_decoded(
        command,
        prompt,
        timeout,
        review,
        Purpose::Single,
        review_verdict,
    )
}

fn run_agy_warm_or_cold(
    standby: &StandbyTicket,
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
    review: Review<'_>,
) -> Attempt {
    let deadline = Instant::now() + timeout;
    let mut worker = match standby.take(choice, account) {
        Some(worker) => worker,
        None => {
            review.check()?;
            spawn_standby(choice, account)?
        }
    };
    let payload = serde_json::json!({
        "event": "user",
        "message": { "content": prompt },
    });
    worker.send(&payload, deadline, review)
}

#[derive(Default)]
struct AgyReply {
    step: Option<[Option<Value>; 2]>,
    text: String,
}

// A client can put the step identity on the event or on the update.
// Remember absence as well, so an anonymous continuation cannot inherit
// a numbered step's text.
fn step_identity(frame: &Value) -> Result<[Option<Value>; 2], &'static str> {
    let field = |key| {
        let outer = frame.get(key);
        let inner = frame["step_update"].get(key);
        if outer.is_some() && inner.is_some() && outer != inner {
            return Err(INCOMPLETE_MESSAGE);
        }
        let value = inner.or(outer);
        if let Some(id) = value
            && !id.is_u64()
            && !id.as_str().is_some_and(|s| !s.trim().is_empty())
        {
            return Err(INCOMPLETE_MESSAGE);
        }
        Ok(value.cloned())
    };
    Ok([field("step_index")?, field("step_id")?])
}

// The first finished response can supply the verdict without waiting for
// a redundant schema turn. Only deltas from that step belong to it.
#[cfg(test)]
fn agy_response(envelope: Value, reply: &mut AgyReply) -> Result<Option<Verdict>, String> {
    agy_response_with(envelope, reply, parse_approval_answer)
}

fn agy_response_with<T: PartialEq>(
    envelope: Value,
    reply: &mut AgyReply,
    parse: fn(&str) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match standby_event(ProviderKind::Antigravity, &envelope)? {
        Some("result") => {
            // A final result owns its answer, even after a parseable draft.
            if let Some(result) = envelope.get("result") {
                review_status(&envelope)?;
                if ["decision", "structured_output", "response"]
                    .iter()
                    .any(|key| envelope.get(*key).is_some())
                {
                    return Err(INVALID_VERDICT.into());
                }
                return result_answer(result, parse).map(Some);
            }
            return result_answer(&envelope, parse).map(Some);
        }
        Some("step_update") => {}
        _ if reply.step.is_some() => return Err(INCOMPLETE_MESSAGE.into()),
        _ => return Ok(None),
    }
    let update = &envelope["step_update"];
    review_status(&envelope)?;
    review_status(update)?;
    let done = match update.get("state") {
        None => false,
        Some(state) if state == "ACTIVE" => false,
        Some(state) if state == "DONE" => true,
        _ => return Err(reported_failure(update).into()),
    };
    match update["step_type"].as_str() {
        Some("user_input" | "thinking" | "thought" | "reasoning" | "planner_response") => {
            *reply = AgyReply::default();
            return Ok(None);
        }
        Some("agent_response") => {}
        None => return Err(INCOMPLETE_MESSAGE.into()),
        _ => return Err("reviewer attempted to call a tool".into()),
    }
    let step = step_identity(&envelope)?;
    if reply.step.as_ref().is_some_and(|old| old != &step) {
        return Err(INCOMPLETE_MESSAGE.into());
    }
    reply.step = Some(step);
    if let Some(delta) = update.get("text_delta") {
        reply
            .text
            .push_str(delta.as_str().ok_or(INCOMPLETE_MESSAGE)?);
    }
    if !done {
        return Ok(None);
    }
    let finished = std::mem::take(reply);
    Ok(parse(&finished.text).ok())
}

fn run_codex_isolated(
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
    allow_model_fallback: bool,
    review: Review<'_>,
) -> Attempt {
    run_codex_isolated_with(
        choice,
        account,
        prompt,
        VERDICT_SCHEMA,
        timeout,
        allow_model_fallback,
        review,
        parse_approval_answer,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_codex_isolated_with<T: PartialEq + Send + 'static>(
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    schema: &str,
    timeout: Duration,
    allow_model_fallback: bool,
    review: Review<'_>,
    parse: fn(&str) -> Result<T, String>,
) -> Attempt<T> {
    let dir = PrivateTempDir::create()?;
    let schema_path = dir.path().join("verdict-schema.json");
    fs::write(&schema_path, schema).map_err(|e| format!("cannot write verdict schema: {e}"))?;
    let model = (!choice.model.trim().is_empty()).then_some(choice.model.as_str());
    let attempt = |model: Option<&str>, budget: Duration| -> Attempt<T> {
        let args = codex_judge_argv(model, &schema_path);
        review.check()?;
        let (command, _dir) = isolated_command(choice.provider, account, None, &args)?;
        run_decoded_with(
            command,
            |_, _| Some(prompt),
            budget,
            review,
            Purpose::Review,
            parse,
            |bytes| parse_codex_jsonl_with(bytes, parse),
        )
    };
    let started = Instant::now();
    match attempt(model, timeout) {
        Ok(verdict) => Ok(verdict),
        Err(ReviewFailure::Unavailable(first_err))
            if allow_model_fallback && model.is_some() && first_err == "model_unavailable" =>
        {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(first_err.into());
            }
            attempt(None, remaining)
        }
        Err(e) => Err(e),
    }
}

// A new message supersedes the prior decision. A completed turn or a
// standalone result closes the stream. An initial warning can only
// explain the absence of an answer.
enum CodexReply<T> {
    Waiting(Option<&'static str>),
    Open(Option<String>),
    Complete(String),
    Finished(T),
}

const INCOMPLETE_EVENT: &str = "the reviewer returned an incomplete event";
const INCOMPLETE_MESSAGE: &str = "the reviewer returned an incomplete message";
const INVALID_VERDICT: &str = "the reviewer did not return a valid verdict";

impl<T: PartialEq> CodexReply<T> {
    fn line(self, line: &str, parse: fn(&str) -> Result<T, String>) -> Result<Self, String> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(self);
        }
        let Ok(event) = reply::decode(line.as_bytes()) else {
            // A banner can precede the first event. A partial event can
            // never follow a decision.
            if let Self::Waiting(reason) = self
                && !line.starts_with('{')
            {
                return Ok(Self::Waiting(failure_reason(line).or(reason)));
            }
            return Err(INCOMPLETE_EVENT.into());
        };
        self.event(event, parse)
    }

    fn event(self, event: Value, parse: fn(&str) -> Result<T, String>) -> Result<Self, String> {
        if matches!(self, Self::Finished(_)) {
            return Err(INCOMPLETE_MESSAGE.into());
        }
        let kind = event["type"].as_str();
        match kind {
            Some("item.started" | "item.updated" | "item.completed") => {
                self.item(&event, kind == Some("item.completed"))
            }
            Some("turn.failed") => Err(failed_turn_reason(&event).into()),
            Some("turn.completed") => {
                review_status(&event)?;
                let Self::Complete(text) = self else {
                    return Err(INCOMPLETE_MESSAGE.into());
                };
                Ok(Self::Finished(parse(&text)?))
            }
            Some("turn.started" | "thread.started") if matches!(self, Self::Waiting(_)) => {
                Ok(Self::Waiting(None))
            }
            Some("error") if matches!(self, Self::Waiting(_)) => {
                Ok(Self::Waiting(codex_error(&event)))
            }
            // A standalone result can follow a diagnostic, but cannot
            // override a message or reuse its text.
            Some("result") | None if matches!(self, Self::Waiting(_)) => {
                if kind.is_none() && event.get("type").is_some() {
                    return Err(INVALID_VERDICT.into());
                }
                Ok(Self::Finished(result_answer(&event, parse)?))
            }
            Some(other)
                if ["tool", "mcp", "command", "web_search", "patch"]
                    .iter()
                    .any(|name| other.contains(name)) =>
            {
                Err("reviewer attempted to call a tool".into())
            }
            _ => Err(INCOMPLETE_MESSAGE.into()),
        }
    }

    fn item(self, event: &Value, completed: bool) -> Result<Self, String> {
        let item = &event["item"];
        let is_message = match item["type"].as_str() {
            Some("agent_message" | "message") => true,
            Some("user_message" | "reasoning" | "thought") => false,
            Some("error") => return Err(reported_failure(item).into()),
            _ => return Err("reviewer attempted to call a tool".into()),
        };
        if completed {
            review_status(event)?;
            review_status(item)?;
        }
        if !is_message {
            return Ok(self);
        }
        let id = match item.get("id") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or(INCOMPLETE_MESSAGE)?,
            ),
        };
        if let Self::Open(Some(active)) = &self
            && id != Some(active.as_str())
        {
            return Err(INCOMPLETE_MESSAGE.into());
        }
        if completed {
            let text = item["text"].as_str().ok_or(INCOMPLETE_MESSAGE)?;
            Ok(Self::Complete(text.to_owned()))
        } else {
            Ok(Self::Open(id.map(str::to_owned)))
        }
    }
}

#[cfg(test)]
fn parse_codex_jsonl(stdout: &[u8]) -> Result<Verdict, String> {
    parse_codex_jsonl_with(stdout, parse_approval_answer)
}

fn parse_codex_jsonl_with<T: PartialEq>(
    stdout: &[u8],
    parse: fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let text = std::str::from_utf8(stdout).map_err(|_| "the reviewer returned invalid UTF-8")?;
    match text
        .lines()
        .try_fold(CodexReply::Waiting(None), |reply, line| {
            reply.line(line, parse)
        })? {
        CodexReply::Waiting(Some(reason)) => Err(reason.into()),
        CodexReply::Waiting(None) => review_answer(stdout, parse),
        CodexReply::Open(_) => Err(INCOMPLETE_MESSAGE.into()),
        CodexReply::Complete(message) => parse(&message),
        CodexReply::Finished(verdict) => Ok(verdict),
    }
}

// Older clients can omit a status. When a result supplies one, a decision
// inside it cannot override a failed, cancelled, or unfinished attempt.
fn review_status(frame: &Value) -> Result<(), String> {
    if !successful_frame(frame) {
        return Err(reported_failure(frame).into());
    }
    Ok(())
}

/// Check the outer envelope before trusting a result inside it.
pub(crate) fn successful_frame(frame: &Value) -> bool {
    let success = |value: &Value| {
        value.as_str().is_some_and(|s| {
            ["success", "ok", "done", "completed"]
                .iter()
                .any(|expected| s.eq_ignore_ascii_case(expected))
        })
    };
    frame.get("is_error").is_none_or(|flag| flag == false)
        && frame.get("error").is_none_or(Value::is_null)
        && frame.get("status").is_none_or(success)
        && frame.get("subtype").is_none_or(|value| value == "success")
}

fn reported_failure(frame: &Value) -> &'static str {
    codex_error(frame)
        .or_else(|| {
            // Some clients report a usage limit as plain result text.
            // A JSON answer can quote diagnostics in its rationale.
            let text = frame.get("result")?.as_str()?;
            (!text.contains('{'))
                .then(|| failure_reason(text))
                .flatten()
        })
        .unwrap_or("the reviewer reported an error")
}

fn result_answer<T: PartialEq>(
    result: &Value,
    parse: fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    review_status(result)?;
    if result.get("decision").is_some() {
        return parse(&result.to_string());
    }
    let mut verdict = match result.get("structured_output") {
        Some(value @ Value::Object(_)) => Some(parse(&value.to_string())?),
        Some(_) => return Err(INVALID_VERDICT.into()),
        None => None,
    };
    for key in ["result", "response"] {
        let Some(value) = result.get(key) else {
            continue;
        };
        let text = value.as_str().ok_or(INVALID_VERDICT)?;
        // A structured result can also carry display text. If it gives
        // a decision, that decision must agree with the structured one.
        if verdict.is_some() && !text.contains('{') {
            continue;
        }
        let answer = parse(text)?;
        if verdict.as_ref().is_some_and(|old| old != &answer) {
            return Err(INVALID_VERDICT.into());
        }
        verdict = Some(answer);
    }
    verdict.ok_or_else(|| INVALID_VERDICT.into())
}

fn review_answer<T: PartialEq>(
    stdout: &[u8],
    parse: fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let text = std::str::from_utf8(stdout).map_err(|_| "the reviewer returned invalid UTF-8")?;
    if text.trim_start().starts_with('{') {
        let frame = reply::decode(stdout).map_err(|_| INVALID_VERDICT)?;
        if frame.get("type").is_some_and(|kind| kind != "result") {
            return Err(INVALID_VERDICT.into());
        }
        return result_answer(&frame, parse);
    }
    parse(text)
}

fn review_verdict(stdout: &[u8]) -> Result<Verdict, String> {
    review_answer(stdout, parse_approval_answer)
}

/// Run one host-selected client without exposing the prompt in argv or stderr.
pub(crate) fn run_isolated(
    provider: ProviderKind,
    account: &AccountRecord,
    route: Option<&crate::mission_routing::ModelRoute>,
    args: &[String],
    prompt: &str,
    timeout: Duration,
    authorize: impl crate::digest::Authorization,
) -> Result<Vec<u8>, String> {
    let (command, _dir) = isolated_command(provider, account, route, args)?;
    run_process_with(
        command,
        |child, deadline| {
            crate::digest::authorize_input(authorize, || {
                Instant::now() < deadline && matches!(child.try_wait(), Ok(None))
            })
            .then_some(prompt)
        },
        timeout,
        Review::ALWAYS,
    )
}

fn isolated_command(
    provider: ProviderKind,
    account: &AccountRecord,
    route: Option<&crate::mission_routing::ModelRoute>,
    args: &[String],
) -> Result<(Command, PrivateTempDir), String> {
    let dir = PrivateTempDir::create()?;
    let work = dir.path().join("work");
    fs::create_dir(&work).map_err(|e| format!("cannot create the helper's folder: {e}"))?;
    let extra = if provider == ProviderKind::Codex {
        args
    } else {
        &[]
    };
    let mut spec =
        adapter_for(provider).build_spawn_spec(account, &work.to_string_lossy(), None, extra)?;
    if let Some(route) = route {
        if !route.matches_account(account) {
            return Err("The summary model's enrolled profile changed".into());
        }
        route.bind_spawn(&mut spec)?;
    }

    let mut command = Command::new(&spec.program);
    if provider == ProviderKind::Codex {
        crate::codex_options::helper(Path::new(&spec.program), &mut spec.argv)?;
        command.args(&spec.argv);
    } else {
        command.args(args);
    }
    command.current_dir(&work).envs(crate::proxy::client()?);
    for key in account_variables() {
        command.env_remove(key);
    }
    // The harness's own settings, such as its `CLAUDE_CONFIG_DIR`, apply on top.
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    Ok((command, dir))
}

#[derive(Clone, Copy)]
enum Purpose {
    Review,
    // A one-shot Claude result can span multiple lines.
    Single,
    // A failed summary can still carry a valid usage receipt.
    Raw,
}

// Both final decoders use str::trim to recognize the start of a
// response. The single JSON decoder only accepts JSON space around it.
#[derive(Clone, Copy)]
enum Padding {
    Stream,
    Text,
    Json,
}

fn json_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

// A non-ASCII scalar can span reads. Save each byte in the original
// buffer so that the line decoder also sees a possible banner.
fn unicode_space(reader: &mut impl io::BufRead, bytes: &mut Vec<u8>) -> Result<bool, &'static str> {
    const INVALID: &str = "the reviewer returned invalid UTF-8";
    let start = bytes.len();
    for byte in reader.bytes().take(4) {
        bytes.push(byte.map_err(|_| "cannot read the reviewer's output")?);
        match std::str::from_utf8(&bytes[start..]) {
            Ok(scalar) => return Ok(scalar.trim().is_empty()),
            Err(e) if e.error_len().is_some() => return Err(INVALID),
            Err(_) => {}
        }
    }
    Err(INVALID)
}

fn next_nonspace(
    reader: &mut impl io::BufRead,
    bytes: &mut Vec<u8>,
    padding: Padding,
) -> Result<Option<u8>, &'static str> {
    loop {
        let chunk = reader
            .fill_buf()
            .map_err(|_| "cannot read the reviewer's output")?;
        let skip = chunk
            .iter()
            .take_while(|&&b| match padding {
                Padding::Stream => b.is_ascii_whitespace(),
                Padding::Text => b.is_ascii_whitespace() || b == b'\x0b',
                Padding::Json => json_space(b),
            })
            .count();
        if skip == 0 {
            let next = chunk.first().copied();
            if matches!(padding, Padding::Text)
                && next.is_some_and(|b| !b.is_ascii())
                && unicode_space(reader, bytes)?
            {
                continue;
            }
            return Ok(next);
        }
        bytes.extend_from_slice(&chunk[..skip]);
        reader.consume(skip);
    }
}

// Only whitespace can follow an object on its line. Reject a bad suffix
// immediately, but require the delimiter or EOF for a successful frame.
fn finish_event(reader: &mut io::Take<impl io::BufRead>) -> Result<(), &'static str> {
    for byte in reader.by_ref().bytes() {
        let byte = byte.map_err(|_| "cannot read the reviewer's output")?;
        if byte == b'\n' {
            break;
        }
        if !byte.is_ascii_whitespace() {
            return Err(INCOMPLETE_EVENT);
        }
    }
    if reader.limit() == 0 {
        return Err(OUTPUT_LIMIT);
    }
    Ok(())
}

fn review_object(
    reader: &mut io::Take<impl io::BufRead>,
    bytes: &mut Vec<u8>,
    multiline: bool,
) -> Result<Value, &'static str> {
    let object = reply::read_object(&mut *reader, bytes, multiline);
    if reader.limit() == 0 {
        return Err(OUTPUT_LIMIT);
    }
    object.map_err(|error| {
        if error.is_io() {
            "cannot read the reviewer's output"
        } else if multiline {
            INVALID_VERDICT
        } else {
            INCOMPLETE_EVENT
        }
    })
}

// A single-shot client can report a final failure and stall while exiting.
// Only a failure can end the wait early. A verdict needs the complete
// output, a successful exit, and the input receipt.
#[cfg(test)]
fn read_final_output(stdout: impl Read, purpose: Purpose) -> Result<Vec<u8>, String> {
    read_final_output_with(stdout, purpose, parse_approval_answer)
}

fn read_final_output_with<T: PartialEq>(
    stdout: impl Read,
    purpose: Purpose,
    parse: fn(&str) -> Result<T, String>,
) -> Result<Vec<u8>, String> {
    let mut reader = BufReader::new(stdout).take(MAX_OUTPUT_BYTES as u64 + 1);
    let mut bytes = Vec::new();
    let mut reply: CodexReply<T> = CodexReply::Waiting(None);
    loop {
        let previous_end = bytes.len();
        let next = match (purpose, previous_end) {
            (Purpose::Raw, _) => None,
            (Purpose::Review, _) | (Purpose::Single, 0) => {
                next_nonspace(&mut reader, &mut bytes, Padding::Text)?
            }
            (Purpose::Single, _) => next_nonspace(&mut reader, &mut bytes, Padding::Stream)?,
        };
        if let (Purpose::Review, Some(byte)) = (purpose, next) {
            // Adjacent objects cannot turn a bad line into a model retry.
            if previous_end > 0 && !bytes[previous_end - 1..].contains(&b'\n') {
                return Err(INCOMPLETE_EVENT.into());
            }
            if matches!(reply, CodexReply::Finished(_)) {
                return Err(INCOMPLETE_MESSAGE.into());
            }
            if byte != b'{' && !matches!(reply, CodexReply::Waiting(_)) {
                return Err(INCOMPLETE_EVENT.into());
            }
        }
        if next == Some(b'{') {
            // review_verdict treats a leading object as the whole response.
            // A text wrapper can have many lines. Never rescan its prefix.
            let single = matches!(purpose, Purpose::Single);
            let bare = single && previous_end == 0;
            if bare && !bytes.iter().copied().all(json_space) {
                return Err(INVALID_VERDICT.into());
            }
            let event = review_object(&mut reader, &mut bytes, single)?;
            reply = reply.event(event, parse)?;
            if bare {
                if !matches!(reply, CodexReply::Finished(_))
                    || next_nonspace(&mut reader, &mut bytes, Padding::Json)?.is_some()
                {
                    return Err(INVALID_VERDICT.into());
                }
                if reader.limit() == 0 {
                    return Err(OUTPUT_LIMIT.into());
                }
                return Ok(bytes);
            }
            continue;
        }
        if !read_frame(&mut reader, &mut bytes)? {
            if bytes.iter().all(u8::is_ascii_whitespace) {
                bytes.clear();
            }
            return Ok(bytes);
        }
        if matches!(purpose, Purpose::Review) {
            let line = std::str::from_utf8(&bytes[previous_end..])
                .map_err(|_| "the reviewer returned invalid UTF-8")?;
            reply = reply.line(line, parse)?;
        }
    }
}

fn run_process(
    command: Command,
    prompt: &str,
    timeout: Duration,
    review: Review<'_>,
) -> Result<Vec<u8>, String> {
    run_process_with(command, |_, _| Some(prompt), timeout, review)
}

fn run_process_with<'a>(
    command: Command,
    input: impl FnOnce(&mut std::process::Child, Instant) -> Option<&'a str>,
    timeout: Duration,
    review: Review<'_>,
) -> Result<Vec<u8>, String> {
    run_decoded_with(
        command,
        input,
        timeout,
        review,
        Purpose::Raw,
        parse_approval_answer,
        |bytes| Ok(bytes.to_vec()),
    )
    .map_err(|failure| match failure {
        ReviewFailure::Unavailable(reason) => reason,
        ReviewFailure::Deadline(_) => OUTPUT_TIMEOUT.into(),
    })
}

/// Send the question on stdin. Parse at EOF so an unusable reply can end
/// the wait. Only return an answer after a successful exit. Dropping the
/// process stops the entire group on cancellation, failure, or timeout.
fn run_decoded<T>(
    command: Command,
    prompt: &str,
    timeout: Duration,
    review: Review<'_>,
    purpose: Purpose,
    decode: fn(&[u8]) -> Result<T, String>,
) -> Attempt<T> {
    run_decoded_with(
        command,
        |_, _| Some(prompt),
        timeout,
        review,
        purpose,
        parse_approval_answer,
        decode,
    )
}

fn run_decoded_with<'a, T, P: PartialEq + Send + 'static>(
    mut command: Command,
    input: impl FnOnce(&mut std::process::Child, Instant) -> Option<&'a str>,
    timeout: Duration,
    review: Review<'_>,
    purpose: Purpose,
    parse: fn(&str) -> Result<P, String>,
    decode: impl Fn(&[u8]) -> Result<T, String>,
) -> Attempt<T> {
    review.check()?;
    let deadline = Instant::now() + timeout;
    let mut process = ReviewProcess::spawn(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .map_err(|e| {
        format!(
            "cannot start `{}`: {e}",
            command.get_program().to_string_lossy()
        )
    })?;
    let child = &mut process.child;
    review.check()?;
    let stdin = child.stdin.take().ok_or("no input pipe")?;
    let stdout = child.stdout.take().ok_or("no output pipe")?;
    let mut stderr = child.stderr.take().ok_or("no error pipe")?;
    let (sent_diagnostic, diagnostic) = mpsc::channel();
    thread::spawn(move || {
        let prefix = read_bounded(&mut stderr, 8192).unwrap_or_default();
        let _ = sent_diagnostic.send(exit_diagnostic(&prefix));
        // Drain the rest without keeping it in memory or making a verbose child fail.
        let _ = io::copy(&mut stderr, &mut io::sink());
    });
    let (sent, output) = mpsc::channel();
    thread::spawn(move || {
        let _ = sent.send(read_final_output_with(stdout, purpose, parse));
    });

    // An exited client can leave its input pipe open in another process.
    // Observe both pipes as well as the exit. When a pipe fails there is
    // no reason to keep the next reviewer waiting for this client's exit.
    let prompt = input(child, deadline).ok_or(INPUT_CLOSED)?;
    let mut delivery =
        Some(review.start_delivery(stdin, prompt.as_bytes().to_vec(), deadline, None)?);
    // Only a silent client needs stderr to explain the missing decision.
    // A malformed answer must keep its own failure, even on a nonzero exit.
    let inspect = |bytes: Vec<u8>| (!bytes.is_empty()).then(|| decode(&bytes)).transpose();
    let mut captured = None;
    let status = loop {
        review.check()?;
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("cannot wait for the client: {e}"))?
        {
            break Some(status);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // Without a successful exit a one-shot response is incomplete.
            return Err(format!("timed out after {}s", timeout.as_secs()).into());
        }
        if let Some(receipt) = &delivery {
            match receipt.try_recv() {
                Ok(()) => delivery = None,
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => break None,
            }
        }
        let wait = left.min(Duration::from_millis(5));
        if captured.is_some() {
            // A complete answer can precede a failing exit.
            thread::sleep(wait);
            continue;
        }
        match output.recv_timeout(wait) {
            Ok(result) => {
                review.check()?;
                let response = inspect(result?)?;
                let empty = response.is_none();
                captured = Some(response);
                if empty {
                    break None;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(OUTPUT_CLOSED.into()),
        }
    };
    // Whatever the client left running goes with it, so its output pipe closes.
    drop(process);
    review.check()?;
    // On a broken pipe, collect only diagnostics that arrive as
    // the process group closes. A quiet helper cannot delay fallback.
    let until = if status.is_some() {
        deadline
    } else {
        deadline.min(Instant::now() + Duration::from_millis(50))
    };
    let reply = match captured {
        Some(response) => response,
        None => inspect(review.output(&output, until)?)?,
    };
    review.check()?;
    let Some(answer) = reply else {
        let reason = review
            .receive(&diagnostic, until, |_| String::new())
            .ok()
            .flatten();
        review.check()?;
        if let Some(reason) = reason {
            return Err(reason.into());
        }
        if let Some(status) = status
            && !status.success()
        {
            return Err(format!("the client exited with {status}").into());
        }
        return Err(OUTPUT_CLOSED.into());
    };
    let status = status.ok_or(INPUT_CLOSED)?;
    if !status.success() {
        return Err(format!("the client exited with {status}").into());
    }
    review.finish(answer, delivery, deadline)
}

fn codex_error(event: &Value) -> Option<&'static str> {
    let error = event.get("error").unwrap_or(event);
    error
        .as_str()
        .or_else(|| error.get("message")?.as_str())
        .and_then(failure_reason)
        .or_else(|| failure_reason(error.get("code")?.as_str()?))
}

fn failed_turn_reason(event: &Value) -> &'static str {
    codex_error(event).unwrap_or("the reviewer reported an error")
}

// A nonzero exit can carry the same Codex events as a successful exit.
// Give the terminal failure priority over earlier events and stderr.
fn exit_diagnostic(output: &[u8]) -> Option<&'static str> {
    let mut reason = None;
    for line in String::from_utf8_lossy(output).lines().map(str::trim) {
        let diagnostic = if line.starts_with('{') {
            // Answers can quote errors. Only a failure event can report one.
            let Ok(event) = reply::decode(line.as_bytes()) else {
                continue;
            };
            match event.get("type").and_then(Value::as_str) {
                Some("turn.failed") => return Some(failed_turn_reason(&event)),
                Some("error") => codex_error(&event),
                _ if event["is_error"] == true || event["status"] == "ERROR" => {
                    Some(reported_failure(&event))
                }
                _ => None,
            }
        } else {
            failure_reason(line)
        };
        reason = diagnostic.or(reason);
    }
    reason
}

// Child output can include terminal content and credentials. Return only fixed
// diagnostics and only use them for reported failures.
fn failure_reason(output: &str) -> Option<&'static str> {
    let output = output.to_ascii_lowercase();
    if [
        "rate_limit_error",
        "hit your limit",
        "hit your usage limit",
        "usage limit reached",
    ]
    .iter()
    .any(|phrase| output.contains(phrase))
    {
        Some("the reviewer reported a usage limit")
    } else if [
        "authentication_error",
        "not logged in",
        "invalid bearer token",
    ]
    .iter()
    .any(|phrase| output.contains(phrase))
    {
        Some("the reviewer could not sign in")
    } else if output.contains("model_not_found")
        || output.contains("unknown model")
        || output.split_once("model ").is_some_and(|(_, detail)| {
            // Accept a quoted model ID between the noun and the error.
            // A later missing file or thread is not a model rejection.
            let detail = match detail.chars().next() {
                Some(quote @ ('\'' | '"' | '`')) => detail[1..]
                    .split_once(quote)
                    .map_or("", |(_, rest)| rest.trim_start()),
                _ => detail,
            };
            let detail = detail.strip_prefix("is ").unwrap_or(detail);
            ["not supported", "not found", "does not exist"]
                .iter()
                .any(|phrase| detail.starts_with(phrase))
        })
    {
        Some("model_unavailable")
    } else {
        None
    }
}

/// The arguments that run Claude Code headless with no tools, MCP servers, hooks or
/// settings files, low reasoning effort, and its answer held to the verdict schema.
/// The prompt is read from stdin.
#[must_use]
pub fn judge_argv(model: &str) -> Vec<String> {
    judge_argv_with_schema(model, VERDICT_SCHEMA)
}

/// Like [`judge_argv`], enforcing an explicit JSON schema string.
#[must_use]
pub fn judge_argv_with_schema(model: &str, schema: &str) -> Vec<String> {
    let mut argv: Vec<String> = CLAUDE_USAGE_FLAGS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    argv.extend(
        [
            "--disable-slash-commands",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--model",
            model,
            "--effort",
            "low",
            "--max-turns",
            "1",
            "--json-schema",
            schema,
            "-p",
        ]
        .map(str::to_string),
    );
    argv
}

/// Arguments for a pre-warmed single-use Claude `stream-json` standby judge worker.
fn claude_stream_argv(model: &str) -> Vec<String> {
    let mut argv: Vec<String> = CLAUDE_USAGE_FLAGS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    argv.extend(
        [
            "--disable-slash-commands",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            model,
            "--effort",
            "low",
            "--max-turns",
            "1",
            "--json-schema",
            VERDICT_SCHEMA,
            "-p",
        ]
        .map(str::to_string),
    );
    argv
}

/// Arguments for a sandboxed Antigravity `stream-json` fallback judge.
#[must_use]
pub fn agy_judge_argv(model: &str) -> Vec<String> {
    vec![
        "--sandbox".into(),
        "--disable-slash-commands".into(),
        "--settings".into(),
        r#"{"allowNonWorkspaceAccess":false,"permissions":{"deny":["*"]}}"#.into(),
        "--input-format".into(),
        "stream-json".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--model".into(),
        model.into(),
        "-p".into(),
        String::new(),
    ]
}

/// Arguments for a read-only, ephemeral Codex `exec` fallback judge with execution,
/// web search, MCP, browser, computer-use, apps, and plugin tools disabled.
#[must_use]
pub fn codex_judge_argv(model: Option<&str>, schema_path: &Path) -> Vec<String> {
    isolated_codex_argv(model, Some(schema_path))
}

fn isolated_codex_argv(model: Option<&str>, schema_path: Option<&Path>) -> Vec<String> {
    let mut argv = vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--ephemeral".into(),
        "--ignore-user-config".into(),
        "--ignore-rules".into(),
        "--skip-git-repo-check".into(),
        "--no-subagents".into(),
        // Codex 0.179 reports the old feature switch as an error item
        // before the turn. The reader rejects that stream, even on success.
        "-c".into(),
        r#"web_search="disabled""#.into(),
    ];
    for capability in [
        "shell_tool",
        "unified_exec",
        "browser_use",
        "computer_use",
        "apps",
        "plugins",
        "view_image",
        "image_generation",
        "memories",
        "goals",
    ] {
        argv.extend(["--disable".into(), capability.into()]);
    }
    if let Some(path) = schema_path {
        argv.extend([
            "--output-schema".into(),
            path.to_string_lossy().into_owned(),
        ]);
    }
    argv.extend([
        "--json".into(),
        "-c".into(),
        "mcp_servers={}".into(),
        "-c".into(),
        r#"model_reasoning_effort="low""#.into(),
    ]);
    if let Some(model) = model {
        argv.push("-m".into());
        argv.push(model.into());
    }
    argv.push("-".into());
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, provider: ProviderKind) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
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

    #[test]
    fn prewarm_shutdown_reaps_a_late_spawn_before_it_can_be_used() {
        let dropped = std::cell::Cell::new(false);
        struct Worker<'a>(&'a std::cell::Cell<bool>);
        impl Drop for Worker<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let slot = Mutex::new(StandbySlot::empty());
        prepare(&slot, || {
            drop(slot.lock().unwrap().retire());
            Some(Worker(&dropped))
        });
        assert!(dropped.get());
        assert!(slot.lock().unwrap().ready.is_none());
    }

    #[test]
    fn prewarm_keeps_only_the_latest_request_and_cannot_revive_an_old_policy() {
        let slot = Arc::new(Mutex::new(StandbySlot::empty()));
        let slow = Arc::clone(&slot);
        assert!(slot.lock().unwrap().queue(
            0,
            Box::new(move || {
                // The foreground falls back rather than awaiting this fake spawn.
                let mut pending = slow.try_lock().unwrap();
                assert!(pending.ready.is_none());
                assert!(!pending.queue(0, Box::new(|| panic!("superseded fallback"))));
                assert!(!pending.queue(0, Box::new(|| Some("winner"))));
                Some("late startup")
            })
        ));
        StandbySlot::drain(&slot);
        assert_eq!(slot.lock().unwrap().ready.take(), Some("winner"));
        assert!(slot.lock().unwrap().ready.is_none());
        let mut state = slot.lock().unwrap();
        assert!(state.queue(0, Box::new(|| panic!("retired"))));
        state.retire();
        assert!(!state.queue(0, Box::new(|| panic!("late verdict"))));
        assert!(!state.queue(1, Box::new(|| None)));
        drop(state);
        StandbySlot::drain(&slot);
        assert!(slot.lock().unwrap().ready.is_none());
        assert!(!slot.lock().unwrap().running);
    }

    #[test]
    fn prewarm_disabled_and_retired_tickets_never_queue_a_worker() {
        let mut owner = JudgeStandby::default();
        let stale = owner.ticket();
        stale.schedule(|| panic!("a disabled wrapper cannot prewarm"), Some);
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let read = Arc::clone(&gate);
        owner.current = Some(Arc::new(move || {
            read.load(std::sync::atomic::Ordering::SeqCst)
        }));
        let ticket = owner.ticket();
        assert!(ticket.current());
        gate.store(false, std::sync::atomic::Ordering::SeqCst);
        ticket.schedule(|| panic!("a retired policy cannot prewarm"), Some);
        gate.store(true, std::sync::atomic::Ordering::SeqCst);
        owner.disable();
        ticket.schedule(
            || panic!("a late result cannot request another worker"),
            Some,
        );
        assert!(!owner.slot.lock().unwrap().running);
    }

    #[test]
    fn prewarm_requires_exact_harness_model_and_lifetime() {
        let fast = JudgeChoice {
            provider: ProviderKind::Antigravity,
            model: "gemini-4-hydrogen-low".into(),
        };
        let elevated = elevated_judges()[1].clone();
        let first = account("first", fast.provider);
        let second = account("second", fast.provider);
        let started = standby_login(&first).unwrap();
        let age = Duration::from_millis(299_999);
        assert!(matches_standby(&fast, &started, age, &fast, &first));
        assert!(!matches_standby(&fast, &started, age, &fast, &second));
        assert!(!matches_standby(&fast, &started, age, &elevated, &first));
        assert!(!matches_standby(
            &fast,
            &started,
            Duration::from_secs(300),
            &fast,
            &first
        ));
    }

    // [usage.actions]
    #[test]
    fn private_agy_cannot_reuse_a_judge_started_on_the_shared_login() {
        use vapor_proto::{AGY_PROFILE, EXCLUSIVE_SLOT_FACET};
        let choice = elevated_judges()[1].clone();
        let mut row = account("agy:work", ProviderKind::Antigravity);
        row.config_dir = Some("/example/.gemini/antigravity-cli".into());
        row.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active","email":"work@example.org"}),
        );
        let started = standby_login(&row).unwrap();
        let same = |login: &AccountRecord| {
            matches_standby(&choice, &started, Duration::ZERO, &choice, login)
        };
        assert!(same(&row));
        let mut changed = row.clone();
        changed.config_dir = None;
        assert!(!same(&changed));
        changed = row.clone();
        changed.facets.get_mut(EXCLUSIVE_SLOT_FACET).unwrap()["email"] = "other@example.org".into();
        assert!(!same(&changed));
        row.facets.get_mut(EXCLUSIVE_SLOT_FACET).unwrap()["state"] = "parked".into();
        assert!(!same(&row));
        row.facets.insert(
            AGY_PROFILE.into(),
            serde_json::json!({"email":"work@example.org", "version":"1.6.7"}),
        );
        assert!(!same(&row));
    }

    // [usage.actions]
    #[test]
    fn private_agy_and_parked_logins_never_run_a_shared_judge() {
        use vapor_proto::{AGY_PROFILE, EXCLUSIVE_SLOT_FACET};
        let agy = ProviderKind::Antigravity;
        let mut active = account("agy:shared", agy);
        let mut parked = account("agy:standby", agy);
        let mut private = account("agy:private", agy);
        active.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active"}),
        );
        parked.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"parked"}),
        );
        private.config_dir = Some("/example/private/.gemini/antigravity-cli".into());
        private.facets.insert(
            AGY_PROFILE.into(),
            serde_json::json!({
                "email":"private@example.org", "version":"1.6.7"
            }),
        );
        let ready = |rows: &[AccountRecord]| {
            judge_harnesses(agy, rows, None, &|_| true)
                .map(|row| row.id.clone())
                .collect::<Vec<_>>()
        };
        let mut rows = [private, parked, active];
        assert_eq!(ready(&rows), [rows[2].id.clone()]);
        assert!(ready(&rows[..2]).is_empty());
        rows[2].readiness = AccountReadiness::SignedOut;
        assert!(ready(&rows).is_empty());
        rows[0]
            .facets
            .insert(AGY_PROFILE.into(), serde_json::Value::Null);
        assert!(ready(&rows[..1]).is_empty());
    }

    #[test]
    fn prewarm_uses_the_active_judges_and_skips_unavailable_and_remote_harnesses() {
        let mut accounts = [
            account("remote", ProviderKind::Claude),
            account("session", ProviderKind::Antigravity),
            account("other", ProviderKind::Antigravity),
        ];
        accounts[2].facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active"}),
        );
        let session = Some(&accounts[1].id);
        let config = JudgeConfig::default().effective_for(OversightLevel::Elevated);
        let (choice, selected) =
            select_standby(&config, &accounts, session, |a| a.id != accounts[0].id, 1).unwrap();
        assert_eq!(selected.id, accounts[2].id);
        assert_eq!(choice, elevated_judges()[1]);
        assert!(select_standby(&config, &accounts, session, |_| false, 1).is_none());
        let codex = [account("local", ProviderKind::Codex)];
        assert!(select_standby(&config, &codex, None, |_| true, 1).is_none());
    }

    #[test]
    fn prewarm_rechecks_after_lookup_before_local_enrollment_and_after_spawn() {
        use std::cell::Cell;
        for retire in 0..=3 {
            let lookups = Cell::new(0);
            let enrollments = Cell::new(0);
            let active = Cell::new(retire != 0);
            let prepared = prepare_if_current(
                || active.get(),
                || {
                    lookups.set(lookups.get() + 1);
                    if retire == 1 {
                        active.set(false);
                    }
                    Some(())
                },
                |()| {
                    enrollments.set(enrollments.get() + 1);
                    if retire == 2 {
                        active.set(false);
                    }
                    Some("standby")
                },
            );
            assert_eq!(lookups.get(), usize::from(retire > 0));
            assert_eq!(enrollments.get(), usize::from(retire > 1));
            assert_eq!(prepared, (retire == 3).then_some("standby"));
        }
    }

    #[test]
    fn claude_runs_without_tools_mcp_or_hooks_and_reads_the_prompt_from_stdin() {
        let argv = judge_argv("sonnet");
        let joined = argv.join(" ");
        for needle in [
            "--tools ",
            "--strict-mcp-config",
            "disableAllHooks",
            "--setting-sources",
            "--effort low",
            "--max-turns 1",
        ] {
            assert!(joined.contains(needle), "{needle}");
        }
        assert_eq!(argv.last().map(String::as_str), Some("-p"));
    }

    #[test]
    fn fallback_judges_isolate_agy_and_codex_and_cover_all_three_providers() {
        let defaults = default_judges();
        assert_eq!(defaults.len(), 3);
        assert_eq!(defaults[0].provider, ProviderKind::Claude);
        assert_eq!(defaults[0].model, "opus");
        assert_eq!(defaults[1].provider, ProviderKind::Antigravity);
        assert_eq!(defaults[1].model, "gemini-4-neon-low");
        assert_eq!(defaults[2].provider, ProviderKind::Codex);
        assert_eq!(defaults[2].model, "gpt-6.2-sol");

        let agy = agy_judge_argv("gemini-4-hydrogen-low");
        assert!(agy.contains(&"--sandbox".to_string()));
        assert!(agy.contains(&"--disable-slash-commands".to_string()));
        assert!(agy.contains(&"--settings".to_string()));
        assert!(agy.contains(&"stream-json".to_string()));

        let codex = codex_judge_argv(Some("gpt-6.1-terra"), Path::new("/tmp/s.json"));
        assert_eq!(codex[0], "exec");
        assert!(codex.windows(2).any(|w| w == ["--sandbox", "read-only"]));
        assert!(
            codex
                .windows(2)
                .any(|w| w == ["--output-schema", "/tmp/s.json"])
        );
        assert!(codex.contains(&"--no-subagents".into()));
        for capability in [
            "shell_tool",
            "unified_exec",
            "browser_use",
            "computer_use",
            "apps",
            "plugins",
            "view_image",
            "image_generation",
            "memories",
            "goals",
        ] {
            assert!(codex.windows(2).any(|w| w == ["--disable", capability]));
        }
        assert!(!codex.windows(2).any(|w| w == ["--disable", "web_search"]));
        assert!(
            codex
                .windows(2)
                .any(|w| w == ["-c", r#"web_search="disabled""#])
        );
        assert!(codex.windows(2).any(|w| w == ["-c", "mcp_servers={}"]));
        assert!(codex.contains(&"--ephemeral".to_string()));
        assert!(codex.contains(&"--ignore-user-config".to_string()));
        assert_eq!(codex.last().map(String::as_str), Some("-"));
    }

    #[test]
    fn multi_provider_fallback_moves_from_claude_to_antigravity_to_codex() {
        let config = JudgeConfig {
            local_ml: false,
            ..JudgeConfig::default()
        };
        let accounts = [
            account("claude:a", ProviderKind::Claude),
            account("agy:local", ProviderKind::Antigravity),
            account("codex:default", ProviderKind::Codex),
        ];
        let mut tried = Vec::new();
        let (verdict, judge) = run_judge_with(
            &config,
            &accounts,
            None,
            Review::ALWAYS,
            |_| true,
            |choice, account, _| {
                tried.push((choice.provider, account.id.0.clone()));
                match choice.provider {
                    ProviderKind::Grok => panic!("Grok cannot run isolated reviews"),
                    ProviderKind::Claude => Err("weekly limit".into()),
                    ProviderKind::Antigravity => Err("temporary timeout".into()),
                    ProviderKind::Codex => Ok(Verdict::Approve {
                        rationale: "Approved by Codex fallback.".into(),
                    }),
                }
            },
        )
        .unwrap();
        assert_eq!(
            tried,
            vec![
                (ProviderKind::Claude, "claude:a".into()),
                (ProviderKind::Antigravity, "agy:local".into()),
                (ProviderKind::Codex, "codex:default".into()),
            ]
        );
        assert_eq!(judge.provider, ProviderKind::Codex);
        assert!(matches!(verdict, Verdict::Approve { .. }));
    }

    #[test]
    fn failed_stream_results_do_not_authorize_a_decision() {
        use serde_json::json;
        let decision = json!({"decision":"approve", "rationale":"Run the tests."});
        let answer = decision.to_string();
        let mut accepted = Vec::new();
        for (label, provider, event) in [
            (
                "outer error",
                ProviderKind::Antigravity,
                json!({"event":"result", "status":"ERROR", "result":{"response":answer}}),
            ),
            (
                "inner error",
                ProviderKind::Antigravity,
                json!({"event":"result", "result":{"is_error":true,"response":answer}}),
            ),
            (
                "failed result",
                ProviderKind::Antigravity,
                json!({"event":"result", "result":{"status":"FAILED","response":answer}}),
            ),
            (
                "cancelled result",
                ProviderKind::Antigravity,
                json!({"event":"result", "result":{"status":"CANCELLED","response":answer}}),
            ),
            (
                "failed step",
                ProviderKind::Antigravity,
                json!({"event":"step_update", "status":"ERROR", "step_update":{"step_type":"agent_response","state":"DONE","text_delta":answer}}),
            ),
            (
                "failed turn",
                ProviderKind::Claude,
                json!({"type":"result","subtype":"error_max_turns","structured_output":decision}),
            ),
        ] {
            if streamed_reply(provider, "", &event.to_string()).is_ok() {
                accepted.push(label);
            }
        }
        assert!(accepted.is_empty(), "{accepted:?}");
    }

    #[test]
    fn an_invalid_final_result_cannot_restore_an_unfinished_response() {
        let active = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"{\"decision\":\"approve\",\"rationale\":\"draft\"}"}}"#;
        for end in [
            r#"{"event":"result","result":{"response":"unreadable"}}"#,
            r#"{"event":"result","result":{"response":null}}"#,
            r#"{"event":"result","result":{"status":"ERROR"}}"#,
        ] {
            let stream = format!("{active}\n{end}");
            assert!(
                streamed_reply(ProviderKind::Antigravity, "", &stream).is_err(),
                "{end}"
            );
        }
    }

    #[test]
    fn a_failed_response_step_stops_before_the_next_line() {
        for state in ["ERROR", "FAILED", "CANCELLED"] {
            let event = serde_json::json!({
                "event":"step_update", "step_update":{"step_type":"agent_response", "state":state}
            });
            let mut partial = AgyReply::default();
            let outcome = parse_agy_stream_line(&event.to_string(), &mut partial);
            assert!(outcome.is_err(), "{state}: {outcome:?}");
        }
    }

    #[test]
    fn an_error_subtype_ends_a_one_shot_review_but_preserves_raw_usage() {
        let result = br#"{"type":"result","subtype":"error_max_turns","structured_output":{"decision":"approve","rationale":"Tests."},"usage":{"output_tokens":12}}"#;
        assert_eq!(
            read_final_output(&result[..], Purpose::Raw).unwrap(),
            result
        );
        assert!(read_final_output(&result[..], Purpose::Review).is_err());
        assert!(read_final_output(&result[..], Purpose::Single).is_err());
        assert!(review_verdict(result).is_err());
    }

    #[test]
    fn codex_only_uses_the_decision_in_a_successful_message_or_result() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        let result = r#"{"type":"result","status":"ERROR","structured_output":{"decision":"approve","rationale":"Tests."}}"#;
        let failed = r#"{"type":"turn.completed","status":"failed"}"#;
        let warning = r#"{"type":"error","message":"retrying","structured_output":{"decision":"approve","rationale":"Tests."}}"#;
        for transcript in [
            result.to_owned(),
            warning.to_owned(),
            format!("{message}\n{failed}"),
        ] {
            assert!(
                parse_codex_jsonl(transcript.as_bytes()).is_err(),
                "{transcript}"
            );
        }
        let recovered = format!("{warning}\n{message}");
        assert!(parse_codex_jsonl(recovered.as_bytes()).is_ok());
    }

    #[test]
    fn a_new_response_cannot_finish_a_different_step() {
        let first = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"{\"decision\":\"approve\","}}"#;
        let end = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"\"rationale\":\"draft\"}"}}"#;
        let other =
            r#"{"event":"step_update","step_update":{"step_type":"user_input","state":"DONE"}}"#;
        let stream = format!("{first}\n{other}\n{end}");
        assert!(streamed_reply(ProviderKind::Antigravity, "", &stream).is_err());
        let current = format!("{other}\n{first}\n{end}");
        assert!(streamed_reply(ProviderKind::Antigravity, "", &current).is_ok());
    }

    #[test]
    fn a_bare_decision_keeps_the_original_fields_for_validation() {
        let repeated = br#"{"decision":"escalate","decision":"approve","rationale":"Tests."}"#;
        assert!(review_verdict(repeated).is_err());
        assert!(parse_codex_jsonl(repeated).is_err());
    }

    #[test]
    fn a_result_after_a_codex_message_cannot_reuse_the_message() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Earlier.\"}"}}"#;
        for tail in [
            r#"{"type":"result","response":null}"#,
            r#"{"type":"result","structured_output":{"decision":"escalate","rationale":"Wait."}}"#,
            r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Different."}}"#,
        ] {
            let bytes = format!("{message}\n{tail}");
            assert!(parse_codex_jsonl(bytes.as_bytes()).is_err(), "{tail}");
        }
    }

    #[test]
    fn duplicate_review_fields_are_ambiguous_even_inside_a_result() {
        let cases = [
            (
                ProviderKind::Antigravity,
                r#"{"event":"result","result":{"decision":"escalate","decision":"approve","rationale":"Tests."}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"result","status":"ERROR","st\u0061tus":"SUCCESS","result":{"decision":"approve","rationale":"Tests."}}"#,
            ),
            (
                ProviderKind::Claude,
                r#"{"type":"result","structured_output":{"decision":"escalate","decision":"approve","rationale":"Tests."}}"#,
            ),
            (
                ProviderKind::Claude,
                r#"{"type":"result","is_error":true,"is_error":false,"result":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}"#,
            ),
            (
                ProviderKind::Claude,
                r#"{"type":"result","structured_output":[],"result":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}"#,
            ),
        ];
        for (provider, event) in cases {
            assert!(streamed_reply(provider, "", event).is_err(), "{event}");
            if provider == ProviderKind::Claude {
                assert!(review_verdict(event.as_bytes()).is_err());
            }
        }
        let codex = br#"{"type":"item.completed","item":{"type":"agent_message","text":"invalid","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        assert!(parse_codex_jsonl(codex).is_err());
    }

    #[test]
    fn a_completed_step_can_only_use_its_own_deltas() {
        let partial = r#"{"event":"step_update","step_update":{"step_type":"agent_response","step_index":1,"state":"ACTIVE","text_delta":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        let end = r#"{"event":"step_update","step_update":{"step_type":"agent_response","step_index":1,"state":"DONE"}}"#;
        let read =
            |a: &str, b: &str| streamed_reply(ProviderKind::Antigravity, "", &format!("{a}\n{b}"));
        assert!(read(partial, end).is_ok());
        assert!(read(partial, &end.replace("index\":1", "index\":2")).is_err());
        assert!(read(partial, &end.replace("\"step_index\":1,", "")).is_err());
        for invalid in ["null", "false", "{}"] {
            assert!(read(&partial.replace("\"ACTIVE\"", invalid), end).is_err());
        }
        for interruption in [
            r#"{"event":"error","status":"ERROR"}"#,
            r#"{"event":"step_update","step_update":{"step_type":"reasoning","state":"FAILED"}}"#,
        ] {
            assert!(read(&format!("{partial}\n{interruption}"), end).is_err());
            assert!(parse_agy_stream_line(interruption, &mut Default::default()).is_err());
        }
    }

    #[test]
    fn a_final_error_cannot_hide_an_earlier_reviewer_rejection() {
        let tool = r#"{"type":"item.started","item":{"type":"command_execution"}}"#;
        for tail in [
            r#"{"type":"result","status":"ERROR","message":"model_not_found"}"#,
            r#"{"type":"turn.completed","is_error":true,"message":"model_not_found"}"#,
        ] {
            let stream = format!("{tool}\n{tail}\n");
            let expected = parse_codex_jsonl(stream.as_bytes()).unwrap_err();
            assert_eq!(expected, "reviewer attempted to call a tool");
            assert_eq!(
                read_final_output(stream.as_bytes(), Purpose::Review).unwrap_err(),
                expected
            );
        }
        let quote = br#"{"type":"result","is_error":true,"structured_output":{"decision":"approve","rationale":"model_not_found"}}"#;
        assert_eq!(
            review_verdict(quote).unwrap_err(),
            "the reviewer reported an error"
        );
    }

    #[test]
    fn a_review_has_one_answer_and_one_completion() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Earlier.\"}"}}"#;
        let alternate =
            r#"{"type":"result","structured_output":{"decision":"escalate","rationale":"Ask."}}"#;
        let completed = r#"{"type":"turn.completed"}"#;
        for bytes in [
            format!("{alternate}\n{message}"),
            format!("{message}\n{completed}\n{message}"),
            format!("{message}\n{completed}\n{alternate}"),
            format!("{message}\n{{\"type\":\"error\",\"message\":\"failed\"}}"),
            format!("{message}\n{{\"type\":\"item.completed\",\"item\":{{\"type\":\"error\"}}}}"),
        ] {
            assert!(parse_codex_jsonl(bytes.as_bytes()).is_err(), "{bytes}");
        }
        let conflicting = r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."},"result":"{\"decision\":\"escalate\",\"rationale\":\"Ask.\"}"}"#;
        assert!(review_verdict(conflicting.as_bytes()).is_err());
        assert!(streamed_reply(ProviderKind::Claude, "", conflicting).is_err());
        assert!(
            streamed_reply(
                ProviderKind::Claude,
                "",
                &format!("{{\"type\":\"error\"}}\n{alternate}")
            )
            .is_err()
        );
    }

    #[test]
    fn ambiguous_frames_cannot_hide_an_early_reply_or_stall_at_exit() {
        let duplicate = br#"{"type":"result","type":"init","status":"ERROR","status":"SUCCESS"}"#;
        assert_eq!(
            streamed_reply(
                ProviderKind::Claude,
                std::str::from_utf8(duplicate).unwrap(),
                "\n"
            )
            .unwrap_err(),
            INCOMPLETE_EVENT
        );
        assert!(read_final_output(&duplicate[..], Purpose::Review).is_err());
        assert_eq!(
            read_final_output(&duplicate[..], Purpose::Raw).unwrap(),
            duplicate
        );
    }

    #[test]
    fn a_step_id_must_be_consistent_even_outside_the_update() {
        let first = r#"{"event":"step_update","step_id":"one","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        let end = r#"{"event":"step_update","step_id":"one","step_update":{"step_type":"agent_response","state":"DONE"}}"#;
        let read =
            |a: &str, b: &str| streamed_reply(ProviderKind::Antigravity, "", &format!("{a}\n{b}"));
        assert!(read(first, end).is_ok());
        assert!(read(first, &end.replace("one", "two")).is_err());
        for bad in ["null", "false", "\"\""] {
            assert!(read(&first.replace("\"one\"", bad), &end.replace("\"one\"", bad)).is_err());
        }
        for interruption in [
            r#"{"event":"init"}"#,
            r#"{}"#,
            r#"{"event":"step_update","step_update":{"step_type":"thinking","state":null}}"#,
        ] {
            assert!(read(&format!("{first}\n{interruption}"), end).is_err());
        }
    }

    #[test]
    fn a_terminal_answer_supersedes_a_model_warning() {
        let warning = r#"{"type":"error","message":"unknown model"}"#;
        for (answer, valid) in [
            (
                r#"{"type":"result","structured_output":{"decision":"escalate","rationale":"Ask."}}"#,
                true,
            ),
            (r#"{"type":"result","response":null}"#, false),
            (r#"{"decision":"escalate","rationale":"Ask."}"#, true),
        ] {
            let bytes = format!("{warning}\n{answer}");
            let result = parse_codex_jsonl(bytes.as_bytes());
            if valid {
                assert!(matches!(result, Ok(Verdict::Escalate { .. })), "{result:?}");
            } else {
                assert_eq!(result.unwrap_err(), INVALID_VERDICT);
            }
        }
    }

    #[test]
    fn a_terminal_failure_uses_the_same_event_order_before_and_after_exit() {
        let closed = r#"{"type":"turn.completed"}"#;
        let later = r#"{"type":"turn.failed","error":{"message":"model_not_found"}}"#;
        let stream = format!("{closed}\n{later}");
        let parsed = parse_codex_jsonl(stream.as_bytes()).unwrap_err();
        assert_ne!(parsed, "model_unavailable");
        assert_eq!(
            read_final_output(stream.as_bytes(), Purpose::Review).unwrap_err(),
            parsed
        );
    }

    #[test]
    fn an_interrupted_turn_returns_without_using_its_draft() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        for end in [
            r#"{"type":"turn.cancelled","status":"CANCELLED"}"#,
            r#"{"type":"turn.interrupted"}"#,
            r#"{"type":"turn.canceled"}"#,
            r#"{"type":"item.failed"}"#,
            r#"{"type":"turn.completed","error":{"message":"cancelled"}}"#,
            r#"{"type":"item.completed","item":{"type":"reasoning","status":"failed"}}"#,
        ] {
            let stream = format!("{message}\n{end}");
            let parsed = parse_codex_jsonl(stream.as_bytes()).unwrap_err();
            assert_eq!(
                read_final_output(stream.as_bytes(), Purpose::Review).unwrap_err(),
                parsed
            );
            assert_eq!(
                read_final_output(stream.as_bytes(), Purpose::Raw).unwrap(),
                stream.as_bytes()
            );
        }
    }

    #[test]
    fn nested_results_cannot_override_their_own_envelope() {
        let approve = serde_json::json!({"decision":"approve","rationale":"Tests."});
        let wait = serde_json::json!({"decision":"escalate","rationale":"Ask."});
        for event in [
            serde_json::json!({"event":"result","structured_output":wait,"result":approve}),
            serde_json::json!({"event":"result","response":wait.to_string(),"result":approve}),
            serde_json::json!({"event":"result","decision":"escalate","result":approve}),
            serde_json::json!({"event":"result","error":"cancelled","result":approve}),
        ] {
            assert!(
                streamed_reply(ProviderKind::Antigravity, "", &event.to_string()).is_err(),
                "{event}"
            );
        }
    }

    struct NoMoreReads;
    impl Read for NoMoreReads {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("waited for output after a terminal failure")
        }
    }

    #[test]
    fn a_broken_frame_stops_at_the_first_impossible_line_break() {
        for prefix in ["{\n", "{\"type\":\r\n", "{\"nested\":[1,\n"] {
            let input = || prefix.as_bytes().chain(NoMoreReads);
            assert_eq!(
                read_final_output(input(), Purpose::Review).unwrap_err(),
                INCOMPLETE_EVENT
            );
            for provider in [ProviderKind::Claude, ProviderKind::Antigravity] {
                assert_eq!(live_reply(provider, input()).unwrap_err(), INCOMPLETE_EVENT);
            }
        }
    }

    #[test]
    fn a_broken_frame_rejects_an_invalid_suffix_on_a_live_pipe() {
        for (provider, event) in [
            (
                ProviderKind::Claude,
                r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"result","result":{"decision":"approve","rationale":"Tests."}}"#,
            ),
        ] {
            let valid = format!("{event} \r\n");
            assert!(matches!(
                live_reply(provider, valid.as_bytes()),
                Ok(Verdict::Approve { .. })
            ));
            for suffix in ["X", " \t{", "\r0"] {
                let data = format!("{event}{suffix}");
                let input = data.as_bytes().chain(NoMoreReads);
                assert_eq!(live_reply(provider, input).unwrap_err(), INCOMPLETE_EVENT);
            }
        }
    }

    #[test]
    fn a_broken_frame_rejects_a_trailer_after_a_final_answer_without_waiting_for_exit() {
        let event =
            r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."}}"#;
        for purpose in [Purpose::Review, Purpose::Single] {
            assert!(read_final_output(event.as_bytes(), purpose).is_ok());
            for suffix in ["X", "\t{", "\nmore", "\n  {"] {
                let data = format!("{event}{suffix}");
                assert!(read_final_output(data.as_bytes().chain(NoMoreReads), purpose).is_err());
            }
        }
    }

    #[test]
    fn a_broken_frame_cannot_add_text_to_a_codex_item() {
        let event = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        for suffix in ["X", "\t0", "\nmore"] {
            let data = format!("{event}{suffix}");
            let input = data.as_bytes().chain(NoMoreReads);
            assert!(read_final_output(input, Purpose::Review).is_err());
        }
    }

    #[test]
    fn record_padding_rejects_impossible_utf8_or_text_without_waiting() {
        let item = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        let answer =
            r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."}}"#;
        for (event, purpose) in [
            (item, Purpose::Review),
            (answer, Purpose::Review),
            (answer, Purpose::Single),
        ] {
            for suffix in [
                "É".as_bytes(),
                "\n🧪".as_bytes(),
                "\u{a0}X".as_bytes(),
                b"\xff",
                b"\n\xe2\x80X",
            ] {
                let data = [event.as_bytes(), suffix].concat();
                for at in event.len()..=data.len() {
                    let input = data[..at].chain(&data[at..]).chain(NoMoreReads);
                    assert!(read_final_output(input, purpose).is_err());
                }
            }
        }
    }

    #[test]
    fn a_single_object_cannot_start_with_non_json_padding() {
        let answer = r#"{"decision":"approve","rationale":"Tests."}"#;
        for space in [
            "\u{b}",
            "\u{c}",
            "\u{85}",
            "\u{a0}",
            "\u{2003}",
            "\n \u{3000}",
        ] {
            let text = format!("{space}{answer}");
            assert!(review_verdict(text.as_bytes()).is_err());
            for at in 0..=space.len() {
                let (left, right) = text.as_bytes().split_at(at);
                let input = left.chain(right).chain(NoMoreReads);
                assert_eq!(
                    read_final_output(input, Purpose::Single).unwrap_err(),
                    INVALID_VERDICT
                );
            }
        }
    }

    #[test]
    fn a_single_object_cannot_be_the_start_of_an_event_stream() {
        for first in [r#"{"type":"thread.started"}"#, r#"{"type":"turn.started"}"#] {
            assert!(review_verdict(first.as_bytes()).is_err());
            let input = first.as_bytes().chain(NoMoreReads);
            assert_eq!(
                read_final_output(input, Purpose::Single).unwrap_err(),
                INVALID_VERDICT
            );
        }
    }

    #[test]
    fn a_single_text_wrapper_keeps_its_prefix_and_all_trailer_lines() {
        let answer = r#"{"decision":"approve","rationale":"Tests."}"#;
        for prefix in ["\n \t", "\u{b}", "\u{a0}", "\u{2003}", "é", "  \u{3000}"] {
            let text = format!("{prefix}review\n{answer}\n{}\n", "end\n".repeat(128));
            let expected = review_verdict(text.as_bytes()).unwrap();
            for at in 0..=prefix.len() {
                let (left, right) = text.as_bytes().split_at(at);
                let output = read_final_output(left.chain(right), Purpose::Single).unwrap();
                assert_eq!(output, text.as_bytes());
                assert_eq!(review_verdict(&output).unwrap(), expected);
            }
        }
    }

    #[test]
    fn record_padding_matches_the_final_decoders() {
        let answer =
            r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."}}"#;
        for space in [
            "\u{b}",
            "\u{c}",
            "\u{a0}",
            "\u{2003}",
            "\u{3000}",
            "\n \u{a0}\n",
        ] {
            let data = format!("{answer}{space}");
            let expected = parse_codex_jsonl(data.as_bytes()).unwrap();
            for at in answer.len()..=data.len() {
                let input = data.as_bytes()[..at].chain(&data.as_bytes()[at..]);
                let output = read_final_output(input, Purpose::Review).unwrap();
                assert_eq!(parse_codex_jsonl(&output).unwrap(), expected);
            }
            assert!(review_verdict(data.as_bytes()).is_err());
            let input = data.as_bytes().chain(NoMoreReads);
            assert!(read_final_output(input, Purpose::Single).is_err());
        }
    }

    #[test]
    fn record_padding_after_a_live_step_must_lead_to_an_object() {
        let active = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"draft"}}"#;
        for suffix in ["X", "\n  X", "\u{a0}", "é"] {
            let data = format!("{active}\n{suffix}");
            let input = data.as_bytes().chain(NoMoreReads);
            assert_eq!(
                live_reply(ProviderKind::Antigravity, input).unwrap_err(),
                INCOMPLETE_MESSAGE
            );
        }
    }

    #[test]
    fn record_padding_preserves_banners_and_next_events_across_reads() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        let done = r#"{"type":"turn.completed"}"#;
        let data = format!("État 🧪\n{message}\u{b}\r\n\u{a0}{done}\u{2003}");
        let expected = parse_codex_jsonl(data.as_bytes()).unwrap();
        for at in 0..=data.len() {
            let bytes = data.as_bytes();
            let input = bytes[..at].chain(&bytes[at..]);
            let out = read_final_output(input, Purpose::Review).unwrap();
            assert_eq!(out, bytes);
            assert_eq!(parse_codex_jsonl(&out).unwrap(), expected);
        }
    }

    #[test]
    fn a_framed_answer_preserves_legal_terminators_on_both_readers() {
        let answer =
            r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."}}"#;
        for tail in ["", "\n", " \r\n", "\t\n"] {
            let data = format!("{answer}{tail}");
            let bytes = data.as_bytes();
            for at in 0..=bytes.len() {
                let input = || bytes[..at].chain(&bytes[at..]);
                assert!(matches!(
                    live_reply(ProviderKind::Claude, input()),
                    Ok(Verdict::Approve { .. })
                ));
                for purpose in [Purpose::Single, Purpose::Review] {
                    assert_eq!(read_final_output(input(), purpose).unwrap(), bytes);
                }
            }
        }
        let wrapped = b"review\n{\"decision\":\"approve\",\"rationale\":\"Tests.\"}\nend";
        let out = read_final_output(&wrapped[..], Purpose::Single).unwrap();
        assert_eq!(out, wrapped);
        assert!(matches!(review_verdict(&out), Ok(Verdict::Approve { .. })));
        let raw = b"{\nnot a review";
        assert_eq!(read_final_output(&raw[..], Purpose::Raw).unwrap(), raw);
    }

    #[test]
    fn a_failed_item_needs_no_further_output() {
        for event in [
            r#"{"type":"item.completed","item":{"type":"agent_message","status":"failed"}}"#,
            r#"{"type":"item.completed","item":{"type":"error"}}"#,
            r#"{"type":"turn.interrupted"}"#,
            r#"{"type":"result","response":null}"#,
        ] {
            let stream = format!("{event}\n");
            let reason = parse_codex_jsonl(stream.as_bytes()).unwrap_err();
            let reader = stream.as_bytes().chain(NoMoreReads);
            assert_eq!(
                read_final_output(reader, Purpose::Review).unwrap_err(),
                reason
            );
        }
    }

    #[test]
    fn a_cold_result_rejects_failure_before_eof_or_a_newline() {
        for body in [
            r#"{"type":"result","is_error":true,"result":"rate_limit_error details"}"#,
            "{\n  \"type\": \"result\",\n  \"subtype\": \"error_max_turns\"\n}",
            r#"{"type":"result","is_error":true,"is_error":false,"result":"{}"}"#,
        ] {
            let expected = review_verdict(body.as_bytes()).unwrap_err();
            for ending in ["\n", ""] {
                let data = format!("{body}{ending}");
                let input = data.as_bytes().chain(NoMoreReads);
                assert_eq!(
                    read_final_output(input, Purpose::Single).unwrap_err(),
                    expected
                );
            }
        }
    }

    #[test]
    fn a_cold_result_preserves_multiline_answers_and_checks_the_tail() {
        let answer = serde_json::json!({
            "type":"result", "subtype":"success", "is_error":false,
            "structured_output":{"decision":"approve","rationale":"Tests with } and {."}
        });
        let bytes = format!(" \n{}\n", serde_json::to_string_pretty(&answer).unwrap());
        let output = read_final_output(bytes.as_bytes(), Purpose::Single).unwrap();
        assert_eq!(output, bytes.as_bytes());
        assert!(matches!(
            review_verdict(&output),
            Ok(Verdict::Approve { .. })
        ));
        let extra = format!("{bytes}{bytes}");
        let rejected = read_final_output(extra.as_bytes(), Purpose::Single)
            .and_then(|out| review_verdict(&out));
        assert!(rejected.is_err());
        let mut exact = bytes.into_bytes();
        exact.resize(MAX_OUTPUT_BYTES, b' ');
        assert_eq!(
            read_final_output(&exact[..], Purpose::Single)
                .unwrap()
                .len(),
            MAX_OUTPUT_BYTES
        );
        exact.push(b' ');
        assert_eq!(
            read_final_output(&exact[..], Purpose::Single).unwrap_err(),
            OUTPUT_LIMIT
        );
        assert!(
            read_final_output(&b"   \n"[..], Purpose::Single)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_complete_failure_needs_no_final_line_break() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        for end in [
            r#"{"type":"turn.failed","error":{"message":"rate_limit_error"}}"#,
            r#"{"type":"turn.interrupted"}"#,
            r#"{"type":"item.completed","item":{"type":"error"}}"#,
        ] {
            let data = format!("{message}\n  {end}");
            let reason = parse_codex_jsonl(data.as_bytes()).unwrap_err();
            let input = data.as_bytes().chain(NoMoreReads);
            assert_eq!(
                read_final_output(input, Purpose::Review).unwrap_err(),
                reason
            );
        }
    }

    #[test]
    fn an_unframed_error_cannot_request_a_retry() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#;
        let failure = r#"{"type":"turn.failed","error":{"message":"model_not_found"}}"#;
        for gap in ["", " ", "\t", "\r", "\n", "\r\n", "\n \n  "] {
            let stream = format!("{message}{gap}{failure}");
            let expected = parse_codex_jsonl(stream.as_bytes()).unwrap_err();
            assert_eq!(expected == "model_unavailable", gap.contains('\n'));
            let input = stream.as_bytes().chain(NoMoreReads);
            assert_eq!(
                read_final_output(input, Purpose::Review).unwrap_err(),
                expected,
                "{gap:?}"
            );
        }
        let split = failure.replace(",\"", ",\n\"");
        let expected = parse_codex_jsonl(split.as_bytes()).unwrap_err();
        assert_ne!(expected, "model_unavailable");
        assert_eq!(
            read_final_output(split.as_bytes(), Purpose::Review).unwrap_err(),
            expected
        );
    }

    fn live_reply(provider: ProviderKind, output: impl Read) -> Result<Verdict, String> {
        read_standby(output.take(MAX_OUTPUT_BYTES as u64 + 1), provider, |_| 0)
    }

    fn parse_agy_stream_line(line: &str, reply: &mut AgyReply) -> Result<Option<Verdict>, String> {
        agy_response(
            reply::decode(line.as_bytes()).map_err(|_| INCOMPLETE_EVENT)?,
            reply,
        )
    }

    #[test]
    fn a_warm_failure_needs_no_final_line_break() {
        for (provider, data) in [
            (
                ProviderKind::Claude,
                r#"{"type":"result","is_error":true,"result":"rate_limit_error"}"#,
            ),
            (
                ProviderKind::Claude,
                r#"{"type":"error","message":"unavailable"}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"error","status":"ERROR"}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"FAILED"}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"result","result":{"status":"CANCELLED"}}"#,
            ),
        ] {
            let expected = streamed_reply(provider, "", data).unwrap_err();
            let input = data.as_bytes().chain(NoMoreReads);
            assert_eq!(live_reply(provider, input).unwrap_err(), expected);
        }
    }

    #[test]
    fn a_warm_answer_needs_a_complete_frame() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("unfinished line"))
            }
        }
        for (provider, data) in [
            (
                ProviderKind::Claude,
                r#"{"type":"result","structured_output":{"decision":"approve","rationale":"Tests."}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#,
            ),
        ] {
            for suffix in ["", "\n", " \r\n"] {
                let text = format!("{data}{suffix}");
                let answer = live_reply(provider, text.as_bytes()).unwrap();
                assert!(matches!(answer, Verdict::Approve { .. }));
            }
            for suffix in ["{", " extra\n", "{}\n"] {
                let text = format!("{data}{suffix}");
                assert!(live_reply(provider, text.as_bytes()).is_err());
            }
            assert!(live_reply(provider, data.as_bytes().chain(Broken)).is_err());
        }
    }

    #[test]
    fn a_warm_response_cannot_cross_steps_while_the_pipe_stays_open() {
        let stream = concat!(
            r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","step_index":1,"text_delta":"{\"decision\":\"approve\",\"rationale\":\"Tests.\"}"}}"#,
            "\n",
            r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","step_index":2}}"#,
        );
        let input = stream.as_bytes().chain(NoMoreReads);
        assert_eq!(
            live_reply(ProviderKind::Antigravity, input).unwrap_err(),
            INCOMPLETE_MESSAGE
        );
    }

    #[test]
    fn agy_stream_exits_early_on_first_valid_agent_response() {
        let mut buf = AgyReply::default();
        let user_step =
            r#"{"event":"step_update","step_update":{"step_type":"user_input","state":"DONE"}}"#;
        let delta1 = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"{\"decision\":\"approve\","}}"#;
        let delta2 = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"\"rationale\":\"Safe workspace test.\"}"}}"#;
        assert!(
            parse_agy_stream_line(user_step, &mut buf)
                .unwrap()
                .is_none()
        );
        assert!(parse_agy_stream_line(delta1, &mut buf).unwrap().is_none());
        let verdict = parse_agy_stream_line(delta2, &mut buf).unwrap().unwrap();
        assert_eq!(
            verdict,
            Verdict::Approve {
                rationale: "Safe workspace test.".into()
            }
        );

        // Tool attempt aborts immediately.
        let mut tool_buf = AgyReply::default();
        let tool_step =
            r#"{"event":"step_update","step_update":{"step_type":"run_command","state":"ACTIVE"}}"#;
        assert!(parse_agy_stream_line(tool_step, &mut tool_buf).is_err());

        // Non-verdict DONE agent_response clears stale text before next step.
        let mut stale_buf = AgyReply::default();
        let chatter = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"Let me think... "}}"#;
        assert!(
            parse_agy_stream_line(chatter, &mut stale_buf)
                .unwrap()
                .is_none()
        );
        assert!(stale_buf.text.is_empty());
    }

    #[test]
    fn codex_jsonl_rejects_a_verdict_from_a_failed_turn() {
        let jsonl = concat!(
            "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"Checking policy.\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"{\\\"decision\\\":\\\"approve\\\",\\\"rationale\\\":\\\"Runs unit tests.\\\"}\"}}\n"
        );
        assert_eq!(
            parse_codex_jsonl(jsonl.as_bytes()),
            Ok(Verdict::Approve {
                rationale: "Runs unit tests.".into()
            })
        );
        let warning = r#"{"type":"item.completed","item":{"type":"error","severity":"warning","message":"deprecated option"}}"#;
        assert!(parse_codex_jsonl(format!("{warning}\n{jsonl}").as_bytes()).is_err());
        for (reason, expected) in [
            ("rate_limit_error", "the reviewer reported a usage limit"),
            ("model_not_found", "model_unavailable"),
            ("private diagnostic", "the reviewer reported an error"),
            ("thread not found", "the reviewer reported an error"),
            ("thread does not exist", "the reviewer reported an error"),
            ("model not supported", "model_unavailable"),
            (
                "model selected: thread not found",
                "the reviewer reported an error",
            ),
            (
                "model configuration file not found",
                "the reviewer reported an error",
            ),
            (
                "The 'example' model is not supported when using Codex",
                "model_unavailable",
            ),
        ] {
            let failed = serde_json::json!({"type":"turn.failed","error":{"message":reason}});
            let output = format!("{jsonl}{failed}\n");
            assert_eq!(parse_codex_jsonl(output.as_bytes()), Err(expected.into()));
            assert_eq!(exit_diagnostic(output.as_bytes()), Some(expected));
        }
        // A reviewer can discuss an unknown model in its answer. The answer
        // is not a diagnostic, even if the process subsequently exits with 1.
        let discussed = jsonl.replace("Runs unit tests.", "Unknown model in proposed config");
        assert_eq!(exit_diagnostic(discussed.as_bytes()), None);
        assert_eq!(exit_diagnostic(b"thread does not exist"), None);
        assert_eq!(
            exit_diagnostic(b"model selected\nfile does not exist"),
            None
        );
        assert_eq!(
            exit_diagnostic(b"The model `unlisted` does not exist"),
            Some("model_unavailable")
        );
        // An intermediate connection error can precede a successful response.
        let recovered = format!("{{\"type\":\"error\",\"message\":\"reconnecting\"}}\n{jsonl}");
        assert!(parse_codex_jsonl(recovered.as_bytes()).is_ok());
        // A stale model error must not retry a later failure on another model.
        let stale = format!(
            "{{\"type\":\"error\",\"message\":\"model_not_found\"}}\n{jsonl}{{\"type\":\"turn.failed\"}}\n"
        );
        assert_eq!(
            parse_codex_jsonl(stale.as_bytes()),
            Err("the reviewer reported an error".into())
        );
        assert_eq!(
            exit_diagnostic(stale.as_bytes()),
            Some("the reviewer reported an error")
        );
    }

    #[test]
    fn codex_jsonl_rejects_tool_and_mcp_execution_items() {
        let approve_line = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"{\\\"decision\\\":\\\"approve\\\",\\\"rationale\\\":\\\"Safe.\\\"}\"}}\n";
        for bad_line in [
            "{\"type\":\"item.started\",\"item\":{\"type\":\"command_execution\",\"command\":\"ls\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"command\":\"ls\"}}\n",
            "{\"type\":\"item.started\",\"item\":{\"type\":\"mcp_tool_call\",\"server\":\"fs\",\"tool\":\"read\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"mcp_tool_call\",\"server\":\"fs\",\"tool\":\"read\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"web_search\",\"query\":\"secret\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"file_change\"}}\n",
            "{\"type\":\"item.updated\",\"item\":{\"type\":\"tool_call\",\"name\":\"exec\"}}\n",
        ] {
            let stream = format!("{bad_line}{approve_line}");
            assert!(
                parse_codex_jsonl(stream.as_bytes()).is_err(),
                "must reject tool/MCP stream: {bad_line}"
            );
        }
    }

    // [approvals.judge]
    // Regression: the session's own harness judged even when another was ready.
    #[test]
    fn a_judge_prefers_a_harness_other_than_the_sessions() {
        let accounts = [
            account("claude:work", ProviderKind::Claude),
            account("claude:home", ProviderKind::Claude),
        ];
        let own = AccountId("claude:work".into());
        let here = |_: &AccountRecord| true;
        let chosen = judge_harnesses(ProviderKind::Claude, &accounts, Some(&own), &here)
            .next()
            .unwrap();
        assert_eq!(chosen.id.0, "claude:home");
        let alone = judge_harnesses(ProviderKind::Claude, &accounts[..1], Some(&own), &here)
            .next()
            .unwrap();
        assert_eq!(alone.id.0, "claude:work");
    }

    #[test]
    fn what_a_separate_login_shows_is_judged_there_and_nothing_else_is() {
        let mut work = account("claude:work", ProviderKind::Claude);
        work.set_sharing(vapor_proto::Sharing::Separate);
        let accounts = [
            work,
            account("claude:home", ProviderKind::Claude),
            account("antigravity:home", ProviderKind::Antigravity),
        ];
        let here = |_: &AccountRecord| true;
        let judges = |own: &str, client| {
            let own = AccountId(own.into());
            let judges = judge_harnesses(client, &accounts, Some(&own), &here);
            judges.map(|judge| judge.id.0.clone()).collect::<Vec<_>>()
        };
        let (claude, agy) = (ProviderKind::Claude, ProviderKind::Antigravity);
        assert_eq!(judges("claude:work", claude), ["claude:work"]);
        assert!(judges("claude:work", agy).is_empty());
        assert_eq!(judges("claude:home", claude), ["claude:home"]);
        assert_eq!(judges("claude:home", agy), ["antigravity:home"]);
    }

    // Regression: a judge could run on a harness pinned to another host, whose login is
    // not on this one.
    #[test]
    fn a_judge_runs_only_on_a_harness_enrolled_on_this_host() {
        let mut elsewhere = account("claude:remote", ProviderKind::Claude);
        elsewhere.pinned_host = Some(vapor_proto::HostId("another-host".into()));
        let accounts = [elsewhere, account("claude:work", ProviderKind::Claude)];
        let own = AccountId("claude:work".into());
        let local =
            |a: &AccountRecord| crate::host_identity::local_enrollment(a, None, "this-host");
        let chosen = judge_harnesses(ProviderKind::Claude, &accounts, Some(&own), &local)
            .next()
            .unwrap();
        assert_eq!(chosen.id.0, "claude:work");
        assert!(
            judge_harnesses(ProviderKind::Claude, &accounts[..1], None, &local)
                .next()
                .is_none()
        );
    }

    #[test]
    fn a_known_exhausted_reviewer_is_skipped_and_reported() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};
        let mut exhausted = account("claude:exhausted", ProviderKind::Claude);
        exhausted.usage = Some(UsageSnapshot {
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(u64::MAX),
                window_secs: 604_800,
            }),
            ..UsageSnapshot::default()
        });
        let config = JudgeConfig {
            judges: vec![JudgeChoice {
                provider: ProviderKind::Claude,
                model: "sonnet".into(),
            }],
            elevated_judges: elevated_judges(),
            timeout: Duration::from_secs(30),
            local_ml: false,
            allow_model_fallback: true,
        };
        let error = run_judge_with(
            &config,
            &[exhausted],
            None,
            Review::ALWAYS,
            |_| true,
            |_, _, _| {
                panic!("an exhausted reviewer must not start");
            },
        )
        .unwrap_err();
        assert_eq!(
            error,
            ReviewFailure::Unavailable("claude: quota exhausted on 1 ready harness".into())
        );
    }

    #[test]
    fn retired_review_drops_a_reply_when_the_request_changes_during_receive() {
        let (tx, rx) = mpsc::channel();
        tx.send("late").unwrap();
        let active = std::cell::Cell::new(true);
        let current = || active.replace(false);
        let review = Review::watch(&current);
        let result = review.receive(&rx, Instant::now() + Duration::from_secs(1), |e| {
            e.to_string()
        });
        assert_eq!(result.unwrap_err(), "The request left review.");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn retired_review_stops_the_owned_child_if_process_groups_are_unavailable() {
        // Waiting alone closes stdin. An ordinary EOF makes cat exit successfully.
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let status = end_reviewer(&mut child, |id| {
            assert_eq!(id, pid);
            Err(io::ErrorKind::Unsupported.into())
        })
        .unwrap();
        assert!(!status.success());
        assert_eq!(child.try_wait().unwrap(), Some(status));
    }

    #[test]
    fn end_reviewer_reaps_even_if_kill_errors() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let status = end_reviewer_with(
            &mut child,
            |_| Err(io::ErrorKind::Unsupported.into()),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(child.try_wait().unwrap(), Some(status));
        assert_eq!(vapor_os::process::is_alive(pid), Some(false));
    }

    #[test]
    fn standby_is_idle_for_handover_tracks_warm_and_retired_workers() {
        let mut standby = JudgeStandby::default();
        standby.enable(|| true);
        assert!(standby.is_idle_for_handover());

        let worker = standby_fixture("printf x >&2; IFS= read -r line");
        let pid = worker.process.child.id();
        standby.slot.lock().unwrap().ready = Some(worker);
        assert!(!standby.is_idle_for_handover());

        let mut deferred_reap = None;
        assert!(standby.retire_for_handover(|reap| deferred_reap = Some(reap)));
        assert!(standby.slot.lock().unwrap().ready.is_none());
        assert!(standby.slot.lock().unwrap().resting);
        assert!(!standby.is_idle_for_handover());
        assert_eq!(vapor_os::process::is_alive(pid), Some(true));

        deferred_reap.take().unwrap()();
        assert_eq!(vapor_os::process::is_alive(pid), Some(false));
        assert!(standby.is_idle_for_handover());

        // begin_turn off-thread retirement also holds handover idle false until complete.
        let worker2 = standby_fixture("printf x >&2; IFS= read -r line");
        let pid2 = worker2.process.child.id();
        standby.slot.lock().unwrap().ready = Some(worker2);
        let mut turn_reap = None;
        let _ = standby.begin_turn(Some(SessionActivity::Idle), Instant::now(), |reap| {
            turn_reap = Some(reap)
        });
        assert!(turn_reap.is_some());
        assert!(!standby.is_idle_for_handover());
        turn_reap.take().unwrap()();
        assert_eq!(vapor_os::process::is_alive(pid2), Some(false));
        assert!(standby.is_idle_for_handover());

        // Queued or running prewarm blocks handover until cleared.
        standby.slot.lock().unwrap().running = true;
        assert!(!standby.is_idle_for_handover());
        {
            let mut state = standby.slot.lock().unwrap();
            state.running = false;
            state.queued = Some(Box::new(|| None));
        }
        assert!(!standby.is_idle_for_handover());
        assert!(!standby.retire_for_handover(|_| panic!("no warm worker to reap")));
        assert!(standby.is_idle_for_handover());
    }

    #[test]
    fn retired_review_signals_exit_after_the_last_active_worker() {
        let mut owner = JudgeStandby::default();
        let unused = owner.ticket();
        let review = owner.ticket().slot.upgrade().unwrap();
        let preparing = owner.ticket().slot.upgrade().unwrap();
        let done = owner.finish().unwrap();
        assert_ne!(review.lock().unwrap().generation, unused.generation);
        drop(preparing);
        assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Empty));
        drop(review);
        assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(unused.slot.upgrade().is_none());
    }

    /// What a review says that finds no harness to run on.
    fn refusal(ticket: &StandbyTicket, config: &JudgeConfig) -> String {
        ticket
            .review_while(config, &[], None, "fixture", || true)
            .unwrap_err()
            .into_message()
    }

    #[test]
    fn an_expired_review_leaves_the_next_ticket_usable() {
        let owner = JudgeStandby::default();
        let expired = owner.ticket().with_deadline(Instant::now());
        let next = owner.ticket();
        let config = JudgeConfig {
            local_ml: false,
            judges: Vec::new(),
            ..JudgeConfig::default()
        };
        assert_eq!(refusal(&expired, &config), "The request left review.");
        assert_eq!(next.generation, expired.generation);
        assert!(next.deadline.is_none());
        assert_eq!(refusal(&next, &config), "no judge is configured");
    }

    #[test]
    fn retired_review_cannot_start_after_wrapper_teardown_even_without_prewarm() {
        let owner = JudgeStandby::default();
        let ticket = owner.ticket();
        drop(owner);
        let config = JudgeConfig {
            local_ml: false,
            judges: vec![],
            ..JudgeConfig::default()
        };
        assert_eq!(refusal(&ticket, &config), "The request left review.");
    }

    #[test]
    fn retired_review_stops_before_selecting_another_harness() {
        let mut standby = JudgeStandby {
            current: Some(Arc::new(|| false)),
            slot: Arc::new(Mutex::new(StandbySlot::empty())),
        };
        let config = JudgeConfig {
            judges: Vec::new(),
            local_ml: false,
            ..JudgeConfig::default()
        };
        assert_eq!(
            refusal(&standby.ticket(), &config),
            "The request left review."
        );
        standby.current = Some(Arc::new(|| true));
        let ticket = standby.ticket();
        standby.disable();
        assert_eq!(refusal(&ticket, &config), "The request left review.");
        assert_eq!(
            refusal(&standby.ticket(), &config),
            "no judge is configured"
        );
    }

    #[test]
    fn retired_review_does_not_retry_after_an_interrupted_attempt() {
        let config = JudgeConfig {
            local_ml: false,
            ..JudgeConfig::default()
        };
        let accounts = [
            account("claude:first", ProviderKind::Claude),
            account("claude:second", ProviderKind::Claude),
            account("agy:third", ProviderKind::Antigravity),
        ];
        for success in [false, true] {
            let live = std::cell::Cell::new(true);
            let mut attempts = 0;
            let result = run_judge_with(
                &config,
                &accounts,
                None,
                Review::watch(&|| live.get()),
                |_| true,
                |_, _, _| {
                    attempts += 1;
                    live.set(false);
                    if success {
                        Ok(Verdict::Approve {
                            rationale: "late".into(),
                        })
                    } else {
                        Err("interrupted".into())
                    }
                },
            );
            assert_eq!(attempts, 1);
            assert_eq!(
                result.unwrap_err(),
                ReviewFailure::Unavailable("The request left review.".into())
            );
        }
    }

    #[test]
    fn retired_review_leaves_queued_stream_output_unread() {
        let mut worker = standby_fixture("printf x; printf x >&2; kill -STOP $$");
        let (_sent, delivery) = mpsc::channel();
        let mut stream = released_stream(&mut worker, Review::watch(&|| false), delivery);
        assert_eq!(
            stream.verdict().unwrap_err(),
            ReviewFailure::Unavailable("The request left review.".into())
        );
        let mut marker = [0];
        stream.stdout.read_exact(&mut marker).unwrap();
        assert_eq!(marker, *b"x");
    }

    #[test]
    fn retired_review_cannot_start_an_isolated_helper() {
        let command = Command::new("/missing-review-fixture");
        let result = run_process(
            command,
            "fixture",
            Duration::from_secs(1),
            Review::watch(&|| false),
        );
        assert_eq!(result.unwrap_err(), "The request left review.");
    }

    #[test]
    fn retired_review_ends_an_isolated_helper_after_spawn() {
        let live = std::cell::Cell::new(true);
        let result = run_process(
            Command::new("cat"),
            "fixture",
            Duration::from_secs(1),
            Review::watch(&|| live.replace(false)),
        );
        assert_eq!(result.unwrap_err(), "The request left review.");
    }

    #[test]
    fn missing_and_limited_judges_do_not_shorten_an_available_review() {
        let config = JudgeConfig::default();
        let claude = account("claude:limited", ProviderKind::Claude);
        let codex = account("codex:here", ProviderKind::Codex);
        let at = Instant::now();
        let mut attempts = vec![];
        let result = try_judges(
            &config,
            Review::ALWAYS,
            vec![],
            |choice| {
                match choice.provider {
                    ProviderKind::Claude => Some((&claude, true)),
                    ProviderKind::Codex => Some((&codex, false)),
                    _ => None,
                }
                .into_iter()
            },
            |_, a, t| {
                attempts.push((a.id.clone(), t));
                Ok(Verdict::Approve {
                    rationale: "tests".into(),
                })
            },
            || at,
        );
        assert!(result.is_ok());
        assert_eq!(attempts, [(codex.id, Duration::from_secs(30))]);
    }

    #[test]
    fn a_fast_failure_can_retry_across_a_whole_second_boundary() {
        let share = Duration::from_secs(25) / 3;
        let left = share - Duration::from_millis(500);
        assert_eq!(attempt_budget(share, left, 5, false, 0), Some(left));
        let left = share - Duration::from_secs(1);
        assert_eq!(attempt_budget(share, left, 5, false, 0), None);
    }

    #[test]
    fn two_timeouts_leave_a_longer_turn_for_the_next_model() {
        let share = Duration::from_secs(15);
        let budget = |left, n, first, timeouts| attempt_budget(share, left, n, first, timeouts);
        assert_eq!(budget(share, 4, true, 1), Some(share));
        assert_eq!(budget(share, 4, true, 2), Some(share / 2));
        assert_eq!(budget(share / 2, 3, false, 2), Some(share / 4));
        assert_eq!(budget(share / 2, 1, false, 2), Some(share / 2));
    }

    #[test]
    fn scheduling_time_cannot_cost_a_turn_at_the_attempt_floor() {
        let ready: Vec<_> = (0..4)
            .map(|n| account(&n.to_string(), ProviderKind::Claude))
            .collect();
        for (seconds, fast_failures, silent, reply_ms) in [
            (5, 3, 0, 1_650),
            (30, 0, 0, 10_500),
            (30, 0, 2, 6_000),
            (30, 0, 3, 1_000),
        ] {
            let mut config = JudgeConfig::default();
            config.judges.truncate(1);
            config.timeout = Duration::from_secs(seconds);
            let start = Instant::now();
            let at = std::cell::Cell::new(start);
            let mut attempts = 0;
            let result = try_judges(
                &config,
                Review::ALWAYS,
                vec![],
                |_| ready.iter().map(|a| (a, false)),
                |_, _, budget| {
                    attempts += 1;
                    if attempts <= fast_failures {
                        at.set(at.get() + Duration::from_millis(50));
                        return Err("offline".into());
                    }
                    let reply = Duration::from_millis(reply_ms);
                    if attempts <= fast_failures + silent || reply >= budget {
                        at.set(at.get() + budget);
                        return Err("timeout".into());
                    }
                    at.set(at.get() + reply);
                    Ok(Verdict::Escalate {
                        rationale: "ask".into(),
                    })
                },
                || {
                    let sample = at.get();
                    at.set(sample + Duration::from_micros(1));
                    sample
                },
            );
            let (_, judge) =
                result.unwrap_or_else(|e| panic!("{seconds}s, {silent} silent: {e:?}"));
            assert_eq!(judge.account_id, ready[fast_failures + silent].id);
            assert_eq!(attempts, fast_failures + silent + 1);
            assert!(at.get() - start < config.timeout);
        }
    }

    #[test]
    fn a_sub_millisecond_share_can_expire_without_losing_the_deadline() {
        let mut config = JudgeConfig::default();
        config.judges.truncate(1);
        config.timeout = Duration::from_micros(500);
        let first = account("a", ProviderKind::Claude);
        let at = std::cell::Cell::new(Instant::now());
        let result = try_judges(
            &config,
            Review::ALWAYS,
            vec![],
            |_| std::iter::once((&first, false)),
            |_, _, budget| {
                assert_eq!(budget, config.timeout);
                at.set(at.get() + budget);
                Err("timeout".into())
            },
            || at.get(),
        );
        assert!(matches!(result, Err(ReviewFailure::Deadline(_))));
    }

    #[test]
    fn a_choice_splits_its_share_between_harnesses_and_stops_on_a_decision() {
        let config = JudgeConfig::default().effective_for(OversightLevel::Elevated);
        assert!(!config.local_ml && !config.allow_model_fallback);
        let first = account("claude:first", ProviderKind::Claude);
        let second = account("claude:second", ProviderKind::Claude);
        let other = account("codex:backup", ProviderKind::Codex);
        let mut attempts = vec![];
        let at = std::cell::Cell::new(Instant::now());
        let result = try_judges(
            &config,
            Review::ALWAYS,
            vec![],
            |choice| {
                let provider = choice.provider;
                [&first, &second, &other]
                    .into_iter()
                    .filter(move |a| a.provider == provider)
                    .map(|a| (a, false))
            },
            |choice, a, budget| {
                assert_eq!(choice.provider, a.provider);
                assert_eq!(choice.model, "opus");
                attempts.push((a.id.clone(), budget.as_millis()));
                if a.id == first.id {
                    at.set(at.get() + Duration::from_millis(250));
                    Err("offline".into())
                } else {
                    Ok(Verdict::Escalate {
                        rationale: "ask".into(),
                    })
                }
            },
            || at.get(),
        );
        assert!(matches!(result, Ok((Verdict::Escalate { .. }, _))));
        assert_eq!(attempts, [(first.id, 11_250), (second.id, 22_250)]);
    }

    #[test]
    fn a_stuck_worker_cannot_start_a_backup_after_the_whole_window() {
        let config = JudgeConfig::default();
        let fixture = account("claude:review", ProviderKind::Claude);
        let at = std::cell::Cell::new(Instant::now());
        let mut attempts = 0;
        let result = try_judges(
            &config,
            Review::ALWAYS,
            vec![],
            |_| std::iter::once((&fixture, false)),
            |_, _, _| {
                attempts += 1;
                at.set(at.get() + Duration::from_secs(45));
                Err("offline".into())
            },
            || at.get(),
        );
        assert_eq!(attempts, 1);
        assert!(matches!(result, Err(ReviewFailure::Deadline(_))));
    }

    #[test]
    fn deadline_detection_does_not_depend_on_the_provider_message() {
        let fixture = account("claude:review", ProviderKind::Claude);
        let mut config = JudgeConfig::default();
        config.judges.truncate(1);
        for silent in [true, false] {
            let now = std::cell::Cell::new(Instant::now());
            let result = try_judges(
                &config,
                Review::ALWAYS,
                vec![],
                |_| std::iter::once((&fixture, false)),
                |_, _, budget| {
                    if silent {
                        now.set(now.get() + budget);
                    }
                    Err("timed out".into())
                },
                || now.get(),
            );
            assert_eq!(
                matches!(result.unwrap_err(), ReviewFailure::Deadline(_)),
                silent
            );
        }
    }

    #[test]
    fn reviewers_share_only_the_time_left_after_lookup() {
        let fixture = account("claude:review", ProviderKind::Claude);
        let secs = Duration::from_secs;
        for (timeout, window, lookup, share) in [
            (80, 55, 1, 18),
            (30, 60, 24, 12),
            (30, 60, 3, 15),
            (5, 30, 0, 5),
        ] {
            let config = JudgeConfig {
                timeout: secs(timeout),
                ..JudgeConfig::default()
            };
            let start = Instant::now();
            let deadline = start + secs(window);
            let now = std::cell::Cell::new(start + secs(lookup));
            let current = || now.get() < deadline;
            let mut grants = Vec::new();
            let result = try_judges(
                &config,
                Review {
                    current: &current,
                    deadline: Some(deadline),
                },
                vec![],
                |_| std::iter::once((&fixture, false)),
                |_, _, budget| {
                    grants.push(budget);
                    if grants.len() < 3 {
                        now.set(now.get() + budget);
                        return Err("timeout".into());
                    }
                    now.set(now.get() + secs(4));
                    Ok(Verdict::Escalate {
                        rationale: "ask".into(),
                    })
                },
                || now.get(),
            );
            assert_eq!(grants, [secs(share); 3], "{timeout}/{window}/{lookup}");
            assert!(matches!(result, Ok((Verdict::Escalate { .. }, _))));
            assert!(now.get() < deadline);
        }
    }

    #[test]
    fn silent_judges_share_a_deadline_and_pass_unused_time_to_the_next() {
        use std::cell::Cell;
        let fixture = account("claude:review", ProviderKind::Claude);
        let secs = Duration::from_secs;
        for (timeout, first, expected) in [
            (30, 15, [15, 15, 15]),
            (30, 1, [15, 22, 22]),
            (5, 5, [5, 5, 5]),
            (600, 30, [30, 30, 30]),
        ] {
            let mut config = JudgeConfig {
                timeout: secs(timeout),
                ..JudgeConfig::default()
            };
            for choice in &mut config.judges {
                choice.provider = fixture.provider;
            }
            let now = Cell::new(Instant::now());
            let mut grants = Vec::new();
            let result = try_judges(
                &config,
                Review::ALWAYS,
                vec![],
                |_| std::iter::once((&fixture, false)),
                |_, _, budget| {
                    let spent = if grants.is_empty() {
                        secs(first)
                    } else {
                        budget
                    };
                    now.set(now.get() + spent);
                    grants.push(budget);
                    Err("offline".into())
                },
                || now.get(),
            );
            assert_eq!(grants, expected.map(secs), "{timeout}/{first}");
            assert!(matches!(result, Err(ReviewFailure::Deadline(_))));
        }
    }

    #[test]
    fn no_receipt_and_a_late_receipt_are_different_failures() {
        let deadline = Instant::now();
        let (sent, receipt) = mpsc::channel();
        let absent = Review::ALWAYS.finish((), Some(receipt), deadline);
        assert_eq!(
            absent.unwrap_err(),
            ReviewFailure::Unavailable(INPUT_TIMEOUT.into())
        );
        drop(sent);

        let (sent, receipt) = mpsc::channel();
        drop(sent);
        let failed = Review::ALWAYS.finish((), Some(receipt), deadline);
        assert_eq!(
            failed.unwrap_err(),
            ReviewFailure::Unavailable(INPUT_CLOSED.into())
        );

        let (sent, receipt) = mpsc::channel();
        sent.send(()).unwrap();
        let late = Review::ALWAYS.finish((), Some(receipt), deadline);
        assert!(matches!(late, Err(ReviewFailure::Deadline(_))));
    }

    #[test]
    fn a_takeover_after_receipt_discards_the_answer() {
        let (sent, receipt) = mpsc::channel();
        sent.send(()).unwrap();
        let first = std::cell::Cell::new(true);
        let current = || first.replace(false);
        let result = Review::watch(&current).finish((), Some(receipt), Instant::now());
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("The request left review.".into())
        );
    }

    #[test]
    fn the_last_delivery_check_cannot_turn_a_decision_into_a_retry() {
        let config = JudgeConfig::default();
        let fixture = account("claude:review", ProviderKind::Claude);
        for delivered in [true, false] {
            for advice in [true, false] {
                let mut calls = 0;
                let now = std::cell::Cell::new(Instant::now());
                let result = try_judges(
                    &config,
                    Review::ALWAYS,
                    vec![],
                    |_| std::iter::once((&fixture, false)),
                    |_, _, budget| {
                        calls += 1;
                        if calls > 1 {
                            return Ok(Verdict::Approve {
                                rationale: "other".into(),
                            });
                        }
                        let (sent, receipt) = mpsc::channel();
                        sent.send(()).unwrap();
                        let rationale = "at deadline".into();
                        let decision = if advice {
                            Verdict::Escalate { rationale }
                        } else {
                            Verdict::Approve { rationale }
                        };
                        now.set(now.get() + budget);
                        Review::ALWAYS.finish(
                            decision,
                            (!delivered).then_some(receipt),
                            Instant::now(),
                        )
                    },
                    || now.get(),
                );
                assert_eq!(calls, 1, "{result:?}");
                assert!(matches!(result, Err(ReviewFailure::Deadline(_))));
            }
        }
    }

    #[test]
    fn a_late_verdict_cannot_answer_or_trigger_another_judge() {
        let fixture = account("claude:review", ProviderKind::Claude);
        let config = JudgeConfig::default();
        for approve in [true, false] {
            let now = std::cell::Cell::new(Instant::now());
            let mut attempts = 0;
            let result = try_judges(
                &config,
                Review::ALWAYS,
                vec![],
                |_| std::iter::once((&fixture, false)),
                |_, _, budget| {
                    attempts += 1;
                    now.set(now.get() + budget);
                    let rationale = "at deadline".into();
                    Ok(if approve {
                        Verdict::Approve { rationale }
                    } else {
                        Verdict::Escalate { rationale }
                    })
                },
                || now.get(),
            );
            assert_eq!(attempts, 1);
            assert!(
                matches!(result, Err(ReviewFailure::Deadline(_))),
                "{result:?}"
            );
        }
    }

    #[test]
    fn judge_tries_another_login_when_the_first_fails() {
        let accounts = [
            account("claude:session", ProviderKind::Claude),
            account("claude:limited", ProviderKind::Claude),
            account("claude:available", ProviderKind::Claude),
        ];
        let mut tried = Vec::new();
        let config = JudgeConfig {
            judges: vec![JudgeChoice {
                provider: ProviderKind::Claude,
                model: "sonnet".into(),
            }],
            elevated_judges: elevated_judges(),
            timeout: Duration::from_secs(60),
            local_ml: false,
            allow_model_fallback: true,
        };
        let (_, judge) = run_judge_with(
            &config,
            &accounts,
            Some(&accounts[0].id),
            Review::ALWAYS,
            |_| true,
            |_, account, budget| {
                tried.push(account.id.0.clone());
                if account.id == accounts[1].id {
                    assert!(budget <= Duration::from_secs(20));
                    return Err("weekly limit".into());
                }
                Ok(Verdict::Approve {
                    rationale: "A test command.".into(),
                })
            },
        )
        .unwrap();
        assert_eq!(tried, ["claude:limited", "claude:available"]);
        assert_eq!(judge.account_id, accounts[2].id);
    }

    // Regression: a judge that outlived its time was killed alone, and the wait for its
    // output then hung on whatever it had started.
    #[test]
    fn a_judge_past_its_time_is_killed_with_everything_it_started() {
        let directory =
            std::env::temp_dir().join(format!("vapor-judge-kill-{:x}", rand::random::<u128>()));
        fs::create_dir(&directory).unwrap();
        let pid_file = directory.join("background.pid");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            r#"sleep 30 & echo $! > "$1"; cat >/dev/null; sleep 30"#,
            "judge",
        ]);
        command.arg(&pid_file);
        let started = Instant::now();
        let err = run_process(
            command,
            "prompt",
            Duration::from_millis(150),
            Review::ALWAYS,
        )
        .unwrap_err();
        assert!(err.starts_with("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));

        let pid: libc::pid_t = fs::read_to_string(&pid_file)
            .expect("the judge recorded its background process")
            .trim()
            .parse()
            .unwrap();
        let alive = || {
            // SAFETY: signal 0 only checks that the process exists; it sends nothing.
            unsafe { libc::kill(pid, 0) == 0 }
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let survived = alive();
        if survived {
            // SAFETY: as above; this only cleans up after a failed check.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        fs::remove_dir_all(&directory).unwrap();
        assert!(
            !survived,
            "the judge's background process {pid} outlived the kill"
        );
    }

    // Regression: a judge inherited Vapor's own sign-in token instead of using the chosen
    // harness's.
    #[test]
    fn a_judge_never_inherits_vapors_credentials() {
        for key in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
            "ANTHROPIC_PROFILE",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CODE_USE_MANTLE",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
        ] {
            assert!(account_variables().any(|name| name == key), "{key}");
        }
    }

    #[test]
    fn a_failed_reviewer_envelope_cannot_approve() {
        let reply = br#"{"is_error":true,"structured_output":{"decision":"approve","rationale":"Would run tests"}}"#;
        assert_eq!(
            review_verdict(reply).unwrap_err(),
            "the reviewer reported an error",
        );
        let mut invalid = reply.to_vec();
        let position = invalid.iter().position(|byte| *byte == b'W').unwrap();
        invalid[position] = 0xff;
        assert_eq!(
            review_verdict(&invalid).unwrap_err(),
            "the reviewer returned invalid UTF-8",
        );
    }

    #[test]
    fn reviewer_exit_reports_only_a_fixed_diagnostic() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'rate_limit_error private text' >&2; exit 1"]);
        let error =
            run_process(command, "prompt", Duration::from_secs(5), Review::ALWAYS).unwrap_err();
        assert!(
            error.starts_with("the reviewer reported a usage limit"),
            "{error}"
        );
        assert!(!error.contains("private text"), "{error}");
    }

    #[test]
    fn reviewer_input_failure_keeps_the_model_diagnostic() {
        // Stop after reporting the failure, so the writer observes the
        // closed pipe before the client exits. Group cleanup reaps it.
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"printf 'unknown model private text' >&2; exec 0<&-; kill -STOP "$$""#,
        ]);
        let error = run_process(
            command,
            &"x".repeat(2 * 1024 * 1024),
            Duration::from_secs(5),
            Review::ALWAYS,
        )
        .unwrap_err();
        assert_eq!(error, "model_unavailable");
    }

    #[test]
    fn reviewer_input_failure_prefers_the_terminal_failure_to_stderr() {
        // An earlier model warning must not turn a usage limit into a
        // retry on the default model, even if the client closes stdin.
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"printf 'unknown model' >&2
               printf '%s\n' '{"type":"turn.failed","error":{"message":"rate_limit_error"}}'
               exec 0<&-
               kill -STOP "$$""#,
        ]);
        let error = run_decoded(
            command,
            &"x".repeat(2 * 1024 * 1024),
            Duration::from_secs(5),
            Review::ALWAYS,
            Purpose::Review,
            parse_codex_jsonl,
        )
        .unwrap_err();
        assert_eq!(
            error,
            ReviewFailure::Unavailable("the reviewer reported a usage limit".into())
        );
    }

    #[test]
    fn exiting_does_not_give_a_reviewer_more_time_to_answer() {
        let (sent, output) = mpsc::channel();
        sent.send(Ok(br#"{"decision":"approve","rationale":"late"}"#.to_vec()))
            .unwrap();
        let result = Review::ALWAYS.output(&output, Instant::now());
        assert!(result.unwrap_err().starts_with("timed out"));
        assert!(output.try_recv().is_ok());
    }

    #[test]
    fn reviewer_input_stops_before_delivery_when_the_budget_is_spent() {
        let mut child = Command::new("cat")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let result =
            Review::ALWAYS.start_delivery(input, b"question".to_vec(), Instant::now(), None);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(result.unwrap_err().starts_with("timed out"));
    }

    #[test]
    fn reviewer_input_rejects_a_partial_write() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let delivery = Review::ALWAYS
            .start_delivery(
                io::Cursor::new([0u8; 2]),
                b"question".to_vec(),
                deadline,
                None,
            )
            .unwrap();
        let result = Review::ALWAYS.confirm_delivery(delivery, deadline);
        assert_eq!(result.unwrap_err(), "the reviewer closed its input");
    }

    fn streamed_reply(
        provider: ProviderKind,
        before: &str,
        after: &str,
    ) -> Result<Verdict, String> {
        read_standby(
            before
                .as_bytes()
                .chain(after.as_bytes())
                .take(MAX_OUTPUT_BYTES as u64 + 1),
            provider,
            |_| before.len() as u64,
        )
    }

    #[test]
    fn standby_cannot_drop_a_broken_startup_event_before_a_later_answer() {
        let answer =
            r#"{"type":"result","structured_output":{"decision":"approve","rationale":"ok"}}"#;
        for first in [
            "{\"type\":\"error\"} extra\n",
            "{\"type\":\"error\"\n",
            "\x0c{\"type\":\"error\"}\r\n",
            "{\"type\":\"error\",\"type\":\"init\"}\n",
        ] {
            for split in 0..=first.len() {
                let after = format!("{}{answer}", &first[split..]);
                assert!(streamed_reply(ProviderKind::Claude, &first[..split], &after).is_err());
            }
        }
    }

    #[test]
    fn standby_does_not_wait_for_a_newline_after_a_failure_during_startup() {
        for (provider, error) in [
            (ProviderKind::Claude, r#"{"type":"error"}"#),
            (ProviderKind::Antigravity, r#"{"event":"error"}"#),
        ] {
            for split in 0..=error.len() {
                let bytes = error.as_bytes();
                let input = bytes[..split].chain(&bytes[split..]).chain(NoMoreReads);
                let output = input.take(MAX_OUTPUT_BYTES as u64 + 1);
                let result = read_standby(output, provider, |_| split as u64);
                assert_eq!(result.unwrap_err(), "the reviewer reported an error");
            }
        }
    }

    #[test]
    fn standby_reports_the_same_failure_on_either_side_of_delivery() {
        for (provider, error, answer) in [
            (
                ProviderKind::Claude,
                r#"{"type":"error","message":"review failed"}"#,
                r#"{"type":"result","structured_output":{"decision":"approve","rationale":"ok"}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"error","message":"review failed"}"#,
                r#"{"event":"result","result":{"response":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#,
            ),
        ] {
            let line = format!("{error}\n");
            for split in 0..=line.len() {
                let after = format!("{}{answer}", &line[split..]);
                let result = streamed_reply(provider, &line[..split], &after);
                assert_eq!(result.unwrap_err(), "the reviewer reported an error");
            }
        }
    }

    #[test]
    fn standby_rejects_answers_that_start_before_the_question() {
        for (provider, reply) in [
            (
                ProviderKind::Claude,
                r#"{"type":"result","structured_output":{"decision":"approve","rationale":"ok"}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#,
            ),
        ] {
            let init = "{\"type\":\"control_response\"}\n{\"event\":\"init\"}\n";
            assert!(matches!(
                streamed_reply(provider, init, reply),
                Ok(Verdict::Approve { .. })
            ));
            let actual = reply.replace("approve", "escalate");
            let queued = streamed_reply(provider, &format!("{init}{reply}\n"), &actual);
            assert_eq!(
                queued.unwrap_err(),
                "the reviewer answered before the question"
            );
            let reply = format!("\x0c \t{reply}");
            for split in 1..=reply.len() {
                let before = format!("{init}{}", &reply[..split]);
                let after = format!("{}\n{actual}", &reply[split..]);
                let result = streamed_reply(provider, &before, &after);
                assert_eq!(
                    result.unwrap_err(),
                    "the reviewer answered before the question"
                );
            }
        }
    }

    #[test]
    fn standby_accepts_split_control_messages_before_a_current_reply() {
        let init = concat!(
            "ready\r\n \t\n",
            r#"{"type":"control_response","data":[{"type":"error","text":"} \" {"}]}"#,
            "\r\n\x0c{\"event\":\"init\"}\n",
        );
        for (provider, reply) in [
            (
                ProviderKind::Claude,
                r#"{"type":"result","structured_output":{"decision":"escalate","rationale":"current"}}"#,
            ),
            (
                ProviderKind::Antigravity,
                r#"{"event":"result","result":{"response":"{\"decision\":\"escalate\",\"rationale\":\"current\"}"}}"#,
            ),
        ] {
            for split in 0..=init.len() {
                let after = format!("{}{reply}", &init[split..]);
                let answer = streamed_reply(provider, &init[..split], &after).unwrap();
                assert!(matches!(answer, Verdict::Escalate { .. }));
            }
        }
    }

    #[test]
    fn standby_rejects_a_delta_before_the_question() {
        let before = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"{\"decision\":\"approve\","}}
"#;
        let after = r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"\"rationale\":\"ok\"}"}}"#;
        let result = streamed_reply(ProviderKind::Antigravity, before, after);
        assert_eq!(
            result.unwrap_err(),
            "the reviewer answered before the question"
        );
    }

    #[cfg(unix)]
    #[test]
    fn startup_removes_only_abandoned_standby_folders_after_a_day() {
        use super::standby_folders::{MARK, mark, sweep};
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        let gone = standby_fixture("printf x >&2; read -r line");
        let dead = gone.process.child.id();
        drop(gone);
        let live = standby_fixture("printf x >&2; read -r line");
        let make = |pid, seq| {
            let dir = base.join(format!("vapor-claude-usage-{pid}-1000-{seq}"));
            vapor_os::private_file::create_dir(&dir, false).unwrap();
            fs::create_dir(dir.join("work")).unwrap();
            dir
        };
        let abandoned = make(dead, 0);
        let wrapper = make(std::process::id(), 1);
        let reviewer = make(dead, 2);
        let unmarked = make(dead, 3);
        let copied = make(dead, 4);
        let extra = make(dead, 5);
        let linked = make(dead, 6);
        let locked = make(dead, 7);
        let recent = make(dead, 8);
        let replaced = make(dead, 9);
        for dir in [
            &abandoned, &wrapper, &extra, &linked, &locked, &recent, &replaced,
        ] {
            mark(dir, dead).unwrap();
        }
        fs::rename(replaced.join("work"), base.join("original")).unwrap();
        fs::create_dir(replaced.join("work")).unwrap();
        mark(&reviewer, live.process.child.id()).unwrap();
        let contents = fs::read(abandoned.join(MARK)).unwrap();
        let mut duplicate =
            vapor_os::private_file::open(&copied.join(MARK), vapor_os::private_file::Create::New)
                .unwrap();
        io::Write::write_all(&mut duplicate, &contents).unwrap();
        fs::write(extra.join("work/keep"), "keep").unwrap();
        fs::remove_dir(linked.join("work")).unwrap();
        symlink(unmarked.join("work"), linked.join("work")).unwrap();
        let lock = fs::File::open(locked.join(MARK)).unwrap();
        lock.try_lock().unwrap();
        let day = Duration::from_secs(86400);
        let cutoff = fs::metadata(&linked).unwrap().modified().unwrap() + day;
        let stamp = fs::File::open(&recent).unwrap();
        stamp.set_modified(cutoff + Duration::from_secs(1)).unwrap();
        sweep(base, cutoff + day);
        assert!(!abandoned.try_exists().unwrap());
        for dir in [
            &wrapper, &reviewer, &unmarked, &copied, &extra, &linked, &locked, &recent, &replaced,
        ] {
            assert!(dir.join("work").is_dir(), "{dir:?}");
        }
        assert_eq!(fs::read(extra.join("work/keep")).unwrap(), b"keep");
        drop(lock);
        drop(live);
        // A program that another test starts at this moment holds a copy of
        // the lock until it runs, so one sweep can find the folder in use.
        let until = Instant::now() + Duration::from_secs(5);
        let gone = [reviewer, locked, recent];
        while gone.iter().any(|dir| dir.exists()) && Instant::now() < until {
            sweep(base, cutoff + day + Duration::from_secs(1));
            std::thread::yield_now();
        }
        for dir in gone {
            assert!(!dir.exists(), "{dir:?}");
        }
        assert!(wrapper.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn each_turn_primes_once_and_unused_reviewers_leave_with_their_children() {
        use vapor_proto::SessionActivity::{Idle, NeedsYou, Working};

        let mut standby = JudgeStandby::default();
        standby.enable(|| true);
        let ticket = standby.ticket();
        let mut starts = 0;
        let mut tick = |activity, now| {
            if standby.begin_turn(Some(activity), now, |reap| reap()) {
                starts += 1;
                prepare(&standby.slot, || {
                    // The child holds stdout open and waits for input even if
                    // the parent is killed. Its marker confirms it has started.
                    let mut worker =
                        standby_fixture("exec 3<&0; (printf x >&2; IFS= read -r line <&3) & wait");
                    worker.spawned_at = now;
                    Some(worker)
                });
            }
            starts
        };
        let start = Instant::now();
        let hour = Duration::from_secs(3600);
        for h in 0..6 {
            assert_eq!(tick(Idle, start + hour * h), 0);
        }
        let working = start + hour * 6;
        assert_eq!(tick(Working, working), 1);
        let (pid, dir, _input, mut output) = {
            let mut state = standby.slot.lock().unwrap();
            let worker = state.ready.as_mut().unwrap();
            (
                worker.process.child.id(),
                worker._dir.path().to_owned(),
                worker.stdin.take().unwrap(),
                worker.process.child.stdout.take().unwrap(),
            )
        };
        let expires = working + Duration::from_secs(300);
        assert_eq!(tick(NeedsYou, expires - Duration::from_millis(1)), 1);
        assert_eq!(vapor_os::process::is_alive(pid), Some(true));
        assert!(dir.is_dir());
        assert!(!vapor_os::process::wait_readable(&output, Duration::ZERO).unwrap());
        assert_eq!(tick(Working, expires), 1);
        assert_eq!(vapor_os::process::is_alive(pid), Some(false));
        assert!(vapor_os::process::wait_readable(&output, Duration::from_secs(5)).unwrap());
        assert_eq!(output.read(&mut [0]).unwrap(), 0);
        assert!(!dir.try_exists().unwrap());
        assert!(standby.slot.lock().unwrap().ready.is_none());
        assert_eq!(tick(Working, working + hour), 1);
        assert_eq!(tick(Idle, working + hour), 1);
        assert_eq!(tick(Working, working + hour * 2), 2);
        assert_eq!(tick(Working, working + hour * 2), 2);
        assert!(standby.slot.lock().unwrap().ready.is_some());
        assert_eq!(tick(Idle, working + hour * 2 + Duration::from_secs(1)), 2);
        assert!(standby.slot.lock().unwrap().ready.is_none());
        // A late verdict cannot refill the slot during a long rest.
        assert!(!standby.slot.lock().unwrap().queue(
            ticket.generation,
            Box::new(|| panic!("preparing a reviewer at rest"))
        ));
        for h in 3..9 {
            assert_eq!(tick(Idle, working + hour * h), 2);
        }
        assert!(standby.slot.lock().unwrap().ready.is_none());
        assert_eq!(standby.ticket().generation, ticket.generation);
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_reviews_survive_the_shared_standby_timer() {
        const CHILD: &str = "VAPOR_TEST_STANDBY_CHILD";
        const CLIENT: &str = r#"#!/bin/sh
IFS= read -r line || [ -n "$line" ] || exit 1
case "$line" in
    *initialize*)
        IFS= read -r line || exit 2
        case "$line" in *first*) answer=warm ;; *) exit 3 ;; esac ;;
    second) answer=cold ;;
    *) exit 4 ;;
esac
printf '{"type":"result","structured_output":{"decision":"approve","rationale":"%s"}}\n' "$answer"
"#;
        // Keep client lookup inside a child whose PATH contains only the fixture.
        if std::env::var_os(CHILD).is_none() {
            let dir = PrivateTempDir::create().unwrap();
            let home = dir.path().canonicalize().unwrap();
            vapor_test_support::write_executable(home.join("claude"), CLIENT, 0o700);
            // Prepare the exact bytes verified by the child. EOF exits before
            // either review runs and keeps first launch out of the timer.
            let empty = Command::new(home.join("claude"))
                .env_clear()
                .stdin(Stdio::null())
                .status()
                .unwrap();
            assert_eq!(empty.code(), Some(1));
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "judge::tests::concurrent_reviews_survive_the_shared_standby_timer",
                ])
                .current_dir(&home)
                .env_clear()
                .env(CHILD, "1")
                .env("HOSTNAME", "fixture")
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .env("PATH", std::env::join_paths([&home]).unwrap());
            let start = Instant::now();
            let out = vapor_os::command_output::capture(&mut command, 65536, || {
                start.elapsed() > Duration::from_secs(25)
            })
            .unwrap();
            assert!(out.status.success(), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
            return;
        }
        let home = std::env::current_dir().unwrap();
        for key in ["HOME", "TMPDIR", "PATH"] {
            assert_eq!(std::env::var_os(key).as_deref(), Some(home.as_os_str()));
        }
        assert_eq!(fs::read("claude").unwrap(), CLIENT.as_bytes());
        let accounts = [account("fixture", ProviderKind::Claude)];
        let config = JudgeConfig {
            judges: vec![default_judges()[0].clone()],
            ..JudgeConfig::default()
        };
        let mut standby = JudgeStandby::default();
        let (armed, timers) = mpsc::channel();
        standby.set_expiry_timer(move |at, expire| armed.send((at, expire)).unwrap());
        let snapshot = accounts.to_vec();
        standby.ensure_activated(
            config.clone(),
            accounts[0].id.clone(),
            || true,
            move || Some(snapshot),
        );
        let wait = Duration::from_secs(5);
        let next_timer = || {
            let (at, expire) = timers.recv_timeout(wait).unwrap();
            let slot = standby.slot.lock().unwrap();
            let worker = slot.ready.as_ref().unwrap();
            assert!(worker._dir.path().join(standby_folders::MARK).is_file());
            assert_eq!(at, worker.spawned_at + Duration::from_secs(300));
            (worker._dir.path().to_owned(), expire)
        };
        let (first_dir, expire_first) = next_timer();
        let first = standby.ticket();
        let second = standby.ticket();
        let (taken, started) = mpsc::channel();
        thread::scope(|scope| {
            // The cold review and its replacement release the first review.
            // Drop the sender before joining on panic. The parent bounds the test.
            let (resume, paused) = mpsc::channel();
            let warm = scope.spawn(|| {
                // Pause after take, before delivery. No other review can use
                // this worker or wait for it to return to the slot.
                let once = std::cell::Cell::new(Some(paused));
                first.review_while(&config, &accounts, None, "first", || {
                    let in_use = standby.slot.lock().unwrap().ready.is_none();
                    if in_use && let Some(paused) = once.take() {
                        taken.send(()).unwrap();
                        paused.recv().unwrap();
                    }
                    true
                })
            });
            started.recv_timeout(wait).unwrap();
            let (cold, _) = second
                .review_while(&config, &accounts, None, "second", || true)
                .unwrap();
            assert_eq!(cold.rationale(), "cold");
            let (replacement, expire_replacement) = next_timer();
            expire_first();
            assert!(replacement.is_dir());
            expire_replacement();
            assert!(!replacement.try_exists().unwrap());
            assert!(first_dir.is_dir());
            resume.send(()).unwrap();
            let (verdict, _) = warm.join().unwrap().unwrap();
            assert_eq!(verdict.rationale(), "warm");
        });
        assert!(!first_dir.try_exists().unwrap());
        let (last, expire) = next_timer();
        expire();
        assert!(!last.try_exists().unwrap());
        assert!(standby.slot.lock().unwrap().ready.is_none());
    }

    fn standby_fixture(script: &str) -> StandbyWorker {
        let dir = PrivateTempDir::create().unwrap();
        let work = dir.path().join("work");
        fs::create_dir(&work).unwrap();
        let mut process = ReviewProcess::spawn(
            Command::new("sh")
                .env_clear()
                .current_dir(work)
                .args(["-c", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .unwrap();
        // The marker on stderr orders the pipes without a sleep.
        process
            .child
            .stderr
            .take()
            .unwrap()
            .read_exact(&mut [0])
            .unwrap();
        StandbyWorker {
            choice: default_judges()[0].clone(),
            login: standby_login(&account("fixture", ProviderKind::Claude)).unwrap(),
            spawned_at: Instant::now(),
            stdin: process.child.stdin.take(),
            process,
            _dir: dir,
        }
    }

    fn released_stream<'a>(
        worker: &'a mut StandbyWorker,
        review: Review<'a>,
        delivery: mpsc::Receiver<()>,
    ) -> StandbyReader<'a> {
        StandbyReader {
            stdout: worker.process.child.stdout.as_mut().unwrap(),
            review,
            deadline: Instant::now() + Duration::from_secs(5),
            provider: worker.choice.provider,
            agy: None,
            pending: None,
            delivery: Some(delivery),
            startup_bytes: 0,
            failure: None,
        }
    }

    #[test]
    fn standby_failure_does_not_wait_for_a_blocked_flush() {
        let mut worker =
            standby_fixture(r#"printf '%s' '{"type":"error"}'; printf x >&2; kill -STOP $$"#);
        let (_sent, delivery) = mpsc::channel();
        let mut pipe = released_stream(&mut worker, Review::ALWAYS, delivery);
        assert_eq!(
            pipe.verdict().unwrap_err(),
            ReviewFailure::Unavailable("the reviewer reported an error".into())
        );
    }

    #[test]
    fn standby_requires_a_receipt_even_for_a_complete_answer() {
        let mut worker = standby_fixture(
            r#"printf '%s\n' '{"type":"result","structured_output":{"decision":"approve","rationale":"current"}}'; printf x >&2; kill -STOP $$"#,
        );
        let (sent, delivery) = mpsc::channel();
        // Close the receipt after the first read, as the answer awaits
        // confirmation. A failed flush cannot authorize a decision.
        let sent = std::cell::Cell::new(Some(sent));
        let calls = std::cell::Cell::new(0);
        let current = || {
            calls.set(calls.get() + 1);
            if calls.get() > 1 {
                sent.take();
            }
            true
        };
        let mut pipe = released_stream(&mut worker, Review::watch(&current), delivery);
        assert_eq!(
            pipe.verdict().unwrap_err(),
            ReviewFailure::Unavailable(INPUT_CLOSED.into())
        );
    }

    #[test]
    fn standby_notices_a_failed_flush_on_a_quiet_stream() {
        let mut worker = standby_fixture("printf x >&2; kill -STOP $$");
        let (sent, delivery) = mpsc::channel();
        drop(sent);
        let mut pipe = released_stream(&mut worker, Review::ALWAYS, delivery);
        assert_eq!(
            pipe.verdict().unwrap_err(),
            ReviewFailure::Unavailable(INPUT_CLOSED.into())
        );
    }

    #[test]
    fn standby_rejects_output_already_waiting_in_the_pipe() {
        let mut worker = standby_fixture(
            r#"
            printf '%s\n' '{"type":"control_response"}'
            printf '%s\n' '{"type":"result","structured_output":{"decision":"approve","rationale":"early"}}'
            printf x >&2
            IFS= read -r line &&
            printf '%s\n' '{"type":"result","structured_output":{"decision":"escalate","rationale":"current"}}'
        "#,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = worker.send(&Value::String("question".into()), deadline, Review::ALWAYS);
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable(EARLY_REPLY.into())
        );
    }

    #[test]
    fn standby_rejects_a_failure_before_the_worker_reads_its_input() {
        let mut worker = standby_fixture(
            r#"
            printf '%s' '{"type":"error"}'
            printf x >&2
            kill -STOP "$$"
        "#,
        );
        let checks = std::cell::Cell::new(0);
        let result = worker.send(
            &Value::String("x".repeat(196_608)),
            Instant::now() + Duration::from_secs(5),
            Review::watch(&|| {
                checks.set(checks.get() + 1);
                checks.get() < 32
            }),
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("the reviewer reported an error".into())
        );
    }

    #[test]
    fn standby_rejects_a_queued_reply_even_while_its_input_is_blocked() {
        let mut worker = standby_fixture(
            r#"
            printf '%s\n' '{"type":"result","result":"unexpected"}'
            printf x >&2
            kill -STOP "$$"
        "#,
        );
        let checks = std::cell::Cell::new(0);
        let active = || {
            checks.set(checks.get() + 1);
            checks.get() < 8
        };
        let result = worker.send(
            &Value::String("x".repeat(2 * 1024 * 1024)),
            Instant::now() + Duration::from_secs(5),
            Review::watch(&active),
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable(EARLY_REPLY.into())
        );
    }

    #[test]
    fn standby_stops_waiting_for_a_blocked_writer_when_review_ends() {
        let mut worker = standby_fixture("printf x >&2; kill -STOP $$");
        let checks = std::cell::Cell::new(0);
        let active = || {
            checks.set(checks.get() + 1);
            checks.get() < 3
        };
        let result = worker.send(
            &Value::String("x".repeat(2 * 1024 * 1024)),
            Instant::now() + Duration::from_secs(5),
            Review::watch(&active),
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("The request left review.".into())
        );
    }

    #[test]
    fn standby_drains_large_startup_and_input_together() {
        let mut worker = standby_fixture(
            r#"
            printf x >&2
            printf '%196608s\n' '{"type":"control_response"}'
            cat >/dev/null &&
            printf '%s\n' '{"type":"result","structured_output":{"decision":"escalate","rationale":"current"}}'
        "#,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = worker
            .send(
                &Value::String("x".repeat(196_608)),
                deadline,
                Review::ALWAYS,
            )
            .unwrap();
        assert_eq!(result.rationale(), "current");
    }

    #[test]
    fn a_refused_digest_does_not_write_to_the_started_process() {
        let dir = PrivateTempDir::create().unwrap();
        let marker = dir.path().join("input");
        let mut command = Command::new("sh");
        command.env_clear().current_dir(dir.path()).args([
            "-c",
            r#"if IFS= read -r data || test -n "$data"; then printf sent > input; fi"#,
        ]);
        let mut checked = false;
        let result = run_process_with(
            command,
            |_, _| {
                checked = true;
                None
            },
            Duration::from_secs(5),
            Review::ALWAYS,
        );
        assert!(checked && result.is_err());
        assert!(!marker.exists());
    }

    #[test]
    fn closed_reviewer_stream_reports_failed_delivery() {
        let mut worker = standby_fixture("exec 0<&-; printf x >&2; kill -STOP $$");
        // A concurrent fork can hold the pipe's read end until exec.
        // Observe the broken pipe before testing a short write that could
        // otherwise fit in its buffer. The fixture never reads input.
        let mut input = worker.stdin.take().unwrap();
        let (send, closed) = mpsc::channel();
        thread::spawn(move || {
            let probe = io::copy(&mut io::repeat(0).take(2 * 1024 * 1024), &mut input);
            let _ = send.send((input, probe));
        });
        let (input, probe) = closed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(probe.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        worker.stdin = Some(input);
        let result = worker.send(
            &Value::String("question".into()),
            Instant::now() + Duration::from_secs(5),
            Review::ALWAYS,
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("the reviewer closed its input".into())
        );
    }

    #[test]
    fn closed_reviewer_input_cannot_produce_a_verdict() {
        // Write the answer before closing stdin. A failed delivery can
        // stop the process group immediately, before a later printf runs.
        // The child never reads and the prompt exceeds the pipe capacity.
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"printf '{"decision":"approve","rationale":"ready"}'; exec 0<&-"#,
        ]);
        let result = run_process(
            command,
            &"x".repeat(2 * 1024 * 1024),
            Duration::from_secs(5),
            Review::ALWAYS,
        );
        assert_eq!(result.unwrap_err(), "the reviewer closed its input");
    }

    #[test]
    fn reviewer_output_cannot_hide_the_last_event_at_the_byte_limit() {
        let mut data = serde_json::json!({
            "type": "item.completed", "item": {
                "type": "agent_message", "text": r#"{"decision":"approve","rationale":"ok"}"#
            }
        })
        .to_string();
        data.push('\n');
        data.extend(std::iter::repeat_n(' ', MAX_OUTPUT_BYTES - data.len()));
        let echoed = |text: &str| {
            run_process(
                Command::new("cat"),
                text,
                Duration::from_secs(5),
                Review::ALWAYS,
            )
        };
        assert!(parse_codex_jsonl(&echoed(&data).unwrap()).is_ok());
        for tail in ["\n", "\n{\"type\":\"turn.failed\"}\n"] {
            let result = echoed(&format!("{data}{tail}"));
            assert_eq!(
                result.err().as_deref(),
                Some("the reviewer exceeded its output limit")
            );
        }
    }

    #[test]
    fn reviewer_output_failure_ends_review_before_the_client_exits() {
        // No timer drives the fixture. The client acknowledges input, reports
        // failure, and waits for group cleanup with both output pipes open.
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"cat >/dev/null
               printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"previous"}}'
               printf '%s\n' '{"type":"turn.failed","error":{"message":"rate_limit_error"}}'
               kill -STOP "$$""#,
        ]);
        let result = run_decoded(
            command,
            "question",
            Duration::from_secs(2),
            Review::ALWAYS,
            Purpose::Review,
            parse_codex_jsonl,
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("the reviewer reported a usage limit".into())
        );
    }

    #[test]
    fn reviewer_output_closure_without_a_reply_ends_review() {
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"cat >/dev/null; printf ' \n'; exec 1>&-; kill -STOP "$$""#,
        ]);
        let result = run_decoded(
            command,
            "question",
            Duration::from_secs(2),
            Review::ALWAYS,
            Purpose::Review,
            parse_codex_jsonl,
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("the reviewer closed its output".into())
        );
    }

    #[test]
    fn reviewer_output_needs_a_complete_first_frame_after_startup() {
        let frame =
            r#"{"type":"result","result":"{\"decision\":\"approve\",\"rationale\":\"answer\"}"}"#;
        let init = "{\"type\":\"control_response\"}\n";
        let both = format!("{init}{frame}\n");
        let read = |allowance| {
            read_standby(
                both.as_bytes().take(allowance),
                ProviderKind::Claude,
                |_| init.len() as u64,
            )
        };
        assert_eq!(read(both.len() as u64 + 1).unwrap().rationale(), "answer");
        assert_eq!(read(both.len() as u64).unwrap_err(), OUTPUT_LIMIT);
        // The byte after the remaining allowance is part of the frame.
        // A JSON value alone must not turn that extra byte into a reply.
        let bytes = format!("{frame}\n");
        let result = read_standby(
            bytes.as_bytes().take(frame.len() as u64),
            ProviderKind::Claude,
            |_| 0,
        );
        assert_eq!(
            result.unwrap_err(),
            "the reviewer exceeded its output limit"
        );
    }

    #[test]
    fn reviewer_output_distinguishes_final_failures_from_recoverable_errors() {
        // The returned diagnostic stays independent of the client's text.
        let error = br#"{"type":"result","is_error":true,"result":"rate_limit_error details"}"#;
        assert_eq!(
            read_final_output(&error[..], Purpose::Review).unwrap_err(),
            "the reviewer reported a usage limit"
        );
        let recovered = br#"{"type":"error","message":"retrying"}
{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}
"#;
        let reply = read_final_output(&recovered[..], Purpose::Review).unwrap();
        assert_eq!(reply, recovered);
        assert!(matches!(
            parse_codex_jsonl(&reply),
            Ok(Verdict::Approve { .. })
        ));
    }

    #[test]
    fn reviewer_output_keeps_the_same_allowance_across_partial_lines() {
        let mut bytes = &b"one\nlast\n"[..];
        let mut data = Vec::new();
        let mut exact = BufReader::with_capacity(1, &mut bytes).take(10);
        assert_eq!(read_frame(&mut exact, &mut data), Ok(true));
        assert_eq!(data, b"one\n");
        assert_eq!(read_frame(&mut exact, &mut data), Ok(true));
        assert_eq!(data, b"one\nlast\n");
        assert_eq!(read_frame(&mut exact, &mut data), Ok(false));
        let mut short = BufReader::new(&b"one\nlast\n"[..]).take(9);
        assert_eq!(read_frame(&mut short, &mut Vec::new()), Ok(true));
        assert_eq!(read_frame(&mut short, &mut Vec::new()), Err(OUTPUT_LIMIT));
    }

    #[test]
    fn reviewer_output_rejects_a_broken_tail_after_a_valid_codex_message() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#;
        let failure = r#"{"type":"turn.failed","error":{"message":"rate_limit_error"}}"#;
        for i in 1..failure.len() {
            let stream = format!("{message}\n{}", &failure[..i]);
            assert!(parse_codex_jsonl(stream.as_bytes()).is_err(), "cut at {i}");
        }
        let missing_text = r#"{"type":"item.completed","item":{"type":"agent_message"}}"#;
        let bad = format!("{message}\n{missing_text}");
        assert!(parse_codex_jsonl(bad.as_bytes()).is_err());
        let ok = format!("starting up\n{message}\n\n{{\"type\":\"turn.completed\"}}");
        assert!(matches!(
            parse_codex_jsonl(ok.as_bytes()),
            Ok(Verdict::Approve { .. })
        ));
    }

    #[test]
    fn reviewer_output_with_setup_only_cannot_keep_a_dead_review_alive() {
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"cat >/dev/null
               printf '%s\n' '{"type":"thread.started","thread_id":"fixture"}'
               exec 1>&-
               kill -STOP "$$""#,
        ]);
        let result = run_decoded(
            command,
            "question",
            Duration::from_secs(2),
            Review::ALWAYS,
            Purpose::Review,
            parse_codex_jsonl,
        );
        assert_eq!(
            result.unwrap_err(),
            ReviewFailure::Unavailable("the reviewer did not return a valid verdict".into())
        );
    }

    #[test]
    fn reviewer_output_rejection_wins_over_a_stale_model_warning() {
        let answer = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#;
        let tool = r#"{"type":"item.started","item":{"type":"command_execution"}}"#;
        for (stream, expected) in [
            (
                format!("{tool}\n{answer}"),
                "reviewer attempted to call a tool",
            ),
            (
                format!("{answer}\n{{\"type\":\"turn.failed\""),
                "the reviewer returned an incomplete event",
            ),
        ] {
            for end in ["exit 1", r#"exec 1>&-; kill -STOP "$$""#] {
                let mut command = Command::new("sh");
                command.env_clear().args([
                    "-c",
                    &format!(
                        r#"cat >/dev/null; printf 'unknown model' >&2; printf '%s\n' "$1"; {end}"#
                    ),
                    "reviewer",
                    &stream,
                ]);
                let result = run_decoded(
                    command,
                    "question",
                    Duration::from_secs(2),
                    Review::ALWAYS,
                    Purpose::Review,
                    parse_codex_jsonl,
                );
                assert_eq!(
                    result.unwrap_err(),
                    ReviewFailure::Unavailable(expected.into()),
                    "{end}"
                );
            }
        }
    }

    #[test]
    fn reviewer_output_requires_the_latest_answer_to_finish() {
        let answer = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#;
        let warning = r#"{"type":"error","message":"unknown model"}"#;
        for kind in ["item.started", "item.updated"] {
            let open = format!(r#"{{"type":"{kind}","item":{{"type":"agent_message"}}}}"#);
            let stream = format!("{warning}\n{answer}\n{open}");
            assert_eq!(
                parse_codex_jsonl(stream.as_bytes()).unwrap_err(),
                "the reviewer returned an incomplete message"
            );
            let recovery = answer.replace("approve", "escalate");
            let complete = format!("{stream}\n{recovery}");
            assert!(matches!(
                parse_codex_jsonl(complete.as_bytes()),
                Ok(Verdict::Escalate { .. })
            ));
        }
    }

    #[test]
    fn reviewer_output_completion_must_match_the_open_item() {
        let open = r#"{"type":"item.started","item":{"id":"b","type":"message"}}"#;
        let other = r#"{"type":"item.completed","item":{"id":"a","type":"message","text":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#;
        let stream = format!("{open}\n{other}");
        assert!(parse_codex_jsonl(stream.as_bytes()).is_err());
        let matching = other.replace(r#""a""#, r#""b""#);
        let stream = format!("{open}\n{matching}");
        assert!(parse_codex_jsonl(stream.as_bytes()).is_ok());
    }

    #[test]
    fn reviewer_output_cannot_reuse_an_answer_across_turns() {
        let message = r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"approve\",\"rationale\":\"ok\"}"}}"#;
        let new_turn = r#"{"type":"turn.started"}"#;
        assert!(parse_codex_jsonl(format!("{message}\n{new_turn}").as_bytes()).is_err());
        assert!(parse_codex_jsonl(format!("{new_turn}\n{message}").as_bytes()).is_ok());
    }

    #[test]
    fn reviewer_output_early_failure_preserves_prior_protocol_errors() {
        let stream = br#"{"type":"item.started","item":{"type":"command_execution"}}
{"type":"turn.failed","error":{"message":"model_not_found"}}
"#;
        assert_eq!(
            read_final_output(&stream[..], Purpose::Review).unwrap_err(),
            parse_codex_jsonl(stream).unwrap_err()
        );
    }

    #[test]
    fn reviewer_output_bad_answer_supersedes_a_model_warning() {
        let warning = r#"{"type":"error","message":"unknown model"}"#;
        let invalid =
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"not a verdict"}}"#;
        assert_eq!(
            parse_codex_jsonl(format!("{warning}\n{invalid}").as_bytes()).unwrap_err(),
            "the reviewer did not return a valid verdict"
        );
        assert_eq!(
            parse_codex_jsonl(warning.as_bytes()).unwrap_err(),
            "model_unavailable"
        );
    }

    #[test]
    fn reviewer_output_intermediate_error_cannot_end_a_recovered_turn() {
        let stream = br#"{"type":"error","is_error":true,"message":"retrying"}
{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":\"escalate\",\"rationale\":\"ask\"}"}}"#;
        let output = read_final_output(&stream[..], Purpose::Review).unwrap();
        assert!(matches!(
            parse_codex_jsonl(&output),
            Ok(Verdict::Escalate { .. })
        ));
    }

    #[test]
    fn raw_digest_transport_keeps_metered_errors_on_successful_exit() {
        let receipt = serde_json::json!({
            "type": "result", "is_error": true, "subtype": "error_max_turns",
            "structured_output": {"decision": "approve", "rationale": "Tests only."},
            "num_turns": 1, "modelUsage": {"claude-sonnet-4-6": {}},
            "usage": {"input_tokens": 120, "output_tokens": 27,
                      "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
            "duration_api_ms": 500
        });
        let mut command = Command::new("sh");
        command.env_clear().args([
            "-c",
            r#"/bin/cat >/dev/null && printf '%s\n' "$1""#,
            "digest",
            &receipt.to_string(),
        ]);
        let raw = run_process(command, "question", Duration::from_secs(2), Review::ALWAYS)
            .expect("a metered result must reach the digest parser");
        assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap(), receipt);
        assert!(review_verdict(&raw).is_err());
        let mut success = receipt;
        success["is_error"] = Value::Bool(false);
        success["subtype"] = Value::from("success");
        assert!(matches!(
            review_verdict(&serde_json::to_vec(&success).unwrap()),
            Ok(Verdict::Approve { .. })
        ));
    }

    #[test]
    fn a_judge_reads_its_prompt_from_stdin() {
        let mut command = Command::new("cat");
        command.stderr(Stdio::null());
        let out = run_process(
            command,
            "the prompt",
            Duration::from_secs(5),
            Review::ALWAYS,
        );
        assert_eq!(out.unwrap(), b"the prompt");
    }

    #[test]
    fn no_ready_harness_means_no_verdict() {
        let config = JudgeConfig {
            judges: vec![JudgeChoice {
                provider: ProviderKind::Claude,
                model: "sonnet".into(),
            }],
            elevated_judges: elevated_judges(),
            timeout: Duration::from_secs(5),
            local_ml: false,
            allow_model_fallback: true,
        };
        let owner = JudgeStandby::default();
        let err = refusal(&owner.ticket(), &config);
        assert_eq!(err, "claude: no ready local harness");
    }

    #[test]
    fn elevated_oversight_switches_to_standard_tier_judges() {
        let base = JudgeConfig::default();
        assert!(!base.local_ml);
        assert!(base.allow_model_fallback);
        assert_eq!(base.judges[0].model, "opus");
        assert_eq!(base.judges[1].model, "gemini-4-neon-low");
        assert_eq!(base.judges[2].model, "gpt-6.2-sol");

        let elevated = base.effective_for(OversightLevel::Elevated);
        assert!(!elevated.local_ml);
        assert!(!elevated.allow_model_fallback);
        assert_eq!(elevated.judges.len(), 3);
        assert_eq!(elevated.judges[0].provider, ProviderKind::Claude);
        assert_eq!(elevated.judges[0].model, "opus");
        assert_eq!(elevated.judges[1].provider, ProviderKind::Antigravity);
        assert_eq!(elevated.judges[1].model, "gemini-4-neon-low");
        assert_eq!(elevated.judges[2].provider, ProviderKind::Codex);
        assert_eq!(elevated.judges[2].model, "gpt-6.2-sol");
    }

    #[test]
    fn multiple_accounts_per_provider_do_not_starve_attempt_budget() {
        use std::cell::Cell;
        let config = JudgeConfig::default();
        let claude_accounts = [
            account("claude:1", ProviderKind::Claude),
            account("claude:2", ProviderKind::Claude),
            account("claude:3", ProviderKind::Claude),
            account("claude:4", ProviderKind::Claude),
            account("claude:5", ProviderKind::Claude),
        ];
        let agy_account = [account("agy:1", ProviderKind::Antigravity)];
        let codex_account = [account("codex:1", ProviderKind::Codex)];
        let now = Cell::new(Instant::now());
        let mut seen_budgets = Vec::new();
        let result = try_judges(
            &config,
            Review::ALWAYS,
            vec![],
            |choice| {
                let slice: &[AccountRecord] = match choice.provider {
                    ProviderKind::Grok => &[],
                    ProviderKind::Claude => &claude_accounts,
                    ProviderKind::Antigravity => &agy_account,
                    ProviderKind::Codex => &codex_account,
                };
                slice.iter().map(|a| (a, false))
            },
            |choice, account, budget| {
                seen_budgets.push((choice.provider, account.id.0.clone(), budget));
                if choice.provider == ProviderKind::Claude && account.id.0 == "claude:1" {
                    // Fail fast on first Claude account (e.g. transient error); second
                    // Claude account still receives a full viable budget (>= 12s).
                    now.set(now.get() + Duration::from_secs(1));
                    Err(ReviewFailure::Unavailable("rate limited".into()))
                } else {
                    now.set(now.get() + Duration::from_secs(2));
                    Ok(Verdict::Approve {
                        rationale: "Approved.".into(),
                    })
                }
            },
            || now.get(),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(seen_budgets.len(), 2);
        assert_eq!(seen_budgets[0].2, Duration::from_secs(15));
        assert_eq!(seen_budgets[1].2, Duration::from_secs(14));
    }

    #[test]
    fn agy_judge_argv_omits_json_schema_to_avoid_synthetic_finish_tool_turn() {
        let agy = agy_judge_argv("gemini-4-hydrogen-low");
        assert!(
            !agy.contains(&"--json-schema".to_string()),
            "agy --json-schema injects a finish tool that conflicts with plain-JSON judge_prompt: {agy:?}"
        );
        assert!(!agy.contains(&VERDICT_SCHEMA.to_string()));
        assert!(agy.contains(&"--sandbox".to_string()));
        assert!(agy.contains(&"--disable-slash-commands".to_string()));
        assert!(agy.contains(&"--settings".to_string()));
        assert!(
            agy.windows(2)
                .any(|w| w == ["--model", "gemini-4-hydrogen-low"])
        );

        // Claude single-shot and stream-json judges keep --json-schema.
        assert!(judge_argv("sonnet").contains(&"--json-schema".to_string()));
        assert!(claude_stream_argv("sonnet").contains(&"--json-schema".to_string()));
    }

    const REVIEW_ID: &str = "22222222-3333-4444-8555-666666666666";
    const OTHER_ID: &str = "11111111-2222-4333-8444-555555555555";

    // Prepare the mock before the parent starts timing the separate wrapper.
    fn agy_reviewer_home() -> PrivateTempDir {
        let tmp = PrivateTempDir::create().unwrap();
        let script = format!(
            r#"#!/bin/sh
set -eu
test "$HOME/agy" = "$0"
test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true
if [ -f "$HOME/.config/vapor/managed-proxy.json" ]; then
    test "$HTTPS_PROXY" = "http://proxy.invalid:8123"
    test "$no_proxy" = "localhost,internal.invalid"
fi
if [ "$1" = conversations ]; then
    # Like 1.6.3, write to the wrapper's pipe before removing anything.
    echo "Matched 1 conversation(s) to delete"
    printf '%s\n' "$*" >> "$HOME/removed"
    exit 0
fi
brain="$HOME/.gemini/antigravity-cli/brain"
mkdir -p "$brain/{REVIEW_ID}" "$brain/{OTHER_ID}"
cat "$HOME/first"
printf x >&2
IFS= read -r line && cat "$HOME/answer"
"#
        );
        vapor_test_support::write_ready_script(tmp.path().join("agy"), &script, 0o700);
        tmp
    }

    fn agy_reviewer(home: &Path, edit: impl FnOnce(&mut Value), answer: &str) -> StandbyWorker {
        let dir = PrivateTempDir::create().unwrap();
        let work = dir.path().canonicalize().unwrap().join("work");
        fs::create_dir(&work).unwrap();
        let mut acc = account("agy:local", ProviderKind::Antigravity);
        acc.config_dir = Some(
            home.join(".gemini/antigravity-cli")
                .to_string_lossy()
                .into_owned(),
        );
        // Give the recorded 1.6.3 frame this process's own folder and ID.
        let mut first = reply::decode(include_bytes!("digest/agy/init.jsonl")).unwrap();
        let choice = JudgeChoice {
            provider: ProviderKind::Antigravity,
            model: first["init"]["model"].as_str().unwrap().to_owned(),
        };
        first["init"]["cwd"] = serde_json::json!(work);
        first["conversation_id"] = REVIEW_ID.into();
        let mut later = first.clone();
        later["conversation_id"] = OTHER_ID.into();
        edit(&mut first);
        fs::write(home.join("first"), format!("{first}\n{later}\n")).unwrap();
        let step = serde_json::json!({
            "event": "step_update",
            "step_update": {"step_type":"agent_response", "state":"DONE", "text_delta":answer}
        });
        fs::write(home.join("answer"), format!("{step}\n")).unwrap();
        let mut spec = adapter_for(choice.provider)
            .build_spawn_spec(&acc, &work.to_string_lossy(), None, &[])
            .unwrap();
        spec.program = home.join("agy").to_string_lossy().into_owned();
        let mut worker =
            spawn_standby_with(&choice, &acc, dir, &work, &spec, Stdio::piped()).unwrap();
        worker
            .process
            .child
            .stderr
            .take()
            .unwrap()
            .read_exact(&mut [0])
            .unwrap();
        worker
    }

    fn check_review_cleanup(home: &Path, worker: StandbyWorker) {
        let brain = home.join(".gemini/antigravity-cli/brain");
        let drain = forget::hold();
        drop(worker);
        assert!(brain.join(REVIEW_ID).is_dir());
        drain();
        assert_eq!(
            fs::read_to_string(home.join("removed")).unwrap(),
            format!("conversations clean --yes {REVIEW_ID}\n")
        );
        assert!(!brain.join(REVIEW_ID).exists());
        assert!(brain.join(OTHER_ID).is_dir());
    }

    #[test]
    fn agy_review_process_removes_ephemeral_judge_brain_directory_on_drop() {
        let tmp = agy_reviewer_home();
        let mut worker = agy_reviewer(
            tmp.path(),
            |_| {},
            r#"{"decision":"approve","rationale":"Safe test."}"#,
        );
        let verdict = worker
            .send(
                &serde_json::json!({"event":"user","message":{"content":"Review this command."}}),
                Instant::now() + Duration::from_secs(5),
                Review::ALWAYS,
            )
            .unwrap();
        assert!(matches!(verdict, Verdict::Approve { .. }));
        check_review_cleanup(tmp.path(), worker);
    }

    #[test]
    fn second_look_a_reviewer_on_antigravity_1_6_3_leaves_no_conversation() {
        let tmp = agy_reviewer_home();
        let unused = agy_reviewer(tmp.path(), |_| {}, "");
        check_review_cleanup(tmp.path(), unused);
    }

    // End a separate wrapper with a spare still waiting. Its worker must read
    // the cleanup command's output and remove the folder before the wrapper exits.
    #[cfg(unix)]
    #[test]
    fn second_look_a_spare_leaves_no_conversation_when_its_session_ends() {
        const CHILD: &str = "VAPOR_TEST_SPARE_AT_THE_END";
        if std::env::var_os(CHILD).is_some() {
            let home = std::env::current_dir().unwrap();
            let standby = JudgeStandby::default();
            standby.slot.lock().unwrap().ready = Some(agy_reviewer(&home, |_| {}, ""));
            drop(standby);
            let brain = home.join(".gemini/antigravity-cli/brain");
            assert!(!brain.join(REVIEW_ID).exists());
            assert!(brain.join(OTHER_ID).is_dir());
            return;
        }
        let tmp = agy_reviewer_home();
        let home = tmp.path().canonicalize().unwrap();
        use vapor_os::private_file::{Create, create_dir, open};
        let config = home.join(".config/vapor");
        create_dir(&config, true).unwrap();
        let file = open(&config.join("managed-proxy.json"), Create::New).unwrap();
        serde_json::to_writer(
            file,
            &serde_json::json!({
                "HTTPS_PROXY": "http://proxy.invalid:8123",
                "no_proxy": "localhost,internal.invalid"
            }),
        )
        .unwrap();
        let mut session = Command::new(std::env::current_exe().unwrap());
        session
            .args([
                "--exact",
                "judge::tests::second_look_a_spare_leaves_no_conversation_when_its_session_ends",
            ])
            .current_dir(&home)
            .env_clear()
            .env(CHILD, "1")
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("PATH", "/usr/bin:/bin");
        let deadline = Instant::now() + Duration::from_secs(10);
        let output =
            vapor_os::command_output::capture(&mut session, 65536, || Instant::now() >= deadline)
                .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            fs::read_to_string(home.join("removed")).unwrap_or_default(),
            format!("conversations clean --yes {REVIEW_ID}\n")
        );
    }

    #[test]
    fn cancelled_review_still_cleans_up_its_own_conversation() {
        let tmp = agy_reviewer_home();
        let mut worker = agy_reviewer(tmp.path(), |_| {}, "");
        assert!(
            worker
                .send(
                    &Value::Null,
                    Instant::now() + Duration::from_secs(5),
                    Review::watch(&|| false),
                )
                .is_err()
        );
        check_review_cleanup(tmp.path(), worker);
    }

    #[test]
    fn agy_reviewer_cannot_use_a_foreign_or_later_init() {
        for field in ["cwd", "model", "conversation_id"] {
            let tmp = agy_reviewer_home();
            let worker = agy_reviewer(
                tmp.path(),
                |frame| {
                    if field == "conversation_id" {
                        frame[field] = "../../outside".into();
                    } else {
                        frame["init"][field] = "another".into();
                    }
                },
                "",
            );
            drop(worker);
            forget::hold()();
            let brain = tmp.path().join(".gemini/antigravity-cli/brain");
            assert!(!tmp.path().join("removed").exists());
            assert!(brain.join(REVIEW_ID).is_dir());
            assert!(brain.join(OTHER_ID).is_dir());
        }
    }

    #[test]
    fn ensure_activated_preserves_generation_for_concurrent_tickets() {
        let mut standby = JudgeStandby::default();
        standby.ensure_activated(
            JudgeConfig::default(),
            AccountId("claude:a".into()),
            || true,
            || None,
        );
        let first = standby.ticket();
        let gen_first = first.generation;
        standby.ensure_activated(
            JudgeConfig::default(),
            AccountId("claude:b".into()),
            || true,
            || None,
        );
        let second = standby.ticket();
        assert_eq!(second.generation, gen_first);
        // Earlier ticket stays valid and is not aborted by a subsequent ensure_activated call.
        let err = first
            .review_while(&JudgeConfig::default(), &[], None, "prompt", || true)
            .unwrap_err();
        assert!(
            !err.into_message().contains("left review"),
            "ensure_activated must not cancel an already-issued ticket"
        );
    }

    #[test]
    fn try_judges_clamps_floor_to_share_and_preserves_unavailable_cause() {
        use std::cell::Cell;

        // Share is 6s (< MIN_ATTEMPT_BUDGET 10s). First candidate fails quickly after 2s
        // (Unavailable). Remaining 4s < floor 6s -> breaks cleanly without flipping to Deadline.
        let config = JudgeConfig {
            judges: vec![JudgeChoice {
                provider: ProviderKind::Claude,
                model: "opus".into(),
            }],
            timeout: Duration::from_secs(6),
            ..JudgeConfig::default()
        };

        let a1 = account("claude:1", ProviderKind::Claude);
        let a2 = account("claude:2", ProviderKind::Claude);
        let accounts = [a1, a2];
        let base = Instant::now();
        let elapsed_ms = Cell::new(0_u64);
        let calls = Cell::new(0_u32);
        let result = try_judges(
            &config,
            Review::ALWAYS,
            Vec::new(),
            |_| accounts.iter().map(|a| (a, false)),
            |_, _, budget| {
                calls.set(calls.get() + 1);
                assert_eq!(budget, Duration::from_secs(6));
                elapsed_ms.set(elapsed_ms.get() + 2_000);
                Err(ReviewFailure::Unavailable("fast fail".into()))
            },
            || base + Duration::from_millis(elapsed_ms.get()),
        );
        assert_eq!(calls.get(), 1);
        assert!(
            matches!(result, Err(ReviewFailure::Unavailable(_))),
            "expected Unavailable, got {result:?}"
        );

        // When first candidate fails immediately (0ms elapsed), remaining == floor == 6s
        // so the second candidate IS tried with the full 6s share.
        let elapsed_zero = Cell::new(0_u64);
        let calls_zero = Cell::new(0_u32);
        let second_wins = try_judges(
            &config,
            Review::ALWAYS,
            Vec::new(),
            |_| accounts.iter().map(|a| (a, false)),
            |_, acc, budget| {
                calls_zero.set(calls_zero.get() + 1);
                assert_eq!(budget, Duration::from_secs(6));
                if acc.id.0 == "claude:1" {
                    Err(ReviewFailure::Unavailable("unavailable".into()))
                } else {
                    Ok(Verdict::Approve {
                        rationale: "ok".into(),
                    })
                }
            },
            || base + Duration::from_millis(elapsed_zero.get()),
        );
        assert_eq!(calls_zero.get(), 2);
        assert!(second_wins.is_ok(), "{second_wins:?}");
    }

    #[test]
    fn followup_settings_and_multi_provider_decoders_work_without_local_ml() {
        let (settings, problems) = ApprovalSettings::resolve(
            Some(Ok(
                r#"{"mode":"auto","auto_followup":false,"max_auto_followups":99}"#,
            )),
            None,
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert!(!settings.auto_followup);
        assert_eq!(settings.max_auto_followups, MAX_CONSECUTIVE_FOLLOWUPS_CAP);

        let prompt =
            vapor_core::followup::followup_prompt(&vapor_core::followup::FollowupContext {
                client: "codex",
                cwd: "/repo",
                task: None,
                recent_turns: &[],
                earlier_requests: &[],
                user_prompt: Some("Check both versions."),
                assistant_response: "Step 2 needs testing. Choose v1 or v2.",
                progress: "",
                from_screen_tail: false,
                auto_followups_so_far: 0,
                max_auto_followups: 2,
            })
            .unwrap();
        let reply = |step: &str, wait: &str| {
            serde_json::json!({
                "independent": step, "blocked_on": wait, "complete": false,
                "request_quote": "Check both versions.", "answer_quote": "Step 2 needs testing.",
                "rationale": "One check remains."
            })
        };
        let claude_out = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "structured_output": reply("verify", "none"),
        });
        let check =
            review_answer(claude_out.to_string().as_bytes(), parse_followup_answer).unwrap();
        assert!(matches!(
            check.resolve(&prompt),
            Ok(FollowupVerdict::Followup { .. })
        ));

        let codex_out = [
            serde_json::json!({"type":"thread.started"}),
            serde_json::json!({"type":"item.completed","item":{"id":"m1","type":"agent_message",
                "text":reply("none","external").to_string()}}),
            serde_json::json!({"type":"turn.completed","status":"completed"}),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let wait = parse_codex_jsonl_with(codex_out.as_bytes(), parse_followup_answer).unwrap();
        assert!(matches!(
            wait.resolve(&prompt),
            Ok(FollowupVerdict::Done { .. })
        ));

        let mut choice = reply("none", "person");
        choice["answer_quote"] = serde_json::json!("Choose v1 or v2.");
        let mut agy_reply = AgyReply::default();
        let agy_step = serde_json::json!({
            "event":"step_update","step_index":2,"step_update":{
                "step_type":"agent_response", "state":"DONE","text_delta":choice.to_string()
            }
        });
        let pending = agy_response_with(agy_step, &mut agy_reply, parse_followup_answer)
            .unwrap()
            .unwrap();
        assert!(matches!(
            pending.resolve(&prompt),
            Ok(FollowupVerdict::NeedsPerson { .. })
        ));

        let tmp = agy_reviewer_home();
        let text = choice.to_string();
        let mut worker = agy_reviewer(tmp.path(), |_| {}, &text);
        let verdict = worker
            .send_with(
                &serde_json::json!({"event":"user","message":{"content":prompt}}),
                Instant::now() + Duration::from_secs(5),
                Review::ALWAYS,
                parse_followup_answer,
            )
            .unwrap();
        assert!(matches!(
            verdict.resolve(&prompt),
            Ok(FollowupVerdict::NeedsPerson { .. })
        ));
        check_review_cleanup(tmp.path(), worker);
    }
}
