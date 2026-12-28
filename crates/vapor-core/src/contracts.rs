// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Frozen trait and event contracts shared across `vapor-core`, `vapor-vt`,
//! `vapor-providers`, `vapord`, `vapor`, `vapor-sim`, and `specs/` (TLA+).

use serde::{Deserialize, Serialize};
use vapor_proto::{
    AccountId, AccountRecord, AcquireLeaseRequest, HandoffBundle, HostId, Lease, LeaseToken,
    ProviderKind, QueuedPrompt, SessionId, SwapEpoch, TranscriptWatermark,
};

pub use vapor_proto::verification::CheckOutcome;

/// A pinned launch must resolve to the same local configuration before any client starts.
pub fn connection_matches(
    saved: &vapor_proto::connection::Selection,
    current: &vapor_proto::connection::Bound,
) -> bool {
    *saved == current.selection()
}

/// Deterministic clock abstraction (real wall clock in production, `SimClock` in DST).
pub trait Clock: Send + Sync {
    fn now_secs(&self) -> u64;
}

/// Phase of an in-place rotation inside a single Rex pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationPhase {
    SwappingInPlace,
    AwaitingAdmission,
    Withdrawing,
    LookingForAccount,
    Running,
    StagingReplacement,
    ConfirmingOriginal,
}

/// Inputs feeding the pure `InPlaceRotation` state machine.
/// Names match `specs/InPlaceRotation.tla` actions 1:1 for trace validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RotationInput {
    LimitDetected {
        now_secs: u64,
        watermark: Option<TranscriptWatermark>,
        reason: String,
    },
    ReplacementLeased {
        now_secs: u64,
        lease: Lease,
        handoff: HandoffBundle,
    },
    NoAccountAvailable {
        now_secs: u64,
        reason: String,
    },
    ReplacementAdmitted {
        now_secs: u64,
    },
    ReplacementLimited {
        now_secs: u64,
        reason: String,
    },
    ReplacementTimedOut {
        now_secs: u64,
    },
    /// User typed directly into the replacement before commit (`KeepTypedReplacement`).
    ReplacementUserTyped {
        now_secs: u64,
    },
    /// Original verification result immediately prior to stopping child A (`NoStaleOriginalStop`).
    OriginalCheckResult {
        now_secs: u64,
        still_limited: bool,
        transcript_advanced: bool,
        quota_renewed: bool,
    },
    UserQueuedPrompt {
        prompt: QueuedPrompt,
    },
}

/// Effects returned by the pure `InPlaceRotation` state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "effect", rename_all = "snake_case")]
pub enum RotationEffect {
    CommitInPlaceSwap {
        new_epoch: SwapEpoch,
        new_lease: Lease,
        deliver_prompts: Vec<QueuedPrompt>,
        banner: String,
    },
    ShowInlineNotice {
        text: String,
    },
    CheckOriginalBeforeStop,
    ReleaseLease {
        lease_token: LeaseToken,
    },
    StageAndSpawnReplacement {
        lease: Lease,
        handoff: HandoffBundle,
    },
    RequestReplacementLease {
        exclude: Vec<AccountId>,
    },
    EmitOsc7501 {
        status: OscStatus,
        message: Option<String>,
    },
    RetireUntypedReplacement {
        lease_token: LeaseToken,
        discard_handoff_id: String,
    },
    ReleaseTypedReplacement {
        lease_token: LeaseToken,
    },
}

/// Standard OSC 7501 Program Status Protocol states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OscStatus {
    Blocked,
    Error,
    Idle,
    Done,
    Working,
}

/// Trace record emitted by `vapor-core` / `vapor-sim` for TLA+ trace validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEvent {
    pub step: u64,
    pub phase_before: RotationPhase,
    pub phase_after: RotationPhase,
    pub swap_epoch: SwapEpoch,
    pub active_lease: Option<LeaseToken>,
    pub pending_lease: Option<LeaseToken>,
    pub queued_count: usize,
    pub input: RotationInput,
}

/// What a renewal tells the session that holds the lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renewal {
    Kept,
    /// The lease is renewed, and only a mission manager's reserve is left. The session
    /// finishes its turn, then moves or waits.
    Leave,
    /// The lease has expired or was released.
    Lost,
}

