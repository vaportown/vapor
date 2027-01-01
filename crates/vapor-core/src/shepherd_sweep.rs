// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pure session-sweep classifier for Vapor Shepherd.
//!
//! Takes pre-collected host facts (sessions, Rex pane layout, process liveness,
//! Git worktrees, tracked pull requests, unacknowledged revivals, landings, and
//! open notifications) and deterministically identifies lost zombies and orphaned
//! unfinished work without performing any I/O or mutations.

use std::collections::{BTreeMap, BTreeSet};

use vapor_proto::shepherd_sweep::{
    SessionSweepReport, SweepFinding, SweepKind, SweepReason, SweepRexStatus, SweepSeverity,
    SweepSummary, SweepUnknown, WorktreeEvidence,
};
use vapor_proto::work::Subject;
use vapor_proto::{ProviderKind, TaskState, TrackedPrAction};

use crate::landing::{
    CHECK_ACTION, CHECKS_PASSED, CONFLICTING, DRAFT, MERGE_MISSING, MERGE_REFUSED, RERUN_CONFLICT,
    RERUN_INCOMPLETE, RERUN_PASSED, RERUN_PENDING, ReviewBlock, WORKFLOW_ACTION,
};
use crate::secrets::redact_secrets;

mod pull_requests;
pub use pull_requests::AuthoredPr;

/// Grace window before a newly launched session counts as stuck in Launching.
pub const LAUNCH_GRACE_SECS: u64 = 120;

/// Grace window so a pane mid-close (`CLOSING = 6s`) or fresh wrapper handshake does not flap.
pub const PANE_CLOSE_GRACE_SECS: u64 = 15;

/// How an ended session terminated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEndKind {
    ClosedInRex,
    GroupClosedInRex,
    ClosedFromVapor,
    Lost,
    Exited,
}

/// Role of a session belonging to a Vapor mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissionSessionRole {
    Chat,
    Worker,
}

/// Pre-collected facts for one session on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFact {
    pub id: String,
    pub wrapper_session_id: Option<String>,
    pub provider: ProviderKind,
    pub title: String,
    pub folder: String,
    pub canonical_worktree: Option<String>,
    pub folder_missing: bool,
    pub state: TaskState,
    pub waiting_for_network: bool,
    pub ended_reason: Option<SessionEndKind>,
    pub exit_code: Option<i32>,
    pub cut_off: bool,
    pub lost_without_recovery: bool,
    pub recovery_exhausted: bool,
    pub rex_block: Option<String>,
    /// `Some(true)` if Rex is connected and has this pane, `Some(false)` if Rex is connected and
    /// lacks it, `None` if Rex layout is unavailable or the session has no `rex_block`.
    pub pane_in_rex: Option<bool>,
    pub pid: Option<u32>,
    pub pid_alive: Option<bool>,
    pub pid_reused: bool,
    pub updated_at_secs: u64,
    pub state_since_secs: u64,
    /// Last usage limit on this login without a switch, wait, reset, answer, or user input.
    pub unresolved_limit_at_secs: Option<u64>,
    /// A replacement lost the draft or the handoff went unanswered through its deadline.
    pub handoff_unconfirmed: bool,
    pub native_conversation: Option<String>,
    pub resumed_from: Option<String>,
    pub earlier_conversations: Vec<String>,
    pub resumable: bool,
    /// A failed read cannot establish whether a waiting session needs an alert.
    pub has_open_notification: Option<bool>,
    pub mission_id: Option<String>,
    pub mission_role: Option<MissionSessionRole>,
    pub mission_status: Option<String>,
    pub mission_worker_reported: bool,
    pub is_shepherd_session: bool,
    /// Whether this session is inside the caller's `--dir` filter. Out-of-scope sessions still
    /// participate in supersession and active-checkout ownership before filtering findings.
    pub in_scope: bool,
}

/// Pre-collected Git facts for one canonical worktree root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeFact {
    pub evidence: WorktreeEvidence,
    pub head_sha: Option<String>,
    pub vapor_mission_id: Option<String>,
    pub vapor_worker_name: Option<String>,
    pub mission_status: Option<String>,
    /// Whether this worktree is inside the caller's `--dir` filter.
    pub in_scope: bool,
}

impl Default for WorktreeFact {
    fn default() -> Self {
        Self {
            evidence: WorktreeEvidence::default(),
            head_sha: None,
            vapor_mission_id: None,
            vapor_worker_name: None,
            mission_status: None,
            in_scope: true,
        }
    }
}

/// Pre-collected facts for one tracked pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrFact {
    pub id: String,
    pub repo: String,
    pub pr: u64,
    pub state: String,
    pub is_draft: bool,
    pub conflicting: bool,
    pub checks_failed: bool,
    pub head_sha: String,
    pub origin_session: Option<String>,
    pub last_action: TrackedPrAction,
    pub updated_at_secs: u64,
}

impl PrFact {
    // updated_at_secs is the time of the local poll. Only the watcher
    // or a fresh forge reading can tell us that the PR itself is stale.
    fn has_signal(&self) -> bool {
        self.conflicting || self.checks_failed || self.last_action != TrackedPrAction::None
    }
}

/// Pre-collected facts for one unacknowledged pull request revival packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevivalFact {
    pub event_key: String,
    pub head_sha: String,
    pub repo: String,
    pub pr: u64,
    pub action: TrackedPrAction,
    pub origin_session: Option<String>,
    pub created_at_secs: u64,
}

/// Pre-collected facts for one landing watcher row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingFact {
    pub id: String,
    pub repo: String,
    pub pr: u64,
    pub phase: String,
    /// Local evidence only. Never copy forge text into a suggested action.
    pub detail: String,
    pub merge_requested: bool,
    pub required_ready: bool,
    /// Session and wrapper pairs with a merge receipt older than the sweep threshold.
    pub delayed_receipts: Vec<(String, String)>,
    pub head_sha: Option<String>,
    pub sessions: Vec<String>,
    pub updated_at_secs: u64,
    pub next_poll_secs: Option<u64>,
    pub cancel_requested: bool,
}

/// [work.request] Match the current owner in memory. Never copy request text into a sweep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkFact {
    pub id: u64,
    pub owner: Subject,
    pub updated: u64,
    pub blocked: bool,
}

/// [work.request] The sweep needs neither the test plan nor the runner identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFact {
    Authorized { work: u64, expires: u64 },
    Claimed { work: u64, claimed: u64 },
}

/// Complete pure input to [`evaluate_session_sweep`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepInput {
    pub now_secs: u64,
    pub since_secs: u64,
    pub stale_after_secs: u64,
    pub exclude_session: Option<String>,
    pub include_missions: bool,
    pub rex_status: SweepRexStatus,
    pub network: vapor_proto::network::Reading,
    pub sessions: Vec<SessionFact>,
    pub worktrees: Vec<WorktreeFact>,
    pub prs: Vec<PrFact>,
    pub revivals: Vec<RevivalFact>,
    pub github: Option<Vec<AuthoredPr>>,
    /// Pull requests with an open work request, including the caller's.
    pub work_prs: BTreeSet<(String, u64)>,
    pub landings: Vec<LandingFact>,
    pub work: Vec<WorkFact>,
    pub upgrades: Vec<UpgradeFact>,
    pub unknowns: Vec<SweepUnknown>,
    pub worktrees_unreadable: usize,
    pub worktrees_skipped: usize,
    pub truncated: bool,
    /// False when mission worker log reports could not be read from `vapor.db`.
    pub worker_reports_known: bool,
}

#[inline(never)]
fn sanitize(raw: &str, max_chars: usize) -> String {
    // Printable whitespace distinguishes paths and the worktree IDs derived from them.
    redact_secrets(raw)
        .chars()
        .filter_map(|ch| match ch {
            '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => Some(' '),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{206f}' => None,
            _ if ch.is_control() => None,
            _ => Some(ch),
        })
        .take(max_chars)
        .collect()
}

fn sanitize_path(raw: &str) -> String {
    sanitize(raw, 400)
}

fn is_live_state(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Launching | TaskState::Working | TaskState::Waiting | TaskState::Idle
    )
}

fn is_merged_phase(phase: &str) -> bool {
    matches!(phase.to_ascii_lowercase().as_str(), "merged" | "advisory")
}

fn is_closed_phase(phase: &str) -> bool {
    matches!(phase.to_ascii_lowercase().as_str(), "abandoned" | "closed")
}

fn is_failed_or_blocked_landing(phase: &str, cancel_requested: bool) -> bool {
    cancel_requested
        || matches!(
            phase.to_ascii_lowercase().as_str(),
            "failed" | "checks_failed" | "conflicting" | "blocked" | "cancelled" | "stopped"
        )
}

#[inline(never)]
fn landing_is_actionable(landing: &LandingFact, live: bool, input: &SweepInput) -> bool {
    if is_merged_phase(&landing.phase) || is_closed_phase(&landing.phase) {
        return false;
    }
    if !live {
        return is_failed_or_blocked_landing(&landing.phase, landing.cancel_requested)
            || (!landing.sessions.is_empty() && landing.next_poll_secs.is_some());
    }
    // A healthy wrapper can wait forever on a blocked watch. An ordinary
    // long build has a future poll, even when its listener has been idle.
    let overdue = input.stale_after_secs > 0
        && landing
            .next_poll_secs
            .is_none_or(|due| input.now_secs.saturating_sub(due) >= input.stale_after_secs);
    overdue
        || (landing.phase == "checking"
            && ((!landing.merge_requested && landing.detail == CHECKS_PASSED)
                || (landing.required_ready && landing.detail == DRAFT)
                || matches!(landing.detail.as_str(), MERGE_REFUSED | MERGE_MISSING)
                || landing.detail == ReviewBlock::Required.detail()
                || landing.detail == ReviewBlock::ChangesRequested.detail()))
        || landing.cancel_requested
        || landing.detail == CONFLICTING
        || landing.detail == WORKFLOW_ACTION
        || landing.detail.starts_with(CHECK_ACTION)
        || (is_failed_or_blocked_landing(&landing.phase, false) && landing.detail != RERUN_PENDING)
}

fn landing_next_step(landing: &LandingFact, live: bool) -> &'static str {
    match landing.detail.as_str() {
        _ if landing.phase == "merged" => MERGE_WAITING,
        _ if landing.cancel_requested => {
            "Check `vapor land --list` and confirm the cancellation on GitHub."
        }
        CHECKS_PASSED if !landing.merge_requested => {
            "Checks passed. This watch queues no merge. Check the requested stopping point, review, and merge permission."
        }
        DRAFT if landing.required_ready => {
            "Checks passed on a draft. Check the requested stopping point, review, and merge permission."
        }
        MERGE_REFUSED => {
            "The forge refused the merge. Check the review and branch rules on GitHub."
        }
        MERGE_MISSING => {
            "GitHub reports no queued merge. Check for a withdrawal and confirm permission and review before another request."
        }
        detail if detail == ReviewBlock::Required.detail() => {
            "GitHub requires an approving review. Check the review on the current commit."
        }
        detail if detail == ReviewBlock::ChangesRequested.detail() => {
            "A reviewer requested changes. Check the review on the current commit."
        }
        RERUN_PASSED => {
            "Checks passed on retry. Check `vapor land --list` and verify the merge on GitHub. The failed watch waits for a new commit."
        }
        RERUN_CONFLICT => {
            "Checks passed on retry, but the branch has merge conflicts. Check `vapor land --list` and verify the conflicts on GitHub."
        }
        CONFLICTING => "Check `vapor land --list` and verify the merge conflicts on GitHub.",
        WORKFLOW_ACTION => "Inspect the workflow on GitHub. Vapor keeps watching the pull request.",
        detail if detail.starts_with(CHECK_ACTION) => {
            "A check asks for action. Open it on GitHub to see what it needs. Vapor keeps watching the pull request."
        }
        RERUN_INCOMPLETE => {
            "Retry results are incomplete. Compare `vapor land --list` with the jobs on GitHub."
        }
        _ if landing.phase == "failed" && landing.detail != RERUN_PENDING => {
            "Check `vapor land --list` and inspect the failed checks on GitHub. The failed watch waits for a new commit."
        }
        _ if live => {
            "The watch missed its next poll. Compare `vapor land --list` with GitHub and check `vapor doctor`."
        }
        _ => "Check `vapor land --list` and review the pull request.",
    }
}

const MERGE_WAITING: &str = "GitHub merged the pull request. The session has a pending merge notice. Check its prompt and inbox delivery before requesting another update.";

