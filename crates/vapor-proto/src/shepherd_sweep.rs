// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Wire types for `vapor shepherd sweep`: a read-only audit of sessions, Rex panes,
//! Git worktrees, pull requests, and landings to surface orphaned or unfinished work.

use serde::{Deserialize, Serialize};

use crate::{ProviderKind, TrackedPrAction};

/// Local daemon route for the read-only session sweep.
pub const SWEEP_ROUTE: &str = "/v1/shepherd/sweep";

/// Older CLIs reject unknown finding types. A query keeps the request
/// body readable by older daemons, which ignore the query.
pub const HANDOFF_QUERY: &str = "handoffs=1";

/// Default lookback window for ended sessions (7 days).
pub const DEFAULT_SWEEP_SINCE_SECS: u64 = 7 * 24 * 60 * 60;

/// Default stall threshold for waiting or launching sessions (30 minutes).
pub const DEFAULT_SWEEP_STALE_SECS: u64 = 30 * 60;

/// Parameters for a read-only session sweep request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionSweepRequest {
    /// Inspect ended sessions updated within this window in seconds. Zero checks all retained rows.
    pub since_secs: u64,
    /// Stall threshold in seconds for waiting, launching, or stuck sessions.
    pub stale_after_secs: u64,
    /// Optional canonical folder prefix to narrow the sweep to one project or checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Session or task ID to exclude (typically the caller so Shepherd never flags itself).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_session: Option<String>,
    /// Whether to include mission workers and Vapor-managed mission worktrees.
    pub include_missions: bool,
    /// Also read the signed-in GitHub.com user's open pull requests.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub github: bool,
}

impl Default for SessionSweepRequest {
    fn default() -> Self {
        Self {
            since_secs: DEFAULT_SWEEP_SINCE_SECS,
            stale_after_secs: DEFAULT_SWEEP_STALE_SECS,
            folder: None,
            exclude_session: None,
            include_missions: true,
            github: false,
        }
    }
}

/// Whether live Rex pane state could be verified during the sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepRexStatus {
    Connected { panes: usize },
    Disconnected,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SweepRexState {
    Connected,
    Disconnected,
    Unknown,
}

#[derive(Serialize, Deserialize)]
struct WireRexStatus {
    state: SweepRexState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    panes: Option<usize>,
}

impl Serialize for SweepRexStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match *self {
            Self::Connected { panes } => WireRexStatus {
                state: SweepRexState::Connected,
                panes: Some(panes),
            },
            Self::Disconnected => WireRexStatus {
                state: SweepRexState::Disconnected,
                panes: None,
            },
            Self::Unknown => WireRexStatus {
                state: SweepRexState::Unknown,
                panes: None,
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SweepRexStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireRexStatus::deserialize(deserializer)?;
        Ok(match wire.state {
            SweepRexState::Connected => Self::Connected {
                panes: wire
                    .panes
                    .ok_or_else(|| serde::de::Error::missing_field("panes"))?,
            },
            SweepRexState::Disconnected => Self::Disconnected,
            SweepRexState::Unknown => Self::Unknown,
        })
    }
}

/// Relative urgency of a sweep finding. Higher variants sort first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepSeverity {
    Low,
    Medium,
    High,
}

impl SweepSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

/// Classification of a session, worktree, pull request, landing, or work request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepKind {
    OrphanedLiveProcess,
    OrphanedRexPane,
    StuckLaunching,
    ClosedInRexWithWork,
    InterruptedOrLost,
    IdleWithUnmergedWork,
    StalledWaiting,
    StalledWorking,
    StalledLimit,
    StalledHandoff,
    OrphanedWorktree,
    OrphanedPr,
    StalledLanding,
    UnfinishedWork,
    BlockedWork,
    StalledUpgrade,
    ExpiredUpgrade,
    MissionWorkerOrphan,
}