/// Abstract pool transport implemented by HTTP/UDS client and by `SimNet` in DST.
pub trait PoolTransport: Send + Sync {
    fn acquire_lease(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String>;
    /// For a move to the one login with room that the request leaves in. `at_work` sessions
    /// worked there when this one looked. With more by now another one was faster, and this one
    /// gets none and looks again. So sessions that look at once don't crowd on one login. With
    /// `use_reserve` the person lets it use what is left for mission managers.
    fn acquire_next(
        &self,
        req: AcquireLeaseRequest,
        _use_reserve: bool,
        _at_work: u32,
    ) -> Result<Option<Lease>, String> {
        self.acquire_lease(req)
    }
    /// Like `acquire_lease`, for a session that opens again while no login of its client has
    /// room. It gets one of them, and waits there for its limit to end. A daemon of an earlier
    /// version grants none.
    fn acquire_at_limit(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
        self.acquire_lease(req)
    }
    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String>;
    /// Like `renew_lease`, and says when only a mission manager's reserve is left. A daemon of
    /// an earlier version never says so.
    fn renew_or_leave(&self, token: LeaseToken, ttl_secs: u64) -> Result<Renewal, String> {
        let renewed = self.renew_lease(token, ttl_secs)?;
        Ok(if renewed {
            Renewal::Kept
        } else {
            Renewal::Lost
        })
    }
    fn release_lease(&self, token: LeaseToken) -> Result<(), String>;
    fn list_accounts(&self) -> Result<Vec<AccountRecord>, String>;
    fn trail_binding(&self, _token: LeaseToken) -> Option<vapor_proto::TrailLeaseBinding> {
        None
    }
}

/// Spawn specification produced by a `ProviderAdapter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub program: String,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: String,
    pub initial_prompt_via_queue: bool,
}

/// Provider-specific adapter contract (Claude Code, Codex, Antigravity).
pub trait ProviderAdapter: Send + Sync {
    fn kind(&self) -> ProviderKind;
    fn supports_images(&self) -> bool;
    fn build_spawn_spec(
        &self,
        account: &AccountRecord,
        cwd: &str,
        model: Option<&str>,
        extra_args: &[String],
    ) -> Result<SpawnSpec, String>;
    /// The arguments that give a new session its first prompt. They follow every option.
    ///
    /// A prompt is prose: it may begin with a dash or span lines. The default puts it
    /// after `--`, which Claude Code and Codex read as the prompt.
    fn first_prompt_args(&self, prompt: &str) -> Vec<String> {
        vec!["--".to_string(), prompt.to_string()]
    }
    fn build_handoff(
        &self,
        session_id: &SessionId,
        cwd: &str,
        source_account: &AccountRecord,
        target_account: &AccountRecord,
        screen_tail: &str,
        handoff_dir: &std::path::Path,
    ) -> Result<HandoffBundle, String>;
}

/// Policy knobs for routing and fallback decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingPolicy {
    pub allow_model_fallback: bool,
    pub allow_cross_provider: bool,
    /// Nothing reads this. A session of Vapor 0.7.84 can stay open across an update, and it
    /// can't open the pool file without it.
    pub frontier_sessions_per_account: u32,
    pub preferred_host: Option<HostId>,
}

impl Default for RoutingPolicy {
    fn default() -> Self {
        Self {
            allow_model_fallback: true,
            allow_cross_provider: true,
            frontier_sessions_per_account: 2,
            preferred_host: None,
        }
    }
}

// Work upgrade edits carry data only (vapor_proto::work::UpgradeEdit).
// The daemon verifies runner statements. The store serializes claims and
// checks the mission, display, and request at commit. [work.request]

/// The signing input is UTF-8 JSON with no trailing newline. The random
/// job identifies a particular approval in this store. Only immutable
/// fields appear here so a new owner can settle an in-flight operation.
pub fn statement(
    record: &vapor_proto::work::Record,
    receipt: Option<(vapor_proto::work::Outcome, &str)>,
) -> Result<Vec<u8>, String> {
    use vapor_proto::work::UpgradePhase;
    let upgrade = record
        .upgrade
        .as_deref()
        .ok_or("Propose an upgrade first.")?;
    let kind = if let Some((outcome, clone)) = receipt {
        crate::work::validate_clone(outcome, clone)?;
        if upgrade.phase != UpgradePhase::Claimed {
            return Err("Check the claimed job before signing a receipt.".into());
        }
        "vapor.work.upgrade.receipt.v1"
    } else {
        if upgrade.phase != UpgradePhase::Authorized {
            return Err("Read the current upgrade authorization first.".into());
        }
        "vapor.work.upgrade.claim.v1"
    };
    serde_json::to_vec(&(
        kind,
        record.id,
        &record.project,
        &upgrade.job,
        &upgrade.owner,
        &upgrade.proposer,
        &upgrade.plan,
        &upgrade.public_key,
        upgrade.expires,
        receipt,
    ))
    .map_err(|_| "Vapor could not prepare the runner statement.".into())
}

/// [missions.turn] Observers return only comparison results, safe summaries and opaque cursors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    pub matched: Option<bool>,
    pub stamp: String,
    pub summary: String,
    pub cursor: Option<String>,
}