#[inline(never)]
fn worktree_reasons(wt: &WorktreeEvidence) -> Vec<SweepReason> {
    let mut reasons = Vec::new();
    if let Some(err) = &wt.error {
        reasons.push(SweepReason::BrokenWorktree {
            detail: sanitize(err, 160),
        });
        return reasons;
    }
    if wt.dirty_tracked > 0 {
        reasons.push(SweepReason::UncommittedChanges {
            count: wt.dirty_tracked,
        });
    }
    if wt.untracked > 0 {
        reasons.push(SweepReason::UntrackedFiles {
            count: wt.untracked,
        });
    }
    if let Some(sample) = &wt.kept_ignored {
        reasons.push(SweepReason::KeptIgnoredFiles {
            sample: sanitize(sample, 120),
        });
    }
    let merged = wt.merged_by_record || wt.merged_by_patch_id;
    if !merged {
        if wt.has_upstream && wt.ahead_of_upstream > 0 {
            reasons.push(SweepReason::UnpushedCommits {
                count: wt.ahead_of_upstream,
            });
        }
        if wt.ahead_of_base > 0 {
            let base = wt
                .base_ref
                .as_deref()
                .map(|b| sanitize(b, 80))
                .unwrap_or_else(|| "default branch".into());
            if wt.detached {
                reasons.push(SweepReason::DetachedHeadUnmerged {
                    base,
                    count: wt.ahead_of_base,
                });
            } else if let Some(branch) = &wt.branch {
                reasons.push(SweepReason::UnmergedCommits {
                    branch: sanitize(branch, 120),
                    base,
                    count: wt.ahead_of_base,
                });
            }
        }
    }
    reasons
}

fn worktree_has_high_risk(wt: &WorktreeEvidence) -> bool {
    wt.error.is_some()
        || wt.dirty_tracked > 0
        || wt.untracked > 0
        || (!(wt.merged_by_record || wt.merged_by_patch_id)
            && ((wt.has_upstream && wt.ahead_of_upstream > 0) || wt.ahead_of_base > 0))
}

