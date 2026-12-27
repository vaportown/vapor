// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Deterministic Simulation Testing (DST) for Rex pane recovery, wrapper
//! lifecycle, and idempotent session starts.
//!
//! Models three asynchronous actors (daemon, Rex server, and wrapper processes)
//! on a virtual clock under seeded fault injection: daemon restarts and
//! upgrades, Rex disconnects and restarts, late pane opens, wrapper SIGKILL
//! and SIGTERM exits, OS PID recycling, manual closes, duplicate start keys,
//! `STARTING` and `CLOSING` timers, rolling recovery caps, and legacy 0.7.35
//! `retained_terminal` checkpoints.

use std::collections::{BTreeMap, BTreeSet};

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

use crate::SimClock;

/// How long a newly opened pane's wrapper has to register before `settle_timeout`.
pub const STARTING_SECS: u64 = 120;
/// Grace period for a manually closed pane's wrapper to exit (`CLOSING`).
pub const CLOSING_SECS: u64 = 6;
/// Maximum automatic recoveries allowed within [`RECOVERY_WINDOW_SECS`].
pub const RECOVERY_LIMIT: usize = 3;
/// Rolling window for automatic recovery accounting (10 minutes).
pub const RECOVERY_WINDOW_SECS: u64 = 600;
/// Grace window before reopening a missing pane on a restarted Rex server.
pub const REX_MISSING_GRACE_SECS: u64 = 5;
/// Grace window before reopening an idle shell pane on a restarted Rex server.
pub const REX_IDLE_SHELL_GRACE_SECS: u64 = 60;
/// Slack used by `reap_reused_pids` when only process age is available.
pub const PID_REUSE_SLACK_SECS: u64 = 120;

const PID_POOL_START: u32 = 100;
const PID_POOL_LEN: u32 = 12;

/// Fault injection probabilities per simulation step.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveryFaults {
    /// Probability of submitting a duplicate `NewSession.key` start request.
    pub duplicate_start: f64,
    /// Probability that Rex accepts an open request but the reply is lost (`Opened::Unsure`).
    pub lost_open_reply: f64,
    /// Probability that Rex refuses an open request (`code=conflict`).
    pub refuse_open: f64,
    /// Probability that an accepted pane delays beyond `STARTING_SECS` before spawning.
    pub late_pane_open: f64,
    /// Probability that a running wrapper dies abruptly (SIGKILL or SIGTERM).
    pub wrapper_crash: f64,
    /// Conditional probability that a crash is a signal (`SIGTERM`) rather than `SIGKILL`.
    pub signal_kill_share: f64,
    /// Probability that a wrapper dies after claiming its receipt and before `attach`.
    pub crash_before_attach: f64,
    /// Probability that the OS recycles a dead PID to an unrelated live process.
    pub pid_recycle: f64,
    /// Probability that the person manually closes a session pane.
    pub manual_close: f64,
    /// Probability that the Rex server crashes and restarts with a new instance ID.
    pub rex_restart: f64,
    /// Probability that the daemon crashes and restarts/upgrades.
    pub daemon_restart: f64,
    /// Probability of a long daemon outage (> `RECOVERY_WINDOW_SECS`).
    pub long_daemon_outage: f64,
    /// Probability that a wrapper exits cleanly (exit 0) during normal operation.
    pub clean_exit: f64,
    /// Probability that a recovery wrapper check fails (`recovery_program_failed`).
    pub program_check_fail: f64,
}

impl RecoveryFaults {
    /// High-stress fault profile exercising every recovery edge case and race.
    #[must_use]
    pub fn aggressive() -> Self {
        Self {
            duplicate_start: 0.25,
            lost_open_reply: 0.25,
            refuse_open: 0.06,
            late_pane_open: 0.20,
            wrapper_crash: 0.18,
            signal_kill_share: 0.40,
            crash_before_attach: 0.25,
            pid_recycle: 0.45,
            manual_close: 0.015,
            rex_restart: 0.025,
            daemon_restart: 0.03,
            long_daemon_outage: 0.05,
            clean_exit: 0.015,
            program_check_fail: 0.08,
        }
    }

    /// Clean baseline with no injected crashes, drops, or restarts.
    #[must_use]
    pub fn none() -> Self {
        Self {
            duplicate_start: 0.15,
            lost_open_reply: 0.0,
            refuse_open: 0.0,
            late_pane_open: 0.0,
            wrapper_crash: 0.0,
            signal_kill_share: 0.0,
            crash_before_attach: 0.0,
            pid_recycle: 0.0,
            manual_close: 0.05,
            rex_restart: 0.0,
            daemon_restart: 0.0,
            long_daemon_outage: 0.0,
            clean_exit: 0.08,
            program_check_fail: 0.0,
        }
    }
}

/// Optional deliberate protocol bug for negative-control mutation testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryBug {
    /// Faithful protocol.
    None,
    /// Skip receipt lock and key fencing in `mission_receipts::hold`.
    SkipReceiptFence,
    /// Allow `claim_rex_restore` to resurrect manually closed or refused sessions.
    ResurrectClosed,
    /// Skip `RecoveryLimit` and `exhausted` enforcement on automatic recovery.
    SkipRecoveryLimit,
    /// Re-adopt a birth-mismatched recycled PID from `watched_tasks` in `recall_wrappers`.
    HijackRecycledPid,
    /// Do not re-arm `settle_timeout` when a wrapper holds the receipt but has not attached.
    DropSettleFollowup,
    /// Leave a stale `vapor.ended` facet on a task reopened by `claim_rex_restore`.
    KeepStaleEndedOnRestore,
    /// Admit a legacy `retained_terminal` checkpoint on the same Rex server instance.
    AllowRetainedSameServer,
}

/// Named invariant checked after every simulation step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvariantKind {
    SingleLiveOwner,
    WrapperOwnershipSound,
    NoResurrectClosedOrRefused,
    BoundedRecoveries,
    NoStaleEndedOnLive,
    RetainedUpgradeOnly,
    EventualConvergence,
}

/// Failure report returned when an invariant is broken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantViolation {
    pub kind: InvariantKind,
    pub seed: u64,
    pub step: usize,
    pub detail: String,
}