impl SweepKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrphanedLiveProcess => "orphaned_live_process",
            Self::OrphanedRexPane => "orphaned_rex_pane",
            Self::StuckLaunching => "stuck_launching",
            Self::ClosedInRexWithWork => "closed_in_rex_with_work",
            Self::InterruptedOrLost => "interrupted_or_lost",
            Self::IdleWithUnmergedWork => "idle_with_unmerged_work",
            Self::StalledWaiting => "stalled_waiting",
            Self::StalledWorking => "stalled_working",
            Self::StalledLimit => "stalled_limit",
            Self::StalledHandoff => "stalled_handoff",
            Self::OrphanedWorktree => "orphaned_worktree",
            Self::OrphanedPr => "orphaned_pr",
            Self::StalledLanding => "stalled_landing",
            Self::UnfinishedWork => "unfinished_work",
            Self::BlockedWork => "blocked_work",
            Self::StalledUpgrade => "stalled_upgrade",
            Self::ExpiredUpgrade => "expired_upgrade",
            Self::MissionWorkerOrphan => "mission_worker_orphan",
        }
    }
}

/// Concrete observable signal supporting a [`SweepFinding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepReason {
    ProcessDead {
        pid: u32,
    },
    PidReused {
        pid: u32,
    },
    PaneMissingFromRex {
        block: String,
    },
    StuckInLaunching {
        age_secs: u64,
    },
    PaneClosedInRex,
    GroupClosedInRex,
    CutOffMidTurn,
    SessionFailed {
        exit_code: Option<i32>,
    },
    LostWithoutRecovery,
    RecoveryExhausted,
    UncommittedChanges {
        count: usize,
    },
    UntrackedFiles {
        count: usize,
    },
    UnpushedCommits {
        count: usize,
    },
    UnmergedCommits {
        branch: String,
        base: String,
        count: usize,
    },
    DetachedHeadUnmerged {
        base: String,
        count: usize,
    },
    KeptIgnoredFiles {
        sample: String,
    },
    BrokenWorktree {
        detail: String,
    },
    FolderMissing,
    OpenPr {
        repo: String,
        pr: u64,
        draft: bool,
        conflicting: bool,
        checks_failed: bool,
    },
    UnackedRevival {
        repo: String,
        pr: u64,
        action: TrackedPrAction,
    },
    StalledLanding {
        repo: String,
        pr: u64,
        phase: String,
    },
    MissingNeedsNotification,
    WaitingTooLong {
        age_secs: u64,
    },
    WorkingWithoutUpdate {
        age_secs: u64,
    },
    UnresolvedLimit {
        age_secs: u64,
    },
    HandoffUnconfirmed,
    // [work.request] Leave the request text and its owner out of the report.
    Work {
        work: u64,
        age_secs: u64,
    },
    Upgrade {
        work: u64,
        age_secs: u64,
    },
    MissionWorkerNoReport,
    MissionNotActive {
        status: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SweepReasonCode {
    ProcessDead,
    PidReused,
    PaneMissingFromRex,
    StuckInLaunching,
    PaneClosedInRex,
    GroupClosedInRex,
    CutOffMidTurn,
    SessionFailed,
    LostWithoutRecovery,
    RecoveryExhausted,
    UncommittedChanges,
    UntrackedFiles,
    UnpushedCommits,
    UnmergedCommits,
    DetachedHeadUnmerged,
    KeptIgnoredFiles,
    BrokenWorktree,
    FolderMissing,
    OpenPr,
    UnackedRevival,
    StalledLanding,
    MissingNeedsNotification,
    WaitingTooLong,
    WorkingWithoutUpdate,
    UnresolvedLimit,
    HandoffUnconfirmed,
    Work,
    Upgrade,
    MissionWorkerNoReport,
    MissionNotActive,
}

/// Flat wire projection for [`SweepReason`]: keeps the exact `{"code": "..."}` JSON format
/// without instantiating separate internally-tagged serde `ContentDeserializer` visitors.
#[derive(Default, Serialize, Deserialize)]
struct WireReason {
    code: Option<SweepReasonCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    block: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    age_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conflicting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checks_failed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action: Option<TrackedPrAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

impl Serialize for SweepReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut w = WireReason::default();
        match self {
            Self::ProcessDead { pid } => {
                w.code = Some(SweepReasonCode::ProcessDead);
                w.pid = Some(*pid);
            }
            Self::PidReused { pid } => {
                w.code = Some(SweepReasonCode::PidReused);
                w.pid = Some(*pid);
            }
            Self::PaneMissingFromRex { block } => {
                w.code = Some(SweepReasonCode::PaneMissingFromRex);
                w.block = Some(block.clone());
            }
            Self::StuckInLaunching { age_secs } => {
                w.code = Some(SweepReasonCode::StuckInLaunching);
                w.age_secs = Some(*age_secs);
            }
            Self::PaneClosedInRex => w.code = Some(SweepReasonCode::PaneClosedInRex),
            Self::GroupClosedInRex => w.code = Some(SweepReasonCode::GroupClosedInRex),
            Self::CutOffMidTurn => w.code = Some(SweepReasonCode::CutOffMidTurn),
            Self::SessionFailed { exit_code } => {
                w.code = Some(SweepReasonCode::SessionFailed);
                w.exit_code = *exit_code;
            }
            Self::LostWithoutRecovery => w.code = Some(SweepReasonCode::LostWithoutRecovery),
            Self::RecoveryExhausted => w.code = Some(SweepReasonCode::RecoveryExhausted),
            Self::UncommittedChanges { count } => {
                w.code = Some(SweepReasonCode::UncommittedChanges);
                w.count = Some(*count);
            }
            Self::UntrackedFiles { count } => {
                w.code = Some(SweepReasonCode::UntrackedFiles);
                w.count = Some(*count);
            }
            Self::UnpushedCommits { count } => {
                w.code = Some(SweepReasonCode::UnpushedCommits);
                w.count = Some(*count);
            }
            Self::UnmergedCommits {
                branch,
                base,
                count,
            } => {
                w.code = Some(SweepReasonCode::UnmergedCommits);
                w.branch = Some(branch.clone());
                w.base = Some(base.clone());
                w.count = Some(*count);
            }
            Self::DetachedHeadUnmerged { base, count } => {
                w.code = Some(SweepReasonCode::DetachedHeadUnmerged);
                w.base = Some(base.clone());
                w.count = Some(*count);
            }
            Self::KeptIgnoredFiles { sample } => {
                w.code = Some(SweepReasonCode::KeptIgnoredFiles);
                w.sample = Some(sample.clone());
            }
            Self::BrokenWorktree { detail } => {
                w.code = Some(SweepReasonCode::BrokenWorktree);
                w.detail = Some(detail.clone());
            }
            Self::FolderMissing => w.code = Some(SweepReasonCode::FolderMissing),
            Self::OpenPr {
                repo,
                pr,
                draft,
                conflicting,
                checks_failed,
            } => {
                w.code = Some(SweepReasonCode::OpenPr);
                w.repo = Some(repo.clone());
                w.pr = Some(*pr);
                w.draft = Some(*draft);
                w.conflicting = Some(*conflicting);
                w.checks_failed = Some(*checks_failed);
            }
            Self::UnackedRevival { repo, pr, action } => {
                w.code = Some(SweepReasonCode::UnackedRevival);
                w.repo = Some(repo.clone());
                w.pr = Some(*pr);
                w.action = Some(*action);
            }
            Self::StalledLanding { repo, pr, phase } => {
                w.code = Some(SweepReasonCode::StalledLanding);
                w.repo = Some(repo.clone());
                w.pr = Some(*pr);
                w.phase = Some(phase.clone());
            }
            Self::MissingNeedsNotification => {
                w.code = Some(SweepReasonCode::MissingNeedsNotification);
            }
            Self::WaitingTooLong { age_secs } => {
                w.code = Some(SweepReasonCode::WaitingTooLong);
                w.age_secs = Some(*age_secs);
            }
            Self::WorkingWithoutUpdate { age_secs } => {
                w.code = Some(SweepReasonCode::WorkingWithoutUpdate);
                w.age_secs = Some(*age_secs);
            }
            Self::UnresolvedLimit { age_secs } => {
                w.code = Some(SweepReasonCode::UnresolvedLimit);
                w.age_secs = Some(*age_secs);
            }
            Self::HandoffUnconfirmed => w.code = Some(SweepReasonCode::HandoffUnconfirmed),
            Self::Work { work, age_secs } => {
                w.code = Some(SweepReasonCode::Work);
                w.work = Some(*work);
                w.age_secs = Some(*age_secs);
            }
            Self::Upgrade { work, age_secs } => {
                w.code = Some(SweepReasonCode::Upgrade);
                w.work = Some(*work);
                w.age_secs = Some(*age_secs);
            }
            Self::MissionWorkerNoReport => w.code = Some(SweepReasonCode::MissionWorkerNoReport),
            Self::MissionNotActive { status } => {
                w.code = Some(SweepReasonCode::MissionNotActive);
                w.status = Some(status.clone());
            }
        }
        w.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SweepReason {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let w = WireReason::deserialize(deserializer)?;
        let req = |field: &'static str| Error::missing_field(field);
        let code = w.code.ok_or_else(|| req("code"))?;
        Ok(match code {
            SweepReasonCode::ProcessDead => Self::ProcessDead {
                pid: w.pid.ok_or_else(|| req("pid"))?,
            },
            SweepReasonCode::PidReused => Self::PidReused {
                pid: w.pid.ok_or_else(|| req("pid"))?,
            },
            SweepReasonCode::PaneMissingFromRex => Self::PaneMissingFromRex {
                block: w.block.ok_or_else(|| req("block"))?,
            },
            SweepReasonCode::StuckInLaunching => Self::StuckInLaunching {
                age_secs: w.age_secs.ok_or_else(|| req("age_secs"))?,
            },
            SweepReasonCode::PaneClosedInRex => Self::PaneClosedInRex,
            SweepReasonCode::GroupClosedInRex => Self::GroupClosedInRex,
            SweepReasonCode::CutOffMidTurn => Self::CutOffMidTurn,
            SweepReasonCode::SessionFailed => Self::SessionFailed {
                exit_code: w.exit_code,
            },
            SweepReasonCode::LostWithoutRecovery => Self::LostWithoutRecovery,
            SweepReasonCode::RecoveryExhausted => Self::RecoveryExhausted,
            SweepReasonCode::UncommittedChanges => Self::UncommittedChanges {
                count: w.count.ok_or_else(|| req("count"))?,
            },
            SweepReasonCode::UntrackedFiles => Self::UntrackedFiles {
                count: w.count.ok_or_else(|| req("count"))?,
            },
            SweepReasonCode::UnpushedCommits => Self::UnpushedCommits {
                count: w.count.ok_or_else(|| req("count"))?,
            },
            SweepReasonCode::UnmergedCommits => Self::UnmergedCommits {
                branch: w.branch.ok_or_else(|| req("branch"))?,
                base: w.base.ok_or_else(|| req("base"))?,
                count: w.count.ok_or_else(|| req("count"))?,
            },
            SweepReasonCode::DetachedHeadUnmerged => Self::DetachedHeadUnmerged {
                base: w.base.ok_or_else(|| req("base"))?,
                count: w.count.ok_or_else(|| req("count"))?,
            },
            SweepReasonCode::KeptIgnoredFiles => Self::KeptIgnoredFiles {
                sample: w.sample.ok_or_else(|| req("sample"))?,
            },
            SweepReasonCode::BrokenWorktree => Self::BrokenWorktree {
                detail: w.detail.ok_or_else(|| req("detail"))?,
            },
            SweepReasonCode::FolderMissing => Self::FolderMissing,
            SweepReasonCode::OpenPr => Self::OpenPr {
                repo: w.repo.ok_or_else(|| req("repo"))?,
                pr: w.pr.ok_or_else(|| req("pr"))?,
                draft: w.draft.ok_or_else(|| req("draft"))?,
                conflicting: w.conflicting.ok_or_else(|| req("conflicting"))?,
                checks_failed: w.checks_failed.ok_or_else(|| req("checks_failed"))?,
            },
            SweepReasonCode::UnackedRevival => Self::UnackedRevival {
                repo: w.repo.ok_or_else(|| req("repo"))?,
                pr: w.pr.ok_or_else(|| req("pr"))?,
                action: w.action.ok_or_else(|| req("action"))?,
            },
            SweepReasonCode::StalledLanding => Self::StalledLanding {
                repo: w.repo.ok_or_else(|| req("repo"))?,
                pr: w.pr.ok_or_else(|| req("pr"))?,
                phase: w.phase.ok_or_else(|| req("phase"))?,
            },
            SweepReasonCode::MissingNeedsNotification => Self::MissingNeedsNotification,
            SweepReasonCode::WaitingTooLong => Self::WaitingTooLong {
                age_secs: w.age_secs.ok_or_else(|| req("age_secs"))?,
            },
            SweepReasonCode::WorkingWithoutUpdate => Self::WorkingWithoutUpdate {
                age_secs: w.age_secs.ok_or_else(|| req("age_secs"))?,
            },
            SweepReasonCode::UnresolvedLimit => Self::UnresolvedLimit {
                age_secs: w.age_secs.ok_or_else(|| req("age_secs"))?,
            },
            SweepReasonCode::HandoffUnconfirmed => Self::HandoffUnconfirmed,
            SweepReasonCode::Work => Self::Work {
                work: w.work.ok_or_else(|| req("work"))?,
                age_secs: w.age_secs.ok_or_else(|| req("age_secs"))?,
            },
            SweepReasonCode::Upgrade => Self::Upgrade {
                work: w.work.ok_or_else(|| req("work"))?,
                age_secs: w.age_secs.ok_or_else(|| req("age_secs"))?,
            },
            SweepReasonCode::MissionWorkerNoReport => Self::MissionWorkerNoReport,
            SweepReasonCode::MissionNotActive => Self::MissionNotActive {
                status: w.status.ok_or_else(|| req("status"))?,
            },
        })
    }
}

/// Read-only Git inspection summary for one canonical worktree root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeEvidence {
    pub root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub detached: bool,
    pub unborn_head: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    pub dirty_tracked: usize,
    pub untracked: usize,
    pub has_upstream: bool,
    pub has_remote: bool,
    pub ahead_of_upstream: usize,
    pub ahead_of_base: usize,
    pub merged_by_record: bool,
    pub merged_by_patch_id: bool,
    pub active_sessions_in_checkout: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_ignored: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One actionable finding produced by the read-only sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepFinding {
    /// Deterministic key across consecutive sweeps so repeats can be recognized.
    pub id: String,
    pub severity: SweepSeverity,
    pub kind: SweepKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rex_block: Option<String>,
    pub age_secs: u64,
    pub resumable: bool,
    pub reasons: Vec<SweepReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<WorktreeEvidence>,
    pub next_step: String,
}

/// Signal that could not be verified during the sweep (reported explicitly as unknown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepUnknown {
    pub scope: String,
    pub reason: String,
}