fn matches_session_ref(session: &SessionFact, reference: &str) -> bool {
    session.id == reference
        || session
            .wrapper_session_id
            .as_deref()
            .is_some_and(|w| w == reference)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveHealth {
    Healthy,
    OrphanedProcess,
    OrphanedPane,
    StuckLaunching,
}

#[inline(never)]
fn assess_live_health(session: &SessionFact, input: &SweepInput) -> LiveHealth {
    let age = input.now_secs.saturating_sub(session.updated_at_secs);
    let state_age = input.now_secs.saturating_sub(session.state_since_secs);
    if session.pid_reused {
        return LiveHealth::OrphanedProcess;
    }
    if session.pid_alive == Some(false) && age >= PANE_CLOSE_GRACE_SECS {
        return LiveHealth::OrphanedProcess;
    }
    if session.state == TaskState::Launching {
        let launch_limit = LAUNCH_GRACE_SECS.max(input.stale_after_secs);
        if state_age >= launch_limit {
            return LiveHealth::StuckLaunching;
        }
        return LiveHealth::Healthy;
    }
    if matches!(input.rex_status, SweepRexStatus::Connected { .. })
        && session.rex_block.is_some()
        && session.pane_in_rex == Some(false)
        && age >= PANE_CLOSE_GRACE_SECS
    {
        return LiveHealth::OrphanedPane;
    }
    LiveHealth::Healthy
}

/// Evaluates all host facts and returns a deterministic, read-only [`SessionSweepReport`].
#[must_use]
#[inline(never)]
pub fn evaluate_session_sweep(input: &SweepInput) -> SessionSweepReport {
    let mut sessions: Vec<_> = input.sessions.iter().collect();
    // Canonical input order so tie-breaks never depend on storage iteration order.
    sessions.sort_unstable_by(|a, b| a.id.cmp(&b.id));

    let mut live_health: Vec<Option<LiveHealth>> = vec![None; sessions.len()];
    let mut live_healthy_refs: BTreeSet<&str> = BTreeSet::new();
    for (idx, s) in sessions.iter().enumerate() {
        if is_live_state(s.state) {
            let health = assess_live_health(s, input);
            live_health[idx] = Some(health);
            if health == LiveHealth::Healthy {
                live_healthy_refs.insert(s.id.as_str());
                if let Some(w) = s.wrapper_session_id.as_deref() {
                    live_healthy_refs.insert(w);
                }
            }
        }
    }

    // Build superseded flags across ALL sessions (including excluded and out-of-scope ones)
    // using connected components across conversation IDs and `resumed_from` edges so transitive
    // multi-hop chains and native conversation resumes never produce false positives.
    let mut parent: Vec<usize> = (0..sessions.len()).collect();
    let find = |parent: &mut [usize], mut x: usize| -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    };
    let union = |parent: &mut [usize], a: usize, b: usize| {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            parent[ra] = rb;
        }
    };

    let mut ref_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    let mut conv_first: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, s) in sessions.iter().enumerate() {
        ref_to_idx.entry(s.id.as_str()).or_insert(idx);
        if let Some(w) = s.wrapper_session_id.as_deref().filter(|w| !w.is_empty()) {
            ref_to_idx.entry(w).or_insert(idx);
        }
        for conv in s.native_conversation.iter().chain(&s.earlier_conversations) {
            if !conv.is_empty() {
                let first = *conv_first.entry(conv.as_str()).or_insert(idx);
                union(&mut parent, first, idx);
            }
        }
    }
    for (idx, s) in sessions.iter().enumerate() {
        if let Some(from) = s.resumed_from.as_deref().filter(|f| !f.is_empty()) {
            if let Some(&earlier) = ref_to_idx.get(from) {
                union(&mut parent, earlier, idx);
            }
            if let Some(&conv_owner) = conv_first.get(from) {
                union(&mut parent, conv_owner, idx);
            }
        }
    }

    let mut components: Vec<Vec<usize>> = vec![Vec::new(); sessions.len()];
    for idx in 0..sessions.len() {
        let root = find(&mut parent, idx);
        components[root].push(idx);
    }
    let mut superseded: Vec<bool> = vec![false; sessions.len()];
    for group in &components {
        if group.len() < 2 {
            continue;
        }
        // Winner prefers a genuinely alive session, then any live state, then newest timestamp.
        let &winner_idx = group
            .iter()
            .max_by_key(|&&idx| {
                let s = &sessions[idx];
                (
                    live_healthy_refs.contains(s.id.as_str()),
                    is_live_state(s.state),
                    s.updated_at_secs,
                    s.id.as_str(),
                )
            })
            .expect("group has at least 2 entries");
        for &idx in group {
            let s = &sessions[idx];
            if idx != winner_idx && !live_healthy_refs.contains(s.id.as_str()) {
                superseded[idx] = true;
                // Attribute a stalled watch to the conversation that continued it.
                ref_to_idx.insert(&s.id, winner_idx);
                if let Some(wrapper) = s.wrapper_session_id.as_deref() {
                    ref_to_idx.insert(wrapper, winner_idx);
                }
            }
        }
    }

    // Collect merged SHAs from tracked PRs and landings to avoid squash-merge false positives.
    let mut merged_shas: BTreeSet<&str> = BTreeSet::new();
    for pr in &input.prs {
        if is_merged_phase(&pr.state) && !pr.head_sha.is_empty() {
            merged_shas.insert(pr.head_sha.as_str());
        }
    }
    for landing in &input.landings {
        if is_merged_phase(&landing.phase)
            && let Some(sha) = landing.head_sha.as_deref().filter(|s| !s.is_empty())
        {
            merged_shas.insert(sha);
        }
    }

    let exclude_owner = |s: &SessionFact| -> bool {
        if !input.include_missions && s.mission_id.is_some() {
            return true;
        }
        input
            .exclude_session
            .as_deref()
            .is_some_and(|ex| matches_session_ref(s, ex))
    };
    let is_excluded = |s: &SessionFact| !s.in_scope || exclude_owner(s);

    // Prefer a mission record for each root. Keep the mission ID and head SHA
    // as lexical tie-breakers. Copy only the selected facts for enrichment.
    let mut roots = BTreeMap::new();
    for (i, wt) in input.worktrees.iter().enumerate() {
        let selected = roots.entry(wt.evidence.root.as_str()).or_insert(i);
        let previous = &input.worktrees[*selected];
        if (&wt.vapor_mission_id, &wt.head_sha) >= (&previous.vapor_mission_id, &previous.head_sha)
        {
            *selected = i;
        }
    }
    let mut worktrees = Vec::with_capacity(roots.len());
    for index in roots.values_mut() {
        worktrees.push(input.worktrees[*index].clone());
        *index = worktrees.len() - 1;
    }
    let find_wt = |root: &str| roots.get(root).copied();

    // Exclude Shepherd's own read-only monitoring sessions so Shepherd sitting in a repo never
    // masks unfinished work left by closed coding sessions.
    let mut active_per_wt: Vec<usize> = vec![0; worktrees.len()];
    for s in &sessions {
        if live_healthy_refs.contains(s.id.as_str())
            && !s.is_shepherd_session
            && let Some(root) = s.canonical_worktree.as_deref()
            && let Some(wt_idx) = find_wt(root)
        {
            active_per_wt[wt_idx] += 1;
        }
    }
    for (wt, active) in worktrees.iter_mut().zip(active_per_wt) {
        wt.evidence.active_sessions_in_checkout =
            wt.evidence.active_sessions_in_checkout.max(active);
        if wt
            .head_sha
            .as_deref()
            .is_some_and(|sha| merged_shas.contains(sha))
        {
            wt.evidence.merged_by_record = true;
        }
    }

    // Reviews may name a previous wrapper or task in a resumed conversation.
    // They have a listener, but the old checkout has no additional live owner.
    for group in &components {
        if group.len() > 1
            && group
                .iter()
                .any(|&i| live_health[i] == Some(LiveHealth::Healthy))
        {
            for &i in group {
                live_healthy_refs.insert(&sessions[i].id);
                if let Some(wrapper) = sessions[i].wrapper_session_id.as_deref() {
                    live_healthy_refs.insert(wrapper);
                }
            }
        }
    }

    // Attribute each unowned checkout (0 active healthy non-Shepherd sessions) with unfinished
    // Git work to AT MOST ONE session: prefer an orphaned live session, then the newest
    // non-superseded, non-Shepherd, non-excluded session in that checkout.
    let mut worktree_owner: Vec<Option<usize>> = vec![None; worktrees.len()];
    for (wt_idx, wt) in worktrees.iter().enumerate() {
        if wt.evidence.active_sessions_in_checkout > 0 || worktree_reasons(&wt.evidence).is_empty()
        {
            continue;
        }
        let owner = sessions
            .iter()
            .enumerate()
            .filter(|(idx, s)| {
                s.canonical_worktree.as_deref() == Some(wt.evidence.root.as_str())
                    && !superseded[*idx]
                    && !s.is_shepherd_session
                    && !is_excluded(s)
            })
            .max_by_key(|(idx, s)| {
                (
                    live_health[*idx].is_some(),
                    s.updated_at_secs,
                    s.id.as_str(),
                )
            })
            .map(|(idx, _)| idx);
        worktree_owner[wt_idx] = owner;
    }

    let mut findings: Vec<SweepFinding> = Vec::new();
    let mut covered_worktrees: Vec<bool> = vec![false; worktrees.len()];
    let coverage = pull_requests::coverage(input, &live_healthy_refs);
    let mut covered_prs = coverage.tracked;
    let mut covered_revivals = coverage.reminders;
    let live_landings: Vec<bool> = input
        .landings
        .iter()
        .map(|l| {
            l.sessions
                .iter()
                .any(|id| live_healthy_refs.contains(id.as_str()))
        })
        .collect();
    let mut covered_landings: Vec<bool> = input
        .landings
        .iter()
        .zip(&live_landings)
        .zip(&coverage.held)
        .map(|((landing, &live), &held)| held || !landing_is_actionable(landing, live, input))
        .collect();

    let mut sessions_scanned = 0usize;
    let mut network_waits = Vec::new();
    let mut active_healthy = 0usize;
    let mut superseded_skipped = 0usize;

    for (idx, s) in sessions.iter().enumerate() {
        if is_excluded(s) {
            continue;
        }
        sessions_scanned += 1;

        if superseded[idx] {
            superseded_skipped += 1;
            continue;
        }

        let health = live_health[idx];
        let age = input.now_secs.saturating_sub(s.updated_at_secs);
        let state_age = input.now_secs.saturating_sub(s.state_since_secs);

        // Linked open PRs, unacknowledged revivals, and unmerged landings for this session.
        let linked_prs: Vec<(usize, &PrFact)> = input
            .prs
            .iter()
            .enumerate()
            .filter(|(i, pr)| {
                !covered_prs[*i]
                    && pr.state.eq_ignore_ascii_case("open")
                    && pr
                        .origin_session
                        .as_deref()
                        .is_some_and(|o| matches_session_ref(s, o))
            })
            .collect();
        let linked_revivals: Vec<(usize, &RevivalFact)> = input
            .revivals
            .iter()
            .enumerate()
            .filter(|(i, rv)| {
                !covered_revivals[*i]
                    && rv
                        .origin_session
                        .as_deref()
                        .is_some_and(|o| matches_session_ref(s, o))
            })
            .collect();
        let linked_landings: Vec<(usize, &LandingFact)> = input
            .landings
            .iter()
            .enumerate()
            .filter(|(index, l)| {
                // Receipt delivery belongs to a single conversation. It cannot
                // turn an ended session into unmerged work, or transfer on resume.
                if l.phase == "merged" {
                    return health == Some(LiveHealth::Healthy)
                        && s.state == TaskState::Idle
                        && l.delayed_receipts.iter().any(|(id, wrapper)| {
                            id == &s.id && s.wrapper_session_id.as_ref() == Some(wrapper)
                        });
                }
                !covered_landings[*index]
                    && (!live_landings[*index] || health == Some(LiveHealth::Healthy))
                    && l.sessions
                        .iter()
                        .any(|id| ref_to_idx.get(id.as_str()) == Some(&idx))
            })
            .collect();

        // Checkout evidence attributed to this session:
        // - For unowned checkouts (`active_sessions_in_checkout == 0`), the designated owner
        //   receives the checkout evidence.
        // - For a sole stale Idle live session (`active_sessions_in_checkout == 1`), that
        //   session owns its checkout so forgotten dirty/unmerged work is caught without blaming
        //   shared checkouts.
        let sole_idle_owner = health == Some(LiveHealth::Healthy)
            && s.state == TaskState::Idle
            && input.stale_after_secs > 0
            && state_age >= input.stale_after_secs
            && !s.is_shepherd_session
            && s.mission_role != Some(MissionSessionRole::Chat);
        let owned_wt_idx: Option<usize> =
            s.canonical_worktree
                .as_deref()
                .and_then(find_wt)
                .filter(|&wt_idx| {
                    worktree_owner[wt_idx] == Some(idx)
                        || (sole_idle_owner
                            && worktrees[wt_idx].evidence.active_sessions_in_checkout == 1)
                });
        let owned_wt: Option<&WorktreeFact> = owned_wt_idx.map(|i| &worktrees[i]);
        let wt_reasons = owned_wt
            .map(|wt| worktree_reasons(&wt.evidence))
            .unwrap_or_default();

        // Age filter applies only to ended sessions with no linked unmerged checkout / PR / landing.
        let has_linked_artifacts = !wt_reasons.is_empty()
            || !linked_prs.is_empty()
            || !linked_revivals.is_empty()
            || !linked_landings.is_empty();
        if health.is_none()
            && input.since_secs > 0
            && age > input.since_secs
            && !has_linked_artifacts
        {
            continue;
        }

        let mut reasons: Vec<SweepReason> = Vec::new();
        let mut kind: Option<SweepKind> = None;
        let mut severity = SweepSeverity::Low;

        match health {
            Some(LiveHealth::OrphanedProcess) => {
                kind = Some(SweepKind::OrphanedLiveProcess);
                severity = SweepSeverity::High;
                if let Some(pid) = s.pid {
                    if s.pid_reused {
                        reasons.push(SweepReason::PidReused { pid });
                    } else {
                        reasons.push(SweepReason::ProcessDead { pid });
                    }
                }
            }
            Some(LiveHealth::OrphanedPane) => {
                kind = Some(SweepKind::OrphanedRexPane);
                severity = SweepSeverity::High;
                if let Some(block) = &s.rex_block {
                    reasons.push(SweepReason::PaneMissingFromRex {
                        block: sanitize(block, 80),
                    });
                }
            }
            Some(LiveHealth::StuckLaunching) => {
                kind = Some(SweepKind::StuckLaunching);
                severity = SweepSeverity::High;
                reasons.push(SweepReason::StuckInLaunching {
                    age_secs: state_age,
                });
            }
            Some(LiveHealth::Healthy) => {
                // A live wait can outlast the outage. Report the client and host
                // independently, even before the ordinary stall threshold.
                if s.state == TaskState::Working && s.waiting_for_network && !s.is_shepherd_session
                {
                    network_waits.push(sanitize(&s.id, 120));
                    continue;
                }
                let working_stall = input.stale_after_secs.saturating_mul(4);
                let idle_or_waiting_stale =
                    input.stale_after_secs > 0 && state_age >= input.stale_after_secs;
                if s.state == TaskState::Waiting && s.handoff_unconfirmed && !s.is_shepherd_session
                {
                    // A visible error doesn't mean the new client got the conversation.
                    // Don't wait through another reminder window or hide it behind a PR.
                    kind = Some(SweepKind::StalledHandoff);
                    severity = SweepSeverity::High;
                    reasons.push(SweepReason::HandoffUnconfirmed);
                } else if s.state == TaskState::Waiting && idle_or_waiting_stale {
                    kind = Some(SweepKind::StalledWaiting);
                    if s.has_open_notification == Some(false) {
                        severity = SweepSeverity::High;
                        reasons.push(SweepReason::MissingNeedsNotification);
                    } else if state_age >= working_stall {
                        severity = SweepSeverity::Low;
                    } else {
                        // Already visible in Needs you and within the long reminder window.
                        kind = None;
                    }
                    if kind.is_some() {
                        reasons.push(SweepReason::WaitingTooLong {
                            age_secs: state_age,
                        });
                    }
                } else if s.state == TaskState::Working
                    && working_stall > 0
                    && age >= working_stall
                    && !s.is_shepherd_session
                {
                    kind = Some(SweepKind::StalledWorking);
                    severity = SweepSeverity::Low;
                    reasons.push(SweepReason::WorkingWithoutUpdate { age_secs: age });
                } else if s.state == TaskState::Idle
                    && idle_or_waiting_stale
                    && !s.is_shepherd_session
                {
                    if s.has_open_notification == Some(false)
                        && let Some(at) = s.unresolved_limit_at_secs
                        && let Some(age_secs) = input.now_secs.checked_sub(at)
                        && age_secs >= input.stale_after_secs
                    {
                        kind = Some(SweepKind::StalledLimit);
                        severity = SweepSeverity::High;
                        reasons.push(SweepReason::UnresolvedLimit { age_secs });
                    } else if s.mission_role != Some(MissionSessionRole::Chat)
                        && has_linked_artifacts
                    {
                        kind = Some(if linked_landings.is_empty() {
                            SweepKind::IdleWithUnmergedWork
                        } else {
                            SweepKind::StalledLanding
                        });
                        severity = SweepSeverity::Medium;
                    }
                }

                if kind.is_none() {
                    active_healthy += 1;
                    continue;
                }
            }
            None => {
                // Ended session (`Exited` or `Failed`).
                let mission_no_report = input.worker_reports_known
                    && s.mission_role == Some(MissionSessionRole::Worker)
                    && !s.mission_worker_reported
                    && !s.is_shepherd_session;
                match s.ended_reason {
                    Some(SessionEndKind::ClosedInRex | SessionEndKind::GroupClosedInRex) => {
                        let unfinished = s.cut_off || has_linked_artifacts || mission_no_report;
                        if unfinished {
                            kind = Some(SweepKind::ClosedInRexWithWork);
                            reasons.push(
                                if s.ended_reason == Some(SessionEndKind::GroupClosedInRex) {
                                    SweepReason::GroupClosedInRex
                                } else {
                                    SweepReason::PaneClosedInRex
                                },
                            );
                            if s.cut_off {
                                reasons.push(SweepReason::CutOffMidTurn);
                                severity = SweepSeverity::High;
                            } else {
                                severity = SweepSeverity::Medium;
                            }
                            if mission_no_report {
                                reasons.push(SweepReason::MissionWorkerNoReport);
                            }
                        }
                    }
                    Some(SessionEndKind::ClosedFromVapor) => {
                        if has_linked_artifacts {
                            kind = Some(SweepKind::IdleWithUnmergedWork);
                            severity = SweepSeverity::Medium;
                        }
                    }
                    Some(SessionEndKind::Lost) => {
                        kind = Some(SweepKind::InterruptedOrLost);
                        severity = if s.cut_off || s.recovery_exhausted || has_linked_artifacts {
                            SweepSeverity::High
                        } else {
                            SweepSeverity::Medium
                        };
                        if s.cut_off {
                            reasons.push(SweepReason::CutOffMidTurn);
                        }
                        if s.recovery_exhausted {
                            reasons.push(SweepReason::RecoveryExhausted);
                        } else if s.lost_without_recovery {
                            reasons.push(SweepReason::LostWithoutRecovery);
                        }
                        if mission_no_report {
                            reasons.push(SweepReason::MissionWorkerNoReport);
                        }
                        if reasons.is_empty() {
                            reasons.push(SweepReason::SessionFailed {
                                exit_code: s.exit_code,
                            });
                        }
                    }
                    Some(SessionEndKind::Exited) | None => {
                        let failed = s.state == TaskState::Failed
                            || s.exit_code.is_some_and(|code| code != 0)
                            || s.cut_off;
                        if failed {
                            kind = Some(SweepKind::InterruptedOrLost);
                            severity = if s.cut_off || has_linked_artifacts {
                                SweepSeverity::High
                            } else {
                                SweepSeverity::Medium
                            };
                            reasons.push(SweepReason::SessionFailed {
                                exit_code: s.exit_code,
                            });
                            if s.cut_off {
                                reasons.push(SweepReason::CutOffMidTurn);
                            }
                            if mission_no_report {
                                reasons.push(SweepReason::MissionWorkerNoReport);
                            }
                        } else if mission_no_report {
                            kind = Some(SweepKind::MissionWorkerOrphan);
                            severity = if has_linked_artifacts {
                                SweepSeverity::High
                            } else {
                                SweepSeverity::Medium
                            };
                            reasons.push(SweepReason::MissionWorkerNoReport);
                        } else if has_linked_artifacts {
                            kind = Some(SweepKind::IdleWithUnmergedWork);
                            severity = SweepSeverity::Medium;
                        }
                    }
                }
            }
        }

        let Some(kind) = kind else {
            continue;
        };

        if s.folder_missing {
            reasons.push(SweepReason::FolderMissing);
        }

        if let Some(wt_idx) = owned_wt_idx
            && !wt_reasons.is_empty()
        {
            if worktree_has_high_risk(&worktrees[wt_idx].evidence) {
                severity = severity.max(SweepSeverity::High);
            }
            reasons.extend(wt_reasons);
            covered_worktrees[wt_idx] = true;
        }

        for &(pr_idx, pr) in &linked_prs {
            covered_prs[pr_idx] = true;
            if pr.conflicting || pr.checks_failed {
                severity = severity.max(SweepSeverity::High);
            }
            reasons.push(SweepReason::OpenPr {
                repo: sanitize(&pr.repo, 120),
                pr: pr.pr,
                draft: pr.is_draft,
                conflicting: pr.conflicting,
                checks_failed: pr.checks_failed,
            });
        }
        for &(rv_idx, rv) in &linked_revivals {
            covered_revivals[rv_idx] = true;
            if matches!(
                rv.action,
                TrackedPrAction::Conflict | TrackedPrAction::ChecksFailed
            ) {
                severity = severity.max(SweepSeverity::High);
            }
            reasons.push(SweepReason::UnackedRevival {
                repo: sanitize(&rv.repo, 120),
                pr: rv.pr,
                action: rv.action,
            });
        }
        for &(l_idx, landing) in &linked_landings {
            covered_landings[l_idx] = true;
            if is_failed_or_blocked_landing(&landing.phase, landing.cancel_requested) {
                severity = severity.max(SweepSeverity::High);
            }
            reasons.push(SweepReason::StalledLanding {
                repo: sanitize(&landing.repo, 120),
                pr: landing.pr,
                phase: sanitize(&landing.phase, 40),
            });
        }

        let next_step = match (kind, linked_landings.as_slice()) {
            (SweepKind::StalledLanding, [(_, landing)]) => landing_next_step(landing, true),
            (SweepKind::StalledLanding, watches)
                if !watches.is_empty() && watches.iter().all(|(_, l)| l.phase == "merged") =>
            {
                "GitHub merged the pull requests. Check the session for pending merge notices."
            }
            (SweepKind::StalledLanding, watches)
                if watches.iter().any(|(_, l)| l.phase == "merged") =>
            {
                "Check `vapor land --list` for open pull requests and the session for pending merge notices."
            }
            (SweepKind::StalledLanding, _) => {
                "Check `vapor land --list` and review the blocked pull requests."
            }
            _ => session_next_step(s, kind),
        }
        .into();
        findings.push(SweepFinding {
            id: format!("session:{}", sanitize(&s.id, 120)),
            severity,
            kind,
            session_id: Some(sanitize(&s.id, 120)),
            provider: Some(s.provider),
            title: (!s.title.trim().is_empty()).then(|| sanitize(&s.title, 120)),
            mission_id: s.mission_id.as_deref().map(|m| sanitize(m, 80)),
            folder: (!s.folder.trim().is_empty()).then(|| sanitize_path(&s.folder)),
            rex_block: s.rex_block.as_deref().map(|b| sanitize(b, 80)),
            age_secs: age,
            resumable: s.resumable,
            reasons,
            git: owned_wt.map(|w| sanitize_worktree(&w.evidence)),
            next_step,
        });
    }

    // Standalone orphaned worktrees (e.g. Vapor-managed mission worktrees whose session record
    // disappeared or whose mission was archived/paused, or unowned dirty/unmerged worktrees).
    for (wt_idx, wt) in worktrees.iter().enumerate() {
        let root = &wt.evidence.root;
        if !wt.in_scope || covered_worktrees[wt_idx] || wt.evidence.active_sessions_in_checkout > 0
        {
            continue;
        }
        if !input.include_missions && wt.vapor_mission_id.is_some() {
            continue;
        }
        let mut reasons = worktree_reasons(&wt.evidence);
        if reasons.is_empty() {
            continue;
        }
        if let Some(status) = &wt.mission_status
            && !status.eq_ignore_ascii_case("active")
        {
            reasons.push(SweepReason::MissionNotActive {
                status: sanitize(status, 32),
            });
        }
        let severity = if worktree_has_high_risk(&wt.evidence) {
            SweepSeverity::High
        } else {
            SweepSeverity::Medium
        };
        let folder = sanitize_path(root);
        let next_step = if wt.vapor_mission_id.is_some() {
            "Check the branch and the worker’s log under Missions."
        } else {
            "Inspect uncommitted changes and the branch history."
        }
        .into();
        findings.push(SweepFinding {
            id: format!("worktree:{folder}"),
            severity,
            kind: SweepKind::OrphanedWorktree,
            session_id: None,
            provider: None,
            title: wt
                .vapor_worker_name
                .as_deref()
                .map(|w| format!("Orphaned worktree ({})", sanitize(w, 60))),
            mission_id: wt.vapor_mission_id.as_deref().map(|m| sanitize(m, 80)),
            folder: Some(folder),
            rex_block: None,
            age_secs: 0,
            resumable: false,
            reasons,
            git: Some(sanitize_worktree(&wt.evidence)),
            next_step,
        });
    }

    // Standalone orphaned open PRs whose originating session is dead, closed, or absent.
    for (pr_idx, pr) in input.prs.iter().enumerate() {
        if covered_prs[pr_idx] || !pr.state.eq_ignore_ascii_case("open") {
            continue;
        }
        if pr
            .origin_session
            .as_deref()
            .is_some_and(|o| live_healthy_refs.contains(o))
        {
            continue;
        }
        let age = input.now_secs.saturating_sub(pr.updated_at_secs);
        if !pr.has_signal() {
            continue;
        }
        let severity = if pr.conflicting || pr.checks_failed {
            SweepSeverity::High
        } else {
            SweepSeverity::Medium
        };
        let repo = sanitize(&pr.repo, 120);
        findings.push(SweepFinding {
            id: format!("pr:{}", sanitize(&pr.id, 120)),
            severity,
            kind: SweepKind::OrphanedPr,
            session_id: pr.origin_session.as_deref().map(|s| sanitize(s, 120)),
            provider: None,
            title: Some(format!("{repo}#{}", pr.pr)),
            mission_id: None,
            folder: None,
            rex_block: None,
            age_secs: age,
            resumable: false,
            reasons: vec![SweepReason::OpenPr {
                repo,
                pr: pr.pr,
                draft: pr.is_draft,
                conflicting: pr.conflicting,
                checks_failed: pr.checks_failed,
            }],
            git: None,
            next_step: "Check the pull request with `vapor prs list`.".into(),
        });
    }

    // Standalone unacknowledged PR revivals.
    for (rv_idx, rv) in input.revivals.iter().enumerate() {
        if covered_revivals[rv_idx] {
            continue;
        }
        if rv
            .origin_session
            .as_deref()
            .is_some_and(|o| live_healthy_refs.contains(o))
        {
            continue;
        }
        let repo = sanitize(&rv.repo, 120);
        let severity = if matches!(
            rv.action,
            TrackedPrAction::Conflict | TrackedPrAction::ChecksFailed
        ) {
            SweepSeverity::High
        } else {
            SweepSeverity::Medium
        };
        findings.push(SweepFinding {
            id: format!("revival:{}", sanitize(&rv.event_key, 160)),
            severity,
            kind: SweepKind::OrphanedPr,
            session_id: rv.origin_session.as_deref().map(|s| sanitize(s, 120)),
            provider: None,
            title: Some(format!("{repo}#{} revival", rv.pr)),
            mission_id: None,
            folder: None,
            rex_block: None,
            age_secs: input.now_secs.saturating_sub(rv.created_at_secs),
            resumable: false,
            reasons: vec![SweepReason::UnackedRevival {
                repo,
                pr: rv.pr,
                action: rv.action,
            }],
            git: None,
            next_step: if rv.action == TrackedPrAction::MergedFollowup {
                "Check `vapor prs revivals` for the requested follow-up after the merge."
            } else {
                "Check `vapor prs revivals` and review the pull request."
            }
            .into(),
        });
    }

    // Standalone stalled landings whose listeners are all dead/closed or whose phase stopped.
    for (l_idx, landing) in input.landings.iter().enumerate() {
        if covered_landings[l_idx] || live_landings[l_idx] {
            continue;
        }
        let failed = is_failed_or_blocked_landing(&landing.phase, landing.cancel_requested);
        let repo = sanitize(&landing.repo, 120);
        let phase = sanitize(&landing.phase, 40);
        let severity = if failed {
            SweepSeverity::High
        } else {
            SweepSeverity::Medium
        };
        findings.push(SweepFinding {
            id: format!("landing:{}", sanitize(&landing.id, 120)),
            severity,
            kind: SweepKind::StalledLanding,
            session_id: landing.sessions.first().map(|s| sanitize(s, 120)),
            provider: None,
            title: Some(format!("{repo}#{} ({phase})", landing.pr)),
            mission_id: None,
            folder: None,
            rex_block: None,
            age_secs: input.now_secs.saturating_sub(landing.updated_at_secs),
            resumable: false,
            reasons: vec![SweepReason::StalledLanding {
                repo,
                pr: landing.pr,
                phase,
            }],
            git: None,
            next_step: landing_next_step(landing, false).into(),
        });
    }

    // [work.request] Requests span linked checkouts. The collector matches the
    // project, and the conversation map follows the owner through a resume.
    // A merge can remove a blocker, but only a work edit closes a request.
    let mut report_work = |work: u64, since: u64, kind: SweepKind, next: &str| {
        let age_secs = input.now_secs - since;
        let reason = match kind {
            SweepKind::BlockedWork | SweepKind::UnfinishedWork => {
                SweepReason::Work { work, age_secs }
            }
            _ => SweepReason::Upgrade { work, age_secs },
        };
        findings.push(SweepFinding {
            id: format!("{}:{work}:{since}", kind.as_str()),
            severity: SweepSeverity::Medium,
            kind,
            session_id: None,
            provider: None,
            title: None,
            mission_id: None,
            folder: None,
            rex_block: None,
            age_secs,
            resumable: false,
            reasons: vec![reason],
            git: None,
            next_step: format!("Use `vapor work show {work}` from your terminal. {next}"),
        });
    };
    let stale = |since| {
        input.stale_after_secs > 0 && input.now_secs.saturating_sub(since) >= input.stale_after_secs
    };
    let defer = |index: usize| {
        let s = sessions[index];
        exclude_owner(s)
            || s.is_shepherd_session
            || (live_health[index] == Some(LiveHealth::Healthy)
                && (matches!(s.state, TaskState::Working | TaskState::Launching)
                    || !stale(s.state_since_secs)))
    };
    for request in &input.work {
        if request.updated > input.now_secs {
            continue;
        }
        let report = match &request.owner {
            Subject::Session(id) if input.exclude_session.as_ref() == Some(id) => false,
            Subject::Session(id) => match ref_to_idx.get(id.as_str()) {
                Some(&i) => {
                    !defer(i)
                        && (live_health[i] != Some(LiveHealth::Healthy) || stale(request.updated))
                }
                None => stale(request.updated),
            },
            Subject::Mission(id) => {
                input.include_missions
                    && stale(request.updated)
                    && !sessions
                        .iter()
                        .enumerate()
                        .any(|(i, s)| s.mission_id.as_ref() == Some(id) && defer(i))
            }
        };
        if !report {
            continue;
        }
        let (kind, next) = if request.blocked {
            (
                SweepKind::BlockedWork,
                "Check the blocker and verify any pending result before retrying.",
            )
        } else {
            (
                SweepKind::UnfinishedWork,
                "Review the next step and verify the outcome before closing.",
            )
        };
        report_work(request.id, request.updated, kind, next);
    }

    // The start window applies only before a claim. After the runner claims
    // the job, report the age of the unresolved operation, even after handoff.
    for upgrade in &input.upgrades {
        let (work, since, kind, next) = match *upgrade {
            UpgradeFact::Authorized { work, expires } if input.now_secs >= expires => (
                work,
                expires,
                SweepKind::ExpiredUpgrade,
                "Review the expired approval.",
            ),
            UpgradeFact::Claimed { work, claimed }
                if input
                    .now_secs
                    .checked_sub(claimed)
                    .is_some_and(|age| age >= input.stale_after_secs) =>
            {
                (
                    work,
                    claimed,
                    SweepKind::StalledUpgrade,
                    "Check the original job before any retry.",
                )
            }
            _ => continue,
        };
        report_work(work, since, kind, next);
    }

    // Deterministic sort: highest severity first, newest first, then stable ID.
    findings.sort_unstable_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.age_secs.cmp(&b.age_secs))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut unknowns: Vec<SweepUnknown> = input
        .unknowns
        .iter()
        .map(|u| SweepUnknown {
            scope: sanitize(&u.scope, 200),
            reason: sanitize(&u.reason, 240),
        })
        .collect();
    if !matches!(input.rex_status, SweepRexStatus::Connected { .. })
        && !unknowns.iter().any(|u| u.scope == "rex")
    {
        unknowns.push(SweepUnknown {
            scope: "rex".into(),
            reason: "Rex pane layout was unavailable; missing panes could not be verified.".into(),
        });
    }
    unknowns.sort_unstable_by(|a, b| a.scope.cmp(&b.scope).then_with(|| a.reason.cmp(&b.reason)));
    unknowns.dedup();

    let (mut high, mut medium, mut low) = (0, 0, 0);
    for f in &findings {
        match f.severity {
            SweepSeverity::High => high += 1,
            SweepSeverity::Medium => medium += 1,
            SweepSeverity::Low => low += 1,
        }
    }

    SessionSweepReport {
        checked_at_secs: input.now_secs,
        since_secs: input.since_secs,
        stale_after_secs: input.stale_after_secs,
        rex_status: input.rex_status,
        network: input.network,
        network_waits,
        github: coverage.github,
        summary: SweepSummary {
            sessions_scanned,
            active_healthy,
            superseded_skipped,
            findings_total: findings.len(),
            high,
            medium,
            low,
            worktrees_scanned: worktrees.len(),
            worktrees_unreadable: input.worktrees_unreadable,
            worktrees_skipped: Some(input.worktrees_skipped),
            prs_scanned: input.prs.len(),
            landings_scanned: input.landings.len(),
            work_scanned: input.work.len(),
            upgrades_scanned: input.upgrades.len(),
            truncated: input.truncated,
        },
        findings,
        unknowns,
    }
}