/// Summary counters and deterministic trace for one recovery simulation seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub seed: u64,
    pub steps: usize,
    pub final_now_secs: u64,
    pub duplicate_starts_deduped: u32,
    pub late_panes_fenced: u32,
    pub lost_open_replies: u32,
    pub open_refusals: u32,
    pub wrapper_sigkills: u32,
    pub wrapper_sigterms: u32,
    pub crashes_before_attach: u32,
    pub pid_recycles: u32,
    pub manual_closes: u32,
    pub clean_exits: u32,
    pub rex_restarts: u32,
    pub daemon_restarts: u32,
    pub rex_inplace_restores: u32,
    pub daemon_reopens: u32,
    pub recovery_caps_hit: u32,
    pub retained_upgrades_admitted: u32,
    pub retained_same_server_refused: u32,
    pub starting_timeouts: u32,
    pub closing_timeouts: u32,
    pub converged_sessions: usize,
    pub trace: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskState {
    None,
    Launching,
    Working,
    Failed,
    Exited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndedKind {
    Closed,
    GroupClosed,
    Exited,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LostFacet {
    at: u64,
    rex_recovery: bool,
    reason: Option<&'static str>,
    retained_only_at: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReceiptMark {
    Empty,
    Claimed(u32),
    Void,
    Next(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReceiptFile {
    mark: ReceiptMark,
    lock_holder: Option<(u32, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Checkpoint {
    session_run: u64,
    block: String,
    server_instance: u64,
    wrapper_pid: u32,
    wrapper_birth: u64,
    conversation: String,
    earlier_terminal: Option<String>,
    signal_killed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OsRole {
    Wrapper {
        task_id: String,
        open_key: Option<u64>,
        rex_instance: u64,
        block: String,
        session_run: u64,
        claimed: bool,
        registered: bool,
        attach_at: u64,
        closing_deadline: Option<u64>,
    },
    Unrelated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OsProcess {
    pid: u32,
    birth: u64,
    started_at: u64,
    role: OsRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingPane {
    task_id: String,
    open_key: u64,
    block: String,
    rex_instance: u64,
    spawn_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RexPane {
    block: String,
    idle_shell: bool,
    foreground_pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionTask {
    id: String,
    start_key: String,
    conversation: String,
    state: TaskState,
    opening_key: Option<u64>,
    has_pane: bool,
    rex_block: Option<String>,
    session_run: Option<u64>,
    pid: Option<u32>,
    ended_facet: Option<EndedKind>,
    lost_facet: Option<LostFacet>,
    /// Mirrors `lost::Retry`: `(session_run, rex_block)` restored on refusal so
    /// `done(task)` stays true and a duplicate `NewSession.key` cannot resurrect it.
    retry_saved: Option<(u64, Option<String>)>,
    opened_here: bool,
    is_legacy_terminal: bool,
    updated_at: u64,
    recoveries: Vec<u64>,
    starting_deadline: Option<u64>,
    /// Ground-truth trackers for invariant checking.
    manual_closed_ever: bool,
    refused_auto: bool,
    retained_claimed_once: bool,
    retained_admitted_server: Option<u64>,
    resurrected_closed: bool,
    resurrected_refused: bool,
}

impl SessionTask {
    fn new_fresh(id: &str, key: &str, conv: &str, now: u64) -> Self {
        Self {
            id: id.to_owned(),
            start_key: key.to_owned(),
            conversation: conv.to_owned(),
            state: TaskState::None,
            opening_key: None,
            has_pane: false,
            rex_block: None,
            session_run: None,
            pid: None,
            ended_facet: None,
            lost_facet: None,
            retry_saved: None,
            opened_here: false,
            is_legacy_terminal: false,
            updated_at: now,
            recoveries: Vec::new(),
            starting_deadline: None,
            manual_closed_ever: false,
            refused_auto: false,
            retained_claimed_once: false,
            retained_admitted_server: None,
            resurrected_closed: false,
            resurrected_refused: false,
        }
    }

    fn new_legacy_retained(id: &str, conv: &str, block: &str, now: u64) -> Self {
        Self {
            id: id.to_owned(),
            start_key: id.to_owned(),
            conversation: conv.to_owned(),
            state: TaskState::Failed,
            opening_key: None,
            has_pane: false,
            rex_block: Some(block.to_owned()),
            session_run: Some(1),
            pid: Some(PID_POOL_START),
            ended_facet: None,
            lost_facet: Some(LostFacet {
                at: now.saturating_sub(30),
                rex_recovery: false,
                reason: None,
                retained_only_at: true,
            }),
            retry_saved: None,
            opened_here: false,
            is_legacy_terminal: true,
            updated_at: now.saturating_sub(30),
            recoveries: Vec::new(),
            starting_deadline: None,
            manual_closed_ever: false,
            refused_auto: false,
            retained_claimed_once: false,
            retained_admitted_server: None,
            resurrected_closed: false,
            resurrected_refused: false,
        }
    }

    fn ended(&self) -> Option<EndedKind> {
        if let Some(kind) = self.ended_facet {
            return Some(kind);
        }
        if !matches!(self.state, TaskState::Exited | TaskState::Failed) {
            return None;
        }
        if self.state == TaskState::Exited && self.manual_closed_ever {
            Some(EndedKind::Closed)
        } else if self.lost_facet.is_some() {
            Some(EndedKind::Lost)
        } else {
            Some(EndedKind::Exited)
        }
    }

    fn done(&self) -> bool {
        let closed = matches!(
            self.ended(),
            Some(EndedKind::Closed | EndedKind::GroupClosed)
        );
        let has_pane = self.rex_block.is_some() && self.state != TaskState::Failed;
        closed || has_pane || self.session_run.is_some()
    }

    fn starting(&self) -> bool {
        self.state == TaskState::Launching
            && self.session_run.is_none()
            && self.opened_here
            && self.ended().is_none()
    }

    fn pending_recovery(&self) -> bool {
        self.state == TaskState::Failed
            && self
                .lost_facet
                .as_ref()
                .is_some_and(|lost| lost.rex_recovery)
    }

    fn recent_recoveries(&self, at: u64) -> Vec<u64> {
        self.recoveries
            .iter()
            .copied()
            .filter(|t| at.saturating_sub(*t) < RECOVERY_WINDOW_SECS)
            .collect()
    }

    fn exhausted(&self) -> bool {
        self.lost_facet
            .as_ref()
            .is_some_and(|lost| self.recent_recoveries(lost.at).len() >= RECOVERY_LIMIT)
    }

    fn record_recovery(&mut self, now: u64, enforce_limit: bool) -> bool {
        let mut times = self.recent_recoveries(now);
        if enforce_limit && times.len() >= RECOVERY_LIMIT {
            return false;
        }
        times.push(now);
        self.recoveries = times;
        true
    }

    fn retained_terminal(&self, cp: &Checkpoint) -> bool {
        self.is_legacy_terminal
            && cp.earlier_terminal.as_deref() == Some(self.id.as_str())
            && self.conversation == cp.conversation
            && self.lost_facet.as_ref().is_some_and(|lost| {
                lost.retained_only_at && !lost.rex_recovery && lost.reason.is_none()
            })
    }
}

struct World {
    seed: u64,
    rng: ChaCha8Rng,
    clock: SimClock,
    faults: RecoveryFaults,
    bug: RecoveryBug,
    step: usize,

    daemon_up: bool,
    daemon_wake_at: u64,

    rex_up: bool,
    rex_wake_at: u64,
    rex_instance: u64,
    rex_started_at: u64,
    rex_keys: BTreeMap<u64, String>,
    rex_panes: BTreeMap<String, RexPane>,
    pending_panes: Vec<PendingPane>,

    next_birth: u64,
    next_open_key: u64,
    next_session_run: u64,
    next_block_seq: u64,

    os_procs: BTreeMap<u32, OsProcess>,
    receipts: BTreeMap<String, ReceiptFile>,
    checkpoints: BTreeMap<String, Checkpoint>,

    /// In-memory daemon `Wrappers` map: session_run -> (pid, birth).
    daemon_wrappers: BTreeMap<u64, (u32, u64)>,
    /// Durable SQLite `_vapor_wrappers` table: session_run -> (pid, birth).
    stored_wrappers: BTreeMap<u64, (u32, u64)>,

    tasks: BTreeMap<String, SessionTask>,
    report: RecoveryReport,
}

impl World {
    fn new(seed: u64, faults: RecoveryFaults, bug: RecoveryBug) -> Self {
        let clock = SimClock::default();
        let now = clock.now_secs();
        let mut tasks = BTreeMap::new();
        let mut checkpoints = BTreeMap::new();
        let mut rex_panes = BTreeMap::new();

        tasks.insert(
            "s-alpha".into(),
            SessionTask::new_fresh("s-alpha", "key-alpha", "conv-alpha", now),
        );
        tasks.insert(
            "s-beta".into(),
            SessionTask::new_fresh("s-beta", "key-beta", "conv-beta", now),
        );
        tasks.insert(
            "s-gamma".into(),
            SessionTask::new_fresh("s-gamma", "key-gamma", "conv-gamma", now),
        );

        let legacy_block = "b-legacy".to_owned();
        tasks.insert(
            "session-legacy".into(),
            SessionTask::new_legacy_retained("session-legacy", "conv-legacy", &legacy_block, now),
        );
        checkpoints.insert(
            "session-legacy".into(),
            Checkpoint {
                session_run: 1,
                block: legacy_block.clone(),
                server_instance: 1,
                wrapper_pid: PID_POOL_START,
                wrapper_birth: 1,
                conversation: "conv-legacy".into(),
                earlier_terminal: Some("session-legacy".into()),
                signal_killed: false,
            },
        );
        rex_panes.insert(
            legacy_block.clone(),
            RexPane {
                block: legacy_block,
                idle_shell: true,
                foreground_pid: None,
            },
        );

        Self {
            seed,
            rng: ChaCha8Rng::seed_from_u64(seed),
            clock,
            faults,
            bug,
            step: 0,
            daemon_up: true,
            daemon_wake_at: now,
            rex_up: true,
            rex_wake_at: now,
            rex_instance: 1,
            rex_started_at: now.saturating_sub(120),
            rex_keys: BTreeMap::new(),
            rex_panes,
            pending_panes: Vec::new(),
            next_birth: 2,
            next_open_key: 10,
            next_session_run: 10,
            next_block_seq: 1,
            os_procs: BTreeMap::new(),
            receipts: BTreeMap::new(),
            checkpoints,
            daemon_wrappers: BTreeMap::new(),
            stored_wrappers: BTreeMap::new(),
            tasks,
            report: RecoveryReport {
                seed,
                steps: 0,
                final_now_secs: now,
                duplicate_starts_deduped: 0,
                late_panes_fenced: 0,
                lost_open_replies: 0,
                open_refusals: 0,
                wrapper_sigkills: 0,
                wrapper_sigterms: 0,
                crashes_before_attach: 0,
                pid_recycles: 0,
                manual_closes: 0,
                clean_exits: 0,
                rex_restarts: 0,
                daemon_restarts: 0,
                rex_inplace_restores: 0,
                daemon_reopens: 0,
                recovery_caps_hit: 0,
                retained_upgrades_admitted: 0,
                retained_same_server_refused: 0,
                starting_timeouts: 0,
                closing_timeouts: 0,
                converged_sessions: 0,
                trace: Vec::new(),
            },
        }
    }

    fn hit(&mut self, prob: f64) -> bool {
        prob > 0.0 && self.rng.random_bool(prob.clamp(0.0, 1.0))
    }

    fn now(&self) -> u64 {
        self.clock.now_secs()
    }

    fn log(&mut self, msg: impl Into<String>) {
        let now = self.now() - SimClock::DEFAULT_START_SECS;
        self.report
            .trace
            .push(format!("t={now} step={} {}", self.step, msg.into()));
    }

    fn alloc_pid(&mut self) -> Option<(u32, u64)> {
        let offset = self.rng.random_range(0..PID_POOL_LEN);
        for i in 0..PID_POOL_LEN {
            let pid = PID_POOL_START + (offset + i) % PID_POOL_LEN;
            if !self.os_procs.contains_key(&pid) {
                let birth = self.next_birth;
                self.next_birth += 1;
                return Some((pid, birth));
            }
        }
        None
    }

    fn alloc_block(&mut self) -> String {
        let seq = self.next_block_seq;
        self.next_block_seq += 1;
        format!("b-{seq}")
    }

    fn alloc_open_key(&mut self) -> u64 {
        let key = self.next_open_key;
        self.next_open_key += 1;
        key
    }

    fn alloc_session_run(&mut self) -> u64 {
        let run = self.next_session_run;
        self.next_session_run += 1;
        run
    }

    fn process_birth(&self, pid: u32) -> Option<u64> {
        self.os_procs.get(&pid).map(|p| p.birth)
    }

    fn wrapper_runs(&self, pid: u32, birth: u64) -> bool {
        self.process_birth(pid) == Some(birth)
    }

    fn prune_live_daemon_wrappers(&mut self) {
        let live = &self.os_procs;
        self.daemon_wrappers
            .retain(|_, (pid, birth)| live.get(pid).is_some_and(|p| p.birth == *birth));
    }

    fn receipt_runs(&self, task_id: &str) -> bool {
        let Some(r) = self.receipts.get(task_id) else {
            return false;
        };
        r.lock_holder
            .is_some_and(|(pid, birth)| self.os_procs.get(&pid).is_some_and(|p| p.birth == birth))
    }

    fn receipt_fence(&mut self, task_id: &str) -> bool {
        if self.receipt_runs(task_id) {
            return false;
        }
        let r = self
            .receipts
            .entry(task_id.to_owned())
            .or_insert(ReceiptFile {
                mark: ReceiptMark::Empty,
                lock_holder: None,
            });
        r.lock_holder = None;
        let free = matches!(r.mark, ReceiptMark::Empty | ReceiptMark::Next(_));
        if free {
            r.mark = ReceiptMark::Void;
        }
        free || r.mark == ReceiptMark::Void
    }

    fn receipt_allow(&mut self, task_id: &str, open_key: u64) -> bool {
        self.prune_live_daemon_wrappers();
        if let Some(run) = self.tasks.get(task_id).and_then(|t| t.session_run)
            && self.daemon_wrappers.contains_key(&run)
        {
            return false;
        }
        if self.receipt_runs(task_id) {
            return false;
        }
        let r = self
            .receipts
            .entry(task_id.to_owned())
            .or_insert(ReceiptFile {
                mark: ReceiptMark::Empty,
                lock_holder: None,
            });
        r.lock_holder = None;
        r.mark = ReceiptMark::Next(open_key);
        true
    }

    fn receipt_hold(&mut self, task_id: &str, open_key: u64, pid: u32, birth: u64) -> bool {
        if self.bug == RecoveryBug::SkipReceiptFence {
            // Bypass lock and opening-key fencing when another wrapper is active
            // or a new opening key was issued, while still honoring manual-close
            // and refused-recovery voids so SingleLiveOwner is isolated cleanly.
            let closed_or_refused = self
                .tasks
                .get(task_id)
                .is_some_and(|t| t.manual_closed_ever || t.refused_auto);
            if closed_or_refused {
                return false;
            }
            let r = self
                .receipts
                .entry(task_id.to_owned())
                .or_insert(ReceiptFile {
                    mark: ReceiptMark::Empty,
                    lock_holder: None,
                });
            r.mark = ReceiptMark::Claimed(pid);
            r.lock_holder = Some((pid, birth));
            return true;
        }
        if self.receipt_runs(task_id) {
            return false;
        }
        let r = self
            .receipts
            .entry(task_id.to_owned())
            .or_insert(ReceiptFile {
                mark: ReceiptMark::Empty,
                lock_holder: None,
            });
        r.lock_holder = None;
        let allowed = match r.mark {
            ReceiptMark::Empty => true,
            ReceiptMark::Next(k) => k == open_key,
            ReceiptMark::Void | ReceiptMark::Claimed(_) => false,
        };
        if !allowed {
            return false;
        }
        r.mark = ReceiptMark::Claimed(pid);
        r.lock_holder = Some((pid, birth));
        true
    }

    fn release_proc_resources(&mut self, pid: u32, birth: u64) {
        for r in self.receipts.values_mut() {
            if r.lock_holder == Some((pid, birth)) {
                r.lock_holder = None;
            }
        }
        for pane in self.rex_panes.values_mut() {
            if pane.foreground_pid == Some(pid) {
                pane.foreground_pid = None;
                pane.idle_shell = true;
            }
        }
    }

    fn begin_session(&mut self, task_id: &str, fault_phase: bool) {
        if !self.daemon_up || !self.rex_up {
            return;
        }
        let now = self.now();
        let Some(task) = self.tasks.get(task_id).cloned() else {
            return;
        };
        if task.is_legacy_terminal {
            return;
        }
        if task.done() {
            self.report.duplicate_starts_deduped += 1;
            self.log(format!("begin({task_id}) -> idempotent noop"));
            return;
        }
        let open_key = if task.state == TaskState::None {
            self.alloc_open_key()
        } else if task.state == TaskState::Failed {
            let k = self.alloc_open_key();
            if !self.receipt_allow(task_id, k) {
                return;
            }
            k
        } else {
            task.opening_key.unwrap_or_else(|| self.alloc_open_key())
        };
        if let Some(t) = self.tasks.get_mut(task_id) {
            if t.state == TaskState::Failed {
                t.rex_block = None;
                t.has_pane = false;
            }
            t.state = TaskState::Launching;
            t.opening_key = Some(open_key);
            t.opened_here = true;
            t.ended_facet = None;
            t.updated_at = now;
            t.starting_deadline = Some(now + STARTING_SECS);
        }
        self.send_open_to_rex(task_id, open_key, fault_phase);
    }

    fn send_open_to_rex(&mut self, task_id: &str, open_key: u64, fault_phase: bool) {
        if !self.daemon_up || !self.rex_up {
            return;
        }
        let now = self.now();
        if !self.rex_keys.contains_key(&open_key)
            && fault_phase
            && self.hit(self.faults.refuse_open)
        {
            self.report.open_refusals += 1;
            if let Some(t) = self.tasks.get_mut(task_id) {
                t.state = TaskState::Failed;
                t.starting_deadline = None;
                if let Some((orig_run, orig_block)) = t.retry_saved.take() {
                    t.refused_auto = true;
                    t.opening_key = None;
                    t.session_run = Some(orig_run);
                    t.rex_block = orig_block;
                    t.lost_facet = Some(LostFacet {
                        at: now,
                        rex_recovery: false,
                        reason: Some("Rex group full"),
                        retained_only_at: false,
                    });
                }
            }
            self.log(format!("open({task_id}, k={open_key}) -> refused"));
            return;
        }

        let block = if let Some(existing) = self.rex_keys.get(&open_key) {
            existing.clone()
        } else {
            let block = self.alloc_block();
            self.rex_keys.insert(open_key, block.clone());
            self.rex_panes.insert(
                block.clone(),
                RexPane {
                    block: block.clone(),
                    idle_shell: false,
                    foreground_pid: None,
                },
            );
            let delay = if fault_phase && self.hit(self.faults.late_pane_open) {
                if self.hit(0.5) {
                    // Arrive right before STARTING_SECS so attach can race settle_timeout.
                    STARTING_SECS.saturating_sub(self.rng.random_range(1..=15))
                } else {
                    // Arrive after STARTING_SECS so a retry can already be running.
                    STARTING_SECS + self.rng.random_range(12..=30)
                }
            } else {
                self.rng.random_range(1..=4)
            };
            self.pending_panes.push(PendingPane {
                task_id: task_id.to_owned(),
                open_key,
                block: block.clone(),
                rex_instance: self.rex_instance,
                spawn_at: now + delay,
            });
            block
        };

        if fault_phase && self.hit(self.faults.lost_open_reply) {
            self.report.lost_open_replies += 1;
            self.log(format!(
                "open({task_id}, k={open_key}) -> reply lost (unsure)"
            ));
            return;
        }

        if let Some(t) = self.tasks.get_mut(task_id)
            && t.rex_block.is_none()
        {
            t.rex_block = Some(block);
            t.has_pane = true;
            t.updated_at = now;
        }
        self.log(format!("open({task_id}, k={open_key}) -> pane opened"));
    }

    fn materialize_pending_panes(&mut self, fault_phase: bool) {
        if !self.rex_up {
            return;
        }
        let now = self.now();
        let mut remaining = Vec::new();
        let pending = std::mem::take(&mut self.pending_panes);
        for p in pending {
            if p.rex_instance != self.rex_instance {
                continue;
            }
            if p.spawn_at > now {
                remaining.push(p);
                continue;
            }
            let Some((pid, birth)) = self.alloc_pid() else {
                remaining.push(p);
                continue;
            };
            let run = self.alloc_session_run();
            if self.receipt_hold(&p.task_id, p.open_key, pid, birth) {
                if let Some(t) = self.tasks.get_mut(&p.task_id) {
                    if t.manual_closed_ever {
                        t.resurrected_closed = true;
                    }
                    if t.refused_auto {
                        t.resurrected_refused = true;
                    }
                }
                if let Some(pane) = self.rex_panes.get_mut(&p.block) {
                    pane.foreground_pid = Some(pid);
                    pane.idle_shell = false;
                }
                let attach_delay = if fault_phase && self.hit(self.faults.crash_before_attach) {
                    self.rng.random_range(25..=55)
                } else {
                    self.rng.random_range(0..=3)
                };
                self.os_procs.insert(
                    pid,
                    OsProcess {
                        pid,
                        birth,
                        started_at: now,
                        role: OsRole::Wrapper {
                            task_id: p.task_id.clone(),
                            open_key: Some(p.open_key),
                            rex_instance: self.rex_instance,
                            block: p.block.clone(),
                            session_run: run,
                            claimed: true,
                            registered: false,
                            attach_at: now + attach_delay,
                            closing_deadline: None,
                        },
                    },
                );
                self.log(format!(
                    "spawn_claim({}, k={}, pid={pid}, b={birth})",
                    p.task_id, p.open_key
                ));
                if fault_phase && attach_delay <= 3 && self.hit(self.faults.crash_before_attach) {
                    self.report.crashes_before_attach += 1;
                    self.os_procs.remove(&pid);
                    self.release_proc_resources(pid, birth);
                    self.log(format!("crash_before_attach({}, pid={pid})", p.task_id));
                }
            } else {
                self.report.late_panes_fenced += 1;
                self.log(format!("fenced_late_pane({}, k={})", p.task_id, p.open_key));
            }
        }
        self.pending_panes = remaining;
    }

    fn attach_unregistered_wrappers(&mut self) {
        if !self.daemon_up {
            return;
        }
        let now = self.now();
        let pids: Vec<u32> = self
            .os_procs
            .iter()
            .filter_map(|(&pid, proc)| match &proc.role {
                OsRole::Wrapper {
                    claimed: true,
                    registered: false,
                    attach_at,
                    closing_deadline: None,
                    ..
                } if now >= *attach_at => Some(pid),
                _ => None,
            })
            .collect();

        for pid in pids {
            let Some(proc_snap) = self.os_procs.get(&pid).cloned() else {
                continue;
            };
            let OsRole::Wrapper {
                task_id,
                rex_instance,
                block,
                session_run,
                ..
            } = proc_snap.role
            else {
                continue;
            };
            let Some(task) = self.tasks.get(&task_id) else {
                continue;
            };
            if task.manual_closed_ever || task.state != TaskState::Launching {
                continue;
            }
            let conv = task.conversation.clone();
            if let Some(t) = self.tasks.get_mut(&task_id) {
                t.state = TaskState::Working;
                t.has_pane = true;
                t.rex_block = Some(block.clone());
                t.session_run = Some(session_run);
                t.pid = Some(pid);
                t.ended_facet = None;
                t.lost_facet = None;
                t.retry_saved = None;
                t.starting_deadline = None;
                t.updated_at = now;
            }
            if let Some(OsProcess {
                role: OsRole::Wrapper { registered, .. },
                ..
            }) = self.os_procs.get_mut(&pid)
            {
                *registered = true;
            }
            self.daemon_wrappers
                .insert(session_run, (pid, proc_snap.birth));
            self.stored_wrappers
                .insert(session_run, (pid, proc_snap.birth));
            self.checkpoints.insert(
                task_id.clone(),
                Checkpoint {
                    session_run,
                    block,
                    server_instance: rex_instance,
                    wrapper_pid: pid,
                    wrapper_birth: proc_snap.birth,
                    conversation: conv,
                    earlier_terminal: None,
                    signal_killed: false,
                },
            );
            self.log(format!("attach({task_id}, pid={pid}, run={session_run})"));
        }
    }

    fn process_starting_timeouts(&mut self) {
        if !self.daemon_up {
            return;
        }
        let now = self.now();
        let due: Vec<String> = self
            .tasks
            .values()
            .filter(|t| {
                t.state == TaskState::Launching && t.starting_deadline.is_some_and(|d| now >= d)
            })
            .map(|t| t.id.clone())
            .collect();

        for id in due {
            let Some(task) = self.tasks.get(&id).cloned() else {
                continue;
            };
            if task.session_run.is_some() {
                if let Some(t) = self.tasks.get_mut(&id) {
                    t.starting_deadline = None;
                }
                continue;
            }
            self.report.starting_timeouts += 1;
            let stopped = self.receipt_fence(&id);
            if !stopped && self.receipt_runs(&id) {
                if let Some(t) = self.tasks.get_mut(&id) {
                    t.starting_deadline = if self.bug == RecoveryBug::DropSettleFollowup {
                        None
                    } else {
                        Some(now + CLOSING_SECS)
                    };
                }
                self.log(format!("settle_timeout({id}) -> wrapper holds receipt"));
                continue;
            }
            if let Some(t) = self.tasks.get_mut(&id) {
                t.starting_deadline = None;
                if t.ended().is_none() && t.session_run.is_none() {
                    t.state = TaskState::Failed;
                    t.updated_at = now;
                    if let Some((orig_run, orig_block)) = t.retry_saved.take() {
                        t.refused_auto = true;
                        t.session_run = Some(orig_run);
                        t.rex_block = orig_block;
                        t.lost_facet = Some(LostFacet {
                            at: now,
                            rex_recovery: false,
                            reason: Some("It never started."),
                            retained_only_at: false,
                        });
                    }
                }
            }
            self.log(format!(
                "settle_timeout({id}) -> failed (stopped={stopped})"
            ));
        }
    }

    fn manual_close(&mut self, task_id: &str) {
        if !self.daemon_up || !self.rex_up {
            return;
        }
        let now = self.now();
        let Some(task) = self.tasks.get(task_id).cloned() else {
            return;
        };
        if task.manual_closed_ever || matches!(task.state, TaskState::None | TaskState::Exited) {
            return;
        }
        self.report.manual_closes += 1;
        let _ = self.receipt_fence(task_id);
        if let Some(block) = &task.rex_block {
            self.rex_panes.remove(block);
        }
        let mut any_running = false;
        for proc in self.os_procs.values_mut() {
            if let OsRole::Wrapper {
                task_id: tid,
                closing_deadline,
                ..
            } = &mut proc.role
                && tid == task_id
            {
                *closing_deadline = Some(now + CLOSING_SECS);
                any_running = true;
            }
        }
        let close_kind = if self.hit(0.30) {
            EndedKind::GroupClosed
        } else {
            EndedKind::Closed
        };
        if let Some(t) = self.tasks.get_mut(task_id) {
            t.manual_closed_ever = true;
            t.ended_facet = Some(close_kind);
            t.starting_deadline = None;
            t.retry_saved = None;
            t.updated_at = now;
            if !any_running {
                t.state = TaskState::Exited;
                t.lost_facet = None;
                self.checkpoints.remove(task_id);
            }
        }
        self.log(format!("manual_close({task_id}, running={any_running})"));
    }

    fn process_closing_wrappers(&mut self) {
        let now = self.now();
        let exiting: Vec<(u32, u64, String, u64)> = self
            .os_procs
            .iter()
            .filter_map(|(&pid, proc)| match &proc.role {
                OsRole::Wrapper {
                    task_id,
                    session_run,
                    closing_deadline: Some(dl),
                    ..
                } if now >= *dl => Some((pid, proc.birth, task_id.clone(), *session_run)),
                _ => None,
            })
            .collect();

        for (pid, birth, task_id, run) in exiting {
            self.report.closing_timeouts += 1;
            self.os_procs.remove(&pid);
            self.release_proc_resources(pid, birth);
            if self.daemon_up {
                self.daemon_wrappers.remove(&run);
                self.stored_wrappers.remove(&run);
                if let Some(t) = self.tasks.get_mut(&task_id)
                    && t.manual_closed_ever
                    && t.state == TaskState::Launching
                {
                    t.state = TaskState::Exited;
                    t.lost_facet = None;
                    self.checkpoints.remove(&task_id);
                }
            }
            self.log(format!("closing_exit({task_id}, pid={pid})"));
        }
    }

    fn crash_wrapper(&mut self, pid: u32, by_signal: bool) {
        let Some(proc) = self.os_procs.remove(&pid) else {
            return;
        };
        let OsRole::Wrapper {
            task_id,
            session_run,
            ..
        } = proc.role
        else {
            return;
        };
        self.release_proc_resources(pid, proc.birth);
        if by_signal {
            self.report.wrapper_sigterms += 1;
            if let Some(cp) = self.checkpoints.get_mut(&task_id)
                && cp.session_run == session_run
                && cp.wrapper_pid == pid
                && cp.wrapper_birth == proc.birth
            {
                cp.signal_killed = true;
            }
            // Rex's layout watcher (`note_panes`) can observe the vanished pane
            // and mark `ENDED = Closed` before `reap_dead_tasks` or restore runs.
            if self.daemon_up
                && self.rex_up
                && let Some(t) = self.tasks.get_mut(&task_id)
                && t.state == TaskState::Working
            {
                t.ended_facet = Some(EndedKind::Closed);
            }
            self.log(format!("wrapper_sigterm({task_id}, pid={pid})"));
        } else {
            self.report.wrapper_sigkills += 1;
            self.log(format!("wrapper_sigkill({task_id}, pid={pid})"));
        }
    }

    fn clean_exit_wrapper(&mut self, pid: u32) {
        if !self.daemon_up {
            return;
        }
        let Some(proc) = self.os_procs.get(&pid).cloned() else {
            return;
        };
        let OsRole::Wrapper {
            task_id,
            session_run,
            registered: true,
            closing_deadline: None,
            ..
        } = proc.role
        else {
            return;
        };
        let now = self.now();
        self.os_procs.remove(&pid);
        self.release_proc_resources(pid, proc.birth);
        self.daemon_wrappers.remove(&session_run);
        self.stored_wrappers.remove(&session_run);
        if self
            .checkpoints
            .get(&task_id)
            .is_some_and(|cp| !cp.signal_killed)
        {
            self.checkpoints.remove(&task_id);
        }
        if let Some(t) = self.tasks.get_mut(&task_id)
            && !t.manual_closed_ever
        {
            t.state = TaskState::Exited;
            t.ended_facet = Some(EndedKind::Exited);
            t.updated_at = now;
        }
        self.report.clean_exits += 1;
        self.log(format!("clean_exit({task_id}, pid={pid})"));
    }

    fn recycle_dead_pid(&mut self) {
        let now = self.now();
        let candidates: Vec<u32> = (PID_POOL_START..PID_POOL_START + PID_POOL_LEN)
            .filter(|pid| !self.os_procs.contains_key(pid))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let pid = candidates[self.rng.random_range(0..candidates.len())];
        let birth = self.next_birth;
        self.next_birth += 1;
        self.os_procs.insert(
            pid,
            OsProcess {
                pid,
                birth,
                started_at: now,
                role: OsRole::Unrelated,
            },
        );
        self.report.pid_recycles += 1;
        self.log(format!("os_recycle_pid(pid={pid}, b={birth})"));
    }

    fn reap_dead_tasks(&mut self) {
        if !self.daemon_up {
            return;
        }
        let now = self.now();
        let ids: Vec<String> = self.tasks.keys().cloned().collect();
        for id in ids {
            let Some(task) = self.tasks.get(&id).cloned() else {
                continue;
            };
            if task.state == TaskState::Launching && task.manual_closed_ever {
                let any_live = self
                    .os_procs
                    .values()
                    .any(|p| matches!(&p.role, OsRole::Wrapper { task_id, .. } if task_id == &id));
                if !any_live {
                    if let Some(t) = self.tasks.get_mut(&id) {
                        t.state = TaskState::Exited;
                        t.lost_facet = None;
                        t.updated_at = now;
                    }
                    self.checkpoints.remove(&id);
                }
                continue;
            }
            if task.state != TaskState::Working {
                continue;
            }
            let Some(pid) = task.pid else {
                continue;
            };
            let dead = !self.os_procs.contains_key(&pid);
            let birth_mismatch = task.session_run.is_some_and(|run| {
                self.stored_wrappers
                    .get(&run)
                    .is_some_and(|&(rpid, rbirth)| {
                        rpid == pid && self.process_birth(pid).is_some_and(|b| b != rbirth)
                    })
            });
            if !dead && !birth_mismatch {
                continue;
            }
            self.settle_lost_task(&id, true, now);
        }
    }

    fn settle_lost_task(&mut self, id: &str, check_panes: bool, now: u64) {
        let Some(task) = self.tasks.get(id).cloned() else {
            return;
        };
        if let Some(run) = task.session_run {
            self.daemon_wrappers.remove(&run);
            self.stored_wrappers.remove(&run);
        }
        let cp = self.checkpoints.get(id).cloned().filter(|cp| {
            Some(cp.session_run) == task.session_run
                && Some(cp.wrapper_pid) == task.pid
                && task.rex_block.as_deref() == Some(cp.block.as_str())
        });
        let seen_closed = matches!(
            task.ended(),
            Some(EndedKind::Closed | EndedKind::GroupClosed)
        );
        let killed = cp.as_ref().is_some_and(|c| c.signal_killed);
        let same_server_missing = check_panes
            && self.rex_up
            && cp.as_ref().is_some_and(|c| {
                c.server_instance == self.rex_instance && !self.rex_panes.contains_key(&c.block)
            });
        let person_closed = !killed && (seen_closed || same_server_missing);

        if person_closed {
            if let Some(t) = self.tasks.get_mut(id) {
                t.state = TaskState::Exited;
                t.ended_facet = Some(EndedKind::Closed);
                t.lost_facet = None;
                t.manual_closed_ever = true;
                t.updated_at = now;
            }
            self.checkpoints.remove(id);
            self.log(format!("reap({id}) -> closed"));
        } else if cp.is_some() {
            if let Some(t) = self.tasks.get_mut(id) {
                t.state = TaskState::Failed;
                t.ended_facet = None;
                t.lost_facet = Some(LostFacet {
                    at: now,
                    rex_recovery: true,
                    reason: None,
                    retained_only_at: false,
                });
                t.updated_at = now;
            }
            self.log(format!("reap({id}) -> lost_with_recovery"));
        } else {
            if let Some(t) = self.tasks.get_mut(id) {
                t.state = TaskState::Failed;
                t.refused_auto = true;
                t.lost_facet = Some(LostFacet {
                    at: now,
                    rex_recovery: false,
                    reason: Some("No checkpoint"),
                    retained_only_at: false,
                });
                t.updated_at = now;
            }
            self.log(format!("reap({id}) -> lost_no_checkpoint"));
        }
    }

    fn rex_crash_and_schedule_restart(&mut self) {
        if !self.rex_up {
            return;
        }
        let now = self.now();
        self.rex_up = false;
        self.rex_wake_at = now + self.rng.random_range(2..=15);
        self.rex_keys.clear();
        self.pending_panes.clear();

        let dying: Vec<(u32, u64)> = self
            .os_procs
            .iter()
            .filter_map(|(&pid, proc)| match &proc.role {
                OsRole::Wrapper { rex_instance, .. } if *rex_instance == self.rex_instance => {
                    Some((pid, proc.birth))
                }
                _ => None,
            })
            .collect();
        for (pid, birth) in dying {
            self.os_procs.remove(&pid);
            self.release_proc_resources(pid, birth);
        }
        self.rex_panes.clear();
        self.report.rex_restarts += 1;
        self.log(format!("rex_down(inst={})", self.rex_instance));
    }

    fn maybe_rex_restart(&mut self) {
        if self.rex_up || self.now() < self.rex_wake_at {
            return;
        }
        let now = self.now();
        self.rex_up = true;
        self.rex_instance += 1;
        self.rex_started_at = now;
        // Recreate panes for saved checkpoints (either as idle shells or ready for in-place restore).
        let cps: Vec<(String, Checkpoint)> = self
            .checkpoints
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (id, cp) in cps {
            if self.hit(0.65) {
                self.rex_panes.insert(
                    cp.block.clone(),
                    RexPane {
                        block: cp.block.clone(),
                        idle_shell: true,
                        foreground_pid: None,
                    },
                );
                if self.hit(0.70) {
                    self.try_rex_inplace_restore(&id);
                }
            }
        }
        self.log(format!("rex_up(inst={})", self.rex_instance));
    }

    fn try_rex_inplace_restore(&mut self, task_id: &str) {
        if !self.rex_up || !self.daemon_up {
            return;
        }
        let now = self.now();
        let Some(cp) = self.checkpoints.get(task_id).cloned() else {
            return;
        };
        let Some(pane) = self.rex_panes.get(&cp.block) else {
            return;
        };
        if pane.foreground_pid.is_some() {
            return;
        }
        let Some((pid, birth)) = self.alloc_pid() else {
            return;
        };
        let new_run = self.alloc_session_run();

        // Check `processes_gone()` (using PID + birth!).
        let old_alive = self
            .os_procs
            .get(&cp.wrapper_pid)
            .is_some_and(|p| p.birth == cp.wrapper_birth);
        if old_alive {
            return;
        }
        // Check competing live owners on same conversation or pane.
        let competing = self.tasks.values().any(|other| {
            if other.id == task_id {
                return false;
            }
            let live = !matches!(other.state, TaskState::Failed | TaskState::Exited);
            live && (other.conversation == cp.conversation
                || other.rex_block.as_deref() == Some(cp.block.as_str()))
        });
        if competing {
            return;
        }
        let Some(task) = self.tasks.get(task_id).cloned() else {
            return;
        };
        let same_match = Some(cp.session_run) == task.session_run
            && Some(cp.wrapper_pid) == task.pid
            && task.rex_block.as_deref() == Some(cp.block.as_str());
        let eligible = same_match
            && task.state != TaskState::Exited
            && (task.state != TaskState::Failed || task.lost_facet.is_some());
        if !eligible {
            return;
        }
        let after_upgrade = cp.earlier_terminal.is_some() && self.rex_instance > cp.server_instance;
        let is_retained = task.retained_terminal(&cp);

        if task.state == TaskState::Failed && !task.pending_recovery() {
            let allow_retained = if self.bug == RecoveryBug::AllowRetainedSameServer {
                is_retained
            } else {
                after_upgrade && is_retained
            };
            let allow_refused = self.bug == RecoveryBug::ResurrectClosed && task.refused_auto;
            if !allow_retained && !allow_refused {
                if is_retained && !after_upgrade {
                    self.report.retained_same_server_refused += 1;
                }
                return;
            }
        }
        let manually_closed = matches!(
            task.ended(),
            Some(EndedKind::Closed | EndedKind::GroupClosed)
        ) && !cp.signal_killed;
        if manually_closed && self.bug != RecoveryBug::ResurrectClosed {
            return;
        }

        let enforce_limit = self.bug != RecoveryBug::SkipRecoveryLimit;
        let mut next_task = task.clone();
        if (enforce_limit && next_task.exhausted())
            || !next_task.record_recovery(now, enforce_limit)
        {
            self.report.recovery_caps_hit += 1;
            return;
        }

        // Admit the in-place restore!
        let was_manual_closed = next_task.manual_closed_ever;
        let was_refused = next_task.refused_auto;
        if is_retained {
            next_task.retained_claimed_once = true;
            next_task.retained_admitted_server = Some(self.rex_instance);
            self.report.retained_upgrades_admitted += 1;
        }
        next_task.rex_block = Some(cp.block.clone());
        next_task.session_run = Some(new_run);
        next_task.pid = Some(pid);
        next_task.state = TaskState::Working;
        next_task.lost_facet = None;
        next_task.has_pane = true;
        next_task.updated_at = now;
        if self.bug != RecoveryBug::KeepStaleEndedOnRestore {
            next_task.ended_facet = None;
        }
        if was_manual_closed {
            next_task.resurrected_closed = true;
        }
        if was_refused {
            next_task.resurrected_refused = true;
        }
        self.tasks.insert(task_id.to_owned(), next_task);
        self.daemon_wrappers.insert(new_run, (pid, birth));
        self.stored_wrappers.insert(new_run, (pid, birth));
        self.checkpoints.insert(
            task_id.to_owned(),
            Checkpoint {
                session_run: new_run,
                block: cp.block.clone(),
                server_instance: self.rex_instance,
                wrapper_pid: pid,
                wrapper_birth: birth,
                conversation: cp.conversation,
                earlier_terminal: None,
                signal_killed: false,
            },
        );
        if let Some(p) = self.rex_panes.get_mut(&cp.block) {
            p.foreground_pid = Some(pid);
            p.idle_shell = false;
        }
        self.os_procs.insert(
            pid,
            OsProcess {
                pid,
                birth,
                started_at: now,
                role: OsRole::Wrapper {
                    task_id: task_id.to_owned(),
                    open_key: None,
                    rex_instance: self.rex_instance,
                    block: cp.block,
                    session_run: new_run,
                    claimed: true,
                    registered: true,
                    attach_at: now,
                    closing_deadline: None,
                },
            },
        );
        self.report.rex_inplace_restores += 1;
        self.log(format!(
            "claim_rex_restore({task_id}, pid={pid}, inst={})",
            self.rex_instance
        ));
    }

    fn recover_lost_sessions(&mut self, fault_phase: bool) {
        if !self.daemon_up || !self.rex_up {
            return;
        }
        let now = self.now();
        let ids: Vec<String> = self
            .tasks
            .values()
            .filter(|t| t.pending_recovery())
            .map(|t| t.id.clone())
            .collect();

        for id in ids {
            let Some(task) = self.tasks.get(&id).cloned() else {
                continue;
            };
            let Some(cp) = self.checkpoints.get(&id).cloned() else {
                if let Some(t) = self.tasks.get_mut(&id) {
                    t.refused_auto = true;
                    if let Some(lost) = &mut t.lost_facet {
                        lost.rex_recovery = false;
                        lost.reason = Some("Missing checkpoint");
                    }
                }
                continue;
            };
            let old_alive = self
                .os_procs
                .get(&cp.wrapper_pid)
                .is_some_and(|p| p.birth == cp.wrapper_birth);
            if old_alive {
                continue;
            }
            let same_server = cp.server_instance == self.rex_instance;
            let pane = self.rex_panes.get(&cp.block);
            let age = now.saturating_sub(self.rex_started_at);
            enum NextAction {
                Wait,
                Closed,
                Reopen,
            }
            let decision = match (pane, same_server) {
                (None, true) if !cp.signal_killed => NextAction::Closed,
                (_, true) => NextAction::Reopen,
                (None, false) if age >= REX_MISSING_GRACE_SECS => NextAction::Reopen,
                (Some(p), false) if age >= REX_IDLE_SHELL_GRACE_SECS && p.idle_shell => {
                    NextAction::Reopen
                }
                _ => NextAction::Wait,
            };

            match decision {
                NextAction::Wait => continue,
                NextAction::Closed => {
                    self.checkpoints.remove(&id);
                    if let Some(t) = self.tasks.get_mut(&id) {
                        t.state = TaskState::Exited;
                        t.ended_facet = Some(EndedKind::Closed);
                        t.lost_facet = None;
                        t.manual_closed_ever = true;
                        t.updated_at = now;
                    }
                    self.log(format!("close_lost({id})"));
                }
                NextAction::Reopen => {
                    let enforce_limit = self.bug != RecoveryBug::SkipRecoveryLimit;
                    if enforce_limit && task.exhausted() {
                        self.report.recovery_caps_hit += 1;
                        if let Some(t) = self.tasks.get_mut(&id) {
                            t.refused_auto = true;
                            if let Some(lost) = &mut t.lost_facet {
                                lost.rex_recovery = false;
                                lost.reason = Some("Stopped after limit");
                            }
                        }
                        self.log(format!("offer_lost({id}, exhausted)"));
                        continue;
                    }
                    if fault_phase && self.hit(self.faults.program_check_fail) {
                        if let Some(t) = self.tasks.get_mut(&id)
                            && (!t.record_recovery(now, enforce_limit)
                                || (enforce_limit && t.exhausted()))
                        {
                            self.report.recovery_caps_hit += 1;
                            t.refused_auto = true;
                            if let Some(lost) = &mut t.lost_facet {
                                lost.rex_recovery = false;
                                lost.reason = Some("Program check failed");
                            }
                        }
                        self.log(format!("recovery_program_failed({id})"));
                        continue;
                    }
                    let open_key = self.alloc_open_key();
                    if !self.receipt_allow(&id, open_key) {
                        continue;
                    }
                    let mut next = task.clone();
                    if !next.record_recovery(now, enforce_limit) {
                        self.report.recovery_caps_hit += 1;
                        if let Some(t) = self.tasks.get_mut(&id) {
                            t.refused_auto = true;
                            if let Some(lost) = &mut t.lost_facet {
                                lost.rex_recovery = false;
                                lost.reason = Some("Stopped after limit");
                            }
                        }
                        continue;
                    }
                    let retry_info = task.session_run.map(|run| (run, task.rex_block.clone()));
                    next.state = TaskState::Launching;
                    next.opening_key = Some(open_key);
                    next.opened_here = true;
                    next.rex_block = None;
                    next.has_pane = false;
                    next.session_run = None;
                    next.pid = None;
                    next.ended_facet = None;
                    next.lost_facet = None;
                    next.retry_saved = retry_info;
                    next.starting_deadline = Some(now + STARTING_SECS);
                    next.updated_at = now;
                    self.tasks.insert(id.clone(), next);
                    self.checkpoints.remove(&id);
                    self.report.daemon_reopens += 1;
                    self.send_open_to_rex(&id, open_key, fault_phase);
                }
            }
        }
    }

    fn daemon_crash_and_schedule_restart(&mut self) {
        if !self.daemon_up {
            return;
        }
        let now = self.now();
        self.daemon_up = false;
        let down_secs = if self.hit(self.faults.long_daemon_outage) {
            RECOVERY_WINDOW_SECS + self.rng.random_range(10..=180)
        } else {
            self.rng.random_range(2..=20)
        };
        self.daemon_wake_at = now + down_secs;
        // Volatile memory cleared on daemon crash/upgrade.
        self.daemon_wrappers.clear();
        for t in self.tasks.values_mut() {
            t.starting_deadline = None;
        }
        self.report.daemon_restarts += 1;
        self.log(format!("daemon_down(for={down_secs}s)"));
    }

    fn maybe_daemon_restart(&mut self, fault_phase: bool) {
        if self.daemon_up || self.now() < self.daemon_wake_at {
            return;
        }
        let now = self.now();
        self.daemon_up = true;

        // 1. reap_reused_pids()
        let ids: Vec<String> = self.tasks.keys().cloned().collect();
        for id in ids {
            let Some(task) = self.tasks.get(&id).cloned() else {
                continue;
            };
            if task.state != TaskState::Working {
                continue;
            }
            let Some(pid) = task.pid else {
                continue;
            };
            let Some(proc) = self.os_procs.get(&pid) else {
                continue;
            };
            let by_birth = self.bug != RecoveryBug::HijackRecycledPid
                && task.session_run.is_some_and(|run| {
                    self.stored_wrappers
                        .get(&run)
                        .is_some_and(|&(rpid, rbirth)| rpid == pid && proc.birth != rbirth)
                });
            let by_age = proc.started_at > task.updated_at.saturating_add(PID_REUSE_SLACK_SECS);
            if by_birth || by_age {
                self.settle_lost_task(&id, false, now);
            }
        }

        // 2. recall_wrappers()
        let mut ended_stored: BTreeSet<(u64, u32)> = BTreeSet::new();
        let mut kept: BTreeMap<u64, (u32, u64)> = BTreeMap::new();
        for (&run, &(pid, birth)) in &self.stored_wrappers {
            if self.wrapper_runs(pid, birth) {
                kept.insert(run, (pid, birth));
            } else {
                ended_stored.insert((run, pid));
            }
        }
        self.stored_wrappers = kept.clone();
        self.daemon_wrappers = kept;

        for task in self.tasks.values() {
            if task.state != TaskState::Working {
                continue;
            }
            let (Some(run), Some(pid)) = (task.session_run, task.pid) else {
                continue;
            };
            if self.daemon_wrappers.contains_key(&run) {
                continue;
            }
            if self.bug != RecoveryBug::HijackRecycledPid && ended_stored.contains(&(run, pid)) {
                continue;
            }
            if let Some(birth) = self.process_birth(pid) {
                self.daemon_wrappers.insert(run, (pid, birth));
                self.stored_wrappers.insert(run, (pid, birth));
            }
        }

        // 3. finish_starts()
        let launching: Vec<(String, Option<u64>, bool, u64)> = self
            .tasks
            .values()
            .filter(|t| t.starting())
            .map(|t| {
                (
                    t.id.clone(),
                    t.opening_key,
                    t.rex_block.is_some(),
                    t.updated_at,
                )
            })
            .collect();
        for (id, opening_key, has_block, updated_at) in launching {
            let age = now.saturating_sub(updated_at);
            let rest = STARTING_SECS.saturating_sub(age);
            if let Some(t) = self.tasks.get_mut(&id) {
                t.starting_deadline = Some(now + rest);
            }
            if !has_block
                && rest > 0
                && let Some(key) = opening_key
            {
                self.send_open_to_rex(&id, key, fault_phase);
            }
        }
        self.log("daemon_up");
    }

    fn verify_invariants(&self) -> Result<(), InvariantViolation> {
        let err = |kind, detail: String| {
            Err(InvariantViolation {
                kind,
                seed: self.seed,
                step: self.step,
                detail,
            })
        };

        // 1. SingleLiveOwner: at most one live claimed wrapper per session key
        //    and per resumable conversation ID.
        let mut live_by_task: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        let mut live_by_conv: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        for (&pid, proc) in &self.os_procs {
            if let OsRole::Wrapper {
                task_id,
                claimed: true,
                ..
            } = &proc.role
            {
                live_by_task.entry(task_id.as_str()).or_default().push(pid);
                if let Some(t) = self.tasks.get(task_id) {
                    live_by_conv
                        .entry(t.conversation.as_str())
                        .or_default()
                        .push(pid);
                }
            }
        }
        for (task_id, pids) in &live_by_task {
            if pids.len() > 1 {
                return err(
                    InvariantKind::SingleLiveOwner,
                    format!("task {task_id} has multiple live wrappers: {pids:?}"),
                );
            }
        }
        for (conv, pids) in &live_by_conv {
            if pids.len() > 1 {
                return err(
                    InvariantKind::SingleLiveOwner,
                    format!("conversation {conv} has multiple live wrappers: {pids:?}"),
                );
            }
        }

        // 2. WrapperOwnershipSound: no unrelated recycled process is ever bound
        //    with its own birth in daemon_wrappers or stored_wrappers.
        for (source, map) in [
            ("daemon_wrappers", &self.daemon_wrappers),
            ("stored_wrappers", &self.stored_wrappers),
        ] {
            for (&run, &(pid, birth)) in map {
                if let Some(proc) = self.os_procs.get(&pid)
                    && proc.role == OsRole::Unrelated
                    && proc.birth == birth
                {
                    return err(
                        InvariantKind::WrapperOwnershipSound,
                        format!(
                            "{source} hijacked unrelated recycled pid={pid} birth={birth} for run={run}"
                        ),
                    );
                }
            }
        }

        // 3. NoResurrectClosedOrRefused: manually closed or refused sessions never resurrect.
        for task in self.tasks.values() {
            if task.resurrected_closed {
                return err(
                    InvariantKind::NoResurrectClosedOrRefused,
                    format!("manually closed session {} was resurrected", task.id),
                );
            }
            if task.resurrected_refused {
                return err(
                    InvariantKind::NoResurrectClosedOrRefused,
                    format!("refused session {} was automatically resurrected", task.id),
                );
            }
        }

        // 4. BoundedRecoveries: rolling-window automatic recoveries never exceed RECOVERY_LIMIT.
        for task in self.tasks.values() {
            for &ts in &task.recoveries {
                let in_window = task
                    .recoveries
                    .iter()
                    .filter(|&&other| {
                        other <= ts && ts.saturating_sub(other) < RECOVERY_WINDOW_SECS
                    })
                    .count();
                if in_window > RECOVERY_LIMIT {
                    return err(
                        InvariantKind::BoundedRecoveries,
                        format!(
                            "task {} exceeded recovery limit: {in_window} > {RECOVERY_LIMIT} at t={ts}",
                            task.id
                        ),
                    );
                }
            }
        }

        // 5. NoStaleEndedOnLive: a working task with a live registered wrapper
        //    that is not manually closed must not carry a stale `ENDED` facet.
        for task in self.tasks.values() {
            let live_registered = task.pid.is_some_and(|pid| {
                self.os_procs.get(&pid).is_some_and(|p| {
                    matches!(
                        &p.role,
                        OsRole::Wrapper {
                            task_id,
                            registered: true,
                            ..
                        } if task_id == &task.id
                    )
                })
            });
            if task.state == TaskState::Working
                && live_registered
                && !task.manual_closed_ever
                && task.ended_facet.is_some()
            {
                return err(
                    InvariantKind::NoStaleEndedOnLive,
                    format!(
                        "live task {} still has stale ended_facet={:?}",
                        task.id, task.ended_facet
                    ),
                );
            }
        }

        // 6. RetainedUpgradeOnly: legacy retained_terminal only admitted after Rex upgrade.
        for task in self.tasks.values() {
            if let Some(server) = task.retained_admitted_server
                && server <= 1
            {
                return err(
                    InvariantKind::RetainedUpgradeOnly,
                    format!(
                        "legacy retained terminal {} admitted on same Rex server instance {server}",
                        task.id
                    ),
                );
            }
        }

        Ok(())
    }

    fn check_convergence(&mut self) -> Result<(), InvariantViolation> {
        let mut converged = 0usize;
        for task in self.tasks.values() {
            let live_wrappers: Vec<&OsProcess> = self
                .os_procs
                .values()
                .filter(
                    |p| matches!(&p.role, OsRole::Wrapper { task_id, .. } if task_id == &task.id),
                )
                .collect();
            let settled_working = task.state == TaskState::Working
                && task.ended_facet.is_none()
                && task.starting_deadline.is_none()
                && live_wrappers.len() == 1
                && task.pid == Some(live_wrappers[0].pid)
                && matches!(
                    &live_wrappers[0].role,
                    OsRole::Wrapper {
                        registered: true,
                        closing_deadline: None,
                        ..
                    }
                );
            let settled_terminal = matches!(
                task.state,
                TaskState::None | TaskState::Exited | TaskState::Failed
            ) && !task.pending_recovery()
                && task.starting_deadline.is_none()
                && live_wrappers.is_empty();
            if settled_working || settled_terminal {
                converged += 1;
            } else {
                return Err(InvariantViolation {
                    kind: InvariantKind::EventualConvergence,
                    seed: self.seed,
                    step: self.step,
                    detail: format!(
                        "task {} did not converge: state={:?} pending={} deadline={:?} live_wrappers={}",
                        task.id,
                        task.state,
                        task.pending_recovery(),
                        task.starting_deadline,
                        live_wrappers.len()
                    ),
                });
            }
        }
        self.report.converged_sessions = converged;
        Ok(())
    }

    fn run(mut self, fault_steps: usize) -> Result<RecoveryReport, InvariantViolation> {
        let task_ids: Vec<String> = self.tasks.keys().cloned().collect();

        // Phase 1: fault-injected execution.
        for _ in 0..fault_steps {
            self.step += 1;
            self.clock.advance_secs(self.rng.random_range(2..=10));

            self.maybe_daemon_restart(true);
            self.maybe_rex_restart();

            if self.daemon_up && self.rex_up {
                // Start fresh sessions, retry NEVER_STARTED failures promptly,
                // and inject duplicate NewSession.key calls.
                for id in &task_ids {
                    let should_start = self.tasks.get(id).is_some_and(|t| {
                        !t.is_legacy_terminal
                            && (t.state == TaskState::None
                                || (t.state == TaskState::Failed
                                    && t.lost_facet.is_none()
                                    && !t.manual_closed_ever))
                    });
                    if should_start || self.hit(self.faults.duplicate_start) {
                        self.begin_session(id, true);
                    }
                    // Rex may attempt in-place restore for a checkpointed pane whose
                    // foreground wrapper exited (including legacy retained_terminal).
                    if self.checkpoints.contains_key(id) && self.hit(0.35) {
                        self.try_rex_inplace_restore(id);
                    }
                }
            }

            // Materialize due Rex panes, process STARTING/CLOSING timers, attach due wrappers,
            // and run periodic daemon maintenance (reaper ticks asynchronously in Phase 1 so
            // crashes and manual closes naturally race Rex restarts, PID recycles, and daemon
            // restarts before the next sweep).
            self.materialize_pending_panes(true);
            self.process_starting_timeouts();
            self.attach_unregistered_wrappers();
            self.process_closing_wrappers();
            if self.hit(0.70) {
                self.reap_dead_tasks();
            }
            self.recover_lost_sessions(true);

            // Inject wrapper faults (SIGKILL / SIGTERM / clean exit) and manual close.
            let live_wrapper_pids: Vec<(u32, bool)> = self
                .os_procs
                .iter()
                .filter_map(|(&pid, p)| match p.role {
                    OsRole::Wrapper { registered, .. } => Some((pid, registered)),
                    _ => None,
                })
                .collect();
            for (pid, registered) in live_wrapper_pids {
                if !registered && self.hit(self.faults.crash_before_attach) {
                    self.report.crashes_before_attach += 1;
                    self.crash_wrapper(pid, false);
                } else if self.hit(self.faults.wrapper_crash) {
                    let by_signal = self.hit(self.faults.signal_kill_share);
                    self.crash_wrapper(pid, by_signal);
                } else if registered && self.hit(self.faults.clean_exit) {
                    self.clean_exit_wrapper(pid);
                }
            }

            if self.daemon_up && self.rex_up {
                for id in &task_ids {
                    if self.hit(self.faults.manual_close) {
                        self.manual_close(id);
                    }
                }
            }

            // Occasionally recycle a dead PID to an unrelated live process.
            if self.hit(self.faults.pid_recycle) {
                self.recycle_dead_pid();
            }

            // Trigger daemon or Rex crash so pending crashes, PID reuse, and
            // stale-close races cross restarts.
            if self.daemon_up && self.hit(self.faults.daemon_restart) {
                self.daemon_crash_and_schedule_restart();
            }
            if self.rex_up && self.hit(self.faults.rex_restart) {
                self.rex_crash_and_schedule_restart();
            }

            self.verify_invariants()?;
        }

        // Phase 2: quiet convergence drain (daemon and Rex stay up, no new faults).
        let wake = self.daemon_wake_at.max(self.rex_wake_at);
        if wake > self.now() {
            self.clock.set_secs(wake);
        }
        self.maybe_daemon_restart(false);
        self.maybe_rex_restart();

        for _ in 0..40 {
            self.step += 1;
            self.clock.advance_secs(10);
            self.materialize_pending_panes(false);
            self.attach_unregistered_wrappers();
            self.process_starting_timeouts();
            self.process_closing_wrappers();
            self.reap_dead_tasks();
            self.recover_lost_sessions(false);
            self.verify_invariants()?;
        }

        self.check_convergence()?;
        self.report.steps = self.step;
        self.report.final_now_secs = self.now();
        Ok(self.report)
    }
}

/// Runs one recovery simulation seed under `faults` with an optional injected bug.
pub fn try_run_recovery_seed(
    seed: u64,
    faults: RecoveryFaults,
    bug: RecoveryBug,
) -> Result<RecoveryReport, InvariantViolation> {
    World::new(seed, faults, bug).run(150)
}

/// Runs one recovery simulation seed under `faults` and panics on any invariant violation.
#[must_use]
pub fn run_recovery_seed(seed: u64, faults: RecoveryFaults) -> RecoveryReport {
    try_run_recovery_seed(seed, faults, RecoveryBug::None)
        .unwrap_or_else(|v| panic!("seed {} step {} {:?}: {}", v.seed, v.step, v.kind, v.detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_violation_with(faults: RecoveryFaults, bug: RecoveryBug, expected: InvariantKind) {
        let mut caught = None;
        for seed in 0..64 {
            if let Err(v) = try_run_recovery_seed(seed, faults.clone(), bug)
                && v.kind == expected
            {
                caught = Some(v);
                break;
            }
        }
        assert!(
            caught.is_some(),
            "bug {bug:?} did not trigger {expected:?} across 64 seeds"
        );
    }

    fn find_violation(bug: RecoveryBug, expected: InvariantKind) {
        find_violation_with(RecoveryFaults::aggressive(), bug, expected);
    }

    #[test]
    fn mutation_skip_receipt_fence_breaks_single_live_owner() {
        find_violation(
            RecoveryBug::SkipReceiptFence,
            InvariantKind::SingleLiveOwner,
        );
    }

    #[test]
    fn mutation_resurrect_closed_breaks_no_resurrect_closed_or_refused() {
        find_violation(
            RecoveryBug::ResurrectClosed,
            InvariantKind::NoResurrectClosedOrRefused,
        );
    }

    #[test]
    fn mutation_skip_recovery_limit_breaks_bounded_recoveries() {
        find_violation(
            RecoveryBug::SkipRecoveryLimit,
            InvariantKind::BoundedRecoveries,
        );
    }

    #[test]
    fn mutation_hijack_recycled_pid_breaks_wrapper_ownership_sound() {
        find_violation(
            RecoveryBug::HijackRecycledPid,
            InvariantKind::WrapperOwnershipSound,
        );
    }

    #[test]
    fn mutation_drop_settle_followup_breaks_eventual_convergence() {
        // A daemon restart rescues a stuck start via `finish_starts`, so check
        // convergence while the daemon and Rex stay up without manual closure.
        let steady = RecoveryFaults {
            daemon_restart: 0.0,
            rex_restart: 0.0,
            manual_close: 0.0,
            ..RecoveryFaults::aggressive()
        };
        find_violation_with(
            steady,
            RecoveryBug::DropSettleFollowup,
            InvariantKind::EventualConvergence,
        );
    }

    #[test]
    fn mutation_keep_stale_ended_breaks_no_stale_ended_on_live() {
        find_violation(
            RecoveryBug::KeepStaleEndedOnRestore,
            InvariantKind::NoStaleEndedOnLive,
        );
    }

    #[test]
    fn mutation_allow_retained_same_server_breaks_retained_upgrade_only() {
        find_violation(
            RecoveryBug::AllowRetainedSameServer,
            InvariantKind::RetainedUpgradeOnly,
        );
    }
}