/// Aggregate counts for a sweep pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepSummary {
    pub sessions_scanned: usize,
    pub active_healthy: usize,
    pub superseded_skipped: usize,
    pub findings_total: usize,
    pub high: usize,
    pub medium: usize,
    pub low: usize,
    pub worktrees_scanned: usize,
    pub worktrees_unreadable: usize,
    /// Older daemons included budget skips in worktrees_unreadable.
    /// None means the two counts cannot be separated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktrees_skipped: Option<usize>,
    pub prs_scanned: usize,
    pub landings_scanned: usize,
    #[serde(default)]
    pub work_scanned: usize,
    #[serde(default)]
    pub upgrades_scanned: usize,
    pub truncated: bool,
}

/// Why an open pull request needs a person to check who will finish it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrOwner {
    SessionEnded,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReview {
    pub repo: String,
    pub pr: u64,
    pub head_sha: String,
    pub draft: bool,
    pub auto_merge: bool,
    pub age_secs: u64,
    pub owner: PrOwner,
    /// A local observation or pending reminder for this commit. Verify it on the forge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_signal: Option<TrackedPrAction>,
}

/// A complete GitHub reading. An unavailable reading belongs in `unknowns`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubSweep {
    pub open: usize,
    pub archived: usize,
    pub held: usize,
    pub linked: usize,
    pub recent: usize,
    pub review: Vec<PrReview>,
}