#[inline(never)]
fn sanitize_worktree(wt: &WorktreeEvidence) -> WorktreeEvidence {
    WorktreeEvidence {
        root: sanitize_path(&wt.root),
        branch: wt.branch.as_deref().map(|b| sanitize(b, 120)),
        base_ref: wt.base_ref.as_deref().map(|b| sanitize(b, 80)),
        kept_ignored: wt.kept_ignored.as_deref().map(|k| sanitize(k, 120)),
        error: wt.error.as_deref().map(|e| sanitize(e, 160)),
        ..wt.clone()
    }
}

// Keep names and paths in the evidence. A worker reading the report must
// never receive a command assembled from a session, repository, or folder.
fn session_next_step(s: &SessionFact, kind: SweepKind) -> &'static str {
    if kind == SweepKind::StalledHandoff {
        return "Check the last turn and draft in Rex. Report the missing handoff. Leave retries to Vapor and the person.";
    }
    if s.mission_id.is_some() {
        return "Check the mission log and worker under Missions.";
    }
    match kind {
        SweepKind::OrphanedLiveProcess | SweepKind::OrphanedRexPane | SweepKind::StuckLaunching => {
            "Check `vapor sessions` and verify whether the agent has stopped."
        }
        SweepKind::ClosedInRexWithWork | SweepKind::InterruptedOrLost if s.resumable => {
            "Review the work in Closed. Ask before reopening the session."
        }
        SweepKind::ClosedInRexWithWork
        | SweepKind::InterruptedOrLost
        | SweepKind::IdleWithUnmergedWork => {
            "Review the session, its branch, and any linked pull request."
        }
        SweepKind::StalledWaiting if s.has_open_notification == Some(false) => {
            "Check the request in Rex. It has no active Needs you item."
        }
        SweepKind::StalledWaiting => "Check Needs you or inspect the request in Rex.",
        SweepKind::StalledWorking => "Check whether the turn is progressing in Rex.",
        SweepKind::StalledLimit => {
            "Check the session in Rex and run `vapor harness resets` to review the limit."
        }
        _ => "Review the session.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::shepherd_sweep::{DEFAULT_SWEEP_SINCE_SECS, DEFAULT_SWEEP_STALE_SECS};

    fn base_input() -> SweepInput {
        SweepInput {
            now_secs: 100_000,
            since_secs: DEFAULT_SWEEP_SINCE_SECS,
            stale_after_secs: DEFAULT_SWEEP_STALE_SECS,
            exclude_session: None,
            include_missions: true,
            rex_status: SweepRexStatus::Connected { panes: 2 },
            network: Default::default(),
            sessions: Vec::new(),
            worktrees: Vec::new(),
            prs: Vec::new(),
            revivals: Vec::new(),
            github: None,
            work_prs: BTreeSet::new(),
            landings: Vec::new(),
            work: Vec::new(),
            upgrades: Vec::new(),
            unknowns: Vec::new(),
            worktrees_unreadable: 0,
            worktrees_skipped: 0,
            truncated: false,
            worker_reports_known: true,
        }
    }

    // [work.request]
    #[test]
    fn unfinished_work_survives_an_idle_session_and_follows_its_successor() {
        let mut input = base_input();
        let mut owner = session("owner", TaskState::Idle);
        owner.state_since_secs = 1;
        input.sessions.push(owner);
        let stale = input.now_secs - input.stale_after_secs;
        input.work = vec![
            WorkFact {
                id: 5,
                updated: stale,
                owner: Subject::Session("owner".into()),
                blocked: false,
            },
            WorkFact {
                id: 6,
                updated: stale + 1,
                owner: Subject::Session("vapor-owner".into()),
                blocked: true,
            },
        ];
        let first = evaluate_session_sweep(&input);
        assert_eq!(first.summary.work_scanned, 2);
        assert_eq!(first.findings.len(), 1);
        assert_eq!(first.findings[0].kind, SweepKind::UnfinishedWork);
        assert!(first.findings[0].next_step.contains("vapor work show 5"));
        input.now_secs += 1;
        let second = evaluate_session_sweep(&input);
        assert_eq!(second.findings.len(), 2);
        assert_eq!(second.findings[1].id, first.findings[0].id);
        assert_eq!(second.findings[0].kind, SweepKind::BlockedWork);
        assert!(second.findings[0].next_step.contains("vapor work show 6"));
        input.sessions[0].state = TaskState::Exited;
        input.work[0].updated = input.now_secs;
        assert_eq!(evaluate_session_sweep(&input).findings.len(), 2);
        let mut resumed = session("new", TaskState::Working);
        resumed.resumed_from = Some("owner".into());
        input.sessions.push(resumed);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[1].state = TaskState::Idle;
        input.sessions[1].state_since_secs = 1;
        input.exclude_session = Some("vapor-new".into());
        assert!(evaluate_session_sweep(&input).findings.is_empty());
    }

    // [work.request] [shepherd.disk] A successful switch can settle the
    // limit without completing the request that the session was working on.
    #[test]
    fn resolving_a_usage_limit_leaves_the_sessions_unfinished_work_visible() {
        let mut input = base_input();
        let mut owner = session("owner", TaskState::Idle);
        let cutoff = input.now_secs - input.stale_after_secs;
        owner.state_since_secs = cutoff;
        owner.unresolved_limit_at_secs = Some(cutoff);
        input.sessions.push(owner);
        input.work.push(WorkFact {
            id: 7,
            updated: cutoff,
            owner: Subject::Session("owner".into()),
            blocked: false,
        });
        let both = evaluate_session_sweep(&input);
        assert_eq!(both.findings.len(), 2);
        assert_eq!(both.findings[0].kind, SweepKind::StalledLimit);
        assert_eq!(both.findings[1].kind, SweepKind::UnfinishedWork);
        input.sessions[0].unresolved_limit_at_secs = None;
        let after = evaluate_session_sweep(&input);
        assert_eq!(after.findings, both.findings[1..]);
    }

    // [work.request]
    #[test]
    fn a_working_mission_keeps_its_open_steps_out_of_the_sweep() {
        let mut input = base_input();
        input.work.push(WorkFact {
            id: 3,
            owner: Subject::Mission("test".into()),
            updated: 1,
            blocked: true,
        });
        let mut worker = session("worker", TaskState::Working);
        worker.mission_id = Some("test".into());
        input.sessions.push(worker);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].state = TaskState::Exited;
        assert_eq!(
            evaluate_session_sweep(&input).findings[0].kind,
            SweepKind::BlockedWork
        );
        input.include_missions = false;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
    }

    // [work.request]
    #[test]
    fn upgrades_use_their_own_deadline_and_keep_the_same_incident_across_sweeps() {
        let mut input = base_input();
        input.stale_after_secs = 60;
        input.upgrades = vec![
            UpgradeFact::Authorized {
                work: 1,
                expires: input.now_secs + 1,
            },
            UpgradeFact::Claimed {
                work: 2,
                claimed: input.now_secs - 59,
            },
        ];
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.now_secs += 1;
        let first = evaluate_session_sweep(&input);
        assert_eq!(first.summary.upgrades_scanned, 2);
        assert_eq!(first.summary.findings_total, 2);
        assert_eq!(first.summary.medium, 2);
        let findings = &first.findings;
        assert_eq!(findings[0].kind, SweepKind::ExpiredUpgrade);
        assert_eq!(findings[0].age_secs, 0);
        assert_eq!(findings[1].kind, SweepKind::StalledUpgrade);
        assert_eq!(findings[1].age_secs, 60);
        assert!(findings[1].next_step.contains("vapor work show 2"));
        input.now_secs += 70;
        input.upgrades.reverse();
        let next = evaluate_session_sweep(&input);
        for (a, b) in findings.iter().zip(&next.findings) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.age_secs + 70, b.age_secs);
        }
    }

    fn session(id: &str, state: TaskState) -> SessionFact {
        SessionFact {
            id: id.into(),
            wrapper_session_id: Some(format!("vapor-{id}")),
            provider: ProviderKind::Codex,
            title: format!("Task {id}"),
            folder: "/repo".into(),
            canonical_worktree: Some("/repo".into()),
            folder_missing: false,
            state,
            waiting_for_network: false,
            ended_reason: None,
            exit_code: None,
            cut_off: false,
            lost_without_recovery: false,
            recovery_exhausted: false,
            rex_block: Some(format!("block-{id}")),
            pane_in_rex: Some(true),
            pid: Some(1000),
            pid_alive: Some(true),
            pid_reused: false,
            updated_at_secs: 99_500,
            state_since_secs: 99_500,
            unresolved_limit_at_secs: None,
            handoff_unconfirmed: false,
            native_conversation: Some(format!("conv-{id}")),
            resumed_from: None,
            earlier_conversations: Vec::new(),
            resumable: true,
            has_open_notification: Some(false),
            mission_id: None,
            mission_role: None,
            mission_status: None,
            mission_worker_reported: false,
            is_shepherd_session: false,
            in_scope: true,
        }
    }

    // [shepherd.disk]
    #[test]
    fn network_waits_respect_scope_and_take_the_place_of_generic_stalls() {
        let mut input = base_input();
        input.exclude_session = Some("vapor-self".into());
        input.include_missions = false;
        input.network = vapor_proto::network::Reading {
            state: vapor_proto::network::State::Online,
            since_secs: input.now_secs - 5,
            sampled_at_secs: input.now_secs,
            last_online_secs: Some(input.now_secs - 5),
        };
        let waiting = |id| {
            let mut s = session(id, TaskState::Working);
            s.waiting_for_network = true;
            s
        };
        let mut old = waiting("old");
        old.updated_at_secs = 90_000;
        let mut mission = waiting("mission");
        mission.mission_id = Some("m1".into());
        let mut elsewhere = waiting("elsewhere");
        elsewhere.in_scope = false;
        let mut gone = waiting("gone");
        gone.pid_alive = Some(false);
        input.sessions = vec![
            old,
            mission,
            elsewhere,
            gone,
            waiting("fresh"),
            waiting("self"),
        ];
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.network, input.network);
        assert_eq!(report.network_waits, ["fresh", "old"]);
        assert_eq!(report.summary.active_healthy, 0);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::OrphanedLiveProcess);
    }

    fn dirty_wt(root: &str) -> WorktreeFact {
        WorktreeFact {
            evidence: WorktreeEvidence {
                root: root.into(),
                branch: Some("feat/work".into()),
                base_ref: Some("origin/main".into()),
                dirty_tracked: 2,
                untracked: 1,
                ahead_of_base: 3,
                has_upstream: true,
                has_remote: true,
                ahead_of_upstream: 1,
                ..WorktreeEvidence::default()
            },
            head_sha: Some("deadbeef".into()),
            vapor_mission_id: None,
            vapor_worker_name: None,
            mission_status: None,
            in_scope: true,
        }
    }

    #[test]
    fn clean_closed_in_rex_pane_is_not_a_zombie() {
        let mut input = base_input();
        let mut s = session("s1", TaskState::Exited);
        s.ended_reason = Some(SessionEndKind::ClosedInRex);
        s.pid_alive = Some(false);
        s.pane_in_rex = Some(false);
        input.sessions.push(s);
        input.worktrees.push(WorktreeFact {
            evidence: WorktreeEvidence {
                root: "/repo".into(),
                branch: Some("main".into()),
                ..WorktreeEvidence::default()
            },
            ..WorktreeFact::default()
        });

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
    }

    #[test]
    fn closed_in_rex_with_unfinished_work_is_flagged_high() {
        let mut input = base_input();
        let mut s = session("s1", TaskState::Exited);
        s.ended_reason = Some(SessionEndKind::ClosedInRex);
        s.pid_alive = Some(false);
        s.pane_in_rex = Some(false);
        input.sessions.push(s);
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        let f = &report.findings[0];
        assert_eq!(f.kind, SweepKind::ClosedInRexWithWork);
        assert_eq!(f.severity, SweepSeverity::High);
        assert!(f.reasons.contains(&SweepReason::PaneClosedInRex));
        assert!(
            f.reasons
                .contains(&SweepReason::UncommittedChanges { count: 2 })
        );
        assert!(
            f.reasons
                .contains(&SweepReason::UntrackedFiles { count: 1 })
        );
        assert!(
            f.reasons
                .contains(&SweepReason::UnpushedCommits { count: 1 })
        );
    }

    #[test]
    fn shared_checkout_with_active_session_never_blames_old_closed_sessions() {
        let mut input = base_input();
        let mut old1 = session("old1", TaskState::Exited);
        old1.ended_reason = Some(SessionEndKind::ClosedInRex);
        old1.updated_at_secs = 90_000;
        let mut old2 = session("old2", TaskState::Exited);
        old2.ended_reason = Some(SessionEndKind::Exited);
        old2.updated_at_secs = 95_000;
        let active = session("active", TaskState::Working);

        input.sessions = vec![old1, old2, active];
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.summary.active_healthy, 1);
    }

    #[test]
    fn shared_checkout_with_no_active_session_attributes_work_only_to_newest_session() {
        let mut input = base_input();
        let mut old = session("old", TaskState::Exited);
        old.ended_reason = Some(SessionEndKind::ClosedInRex);
        old.updated_at_secs = 90_000;
        let mut newer = session("newer", TaskState::Exited);
        newer.ended_reason = Some(SessionEndKind::ClosedInRex);
        newer.updated_at_secs = 99_000;

        input.sessions = vec![old, newer];
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].session_id.as_deref(), Some("newer"));
    }

    #[test]
    fn resumed_conversation_chain_suppresses_superseded_predecessors() {
        let mut input = base_input();
        let mut first = session("s1", TaskState::Failed);
        first.ended_reason = Some(SessionEndKind::Lost);
        first.cut_off = true;
        first.native_conversation = Some("conv-shared".into());
        first.updated_at_secs = 90_000;

        let mut second = session("s2", TaskState::Failed);
        second.ended_reason = Some(SessionEndKind::Lost);
        second.native_conversation = Some("conv-shared".into());
        second.resumed_from = Some("s1".into());
        second.updated_at_secs = 95_000;

        let mut live = session("s3", TaskState::Working);
        live.native_conversation = Some("conv-shared".into());
        live.resumed_from = Some("s2".into());
        live.updated_at_secs = 99_500;

        input.sessions = vec![first, second, live];

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.summary.superseded_skipped, 2);
        assert_eq!(report.summary.active_healthy, 1);
    }

    #[test]
    fn chain_of_two_crashes_reports_only_the_newest_unresumed_tip() {
        let mut input = base_input();
        let mut first = session("s1", TaskState::Failed);
        first.ended_reason = Some(SessionEndKind::Lost);
        first.native_conversation = Some("conv-shared".into());
        first.updated_at_secs = 90_000;

        let mut second = session("s2", TaskState::Failed);
        second.ended_reason = Some(SessionEndKind::Lost);
        second.native_conversation = Some("conv-shared".into());
        second.resumed_from = Some("s1".into());
        second.updated_at_secs = 95_000;

        input.sessions = vec![first, second];

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].session_id.as_deref(), Some("s2"));
        assert_eq!(report.summary.superseded_skipped, 1);
    }

    #[test]
    fn squash_merged_pr_clears_unmerged_commits_false_positive() {
        let mut input = base_input();
        let mut s = session("s1", TaskState::Exited);
        s.ended_reason = Some(SessionEndKind::ClosedInRex);
        input.sessions.push(s);
        input.worktrees.push(WorktreeFact {
            evidence: WorktreeEvidence {
                root: "/repo".into(),
                branch: Some("feat/squashed".into()),
                base_ref: Some("origin/main".into()),
                ahead_of_base: 4,
                ..WorktreeEvidence::default()
            },
            head_sha: Some("aaa111".into()),
            ..WorktreeFact::default()
        });
        input.prs.push(PrFact {
            id: "pr-1".into(),
            repo: "vaportown/vapor".into(),
            pr: 42,
            state: "merged".into(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            head_sha: "aaa111".into(),
            origin_session: Some("s1".into()),
            last_action: TrackedPrAction::None,
            updated_at_secs: 99_400,
        });

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
    }

    #[test]
    fn disconnected_rex_reports_unknown_and_never_false_positives_missing_pane() {
        let mut input = base_input();
        input.rex_status = SweepRexStatus::Disconnected;
        let mut s = session("s1", TaskState::Working);
        s.pane_in_rex = None;
        input.sessions.push(s);

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty());
        assert!(report.unknowns.iter().any(|u| u.scope == "rex"));
    }

    #[test]
    fn live_session_with_missing_rex_pane_or_dead_or_reused_pid_is_high_severity() {
        let mut input = base_input();
        let mut dead = session("dead", TaskState::Working);
        dead.pid_alive = Some(false);
        dead.canonical_worktree = None;

        let mut reused = session("reused", TaskState::Idle);
        reused.pid_reused = true;
        reused.updated_at_secs = 99_999; // Reused PID flags immediately.
        reused.canonical_worktree = None;

        let mut missing_pane = session("no-pane", TaskState::Working);
        missing_pane.pane_in_rex = Some(false);
        missing_pane.canonical_worktree = None;

        input.sessions = vec![dead, reused, missing_pane];

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 3);
        let kinds: BTreeMap<_, _> = report
            .findings
            .iter()
            .map(|f| (f.session_id.as_deref().unwrap(), f.kind))
            .collect();
        assert_eq!(kinds["dead"], SweepKind::OrphanedLiveProcess);
        assert_eq!(kinds["reused"], SweepKind::OrphanedLiveProcess);
        assert_eq!(kinds["no-pane"], SweepKind::OrphanedRexPane);
    }

    #[test]
    fn non_rex_session_with_live_pid_is_never_flagged_for_missing_pane() {
        let mut input = base_input();
        let mut s = session("plain-tty", TaskState::Working);
        s.rex_block = None;
        s.pane_in_rex = None;
        input.sessions.push(s);

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty());
        assert_eq!(report.summary.active_healthy, 1);
    }

    // [shepherd.disk]
    #[test]
    fn sweep_requires_a_stale_limit_and_a_stale_idle_session() {
        let mut input = base_input();
        let mut idle = session("idle", TaskState::Idle);
        let cutoff = input.now_secs - input.stale_after_secs;
        idle.unresolved_limit_at_secs = Some(cutoff);
        idle.state_since_secs = cutoff + 1;
        // The login can renew its lease without the client answering.
        idle.updated_at_secs = input.now_secs;
        input.sessions.push(idle);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].state_since_secs = cutoff;
        input.sessions[0].unresolved_limit_at_secs = Some(cutoff + 1);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].unresolved_limit_at_secs = Some(cutoff);
        let report = evaluate_session_sweep(&input);
        let [item] = report.findings.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(item.kind, SweepKind::StalledLimit);
        assert_eq!(item.severity, SweepSeverity::High);
        assert_eq!(
            item.reasons,
            [SweepReason::UnresolvedLimit {
                age_secs: input.stale_after_secs
            }]
        );
        assert_eq!(report.summary.active_healthy, 0);
        input.sessions[0].has_open_notification = Some(true);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].has_open_notification = Some(false);
        input.sessions[0].state = TaskState::Working;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].state = TaskState::Idle;
        input.sessions[0].is_shepherd_session = true;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
    }

    // [shepherd.disk] An existing notification usually postpones a reminder.
    // A handoff that ran out of time needs attention on the very next sweep.
    #[test]
    fn needs_you_does_not_hide_a_timed_out_handoff() {
        let mut input = base_input();
        let mut waiting = session("handoff", TaskState::Waiting);
        waiting.state_since_secs = input.now_secs;
        waiting.has_open_notification = Some(true);
        input.sessions.push(waiting);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].handoff_unconfirmed = true;
        for notification in [Some(true), Some(false), None] {
            input.sessions[0].has_open_notification = notification;
            let report = evaluate_session_sweep(&input);
            assert_eq!(report.summary.active_healthy, 0);
            assert_eq!(report.findings.len(), 1);
            assert_eq!(report.findings[0].kind, SweepKind::StalledHandoff);
            assert_eq!(report.findings[0].severity, SweepSeverity::High);
            assert_eq!(
                report.findings[0].reasons,
                [SweepReason::HandoffUnconfirmed]
            );
        }
        input.sessions[0].is_shepherd_session = true;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].is_shepherd_session = false;
        input.sessions[0].state = TaskState::Working;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
    }

    // [shepherd.disk]
    #[test]
    fn a_long_turn_with_new_updates_has_not_stalled() {
        let mut input = base_input();
        let mut worker = session("working", TaskState::Working);
        worker.state_since_secs = 80_000;
        input.sessions.push(worker);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].updated_at_secs = 90_000;
        let report = evaluate_session_sweep(&input);
        assert_eq!(
            report.findings[0].reasons,
            [SweepReason::WorkingWithoutUpdate { age_secs: 10_000 }]
        );
    }

    // [shepherd.disk]
    #[test]
    fn a_resumed_session_keeps_its_predecessors_review_and_landing() {
        let mut input = base_input();
        let mut next = session("new", TaskState::Working);
        next.resumed_from = Some("old".into());
        input.sessions = vec![session("old", TaskState::Failed), next];
        input.revivals.push(RevivalFact {
            event_key: "review".into(),
            head_sha: "a".repeat(40),
            repo: "example/repo".into(),
            pr: 7,
            action: TrackedPrAction::Conflict,
            origin_session: Some("vapor-old".into()),
            created_at_secs: 95_000,
        });
        input.landings.push(LandingFact {
            id: "land".into(),
            repo: "example/repo".into(),
            pr: 7,
            phase: "checking".into(),
            merge_requested: false,
            required_ready: false,
            delayed_receipts: Vec::new(),
            head_sha: None,
            sessions: vec!["old".into()],
            updated_at_secs: 96_000,
            detail: String::new(),
            next_poll_secs: Some(100_020),
            cancel_requested: false,
        });
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.landings[0].phase = "failed".into();
        input.sessions[1].state = TaskState::Idle;
        input.sessions[1].state_since_secs = 90_000;
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
        assert_eq!(report.findings[0].session_id.as_deref(), Some("new"));
        input.sessions.pop();
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].reasons.len(), 3);
    }

    // [shepherd.disk]
    #[test]
    fn sweep_cannot_infer_instructions_from_checkout_or_session_names() {
        let mut input = base_input();
        let mut lost = session("quoted-name", TaskState::Failed);
        lost.ended_reason = Some(SessionEndKind::Lost);
        lost.canonical_worktree = None;
        input.sessions.push(lost);
        input.worktrees.push(dirty_wt("/project/quoted-name"));
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 2);
        for item in report.findings {
            assert!(!item.next_step.contains("quoted-name"));
            assert!(!item.next_step.contains("sessions resume"));
        }
    }

    // [shepherd.disk]
    #[test]
    fn an_idle_watcher_gets_a_landing_action_even_when_the_last_poll_is_fresh() {
        let mut input = base_input();
        let mut idle = session("watcher", TaskState::Idle);
        idle.state_since_secs = input.now_secs - input.stale_after_secs;
        input.sessions.push(idle);
        input.landings.push(LandingFact {
            id: "watch".into(),
            repo: "example/repo".into(),
            pr: 7,
            phase: "failed".into(),
            merge_requested: true,
            required_ready: false,
            delayed_receipts: Vec::new(),
            head_sha: Some("a".repeat(40)),
            sessions: vec!["vapor-watcher".into()],
            updated_at_secs: input.now_secs,
            detail: String::new(),
            next_poll_secs: Some(100_020),
            cancel_requested: false,
        });
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        let finding = &report.findings[0];
        assert_eq!(finding.kind, SweepKind::StalledLanding);
        assert_eq!(finding.severity, SweepSeverity::High);
        assert_eq!(finding.session_id.as_deref(), Some("watcher"));
        assert!(finding.next_step.contains("vapor land --list"));
        input.landings[0].detail = RERUN_PENDING.into();
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.landings[0].detail = RERUN_PASSED.into();
        let report = evaluate_session_sweep(&input);
        assert!(report.findings[0].next_step.contains("passed"));
        input.landings[0].detail = RERUN_CONFLICT.into();
        let report = evaluate_session_sweep(&input);
        assert!(report.findings[0].next_step.contains("conflict"));
        input.sessions[0].state = TaskState::Working;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].state = TaskState::Idle;
        input.landings[0].detail.clear();
        input.landings[0].phase = "checking".into();
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.landings[0].merge_requested = false;
        input.landings[0].detail = "checks passed".into();
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
        assert!(report.findings[0].next_step.contains("permission"));
        input.landings[0].detail = DRAFT.into();
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.landings[0].required_ready = true;
        let report = evaluate_session_sweep(&input);
        assert!(report.findings[0].next_step.contains("draft"));
        let mut mixed = input.clone();
        let mut done = mixed.landings[0].clone();
        done.phase = "merged".into();
        done.id = "another".into();
        done.pr += 1;
        done.next_poll_secs = None;
        done.delayed_receipts = vec![("watcher".into(), "vapor-watcher".into())];
        mixed.landings.push(done);
        let report = evaluate_session_sweep(&mixed);
        let step = &report.findings[0].next_step;
        assert!(
            step.contains("open pull requests") && step.contains("merge notices"),
            "{step}"
        );
        input.sessions[0].state_since_secs += 1;
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.sessions[0].state_since_secs -= 1;
        for reason in [ReviewBlock::ChangesRequested, ReviewBlock::Required] {
            input.landings[0].detail = reason.detail().into();
            assert!(
                evaluate_session_sweep(&input).findings[0]
                    .next_step
                    .contains("review")
            );
        }
        input.landings[0].detail = "held by the hold label".into();
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.landings[0].merge_requested = true;
        input.landings[0].detail = MERGE_MISSING.into();
        assert!(
            evaluate_session_sweep(&input).findings[0]
                .next_step
                .contains("withdrawal")
        );
        input.landings[0].detail = WORKFLOW_ACTION.into();
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
        assert!(report.findings[0].next_step.contains("workflow"));
        for phase in ["checking", "failed"] {
            input.landings[0].phase = phase.into();
            input.landings[0].detail = format!("{CHECK_ACTION}DCO");
            let report = evaluate_session_sweep(&input);
            assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
            let next = &report.findings[0].next_step;
            assert!(next.starts_with("A check asks for action. "), "{next}");
        }
        input.landings[0].phase = "checking".into();
        input.landings[0].detail.clear();
        input.landings[0].next_poll_secs = Some(input.now_secs - input.stale_after_secs);
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
        input.exclude_session = Some("watcher".into());
        assert!(evaluate_session_sweep(&input).findings.is_empty());
    }

    #[test]
    fn stalled_waiting_without_needs_you_notification_is_high_severity() {
        let mut input = base_input();
        let mut s = session("stuck", TaskState::Waiting);
        s.state_since_secs = 90_000;
        s.has_open_notification = Some(false);
        s.canonical_worktree = None;
        input.sessions.push(s);

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::StalledWaiting);
        assert_eq!(report.findings[0].severity, SweepSeverity::High);
        assert!(
            report.findings[0]
                .reasons
                .contains(&SweepReason::MissingNeedsNotification)
        );
    }

    #[test]
    fn orphaned_mission_worktree_and_mission_worker_without_log_are_detected() {
        let mut input = base_input();
        let mut worker = session("m-abc-w1", TaskState::Exited);
        worker.ended_reason = Some(SessionEndKind::Exited);
        worker.exit_code = Some(0);
        worker.mission_id = Some("m-abc".into());
        worker.mission_role = Some(MissionSessionRole::Worker);
        worker.mission_worker_reported = false;
        worker.canonical_worktree = None;

        let mut orphan_wt = dirty_wt("/state/worktrees/m-dead/repo-dead-w2");
        orphan_wt.vapor_mission_id = Some("m-dead".into());
        orphan_wt.vapor_worker_name = Some("w2".into());
        orphan_wt.mission_status = Some("archived".into());

        input.sessions.push(worker);
        input.worktrees.push(orphan_wt);

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 2);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == SweepKind::MissionWorkerOrphan)
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == SweepKind::OrphanedWorktree)
        );
    }

    #[test]
    fn shepherd_pr_checks_every_authored_head_and_preserves_holds_and_live_owners() {
        use vapor_proto::shepherd_sweep::PrOwner;
        let mut input = base_input();
        input.now_secs = 1_000_000;
        let threshold = input.now_secs - crate::shepherd::DEFAULT_STALE_AFTER_SECS;
        let mut items = (1..=9)
            .map(|pr| AuthoredPr {
                repo: "org/project".into(),
                pr,
                head_sha: "a".repeat(40),
                draft: pr == 9,
                auto_merge: pr == 8,
                held: pr == 1,
                archived: pr == 2,
                updated_at_secs: if pr == 3 {
                    threshold + 1
                } else {
                    threshold - pr
                },
            })
            .collect::<Vec<_>>();
        items[6].updated_at_secs = threshold;
        input.github = Some(items);
        input.work_prs.insert(("org/project".into(), 4));
        let mut next = session("current", TaskState::Working);
        next.resumed_from = Some("previous".into());
        let mut paused = session("worker", TaskState::Exited);
        paused.mission_id = Some("mission".into());
        paused.mission_status = Some("paused".into());
        input.sessions = vec![
            session("previous", TaskState::Exited),
            next,
            paused,
            session("ended", TaskState::Exited),
        ];
        input.exclude_session = Some("current".into());
        for (pr, owner) in [
            (1, "ended"),
            (3, "ended"),
            (4, "ended"),
            (5, "vapor-previous"),
            (6, "worker"),
            (7, "ended"),
            (8, "ended"),
        ] {
            input.prs.push(PrFact {
                id: format!("pr-{pr}"),
                repo: "Org/Project".into(),
                pr,
                state: "open".into(),
                is_draft: true,
                conflicting: false,
                checks_failed: false,
                head_sha: if pr == 8 { "b" } else { "a" }.repeat(40),
                origin_session: Some(owner.into()),
                last_action: TrackedPrAction::Stale,
                updated_at_secs: input.now_secs,
            });
        }
        let report = evaluate_session_sweep(&input);
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.kind != SweepKind::OrphanedPr)
        );
        let github = report.github.as_ref().unwrap();
        assert_eq!(
            (
                github.open,
                github.held,
                github.archived,
                github.linked,
                github.recent
            ),
            (9, 1, 1, 3, 1)
        );
        assert_eq!(
            github
                .review
                .iter()
                .map(|item| (item.pr, item.owner))
                .collect::<Vec<_>>(),
            [
                (7, PrOwner::SessionEnded),
                (8, PrOwner::Unknown),
                (9, PrOwner::Unknown)
            ]
        );
        assert!(github.review[2].draft);
        assert!(github.review[1].auto_merge);
        input.github.as_mut().unwrap().reverse();
        input.prs.reverse();
        assert_eq!(evaluate_session_sweep(&input), report);
        // A fresh failure against this exact commit is independent of age.
        let fresh = input.prs.iter_mut().find(|pr| pr.pr == 3).unwrap();
        fresh.checks_failed = true;
        fresh.last_action = TrackedPrAction::ChecksFailed;
        fresh.origin_session = None;
        let report = evaluate_session_sweep(&input);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.id == "pr:pr-3" && f.severity == SweepSeverity::High)
        );
        input.prs.iter_mut().find(|pr| pr.pr == 3).unwrap().head_sha = "b".repeat(40);
        assert!(
            !evaluate_session_sweep(&input)
                .findings
                .iter()
                .any(|f| f.id == "pr:pr-3")
        );
    }

    #[test]
    fn shepherd_pr_groups_reminders_and_skips_finished_work() {
        let mut input = base_input();
        input.prs.push(PrFact {
            id: "tracked".into(),
            repo: "org/project".into(),
            pr: 7,
            state: "open".into(),
            is_draft: false,
            conflicting: false,
            checks_failed: true,
            head_sha: "abc1234".into(),
            origin_session: None,
            last_action: TrackedPrAction::ChecksFailed,
            updated_at_secs: 95_000,
        });
        for n in 1..=3 {
            input.revivals.push(RevivalFact {
                event_key: format!("event-{n}"),
                head_sha: "abc1234".into(),
                repo: "Org/Project".into(),
                pr: 7,
                action: TrackedPrAction::ChecksFailed,
                origin_session: None,
                created_at_secs: 90_000 + n,
            });
        }
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        input.revivals.reverse();
        assert_eq!(evaluate_session_sweep(&input), report);
        // The same PR can have two saved URLs, with and without :443.
        let mut alias = input.prs[0].clone();
        alias.id = "alias".into();
        alias.updated_at_secs -= 1;
        input.prs.push(alias);
        assert_eq!(evaluate_session_sweep(&input).findings, report.findings);
        input.prs.reverse();
        assert_eq!(evaluate_session_sweep(&input).findings, report.findings);
        input.prs.remove(0);
        // A poll timestamp and a draft alone say nothing about activity on the forge.
        input.prs[0].checks_failed = false;
        input.prs[0].last_action = TrackedPrAction::None;
        input.prs[0].is_draft = true;
        let pending = std::mem::take(&mut input.revivals);
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.revivals = pending;
        input.revivals[0].action = TrackedPrAction::ReviewRequested;
        assert_eq!(
            evaluate_session_sweep(&input).findings[0].id,
            "revival:event-3"
        );
        input.github = Some(vec![AuthoredPr {
            repo: "org/project".into(),
            pr: 7,
            head_sha: "abc1234".into(),
            draft: true,
            auto_merge: false,
            held: false,
            archived: false,
            updated_at_secs: input.now_secs,
        }]);
        assert_eq!(evaluate_session_sweep(&input).findings.len(), 1);
        // Once the PR ages into the queue, keep the reason with its one
        // entry. An older head cannot supply a reason for its replacement.
        input.now_secs += crate::shepherd::DEFAULT_STALE_AFTER_SECS;
        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty());
        assert_eq!(
            report.github.unwrap().review[0].last_signal,
            Some(TrackedPrAction::ReviewRequested)
        );
        input.github.as_mut().unwrap()[0].head_sha = "bbbbbbb".into();
        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty());
        assert!(report.github.unwrap().review[0].last_signal.is_none());
        input.github = None;
        for state in ["merged", "closed"] {
            input.prs[0].state = state.into();
            assert!(evaluate_session_sweep(&input).findings.is_empty());
        }
        input.prs.clear();
        assert_eq!(evaluate_session_sweep(&input).findings.len(), 1);
        input.revivals[0].action = TrackedPrAction::MergedFollowup;
        assert_eq!(evaluate_session_sweep(&input).findings.len(), 2);
    }

    #[test]
    fn shepherd_pr_recognizes_a_live_landing_listener_without_a_tracking_owner() {
        let mut input = base_input();
        input.sessions.push(session("current", TaskState::Working));
        input.revivals.push(RevivalFact {
            event_key: "event".into(),
            head_sha: "abc1234".into(),
            repo: "org/project".into(),
            pr: 7,
            action: TrackedPrAction::ChecksFailed,
            origin_session: None,
            created_at_secs: 90_000,
        });
        input.landings.push(LandingFact {
            id: "watch".into(),
            repo: "Org/Project".into(),
            pr: 7,
            phase: "checking".into(),
            merge_requested: false,
            required_ready: false,
            delayed_receipts: vec![],
            head_sha: Some("abc1234".into()),
            sessions: vec!["vapor-current".into()],
            updated_at_secs: input.now_secs,
            detail: String::new(),
            next_poll_secs: Some(input.now_secs + 60),
            cancel_requested: false,
        });
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.revivals[0].origin_session = Some("replaced".into());
        assert!(evaluate_session_sweep(&input).findings.is_empty());
        input.landings[0].sessions.clear();
        input.landings[0].detail = "held by the hold label".into();
        assert!(evaluate_session_sweep(&input).findings.is_empty());
    }

    #[test]
    fn orphaned_pr_revival_and_stalled_landing_surface_without_live_owner() {
        let mut input = base_input();
        input.prs.push(PrFact {
            id: "pr-9".into(),
            repo: "vaportown/vapor".into(),
            pr: 99,
            state: "open".into(),
            is_draft: false,
            conflicting: true,
            checks_failed: false,
            head_sha: "bbb222".into(),
            origin_session: Some("dead-session".into()),
            last_action: TrackedPrAction::Conflict,
            updated_at_secs: 90_000,
        });
        input.revivals.push(RevivalFact {
            event_key: "shepherd/pr-10/checks".into(),
            head_sha: "abc1234".into(),
            repo: "vaportown/vapor".into(),
            pr: 100,
            action: TrackedPrAction::ChecksFailed,
            origin_session: None,
            created_at_secs: 95_000,
        });
        input.landings.push(LandingFact {
            id: "land-1".into(),
            repo: "vaportown/vapor".into(),
            pr: 101,
            phase: "checks_failed".into(),
            merge_requested: true,
            required_ready: false,
            delayed_receipts: Vec::new(),
            head_sha: Some("ccc333".into()),
            sessions: vec!["dead-session".into()],
            updated_at_secs: 96_000,
            detail: String::new(),
            next_poll_secs: None,
            cancel_requested: false,
        });

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 3);
        assert_eq!(report.summary.high, 3);
    }

    #[test]
    fn exclude_session_never_flags_caller_and_still_counts_its_checkout_active() {
        let mut input = base_input();
        input.exclude_session = Some("vapor-self".into());
        let caller = session("self", TaskState::Working);
        let mut old = session("old", TaskState::Exited);
        old.ended_reason = Some(SessionEndKind::ClosedInRex);
        old.updated_at_secs = 90_000;
        input.sessions = vec![caller, old];
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{:?}", report.findings);
    }

    // [shepherd.disk]
    #[test]
    fn a_mission_copy_and_its_checkout_remain_one_finding_in_either_order() {
        let mut input = base_input();
        let mut mission = dirty_wt("/one");
        mission.vapor_mission_id = Some("m-one".into());
        input.worktrees = vec![dirty_wt("/two"), mission, dirty_wt("/one")];
        let report = evaluate_session_sweep(&input);
        input.worktrees.reverse();
        assert_eq!(evaluate_session_sweep(&input), report);
        assert_eq!(report.findings.len(), 2);
        assert_eq!(report.findings[0].mission_id.as_deref(), Some("m-one"));
    }

    // [shepherd.disk]
    #[test]
    fn two_worktrees_distinguished_by_spaces_keep_their_paths_and_ids() {
        let mut input = base_input();
        for folder in ["/two words", "/two  words", "/two words "] {
            input.worktrees.push(dirty_wt(folder));
        }
        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 3);
        for tree in &input.worktrees {
            let root = &tree.evidence.root;
            let id = format!("worktree:{root}");
            let item = report.findings.iter().find(|item| item.id == id).unwrap();
            assert_eq!(item.folder.as_ref(), Some(root));
            assert_eq!(&item.git.as_ref().unwrap().root, root);
        }
    }

    #[test]
    fn control_chars_and_secrets_are_scrubbed_from_output() {
        let mut input = base_input();
        let mut s = session("s1", TaskState::Failed);
        s.title = "Fix \x1b[31m\u{202e}sk-ant-api03-1234567890abcdef1234567890abcdef\nboom\u{2028}\u{2029}".into();
        s.canonical_worktree = None;
        input.sessions.push(s);

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        let title = report.findings[0].title.as_deref().unwrap();
        assert!(!title.contains('\x1b'));
        assert!(!title.contains('\u{202e}'));
        assert!(!title.contains("sk-ant-api03"));
        assert!(!title.contains(['\u{2028}', '\u{2029}']));
    }

    #[test]
    fn idle_live_session_with_dirty_unmerged_work_is_flagged_only_when_sole_owner() {
        let mut input = base_input();
        let mut idle = session("idle-1", TaskState::Idle);
        idle.updated_at_secs = 90_000;
        idle.state_since_secs = 90_000;
        input.sessions.push(idle);
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::IdleWithUnmergedWork);
        assert_eq!(report.findings[0].severity, SweepSeverity::High);
        assert_eq!(report.findings[0].session_id.as_deref(), Some("idle-1"));

        // Adding another active session in the same checkout prevents false blame.
        input.sessions.push(session("worker-2", TaskState::Working));
        let shared = evaluate_session_sweep(&input);
        assert!(shared.findings.is_empty(), "{shared:?}");
    }

    #[test]
    fn shepherd_session_in_repo_does_not_mask_closed_session_or_steal_owner() {
        let mut input = base_input();
        let mut closed = session("closed-dev", TaskState::Exited);
        closed.ended_reason = Some(SessionEndKind::ClosedInRex);
        closed.updated_at_secs = 95_000;
        closed.pid_alive = Some(false);
        closed.pane_in_rex = Some(false);

        let mut shepherd = session("m-shep-w1", TaskState::Working);
        shepherd.mission_id = Some("m-shep".into());
        shepherd.mission_role = Some(MissionSessionRole::Worker);
        shepherd.is_shepherd_session = true;
        shepherd.updated_at_secs = 99_990;
        input.exclude_session = Some("m-shep-w1".into());

        input.sessions.push(closed);
        input.sessions.push(shepherd);
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1, "{report:?}");
        assert_eq!(report.findings[0].session_id.as_deref(), Some("closed-dev"));
        assert_eq!(report.findings[0].kind, SweepKind::ClosedInRexWithWork);
    }

    #[test]
    fn landing_phases_abandoned_advisory_and_person_owned_do_not_false_positive() {
        let mut input = base_input();

        // 1. Abandoned landing attached to an old ended session must not revive or flag it.
        let mut old = session("old-sess", TaskState::Exited);
        old.updated_at_secs = 10_000;
        old.canonical_worktree = None;
        input.sessions.push(old);
        input.landings.push(LandingFact {
            id: "land-abandoned".into(),
            repo: "vaportown/vapor".into(),
            pr: 101,
            phase: vapor_proto::LandingPhase::Abandoned.as_str().into(),
            merge_requested: false,
            required_ready: false,
            delayed_receipts: Vec::new(),
            head_sha: Some("sha101".into()),
            sessions: vec!["old-sess".into()],
            updated_at_secs: 10_000,
            detail: String::new(),
            next_poll_secs: None,
            cancel_requested: false,
        });

        // 2. Advisory landing (already merged while non-required checks run) clears its branch
        //    and is not flagged as stalled.
        let mut adv_sess = session("adv-sess", TaskState::Exited);
        adv_sess.ended_reason = Some(SessionEndKind::ClosedInRex);
        adv_sess.canonical_worktree = Some("/wt-adv".into());
        input.sessions.push(adv_sess);
        input.worktrees.push(WorktreeFact {
            evidence: WorktreeEvidence {
                root: "/wt-adv".into(),
                branch: Some("feat/adv".into()),
                base_ref: Some("origin/main".into()),
                ahead_of_base: 1,
                ..WorktreeEvidence::default()
            },
            head_sha: Some("sha102".into()),
            ..WorktreeFact::default()
        });
        input.landings.push(LandingFact {
            id: "land-advisory".into(),
            repo: "vaportown/vapor".into(),
            pr: 102,
            phase: vapor_proto::LandingPhase::Advisory.as_str().into(),
            merge_requested: true,
            required_ready: false,
            delayed_receipts: Vec::new(),
            head_sha: Some("sha102".into()),
            sessions: vec!["adv-sess".into()],
            updated_at_secs: 99_800,
            detail: String::new(),
            next_poll_secs: Some(100_020),
            cancel_requested: false,
        });

        // 3. Healthy person-owned checking and merging landings (no session listeners) stay clear.
        for (id, pr, phase) in [
            (
                "land-person-check",
                103,
                vapor_proto::LandingPhase::Checking,
            ),
            ("land-person-merge", 104, vapor_proto::LandingPhase::Merging),
        ] {
            input.landings.push(LandingFact {
                id: id.into(),
                repo: "vaportown/vapor".into(),
                pr,
                phase: phase.as_str().into(),
                merge_requested: true,
                required_ready: false,
                delayed_receipts: Vec::new(),
                head_sha: Some(format!("sha{pr}")),
                sessions: Vec::new(),
                updated_at_secs: 99_900,
                detail: String::new(),
                next_poll_secs: Some(100_020),
                cancel_requested: false,
            });
        }

        // 4. Failed landing IS flagged as High StalledLanding.
        input.landings.push(LandingFact {
            id: "land-failed".into(),
            repo: "vaportown/vapor".into(),
            pr: 105,
            phase: vapor_proto::LandingPhase::Failed.as_str().into(),
            merge_requested: true,
            required_ready: false,
            delayed_receipts: Vec::new(),
            head_sha: Some("sha105".into()),
            sessions: Vec::new(),
            updated_at_secs: 99_700,
            detail: String::new(),
            next_poll_secs: Some(100_020),
            cancel_requested: false,
        });

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1, "{report:?}");
        assert_eq!(report.findings[0].id, "landing:land-failed");
        assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
        assert_eq!(report.findings[0].severity, SweepSeverity::High);
    }

    #[test]
    fn out_of_scope_live_coowner_and_successor_prevent_dir_false_positives() {
        let mut input = base_input();

        // Active session in /repo/packages/web shares git root /repo with closed session in /repo/packages/api.
        let mut active = session("active-web", TaskState::Working);
        active.folder = "/repo/packages/web".into();
        active.canonical_worktree = Some("/repo".into());
        active.in_scope = false;

        let mut closed_api = session("closed-api", TaskState::Exited);
        closed_api.ended_reason = Some(SessionEndKind::ClosedInRex);
        closed_api.folder = "/repo/packages/api".into();
        closed_api.canonical_worktree = Some("/repo".into());
        closed_api.in_scope = true;

        // Ended session in /repo/packages/api resumed in /repo (out of --dir scope).
        let mut ended_sub = session("ended-sub", TaskState::Failed);
        ended_sub.folder = "/repo/packages/api".into();
        ended_sub.canonical_worktree = None;
        ended_sub.native_conversation = Some("conv-moved".into());
        ended_sub.in_scope = true;

        let mut live_root = session("live-root", TaskState::Launching);
        live_root.folder = "/repo".into();
        live_root.canonical_worktree = None;
        live_root.native_conversation = None;
        live_root.earlier_conversations = vec!["conv-moved".into()];
        live_root.in_scope = false;

        input
            .sessions
            .extend([active, closed_api, ended_sub, live_root]);
        input.worktrees.push(dirty_wt("/repo"));

        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{report:?}");
    }

    #[test]
    fn transitive_three_hop_resumed_from_chain_suppresses_all_predecessors_even_with_late_reap() {
        let mut input = base_input();

        // s1 <- s2 <- s3 where s3 is live healthy, s2 crashed earlier, and s1 had a newer reap timestamp.
        let mut s1 = session("s1", TaskState::Failed);
        s1.canonical_worktree = None;
        s1.native_conversation = Some("conv-a".into());
        s1.updated_at_secs = 95_000;

        let mut s2 = session("s2", TaskState::Failed);
        s2.canonical_worktree = None;
        s2.native_conversation = Some("conv-b".into());
        s2.resumed_from = Some("s1".into());
        s2.updated_at_secs = 94_000;

        let mut s3 = session("s3", TaskState::Working);
        s3.canonical_worktree = None;
        s3.native_conversation = Some("conv-c".into());
        s3.resumed_from = Some("s2".into());
        s3.updated_at_secs = 99_900;

        input.sessions.extend([s1, s2, s3]);
        let report = evaluate_session_sweep(&input);
        assert!(report.findings.is_empty(), "{report:?}");
        assert_eq!(report.summary.superseded_skipped, 2);
    }

    #[test]
    fn lost_session_with_rex_recovery_flag_still_includes_reason() {
        let mut input = base_input();
        let mut lost = session("lost-rec", TaskState::Failed);
        lost.canonical_worktree = None;
        lost.ended_reason = Some(SessionEndKind::Lost);
        lost.lost_without_recovery = false;
        lost.recovery_exhausted = false;
        lost.cut_off = false;
        input.sessions.push(lost);

        let report = evaluate_session_sweep(&input);
        assert_eq!(report.findings.len(), 1, "{report:?}");
        assert!(!report.findings[0].reasons.is_empty(), "{report:?}");
    }

    proptest! {
        #[test]
        fn sweep_is_order_independent_and_respects_core_invariants(
            rex_connected in any::<bool>(),
            dirty in 0usize..5,
            unmerged in 0usize..5,
            merged_by_record in any::<bool>(),
            has_active_in_repo in any::<bool>(),
            closed_count in 1usize..6,
        ) {
            let mut input = base_input();
            input.rex_status = if rex_connected {
                SweepRexStatus::Connected { panes: 1 }
            } else {
                SweepRexStatus::Disconnected
            };
            input.exclude_session = Some("self-caller".into());

            if has_active_in_repo {
                input.sessions.push(session("live-owner", TaskState::Working));
            }
            for i in 0..closed_count {
                let mut s = session(&format!("closed-{i}"), TaskState::Exited);
                s.ended_reason = Some(SessionEndKind::ClosedInRex);
                s.updated_at_secs = 90_000 + i as u64;
                s.pane_in_rex = if rex_connected { Some(false) } else { None };
                input.sessions.push(s);
            }
            let mut caller = session("self-caller", TaskState::Failed);
            caller.canonical_worktree = None;
            input.sessions.push(caller);

            input.worktrees.push(WorktreeFact {
                evidence: WorktreeEvidence {
                    root: "/repo".into(),
                    branch: Some("feat/pbt".into()),
                    base_ref: Some("origin/main".into()),
                    dirty_tracked: dirty,
                    ahead_of_base: unmerged,
                    merged_by_record,
                    ..WorktreeEvidence::default()
                },
                ..WorktreeFact::default()
            });

            let forward = evaluate_session_sweep(&input);
            let mut reversed_input = input.clone();
            reversed_input.sessions.reverse();
            let backward = evaluate_session_sweep(&reversed_input);

            // Determinism across input orderings.
            prop_assert_eq!(&forward, &backward);
            // Caller is never reported.
            prop_assert!(forward.findings.iter().all(|f| f.session_id.as_deref() != Some("self-caller")));
            // Disconnected Rex never emits OrphanedRexPane.
            if !rex_connected {
                prop_assert!(forward.findings.iter().all(|f| f.kind != SweepKind::OrphanedRexPane));
            }
            // Shared checkout never blames multiple closed sessions, and blames zero when active.
            let git_attributed = forward.findings.iter().filter(|f| f.git.is_some()).count();
            if has_active_in_repo {
                prop_assert_eq!(git_attributed, 0);
            } else {
                prop_assert!(git_attributed <= 1);
            }
            // Clean merged checkout never flags unmerged commits.
            if dirty == 0 && merged_by_record {
                prop_assert!(forward.findings.is_empty());
            }
        }
    }
}