/// Complete structured report returned by `vapor shepherd sweep --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSweepReport {
    pub checked_at_secs: u64,
    pub since_secs: u64,
    pub stale_after_secs: u64,
    pub rex_status: SweepRexStatus,
    /// Host connectivity at the start of the sweep.
    #[serde(default)]
    pub network: crate::network::Reading,
    /// Live Codex sessions reporting a network wait, even if the host is back online.
    #[serde(default)]
    pub network_waits: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GithubSweep>,
    pub summary: SweepSummary,
    pub findings: Vec<SweepFinding>,
    pub unknowns: Vec<SweepUnknown>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_defaults_and_rejects_unknown_fields() {
        let req: SessionSweepRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(req, SessionSweepRequest::default());
        assert_eq!(req.since_secs, DEFAULT_SWEEP_SINCE_SECS);
        assert_eq!(req.stale_after_secs, DEFAULT_SWEEP_STALE_SECS);
        assert!(req.include_missions);
        assert!(
            !serde_json::to_value(&req)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("github")
        );
        assert!(
            serde_json::from_str::<SessionSweepRequest>(r#"{"github":true}"#)
                .unwrap()
                .github
        );
        assert!(serde_json::from_str::<SessionSweepRequest>(r#"{"unknown":1}"#).is_err());
    }

    #[test]
    fn report_round_trips_through_json() {
        let report = SessionSweepReport {
            checked_at_secs: 1_700_000_000,
            since_secs: DEFAULT_SWEEP_SINCE_SECS,
            stale_after_secs: DEFAULT_SWEEP_STALE_SECS,
            rex_status: SweepRexStatus::Connected { panes: 3 },
            network: crate::network::Reading {
                state: crate::network::State::Offline,
                since_secs: 1_699_999_995,
                sampled_at_secs: 1_700_000_000,
                last_online_secs: None,
            },
            network_waits: vec!["task-2".into()],
            github: Some(GithubSweep {
                open: 1,
                review: vec![PrReview {
                    repo: "org/project".into(),
                    pr: 7,
                    head_sha: "a".repeat(40),
                    draft: false,
                    age_secs: 172_800,
                    auto_merge: false,
                    owner: PrOwner::SessionEnded,
                    last_signal: Some(TrackedPrAction::Conflict),
                }],
                ..Default::default()
            }),
            summary: SweepSummary {
                sessions_scanned: 4,
                active_healthy: 2,
                superseded_skipped: 1,
                findings_total: 1,
                high: 1,
                ..SweepSummary::default()
            },
            findings: vec![SweepFinding {
                id: "session:task-1".into(),
                severity: SweepSeverity::High,
                kind: SweepKind::ClosedInRexWithWork,
                session_id: Some("task-1".into()),
                provider: Some(ProviderKind::Codex),
                title: Some("Fix parser".into()),
                mission_id: None,
                folder: Some("/repo".into()),
                rex_block: Some("block-1".into()),
                age_secs: 600,
                resumable: true,
                reasons: vec![
                    SweepReason::PaneClosedInRex,
                    SweepReason::UncommittedChanges { count: 2 },
                ],
                git: Some(WorktreeEvidence {
                    root: "/repo".into(),
                    branch: Some("feat/fix".into()),
                    dirty_tracked: 2,
                    ..WorktreeEvidence::default()
                }),
                next_step: "Run `vapor sessions resume task-1`.".into(),
            }],
            unknowns: vec![SweepUnknown {
                scope: "/slow-mount".into(),
                reason: "git status timed out".into(),
            }],
        };
        let encoded = serde_json::to_string(&report).unwrap();
        let decoded: SessionSweepReport = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, report);

        let mut older = serde_json::to_value(report).unwrap();
        let fields = older.as_object_mut().unwrap();
        fields.remove("network");
        fields.remove("network_waits");
        let decoded: SessionSweepReport = serde_json::from_value(older).unwrap();
        assert_eq!(decoded.network.state, crate::network::State::Unknown);
        assert!(decoded.network_waits.is_empty());
    }

    #[test]
    fn all_reasons_and_rex_statuses_round_trip_with_flat_tagged_json() {
        for status in [
            SweepRexStatus::Connected { panes: 4 },
            SweepRexStatus::Disconnected,
            SweepRexStatus::Unknown,
        ] {
            let encoded = serde_json::to_string(&status).unwrap();
            assert!(encoded.contains("\"state\""), "{encoded}");
            let decoded: SweepRexStatus = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, status);
        }
        assert!(serde_json::from_str::<SweepRexStatus>(r#"{"state":"connected"}"#).is_err());

        let reasons = vec![
            SweepReason::ProcessDead { pid: 10 },
            SweepReason::PidReused { pid: 11 },
            SweepReason::PaneMissingFromRex { block: "b1".into() },
            SweepReason::StuckInLaunching { age_secs: 180 },
            SweepReason::PaneClosedInRex,
            SweepReason::GroupClosedInRex,
            SweepReason::CutOffMidTurn,
            SweepReason::SessionFailed { exit_code: None },
            SweepReason::SessionFailed { exit_code: Some(1) },
            SweepReason::LostWithoutRecovery,
            SweepReason::RecoveryExhausted,
            SweepReason::UncommittedChanges { count: 2 },
            SweepReason::UntrackedFiles { count: 3 },
            SweepReason::UnpushedCommits { count: 4 },
            SweepReason::UnmergedCommits {
                branch: "feat/a".into(),
                base: "origin/main".into(),
                count: 5,
            },
            SweepReason::DetachedHeadUnmerged {
                base: "origin/main".into(),
                count: 1,
            },
            SweepReason::KeptIgnoredFiles {
                sample: "out.pdf".into(),
            },
            SweepReason::BrokenWorktree {
                detail: "missing".into(),
            },
            SweepReason::FolderMissing,
            SweepReason::OpenPr {
                repo: "vaportown/vapor".into(),
                pr: 42,
                draft: true,
                conflicting: false,
                checks_failed: true,
            },
            SweepReason::UnackedRevival {
                repo: "vaportown/vapor".into(),
                pr: 42,
                action: TrackedPrAction::Conflict,
            },
            SweepReason::StalledLanding {
                repo: "vaportown/vapor".into(),
                pr: 42,
                phase: "failed".into(),
            },
            SweepReason::MissingNeedsNotification,
            SweepReason::WaitingTooLong { age_secs: 1800 },
            SweepReason::WorkingWithoutUpdate { age_secs: 7200 },
            SweepReason::UnresolvedLimit { age_secs: 1800 },
            SweepReason::HandoffUnconfirmed,
            SweepReason::Work {
                work: 9,
                age_secs: 900,
            },
            SweepReason::Upgrade {
                work: 10,
                age_secs: 1800,
            },
            SweepReason::MissionWorkerNoReport,
            SweepReason::MissionNotActive {
                status: "paused".into(),
            },
        ];
        for reason in reasons {
            let encoded = serde_json::to_string(&reason).unwrap();
            assert!(encoded.contains("\"code\""), "{encoded}");
            let decoded: SweepReason = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, reason);
        }
        assert!(serde_json::from_str::<SweepReason>(r#"{"code":"process_dead"}"#).is_err());
        assert!(serde_json::from_str::<SweepReason>(r#"{}"#).is_err());
    }
}
