// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Canonical wire and domain types shared across Vapor crates (`vapor-core`,
//! `vapor-providers`, `vapord`, `vapor`, and `vapor-sim`).

pub mod below;
pub mod chapters;
pub mod connection;
pub mod dispatch;
pub mod field;
pub mod guidance;
pub mod home;
mod login;
pub mod verification;
pub use login::{
    AGY_DEFAULT, AGY_PROFILE, AgyProfile, AgySignIn, FIRST_LOGIN, NATIVE_LOGIN, SHARING, Sharing,
    login_address, login_plan_code,
};
pub mod messaging_shepherd;
pub mod missions;
pub mod monitors;
pub mod network;
pub mod pool_governor;
pub mod reclaim;
pub mod selection_effects;
pub mod session_approval;
pub mod session_input;
pub mod settings;
pub mod shepherd_sweep;
pub mod targets;
pub mod watches;
pub mod work;

pub use messaging_shepherd::{
    ForgeKind, MAX_PEER_BACKLOG, MAX_PEER_BATCH, MessageBatch, MessageDelivery,
    MessageDeliveryMode, MessageResolution, MessageStatus, MessageUntil, PrFollowupObligation,
    RegisterTrackedPrRequest, ReplySessionMessageRequest, RevivalPacket, ScopedMessage,
    SendSessionMessageRequest, SendSessionMessageResponse, SessionDeliveryState,
    SweepTrackedPrsRequest, SweepTrackedPrsResponse, TrackedPrAction, TrackedPrKind,
    TrackedPrRecord, valid_correlation_id, valid_peer_message_id,
};
pub use pool_governor::{
    EXCLUSIVE_SLOT_FACET, ExclusiveSlotMeta, ExclusiveSlotState, HEALTH_FACET, HarnessHealthEvent,
    HarnessHealthEventKind, HarnessHealthSummary, HarnessQuotaHistory, HarnessQuotaMark,
    HarnessQuotaSummary, HealthComparisonReport, ProviderConcurrency, QUOTA_HISTORY_RETENTION_SECS,
    QuotaMarkKind, QuotaResetCause, QuotaWindowName, SwitchSlotResponse, UsageReading,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Nonblank single-line text that fits within the byte limit and can appear in the terminal.
pub fn valid_display_text(s: &str, limit: usize) -> bool {
    s.len() <= limit
        && !s.trim().is_empty()
        && s.chars().all(|ch| {
            // Preserve joining characters used by scripts and emoji, but refuse
            // control sequences, directional overrides and Kitty placeholders.
            !ch.is_control()
                && !matches!(
                    ch,
                    '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
                        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{10eeee}'
                )
        })
}

/// Supported AI coding agent providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Claude,
    Codex,
    Antigravity,
    Grok,
}

impl ProviderKind {
    /// Subscription clients in their initial routing order. An API connection
    /// and OpenCode cannot enter this list. [prompt.default]
    pub const ALL: [Self; 4] = [Self::Codex, Self::Claude, Self::Antigravity, Self::Grok];

    /// Product name in setup, login instructions, and diagnostics.
    pub const fn product_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Grok => "Grok Build",
        }
    }

    /// The installed executable, also the short name in settings and commands.
    pub const fn command(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            other => other.as_str(),
        }
    }

    /// Parse a stored name. Aliases belong only at the command boundary.
    pub fn parse_str(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }

    /// Accept both the executable and its full name in a command.
    pub fn from_command(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.command() == name || p.as_str() == name)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Grok => "grok",
        }
    }

    /// Whether Vapor can ask a side question while work continues. The /btw panels in
    /// Claude Code and Grok Build hold the keyboard until the person closes them.
    #[must_use]
    pub const fn supports_btw(self) -> bool {
        matches!(self, Self::Codex | Self::Antigravity)
    }

    /// Returns whether harnesses for this provider can run concurrently on one host
    /// or share a single host-exclusive login slot.
    #[must_use]
    pub const fn concurrency_mode(self) -> ProviderConcurrency {
        match self {
            Self::Claude | Self::Codex | Self::Grok => ProviderConcurrency::ConcurrentProfiles,
            Self::Antigravity => ProviderConcurrency::ExclusiveHostSlot,
        }
    }
}

/// Unique identifier for an enrolled subscription account in the pool.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountId(pub String);

/// Unique identifier for a host/machine participating in the Rex mesh.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HostId(pub String);

/// Unique identifier for a live Vapor-wrapped terminal session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SessionId(pub String);

impl SessionId {
    /// The session whose wrapper has this `pid` and `began` then, in seconds since 1970.
    pub fn new(pid: u32, began: u64) -> Self {
        Self(format!("vapor-{pid}-{began}"))
    }

    /// When its wrapper began, or none if the ID has another form.
    pub fn began(&self) -> Option<u64> {
        let (_, began) = self.0.strip_prefix("vapor-")?.split_once('-')?;
        began.parse().ok()
    }
}

/// Monotonic fencing token issued by `vapord` for every lease acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LeaseToken(pub u64);

/// Monotonic epoch incremented on every in-place child swap within a session.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct SwapEpoch(pub u64);

/// Logical model tier used for fallback decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Frontier,
    Standard,
    Hydrogen,
}

/// Percentage usage in basis points (0..=10_000, where 10_000 = 100.00%) for exact integer math.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BasisPoints(pub u16);

impl BasisPoints {
    pub const ZERO: Self = Self(0);
    pub const FULL: Self = Self(10_000);
    pub const NINETY_PERCENT: Self = Self(9_000);

    pub fn from_percent(pct: u8) -> Self {
        Self((pct.min(100) as u16) * 100)
    }

    pub fn remaining(self) -> u16 {
        10_000u16.saturating_sub(self.0.min(10_000))
    }
}

/// Usage reading for a single rolling quota window (e.g., 5-hour or 7-day).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub used: BasisPoints,
    /// Unix epoch seconds when this window resets, if known.
    pub resets_at_secs: Option<u64>,
    /// Window length in seconds (e.g., 18_000 for 5h, 604_800 for 7d).
    pub window_secs: u64,
}

/// Named quota pool (used especially by Antigravity `agy usage --json` groups).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub name: String,
    pub models: Vec<String>,
    pub five_hour: Option<QuotaWindow>,
    pub weekly: Option<QuotaWindow>,
}

/// Point-in-time usage observation for an account.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub observed_at_secs: u64,
    pub five_hour: Option<QuotaWindow>,
    pub weekly: Option<QuotaWindow>,
    pub groups: Vec<QuotaGroup>,
    pub earned_reset_available: bool,
}

/// Additional usage reported alongside a subscription. These amounts are
/// never part of the quota used for routing or forecasts. [usage.actions]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "mode",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AdditionalUsage {
    Disabled,
    Limited {
        limit_cents: Option<u64>,
        used_cents: Option<u64>,
    },
    Unlimited,
    NoPersonalLimit,
}

/// Details from the same model-specific read as the allowance. Never
/// persist them as a standing permission to start a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub model: String,
    pub additional_usage: AdditionalUsage,
}

/// A local refresh omits the old meter when the client couldn't supply
/// a new one. A fresh meter can also explain why a login is blocked.
#[derive(Debug, Serialize, Deserialize)]
pub struct RefreshedLogin {
    pub account: AccountRecord,
    pub details: Option<ModelUsage>,
}

impl RefreshedLogin {
    pub const ROUTE: &str = "/v1/harnesses/refresh";
}

impl UsageSnapshot {
    /// Long and short limits for the forecast. A single monthly limit can occupy
    /// the same slot as a five-hour limit in the provider's reply.
    pub fn shared_limits(&self) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
        match (&self.weekly, &self.five_hour) {
            (None, Some(month)) if month.window_secs > 7 * 86_400 => (Some(month), None),
            (long, short) => (long.as_ref(), short.as_ref()),
        }
    }
}

/// Current operational readiness of an account in the pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountReadiness {
    SignedOut,
    Held {
        reason: String,
    },
    Ready,
    Limited {
        resets_at_secs: Option<u64>,
        reason: String,
    },
}

/// Enrolled account metadata stored in `vapord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facets: BTreeMap<String, serde_json::Value>,
    pub id: AccountId,
    pub label: String,
    pub provider: ProviderKind,
    /// Originating host in a paired multi-host pool. Local-only snapshots omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    /// Optional host affinity (e.g., Antigravity single-login per host).
    pub pinned_host: Option<HostId>,
    /// Local profile/config directory (`CLAUDE_CONFIG_DIR` / `CODEX_HOME`), if applicable.
    pub config_dir: Option<String>,
    pub readiness: AccountReadiness,
    pub usage: Option<UsageSnapshot>,
    pub active_sessions: u32,
    pub active_frontier_sessions: u32,
    pub supports_images: bool,
}

/// The private body of `harness add`. Older commands send only the account.
#[derive(Serialize, Deserialize)]
pub struct AddLogin {
    #[serde(flatten)]
    pub account: AccountRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude: Option<ClaudeAdd>,
}

/// A new display name need not include the address. Keep the folder that
/// Claude Code suggests separate from one the person explicitly chose.
#[derive(Serialize, Deserialize)]
pub struct ClaudeAdd {
    pub address: String,
    pub inferred_folder: Option<String>,
}

impl ClaudeAdd {
    /// Older daemons must reject this request. They would ignore the address
    /// and could save another profile after a command-line upgrade.
    pub const ROUTE: &'static str = "/v1/accounts/add/claude";
}

/// Active lease binding a session on a host to a pooled account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub token: LeaseToken,
    pub session_id: SessionId,
    pub host_id: HostId,
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub tier: ModelTier,
    pub acquired_at_secs: u64,
    pub expires_at_secs: u64,
}

/// Redacted subscription identity observed for a local active lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailLeaseBinding {
    pub daemon_host: HostId,
    pub profile_key: String,
    pub account: String,
    pub provider: ProviderKind,
    pub session_id: SessionId,
    pub acquired_at: u64,
    pub observed_at: u64,
}

/// Captured transcript watermark before staging a handoff (used for `NoStaleOriginalStop`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptWatermark {
    pub path: String,
    pub inode: u64,
    pub byte_len: u64,
}

/// A prompt queued by the user while a turn or rotation is in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub id: String,
    pub text: String,
    pub has_images: bool,
    pub queued_at_secs: u64,
}

/// Portable handoff payload written to disk and referenced by the continuation prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffBundle {
    pub handoff_id: String,
    pub session_id: SessionId,
    pub cwd: String,
    pub source_provider: ProviderKind,
    pub source_account: AccountId,
    pub target_provider: ProviderKind,
    pub target_account: AccountId,
    pub active_prompt: Option<String>,
    pub recent_turns: Vec<PublicTurn>,
    /// Zero-based position of the latest final answer, before any later
    /// progress messages or refused request. Older bundles omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_final_answer_index: Option<usize>,
    /// Provider-generated reminder of background work without a recorded
    /// result. Independent of the staged file for this particular client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_note: Option<String>,
    pub redacted_screen_tail: String,
    pub staged_transcript_path: Option<String>,
    pub watermark: Option<TranscriptWatermark>,
    pub continuation_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicTurn {
    pub role: String,
    pub text: String,
}

/// Records the change of login. Delivery and the first answer are tracked separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffReceipt {
    pub session_id: SessionId,
    pub swap_epoch: SwapEpoch,
    pub from_account: AccountId,
    pub to_account: AccountId,
    pub to_provider: ProviderKind,
    pub committed_at_secs: u64,
    /// Why the session switched, such as the usage limit the client reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A native session that another login started, copied by the client to the login of the
/// harness a session runs on, after Vapor answered the client's question about it.
/// Reported by the wrapper; `to_id` is the copy's own id once the wrapper found it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeSessionCopy {
    pub session_id: SessionId,
    /// The harness whose login received the copy.
    pub account_id: AccountId,
    pub provider: ProviderKind,
    /// The native session that was copied.
    pub from_id: String,
    /// The copy's id, when the wrapper found it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_id: Option<String>,
    pub copied_at_secs: u64,
    #[serde(default)]
    pub outcome: NativeSessionCopyOutcome,
}

/// What became of a copy Vapor asked the client to make.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeSessionCopyOutcome {
    /// The session continues on the copy.
    #[default]
    Continued,
    /// The switch passed over the harness, and Vapor removed the copy it had made there,
    /// which nothing had used.
    Removed,
    /// The copy stays where it was made, and the session does not continue on it: the
    /// switch passed over the harness and Vapor could not show that it made the copy and
    /// that nothing used it, or the launch forked the session under another id.
    Kept,
    /// The session Vapor placed on a harness for a launch to resume stays there, with the
    /// older copy it moved aside, if any: the switch passed over the harness, or the
    /// launch failed to start, and Vapor could not show that the placement was unchanged
    /// and still copied elsewhere. `from_id` names it.
    PlacementKept,
    /// An outcome a newer wrapper reports.
    #[serde(other)]
    Unknown,
}

/// Pool snapshot returned by `vapord` over HTTP/UDS or pushed over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PoolSnapshot {
    pub generated_at_secs: u64,
    pub accounts: Vec<AccountRecord>,
    pub leases: Vec<Lease>,
    pub metadata: BTreeMap<String, String>,
}

/// Facts the wrapper adds to its local reports while a session is at a limit.
/// A move and an answer are separate observations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitProgress {
    pub seen_at_secs: u64,
    /// The login that hit this limit, even after a move to another login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_account: Option<AccountId>,
    /// That login's client, from the report of the limit on. The daemon can miss that report,
    /// and then takes the limit from a later one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    pub kind: Option<LimitKind>,
    pub model: Option<String>,
    pub effort: Option<home::Effort>,
    pub waited: bool,
    pub person_typed: bool,
    pub first_answer_at_secs: Option<u64>,
}

impl LimitProgress {
    pub const ANSWER_WAIT_SECS: u64 = 10 * 60;

    pub fn identifier(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    Session,
    Week,
    Model,
}

/// A session at its limit that did not go on with another login. The wrapper tries again
/// for as long as it takes, and reports each reason once per limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchMissed {
    pub session_id: SessionId,
    /// The login at its limit. The session stays on it.
    pub account_id: AccountId,
    pub provider: ProviderKind,
    /// The login that was tried last, if there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_account: Option<AccountId>,
    pub why: SwitchMissedWhy,
    pub at_secs: u64,
}

/// Why a switch failed or was called off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchMissedWhy {
    /// No other login has room.
    NoRoom,
    /// The next login's client did not get ready.
    NotStarted,
    /// The daemon did not say which login has room.
    NoAnswer,
    /// The session's folder is gone.
    Folder,
    /// The person typed.
    Person,
    /// The client went on, or drew something else.
    Client,
    /// The client's record of the conversation changed.
    Record,
}

impl SwitchMissedWhy {
    /// `false` for a switch that was called off.
    #[must_use]
    pub const fn failed(self) -> bool {
        matches!(
            self,
            Self::NoRoom | Self::NotStarted | Self::NoAnswer | Self::Folder
        )
    }
}

/// One replacement harness tried during a rotation walk that did not take over.
/// Emitted for every rejected candidate attempt, including when a later candidate succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchAttemptRejected {
    pub session_id: SessionId,
    /// The session's swap epoch before this walk commits (`0` before the first switch).
    #[serde(default)]
    pub swap_epoch: SwapEpoch,
    /// One-based attempt counter within this rotation walk.
    #[serde(default)]
    pub attempt: u32,
    /// The harness the session was trying to leave.
    pub from_account: AccountId,
    pub from_provider: ProviderKind,
    /// The rejected replacement harness.
    pub account_id: AccountId,
    pub provider: ProviderKind,
    /// Pipeline stage where the candidate was rejected.
    pub stage: SwitchAttemptStage,
    /// Structured reason the candidate was rejected.
    pub reason: SwitchAttemptReason,
    /// Startup prompt that stopped the replacement when `reason == Asks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<SwitchStartQuestion>,
    /// Elapsed milliseconds spent on this attempt before rejection.
    pub elapsed_ms: u64,
    /// Unix timestamp in seconds when the attempt was rejected.
    pub at_secs: u64,
    /// Whether this attempt tried to resume the running conversation in place
    /// rather than starting a new conversation with a handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_conversation: Option<bool>,
    /// Whether `opening_history` was active on the replacement PTY at rejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_history: Option<bool>,
    /// Last effective VT screen classification of the replacement PTY, when spawned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<SwitchScreenState>,
    /// Specific startup or pre-commit blocker observed on the replacement PTY, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<SwitchAttemptBlocker>,
    /// Safe VT frame and output flags on the replacement PTY at rejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_text: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawn_since_resize: Option<bool>,
    /// Child process exit code if the replacement had already exited at rejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchAttemptStage {
    Select,
    StageHandoff,
    Spawn,
    Admission,
    PreCommit,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchAttemptReason {
    Limited,
    StartupFailed,
    CodexRefused,
    DidNotStart,
    Asks,
    SignedOut,
    HandoffFailed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchStartQuestion {
    Hooks,
    Folder,
    Imports,
    Model,
    Other,
    #[serde(other)]
    Unknown,
}

/// Lossless mirror of `vapor_vt::ScreenClassification` states without adding a `vapor-vt`
/// dependency to `vapor-proto` (paired with `provider` on `SwitchAttemptRejected`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchScreenState {
    Unknown,
    EmptyInputBox,
    Working,
    LimitDialog,
    ClientResetWait,
    FolderTrustDialog,
    UsageLimitRefusal,
    RateLimitWarning,
    CommandApprovalPrompt,
    WorkspaceTrustDialog,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchAttemptBlocker {
    Exited,
    NoOutput,
    IncompleteFrame,
    AccountCopy,
    FolderQuestion,
    ApprovalPrompt,
    Dialog,
    RecapCard,
    Menu,
    PaidUsageOffer,
    DraftVisible,
    NeedsYou,
    Working,
    OutputBehind,
    NotReady,
    #[serde(other)]
    Unknown,
}

/// Vapor's picture of a client's screen contradicted the client, so Vapor had the client draw
/// everything again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRedrawn {
    pub session_id: SessionId,
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub why: ScreenDoubt,
    /// The last control since the redraw before that Vapor's screen model didn't know, such as
    /// `CSI ?6h`. It never has the text or the numbers that came with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    /// Whether the two agreed after that.
    pub helped: bool,
    pub at_secs: u64,
}

/// What the picture didn't show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenDoubt {
    /// The client reports that it waits for the person.
    Dialog,
    /// The client reports that its turn is over.
    Ended,
    /// The client's record of the conversation ends at a usage limit.
    Limit,
    /// The client moved something in a way that Vapor's screen model doesn't know.
    Control,
}

/// Push events streamed over `vapord`'s WebSocket endpoint (`/v1/events`)
/// and dispatched to subscribed lifecycle plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PoolEvent {
    Snapshot(PoolSnapshot),
    LeaseAcquired(Lease),
    LeaseReleased {
        token: LeaseToken,
        session_id: SessionId,
    },
    AccountUpdated(AccountRecord),
    UsageObserved {
        account_id: AccountId,
        provider: ProviderKind,
        usage: UsageSnapshot,
    },
    SessionStarted {
        session_id: SessionId,
        account_id: AccountId,
        provider: ProviderKind,
        cwd: String,
        started_at_secs: u64,
    },
    SessionEnded {
        session_id: SessionId,
        account_id: AccountId,
        provider: ProviderKind,
        cwd: String,
        exit_code: i32,
        transcript_path: Option<String>,
        duration_secs: u64,
    },
    LimitHit {
        session_id: SessionId,
        account_id: AccountId,
        provider: ProviderKind,
        reason: String,
        /// An inline earned reset restored the session without a handoff.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        resolved_by_reset: bool,
    },
    HandoffCommitted(HandoffReceipt),
    ResetEligible {
        account_id: AccountId,
        provider: ProviderKind,
        claim_url: Option<String>,
    },
    TaskUpdated(TaskRecord),
    TaskRemoved {
        task_id: String,
    },
    /// Live activity of a wrapped session, reported by the `vapor` wrapper as it changes.
    /// A working session can also have a queued question for the person.
    SessionStatus {
        session_id: SessionId,
        activity: SessionActivity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attention: Option<TaskAttention>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// The window title the wrapped client last set for its terminal, with any leading
    /// status glyph removed. Reported by the `vapor` wrapper when it changes; the daemon
    /// uses it to name the session's task.
    SessionTitle {
        session_id: SessionId,
        title: String,
    },
    /// A client's request to run a command, edit a file, or use a tool, and what Vapor or
    /// a person did about it. Sent each time the record changes; the newest copy wins.
    ApprovalUpdated(ApprovalRecord),
    /// Vapor had a client copy a native session from another login. Older daemons and
    /// apps do not know this event and pass over it.
    NativeSessionCopied(NativeSessionCopy),
    SwitchMissed(SwitchMissed),
    SwitchAttemptRejected(SwitchAttemptRejected),
    ScreenRedrawn(ScreenRedrawn),
}

impl PoolEvent {
    /// Returns `true` for events a wrapper reports to its own daemon as input. The daemon
    /// folds them into state (a `SessionStatus` becomes a `TaskUpdated`) and never forwards
    /// the raw event to WebSocket subscribers, plugins, or the cloud relay.
    #[must_use]
    pub const fn is_host_local(&self) -> bool {
        matches!(self, Self::SessionStatus { .. } | Self::SessionTitle { .. })
    }
}

/// What a client asked permission to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalActionKind {
    /// Run a shell command.
    Command,
    /// Create, change, or delete a file.
    Edit,
    /// Fetch a URL or call a network service.
    Fetch,
    /// Use any other tool, including an MCP tool.
    Tool,
}

/// Where an approval request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    /// Vapor's judge is deciding. The session does not need a person yet.
    Reviewing,
    /// Vapor approved the request in the client and the client moved on.
    Approved,
    /// Vapor left the request to a person: the session needs you.
    Escalated,
    /// A person answered the request in the client.
    Answered,
    /// The request closed without confirmation that the client accepted an answer.
    Withdrawn,
}

impl ApprovalState {
    /// `true` once nothing more will happen to the request.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Approved | Self::Answered | Self::Withdrawn)
    }
}

/// What closed an approval request without a confirmed answer.
/// This is separate from the stage it reached and any earlier handoff.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawalEvent {
    ClientMovedOn,
    DifferentRequest,
    MenuDisappeared,
    OtherDialog,
    ClientExited,
    ClientSwitched,
    Interrupted,
    /// The host saw the session end without a final report from its wrapper.
    SessionEnded,
    #[serde(other)]
    Unmeasured,
}

/// The model that judged an approval request, and the harness it ran on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalJudge {
    pub provider: ProviderKind,
    pub model: String,
    pub account_id: AccountId,
}

/// Structured tool permission request forwarded by a native harness hook
/// (`PreToolUse` on Antigravity or `PermissionRequest` on Claude Code) to the local
/// daemon for fast-floor + mid-tier judge evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveHookRequest {
    pub provider: ProviderKind,
    pub tool_name: String,
    /// Action category: `"command"`, `"edit"`, `"fetch"`, or `"tool"`.
    pub kind: String,
    /// Exact untruncated command line, file path, URL, or tool call summary.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_input: Option<String>,
}

/// Local daemon verdict returned to a native harness approval hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveHookResponse {
    /// `"allow"` to auto-approve or `"ask"` to fall back to the harness's interactive prompt.
    pub decision: String,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<ApprovalJudge>,
}

/// One approval request from a wrapped client, from the moment Vapor read it off the
/// screen to the moment it was answered or went away.
///
/// `approval_id` is `<wrapper session id>/<sequence>` and never repeats within a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub approval_id: String,
    pub session_id: SessionId,
    pub provider: ProviderKind,
    pub account_id: AccountId,
    pub kind: ApprovalActionKind,
    /// The command line, file path, URL, or tool call as the client showed it.
    pub summary: String,
    /// The reason the client gave for asking, when it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_reason: Option<String>,
    pub cwd: String,
    pub state: ApprovalState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<ApprovalJudge>,
    /// One sentence from the judge, or from Vapor's fixed rules, on why it approved or
    /// escalated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// What closed a withdrawn request. The reviewer's reason stays in `rationale`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn_on: Option<WithdrawalEvent>,
    pub requested_at_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at_secs: Option<u64>,
}

/// Lifecycle state of a dispatched Rex task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Launching,
    Working,
    Waiting,
    Idle,
    Exited,
    Failed,
}

/// Why a session is waiting on a person ("Needs you").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// A tool, command, or folder-trust approval is pending.
    Permission,
    /// The agent asked a question or is waiting for a plan decision.
    Question,
    /// Sign-in or re-authentication is required.
    Auth,
    /// Every eligible account is out of usage, so the session cannot continue on its own.
    Limit,
    /// The session hit an error it could not recover from by itself.
    Error,
}

/// The reason a task needs a person, with a short human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAttention {
    pub kind: AttentionKind,
    pub message: String,
    pub since_secs: u64,
}

/// What a session at its limit says last when it stays there until the person acts.
pub const KEPT_BY_TEXT: &str = "Vapor keeps this login, because you typed in the session.";

/// An older wrapper used this for both queued messages and handoffs.
pub const DELIVERY_TIMEOUT: &str = "Vapor couldn't confirm delivery after ten minutes. Check the last turn and the draft before continuing.";
/// An ordinary message or a continuation on the same login timed out.
pub const MESSAGE_TIMEOUT: &str =
    "Vapor couldn't confirm this message after ten minutes. Check the last turn and draft.";
/// Only a failed handoff has this prefix. The rest can name a private file.
pub const HANDOFF_TIMEOUT: &str = "Handoff timed out.";
/// A confirmed handoff is still visible after repeated submission attempts.
pub const HANDOFF_WAITING: &str =
    "The handoff is still in the editor. Check the last turn before pressing Enter.";
/// A failed file or draft check kept the session on its original login.
pub const HANDOFF_NOT_SHOWN: &str =
    "Vapor couldn't verify the handoff. The session stayed on its original login.";

impl TaskAttention {
    /// Whether the session waits for usage and then goes on by itself.
    #[must_use]
    pub fn waits_for_usage(&self) -> bool {
        self.kind == AttentionKind::Limit && !self.message.ends_with(KEPT_BY_TEXT)
    }
}

/// A request closed without a new report from the client. The session
/// remains active, but this does not establish work or a successful switch.
pub const AWAITING_CLIENT: &str = "Waiting for client status";

/// [queue.unsure] The client reports a dialog but gives no kind or prompt.
pub const CLIENT_DIALOG: &str = "Vapor couldn’t read the prompt. Open the session.";

/// The client reports a question without its text or controls.
pub const CLIENT_QUESTION: &str = "Open the session to read the question.";

/// [queue.unsure] A menu is visible, but its choices may have nothing to do with permission.
pub const CLIENT_CHOICES: &str = "Open the session to review the choices.";

/// Wrapper status reported while walking candidate logins at a limit.
pub const SWITCHING_LOGIN: &str = "Looking for a login with room";

/// Coarse live activity of a wrapped session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivity {
    /// The agent is running a turn.
    Working,
    /// The agent finished its turn and is ready for the next prompt.
    Idle,
    /// The session is stopped until a person acts.
    NeedsYou,
}

/// Fixed, public working states. Unknown work carries no inference timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveActivity {
    TurnEnd(home::TurnEnd),
    ReviewUnavailable,
    ReviewTooLong,
    FollowupLimit,
    Working,
    Thinking,
    ReadingFiles,
    EditingFiles,
    RunningCommands,
    Searching,
    CallingTools,
    WaitingForNetwork,
    Compacting,
    Switching,
}

impl LiveActivity {
    pub const fn label(self) -> &'static str {
        match self {
            Self::TurnEnd(end) => end.label(),
            Self::ReviewUnavailable => "Follow-up review unavailable",
            Self::ReviewTooLong => "Exchange too long for follow-up review",
            Self::FollowupLimit => "Automatic follow-up limit reached",
            Self::Working => "Working",
            Self::Thinking => "Thinking",
            Self::ReadingFiles => "Reading files",
            Self::EditingFiles => "Editing files",
            Self::RunningCommands => "Running commands",
            Self::Searching => "Searching",
            Self::CallingTools => "Calling tools",
            Self::WaitingForNetwork => "Waiting for network",
            Self::Compacting => "Compacting the conversation",
            Self::Switching => SWITCHING_LOGIN,
        }
    }
}

/// How a task came to be tracked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOrigin {
    /// Created by `POST /v1/dispatch`; `vapord` opened the terminal for it.
    #[default]
    Dispatch,
    /// A person ran `vapor <provider>` in a terminal and the wrapper registered it. When it
    /// ends, its record stays only if its conversation can be opened again.
    Terminal,
}

impl TaskOrigin {
    /// Returns `true` for the default origin, which is omitted from the wire.
    #[must_use]
    pub fn is_dispatch(&self) -> bool {
        matches!(self, Self::Dispatch)
    }
}

/// Task tracked by `vapord`: a dispatched prompt, or a session a person started themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub prompt: String,
    pub title: String,
    pub provider: ProviderKind,
    pub cwd: String,
    pub project: String,
    pub rex_session: String,
    pub rex_window: Option<String>,
    pub rex_block: Option<String>,
    pub account_id: Option<AccountId>,
    pub session_id: Option<SessionId>,
    pub pid: Option<u32>,
    pub state: TaskState,
    pub headline: String,
    pub created_at_secs: u64,
    pub updated_at_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<ModelTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A request for the person, including a question alongside a running turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<TaskAttention>,
    #[serde(default, skip_serializing_if = "TaskOrigin::is_dispatch")]
    pub origin: TaskOrigin,
    /// Open extension facets bag (`namespace -> json`), omitted on the wire when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facets: BTreeMap<String, serde_json::Value>,
}

impl TaskRecord {
    /// Whether the wrapper must register this resume before starting Claude.
    /// Earlier session-ID resumes used an ordinary wrapper without that step.
    pub fn resumes_native_conversation(&self) -> bool {
        self.provider == ProviderKind::Claude
            && self.facets.get(RESUME_FACET).is_some_and(|resume| {
                resume["from"].as_str().is_some_and(|original| {
                    if resume["register_before_start"] == true {
                        return !original.is_empty()
                            && original != self.id
                            && resume["id"].as_str().is_some_and(is_conversation_id)
                            && self.id.rsplit_once("-resume-").is_some_and(|(base, at)| {
                                original.split("-resume-").next() == Some(base)
                                    && at.parse::<u64>().is_ok_and(|n| n.to_string() == at)
                            });
                    }
                    is_conversation_id(original)
                        && self
                            .id
                            .strip_prefix("resume-")
                            .and_then(|suffix| suffix.strip_prefix(original))
                            .is_some_and(|suffix| suffix.starts_with('-'))
                })
            })
    }

    /// The client that owns the last reported conversation. A switch changes
    /// the running client before the replacement reports a conversation.
    pub fn conversation_provider(&self) -> Option<ProviderKind> {
        let known = self.facets.get(NATIVE_SESSION_FACET)?;
        Some(ProviderKind::deserialize(&known["provider"]).unwrap_or(self.provider))
    }

    /// The saved Claude conversation of a lost session, if it can be resumed:
    /// its wrapper vanished (a crash, a reboot, a killed process), or a resume of it never
    /// started, rather than it exiting or being closed; and its conversation id is known.
    pub fn resumable_conversation(&self) -> Option<&str> {
        if self.state != TaskState::Failed || self.conversation_provider()? != ProviderKind::Claude
        {
            return None;
        }
        if !self.facets.contains_key(LOST_FACET) {
            return None;
        }
        self.facets
            .get(NATIVE_SESSION_FACET)?
            .get("id")?
            .as_str()
            .filter(|id| is_conversation_id(id))
    }

    /// The account the resumable conversation was last written under: the one recorded
    /// with it, which a switch still waiting for its replacement has not changed yet.
    pub fn conversation_account(&self) -> Option<AccountId> {
        self.facets
            .get(NATIVE_SESSION_FACET)
            .and_then(|f| f.get("account_id"))
            .and_then(|a| a.as_str())
            .map(|a| AccountId(a.to_owned()))
            .or_else(|| self.account_id.clone())
    }
}

/// Whether `id` has the shape of a Claude conversation id: a UUID, 8-4-4-4-12 hex digits.
/// Nothing else is taken for one, so no stray word or flag can name a file to resume.
pub fn is_conversation_id(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The facet a session record carries while `vapord` lands its pull request.
pub const LANDING_FACET: &str = "vapor.landing";

/// Where a landing stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingPhase {
    /// `vapord` watches the checks of the current head commit.
    Checking,
    /// A check failed on the current head commit. Only a new head commit leaves this phase.
    Failed,
    /// The merge is queued and waits on the forge.
    Merging,
    /// The pull request merged. Final.
    Merged,
    /// The pull request merged while checks that are not required still run.
    Advisory,
    /// The pull request closed without merging, the landing timed out, or it was cancelled. Final.
    Abandoned,
}

impl LandingPhase {
    /// The wire name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Failed => "failed",
            Self::Merging => "merging",
            Self::Merged => "merged",
            Self::Advisory => "advisory",
            Self::Abandoned => "abandoned",
        }
    }

    /// Whether the landing is over: `vapord` stops watching it.
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(self, Self::Merged | Self::Abandoned)
    }
}

/// The value of [`LANDING_FACET`]: the pull request a session lands and how far it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLanding {
    /// `owner/name`.
    pub repo: String,
    pub pr: u64,
    pub url: String,
    pub phase: LandingPhase,
    pub checks_passed: u32,
    pub checks_total: u32,
    /// A short reason, omitted on the wire when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Whether `vapord` queues the merge once the required checks pass. `false`
    /// for a landing that only watches (`vapor land --no-merge`). Always sent. A
    /// facet written before this field reads as `true`.
    #[serde(default = "default_true")]
    pub merge: bool,
    /// The forge refused the merge of the head commit too often for `vapord` to
    /// ask again, so the merge is the person's to make. Omitted when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_refused: bool,
}

impl TaskRecord {
    /// The landing this record carries, when it has a readable [`LANDING_FACET`].
    #[must_use]
    pub fn landing(&self) -> Option<TaskLanding> {
        TaskLanding::deserialize(self.facets.get(LANDING_FACET)?).ok()
    }
}

/// Merge strategy used when `vapor land` merges a change request.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    #[default]
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    /// The wire and CLI name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Squash => "squash",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
        }
    }

    /// Parses a CLI or wire merge method name.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "squash" => Some(Self::Squash),
            "merge" => Some(Self::Merge),
            "rebase" => Some(Self::Rebase),
            _ => None,
        }
    }

    /// Whether this is the default `squash` strategy.
    #[must_use]
    pub fn is_squash(&self) -> bool {
        matches!(self, Self::Squash)
    }
}

/// Request payload for `POST /v1/landings`: watch a pushed pull request for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandRequest {
    /// `owner/name`.
    pub repo: String,
    pub pr: u64,
    pub url: String,
    /// The wrapper session that asked (`VAPOR_SESSION_ID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The session record that asked (`VAPOR_TASK_ID`), for a dispatched pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Queue the merge once the required checks pass. `false` only watches.
    #[serde(default)]
    pub merge: bool,
    /// Explicitly upgrade an existing watch-only landing to merge in place.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upgrade_merge: bool,
    /// Merge strategy (`squash`, `merge`, or `rebase`). Defaults to `squash`.
    #[serde(default, skip_serializing_if = "MergeMethod::is_squash")]
    pub merge_method: MergeMethod,
    /// The wrapper of the session that asked types the lines `vapord` holds for
    /// it (`VAPOR_SESSION_LINES`). A wrapper from before that marker leaves it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub types_lines: bool,
    /// The reviewed commit on a merge request, or the pushed upstream commit
    /// (`@{u}`) observed locally by `vapor land --wait`,
    /// used to avoid acting on an earlier commit when the forge's pull request
    /// view lags behind `git push`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head_sha: Option<String>,
    /// When supplied with a merge request, the reviewed destination branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base: Option<String>,
}

fn default_true() -> bool {
    true
}

/// What became of the merge a landing had queued when it was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeRecall {
    /// The forge holds no queued merge for the pull request.
    Recalled,
    /// The pull request had merged before the merge could be recalled.
    Merged,
    /// The forge could not be asked, or refused. The merge may still be queued.
    Failed,
}

/// One landing as `vapord` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingRecord {
    pub id: String,
    /// `owner/name`.
    pub repo: String,
    pub pr: u64,
    pub url: String,
    pub phase: LandingPhase,
    pub checks_passed: u32,
    pub checks_total: u32,
    /// A short reason, omitted on the wire when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Whether `vapord` queues the merge once the required checks pass.
    pub merge: bool,
    /// Merge strategy (`squash`, `merge`, or `rebase`). Omitted when `squash`.
    #[serde(default, skip_serializing_if = "MergeMethod::is_squash")]
    pub merge_method: MergeMethod,
    /// The head commit the checks were last read for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// The session records registered on it, the newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
    /// A merge the landing queued is on the forge, as far as `vapord` knows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_queued: bool,
    /// What became of that merge when the landing was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_recall: Option<MergeRecall>,
    /// A cancel was accepted and `vapord` has not ended the landing yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelling: bool,
    /// The running session a line would go to has a wrapper that never asked
    /// `vapord` for one, so the landing's lines reach nobody.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cannot_message: bool,
    pub created_at_secs: u64,
    pub updated_at_secs: u64,
}

/// Response payload for `POST /v1/landings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandResponse {
    pub landing: LandingRecord,
    /// `false` when the pull request was already being landed and the session joined it.
    pub created: bool,
}

/// One message `vapord` holds for a session's wrapper to type at an empty prompt
/// or via `/btw` side-chat. `GET /v1/sessions/{id}/inbox` answers with the next
/// deliverable one, or `null`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxMessage {
    pub id: String,
    /// One line with no control characters.
    pub text: String,
    /// Present only after the live wrapper privately claims a reviewed selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_binding: Option<selection_effects::SelectionBinding>,
    /// Optional sender session id for reply routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    /// Optional correlation id for bidirectional ask/reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    /// Delivery etiquette mode (`main_turn`, `btw_side_chat`, or `urgent_interrupt`).
    #[serde(default, skip_serializing_if = "MessageDeliveryMode::is_main_turn")]
    pub delivery_mode: MessageDeliveryMode,
    /// Exclusive Unix deadline for a side question or urgent session message.
    /// The host sets this before applying any main-prompt fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_secs: Option<u64>,
    /// Whether the sender expects a reply back via `vapor msg reply`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expects_reply: bool,
    /// Optional original message id this reply answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<String>,
    /// The session had this message before, and nobody heard what became of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub offered_before: bool,
    /// Other peer messages in this prompt. Remember each outcome across a lost reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_ids: Vec<String>,
    /// The prompt asks the recipient to open the messages separately.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_batch: bool,
}

impl InboxMessage {
    /// One delivery window, including time spent waiting for a free editor.
    pub const LIVE_SECS: u64 = 120;

    /// A numbered instruction for a worker, distinct from chat and effect keys.
    #[must_use]
    pub fn is_worker_instruction(id: &str) -> bool {
        id.strip_prefix("mission/")
            .and_then(|tail| tail.split_once('/'))
            .is_some_and(|(mission, number)| {
                !mission.is_empty()
                    && number.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    && number.parse::<u64>().is_ok()
            })
    }

    /// Limit only time-sensitive session messages and replies. A pull request
    /// reminder can also use side chat and follows its own relevance rules.
    #[must_use]
    pub fn is_live(id: &str, mode: MessageDeliveryMode) -> bool {
        !mode.is_main_turn() && (id.starts_with("msg/") || id.starts_with("reply/"))
    }

    #[must_use]
    pub fn live_deadline(id: &str, mode: MessageDeliveryMode, created: u64) -> Option<u64> {
        Self::is_live(id, mode).then(|| created.saturating_add(Self::LIVE_SECS))
    }

    #[must_use]
    pub fn expired(&self, now_secs: u64) -> bool {
        self.expires_at_secs.is_some_and(|until| now_secs >= until)
    }

    #[must_use]
    pub fn simple(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            ..Self::default()
        }
    }
}

/// Request payload for `POST /v1/sessions/{id}/inbox/{message}`: what became of a
/// claimed message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxSettle {
    /// [`InboxSettle::SENT`], [`InboxSettle::LEFT_IN_EDITOR`], or a short reason
    /// the message was not typed.
    pub outcome: String,
}

impl InboxSettle {
    /// The delivery window closed before the wrapper could type the message.
    pub const EXPIRED: &'static str = "expired";
    /// The wrapper typed and submitted the message, and the session started working.
    pub const SENT: &'static str = "sent";
    /// The wrapper submitted a prompt to open a batch of messages.
    pub const NOTIFIED: &'static str = "notified";
    /// Enter may have reached the client. Repeating the instruction could run it twice.
    pub const UNCONFIRMED: &'static str = "unconfirmed";
    /// The wrapper typed the message and left it for the person to submit. The session
    /// has not received it.
    pub const LEFT_IN_EDITOR: &'static str = "left_in_editor";
    /// The complete line would exceed the typing limit. Nothing was typed.
    pub const TOO_LONG: &'static str = "too_long";
}

/// Request payload for `POST /v1/dispatch`.
/// Ignoring a field from a newer route can turn a receipt lookup into a launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchRequest {
    pub prompt: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub provider: Option<ProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
}

/// The facet holding a session's native conversation: `{"provider", "id", "account_id"}`.
/// The wrapper reports it at each launch; it names the conversation to resume.
pub const NATIVE_SESSION_FACET: &str = "vapor.native_session";

/// The facet of a session whose wrapper vanished without reporting an exit, or whose
/// resume never started: `{"at": unix_secs}`. Only such a session can be resumed. `began`, the
/// time when its wrapper did, is in it until Vapor knows whether to offer to open it again.
pub const LOST_FACET: &str = "vapor.lost";

/// The recovery conflict that the wrapper can explain in the original Rex pane.
pub const REX_RECOVERY_LIMIT: &str =
    "Vapor tried to reopen this session three times in ten minutes. It stopped trying.";

/// The wrapper resumes conversation `id` from `account_id`, then sends the facet's
/// optional `prompt` to the client. It ignores the task's original prompt.
/// When present, `from` names the original session.
pub const RESUME_FACET: &str = "vapor.resume";

/// Response payload for `POST /v1/tasks/{id}/resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeTaskResponse {
    /// The new session record that resumes the conversation.
    pub task: TaskRecord,
}

/// Response payload for `POST /v1/dispatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchResponse {
    pub task: TaskRecord,
}

/// Request payload for `POST /v1/sessions/adopt`: registers a session a person started in
/// their own terminal so its status ("Needs you", working, ready) is tracked like a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptSessionRequest {
    /// The wrapper's process id. Only meaningful on the machine named by `host_id`.
    pub pid: u32,
    /// The installation the wrapper runs on. A daemon watches the process only when this
    /// is its own installation; without it, or for another machine, the pid says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    pub session_id: SessionId,
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rex_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rex_block: Option<String>,
    /// The client's own conversation id (Claude's `--session-id`), when the wrapper knows
    /// it. With it, a session lost to a crash or reboot can be resumed where it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
}

/// Request payload for `POST /v1/tasks/{id}/attach`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachTaskRequest {
    /// The wrapper's process id. Only meaningful on the machine named by `host_id`.
    pub pid: u32,
    /// The installation the wrapper runs on; see [`AdoptSessionRequest::host_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    pub session_id: SessionId,
    pub account_id: AccountId,
    #[serde(default)]
    pub rex_block: Option<String>,
    /// The client's own conversation id (Claude's `--session-id`), when the wrapper knows
    /// it. With it, a session lost to a crash or reboot can be resumed where it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
}

/// Response payload for `POST /v1/tasks/{id}/focus-pane`.
///
/// The daemon makes the task's tab the active one of its Rex session and focuses its block.
/// Bringing the Rex app forward on that session is the caller's part whenever
/// `needs_app_activate` is set (the daemon can only ask the app itself when Rex's Remote
/// Control setting is on): `tell application "Rex" to show (first session whose id ends with
/// "<rex_session>")`, or `show "<rex_session_label>"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusTaskResponse {
    /// The task's block took the focus inside its session.
    pub focused_block: bool,
    /// The Rex app was not switched to the session: the caller still has to.
    pub needs_app_activate: bool,
    /// The Rex session id as Rex has it now (empty when the session could not be found).
    pub rex_session: String,
    pub rex_window: Option<String>,
    pub rex_block: Option<String>,
    /// The session's label in Rex, when the session was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rex_session_label: Option<String>,
}

/// Known project directory discovered under `~/src` or active Rex sessions (`GET /v1/projects`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// Opaque key for synchronized project facets across workspace reads.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub facet_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facets: BTreeMap<String, serde_json::Value>,
    pub name: String,
    pub path: String,
    pub active_rex_session: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    /// For a linked git worktree, the name of the repository it belongs to, so clients can
    /// group the many short-lived checkouts of one repository under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_of: Option<String>,
}

/// Summary of a host participating in a multi-host Vapor pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSummary {
    pub host_id: HostId,
    pub name: String,
    pub online: bool,
    pub last_seen_secs: u64,
    pub project_count: u32,
    pub active_tasks: u32,
}

/// Outcome of a native or plugin-backed earned-reset claim attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimResetStatus {
    /// Quota recovery was directly confirmed by the provider (e.g., Codex RPC).
    Restored,
    /// A claim action was submitted (e.g., by an external plugin); `vapord` will
    /// re-probe natively to verify quota recovery before marking the account Ready.
    Submitted,
    /// No reset was claimed (e.g., not offered, session needs sign-in, or transient issue).
    NotClaimed,
    /// Provider explicitly reported no earned-reset credit/offer available.
    NotOffered,
    /// No native claimer or capability plugin is configured for this provider.
    Unavailable,
}

/// Why a claim for an earned reset redeemed nothing, for a client to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimResetReason {
    /// An unattended claim: a credit was redeemed for this account's limit window already,
    /// and the window has not reset.
    SpentOnThisWindow,
    /// A reason this version does not know.
    #[serde(other)]
    Other,
}

/// Response returned by `POST /v1/accounts/{id}/claim-reset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimResetResponse {
    pub account_id: AccountId,
    pub provider: ProviderKind,
    pub status: ClaimResetStatus,
    pub reason: Option<String>,
    /// Why nothing was claimed, when a client is meant to act on it. Absent from older
    /// daemons and for any other reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<ClaimResetReason>,
    pub claim_url: Option<String>,
    /// Name of the handler that served the request (e.g., `"native:codex"` or `"plugin:claude-reset"`).
    pub source: String,
}

/// Response returned by `POST /v1/accounts/{id}/renew-sign-in`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewSignInResponse {
    pub account_id: AccountId,
    pub renewed: bool,
    /// When the sign-in expires, in Unix seconds, as last read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_secs: Option<u64>,
    /// Why the renewal did not happen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request payload for `POST /v1/events/emit` (used by `vapor` CLI to publish
/// session lifecycle events like `session_started`, `session_ended`, and `limit_hit`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmitEventRequest {
    pub event: PoolEvent,
}

/// Response payload for `GET /v1/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

/// How Sync local discovered an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportSource {
    Local,
    VaporProfile,
    #[serde(other)]
    Unknown,
}

/// Outcome of one discovery candidate, including candidates with no routable login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    Imported,
    Unavailable,
    Alias,
    Existing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportInventoryRow {
    pub provider: ProviderKind,
    pub account_id: Option<AccountId>,
    pub source: ImportSource,
    pub status: ImportStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response payload for `POST /v1/accounts/import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportAccountsResponse {
    pub imported: Vec<AccountRecord>,
    pub skipped: Vec<AccountId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inventory: Vec<ImportInventoryRow>,
}

/// Response payload for `DELETE /v1/accounts/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveAccountResponse {
    pub removed: bool,
    pub revoked_leases: u32,
}

/// Error payload returned with `409 Conflict` from `DELETE /v1/accounts/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveAccountConflict {
    pub error: String,
    pub active_sessions: u32,
}

/// Request payload for acquiring a lease from `vapord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireLeaseRequest {
    pub session_id: SessionId,
    pub host_id: HostId,
    pub provider: ProviderKind,
    pub tier: ModelTier,
    pub exclude_accounts: Vec<AccountId>,
    pub allow_model_fallback: bool,
    pub allow_cross_provider: bool,
    pub has_queued_images: bool,
    pub ttl_secs: u64,
}

/// Fixed-width lexicographic Hybrid Logical Clock stamp: `<ms:13><counter:4>-<device:16hex>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HlcStamp(pub String);

impl HlcStamp {
    /// Formats a canonical 34-character HLC stamp (`<ms:013><counter:04>-<device:16hex>`).
    #[must_use]
    pub fn format(wall_ms: u64, counter: u16, device_id_hex16: &str) -> Self {
        let clamped_ms = wall_ms.min(9_999_999_999_999);
        let clamped_counter = counter.min(9_999);
        let mut dev = String::with_capacity(16);
        for b in device_id_hex16.bytes() {
            if dev.len() == 16 {
                break;
            }
            if b.is_ascii_hexdigit() {
                dev.push((b as char).to_ascii_lowercase());
            }
        }
        while dev.len() < 16 {
            dev.push('0');
        }
        Self(format!("{clamped_ms:013}{clamped_counter:04}-{dev}"))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn approval_withdrawal_keeps_the_closing_event_separate_from_review() {
        use super::*;
        let mut value = serde_json::json!({
            "type": "approval_updated",
            "approval_id": "wrap-1/1",
            "session_id": "wrap-1",
            "provider": "codex",
            "account_id": "work",
            "kind": "command",
            "summary": "cargo test",
            "cwd": "/work",
            "state": "withdrawn",
            "rationale": "Choose the test suite.",
            "requested_at_secs": 1,
            "decided_at_secs": 4
        });
        let old: PoolEvent = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(old).unwrap(), value);
        value["withdrawn_on"] = serde_json::json!("other_dialog");
        let event: PoolEvent = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&event).unwrap(), value);
        let PoolEvent::ApprovalUpdated(record) = event else {
            unreachable!()
        };
        assert_eq!(record.withdrawn_on, Some(WithdrawalEvent::OtherDialog));
        value["withdrawn_on"] = serde_json::json!("future_closing_event");
        let future: PoolEvent = serde_json::from_value(value).unwrap();
        let result = serde_json::to_value(future).unwrap();
        assert_eq!(result["withdrawn_on"], "unmeasured");
        assert_eq!(result["rationale"], "Choose the test suite.");
    }

    #[test]
    fn approval_updated_has_a_stable_wire_shape() {
        use super::*;
        let record = ApprovalRecord {
            approval_id: "wrap-1/3".into(),
            session_id: SessionId("wrap-1".into()),
            provider: ProviderKind::Antigravity,
            account_id: AccountId("agy-work".into()),
            kind: ApprovalActionKind::Command,
            summary: "npm run seo:indexnow".into(),
            client_reason: Some("Notifies search engines".into()),
            cwd: "/work/site".into(),
            state: ApprovalState::Approved,
            judge: Some(ApprovalJudge {
                provider: ProviderKind::Claude,
                model: "opus".into(),
                account_id: AccountId("claude-1".into()),
            }),
            rationale: Some("Part of the SEO task the person asked for.".into()),
            withdrawn_on: None,
            requested_at_secs: 100,
            decided_at_secs: Some(104),
        };
        let event = PoolEvent::ApprovalUpdated(record);
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "approval_updated",
                "approval_id": "wrap-1/3",
                "session_id": "wrap-1",
                "provider": "antigravity",
                "account_id": "agy-work",
                "kind": "command",
                "summary": "npm run seo:indexnow",
                "client_reason": "Notifies search engines",
                "cwd": "/work/site",
                "state": "approved",
                "judge": {"provider": "claude", "model": "opus", "account_id": "claude-1"},
                "rationale": "Part of the SEO task the person asked for.",
                "requested_at_secs": 100,
                "decided_at_secs": 104
            })
        );
        assert_eq!(serde_json::from_value::<PoolEvent>(value).unwrap(), event);
        assert!(!event.is_host_local());
        assert!(ApprovalState::Approved.is_final());
        assert!(!ApprovalState::Escalated.is_final());
    }

    #[test]
    fn switch_missed_has_a_stable_wire_shape() {
        let mut miss = SwitchMissed {
            session_id: SessionId("wrap-1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            to_account: Some(AccountId("claude:b".into())),
            why: SwitchMissedWhy::NotStarted,
            at_secs: 100,
        };
        let wire = |miss: &SwitchMissed| {
            let event = PoolEvent::SwitchMissed(miss.clone());
            let value = serde_json::to_value(&event).unwrap();
            let read: PoolEvent = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(read, event);
            assert!(!event.is_host_local());
            value
        };
        assert_eq!(
            wire(&miss),
            serde_json::json!({
                "type": "switch_missed",
                "session_id": "wrap-1",
                "account_id": "claude:a",
                "provider": "claude",
                "to_account": "claude:b",
                "why": "not_started",
                "at_secs": 100
            })
        );
        miss.to_account = None;
        for (why, name, failed) in [
            (SwitchMissedWhy::NoRoom, "no_room", true),
            (SwitchMissedWhy::NotStarted, "not_started", true),
            (SwitchMissedWhy::NoAnswer, "no_answer", true),
            (SwitchMissedWhy::Folder, "folder", true),
            (SwitchMissedWhy::Person, "person", false),
            (SwitchMissedWhy::Client, "client", false),
            (SwitchMissedWhy::Record, "record", false),
        ] {
            miss.why = why;
            let value = wire(&miss);
            assert_eq!(value["why"], name);
            assert_eq!(value.get("to_account"), None);
            assert_eq!(why.failed(), failed, "{name}");
        }
    }

    #[test]
    fn native_session_copied_has_a_stable_wire_shape() {
        let event = PoolEvent::NativeSessionCopied(NativeSessionCopy {
            session_id: SessionId("wrap-1".into()),
            account_id: AccountId("claude:b".into()),
            provider: ProviderKind::Claude,
            from_id: "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab".into(),
            to_id: Some("0f8e6c1a-bbbb-4bbb-8ccc-0123456789ab".into()),
            copied_at_secs: 100,
            outcome: NativeSessionCopyOutcome::Continued,
        });
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "native_session_copied",
                "session_id": "wrap-1",
                "account_id": "claude:b",
                "provider": "claude",
                "from_id": "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
                "to_id": "0f8e6c1a-bbbb-4bbb-8ccc-0123456789ab",
                "copied_at_secs": 100,
                "outcome": "continued"
            })
        );
        assert_eq!(serde_json::from_value::<PoolEvent>(value).unwrap(), event);
        assert!(!event.is_host_local());

        // A copy whose id was never found, from a wrapper that predates `outcome`, and an
        // outcome from a newer wrapper all read.
        let older: PoolEvent = serde_json::from_value(serde_json::json!({
            "type": "native_session_copied",
            "session_id": "wrap-1",
            "account_id": "claude:b",
            "provider": "claude",
            "from_id": "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
            "copied_at_secs": 100
        }))
        .unwrap();
        let PoolEvent::NativeSessionCopied(older) = older else {
            panic!("{older:?}");
        };
        assert_eq!(older.to_id, None);
        assert_eq!(older.outcome, NativeSessionCopyOutcome::Continued);
        let newer: NativeSessionCopyOutcome = serde_json::from_str("\"archived\"").unwrap();
        assert_eq!(newer, NativeSessionCopyOutcome::Unknown);
        for (outcome, name) in [
            (NativeSessionCopyOutcome::Removed, "\"removed\""),
            (NativeSessionCopyOutcome::Kept, "\"kept\""),
            (
                NativeSessionCopyOutcome::PlacementKept,
                "\"placement_kept\"",
            ),
        ] {
            assert_eq!(serde_json::to_string(&outcome).unwrap(), name);
        }
    }

    use super::*;
    use std::path::Path;

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct GoldenFixturesV1 {
        health_response: HealthResponse,
        pool_snapshot: PoolSnapshot,
        claim_reset_response: ClaimResetResponse,
        import_accounts_response: ImportAccountsResponse,
        task_record: TaskRecord,
        dispatch_response: DispatchResponse,
        focus_task_response: FocusTaskResponse,
        project_info: ProjectInfo,
        pool_events: BTreeMap<String, PoolEvent>,
    }

    fn build_golden_fixtures_v1() -> GoldenFixturesV1 {
        let ready_usage = UsageSnapshot {
            observed_at_secs: 1_765_000_100,
            five_hour: Some(QuotaWindow {
                used: BasisPoints(3_250),
                resets_at_secs: Some(1_765_014_400),
                window_secs: 18_000,
            }),
            weekly: Some(QuotaWindow {
                used: BasisPoints(5_400),
                resets_at_secs: Some(1_765_500_000),
                window_secs: 604_800,
            }),
            groups: vec![QuotaGroup {
                name: "claude-opus".to_string(),
                models: vec![
                    "claude-opus-4-6".to_string(),
                    "claude-sonnet-4-6".to_string(),
                ],
                five_hour: Some(QuotaWindow {
                    used: BasisPoints(2_500),
                    resets_at_secs: Some(1_765_014_400),
                    window_secs: 18_000,
                }),
                weekly: Some(QuotaWindow {
                    used: BasisPoints(4_000),
                    resets_at_secs: Some(1_765_500_000),
                    window_secs: 604_800,
                }),
            }],
            earned_reset_available: true,
        };

        let ready_account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:work".to_string()),
            label: "work@example.com".to_string(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: Some("/Users/dev/.config/vapor/profiles/claude/work".to_string()),
            readiness: AccountReadiness::Ready,
            usage: Some(ready_usage.clone()),
            active_sessions: 1,
            active_frontier_sessions: 1,
            supports_images: true,
        };

        let limited_account = AccountRecord {
            facets: Default::default(),
            id: AccountId("codex:team".to_string()),
            label: "team@example.com".to_string(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: Some("/Users/dev/.codex".to_string()),
            readiness: AccountReadiness::Limited {
                resets_at_secs: Some(1_765_010_000),
                reason: "5h rate limit reached".to_string(),
            },
            usage: Some(UsageSnapshot {
                observed_at_secs: 1_765_000_050,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::FULL,
                    resets_at_secs: Some(1_765_010_000),
                    window_secs: 18_000,
                }),
                weekly: None,
                groups: vec![],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };

        let held_account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:personal".to_string()),
            label: "personal@example.com".to_string(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: Some("/Users/dev/.claude".to_string()),
            readiness: AccountReadiness::Held {
                reason: "held by operator".to_string(),
            },
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };

        let signed_out_account = AccountRecord {
            facets: Default::default(),
            id: AccountId("antigravity:local".to_string()),
            label: "Antigravity (local)".to_string(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: Some(HostId("macbook-pro".to_string())),
            config_dir: Some("/Users/dev/.gemini/antigravity-cli".to_string()),
            readiness: AccountReadiness::SignedOut,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };

        let lease = Lease {
            token: LeaseToken(7),
            session_id: SessionId("sess-01".to_string()),
            host_id: HostId("macbook-pro".to_string()),
            account_id: AccountId("claude:work".to_string()),
            provider: ProviderKind::Claude,
            tier: ModelTier::Frontier,
            acquired_at_secs: 1_765_000_000,
            expires_at_secs: 1_765_000_300,
        };

        let mut metadata = BTreeMap::new();
        metadata.insert("daemon".to_string(), "vapord".to_string());

        let pool_snapshot = PoolSnapshot {
            generated_at_secs: 1_765_000_120,
            accounts: vec![
                ready_account.clone(),
                limited_account.clone(),
                held_account.clone(),
                signed_out_account.clone(),
            ],
            leases: vec![lease.clone()],
            metadata,
        };

        let claim_reset_response = ClaimResetResponse {
            account_id: AccountId("codex:team".to_string()),
            provider: ProviderKind::Codex,
            status: ClaimResetStatus::Restored,
            reason: Some("redeemed earned reset credit".to_string()),
            reason_code: None,
            claim_url: None,
            source: "native:codex".to_string(),
        };

        let import_accounts_response = ImportAccountsResponse {
            imported: vec![ready_account.clone()],
            skipped: vec![AccountId("claude:personal".to_string())],
            inventory: Vec::new(),
        };

        let task_record = TaskRecord {
            id: "task-01".to_string(),
            prompt: "@vapor fix ci lint failure in http router".to_string(),
            title: "fix-ci-lint".to_string(),
            provider: ProviderKind::Claude,
            cwd: "/Users/dev/src/vapor".to_string(),
            project: "vapor".to_string(),
            rex_session: "vapor".to_string(),
            rex_window: Some("ci".to_string()),
            rex_block: Some("blk-42".to_string()),
            account_id: Some(AccountId("claude:work".to_string())),
            session_id: Some(SessionId("sess-01".to_string())),
            pid: Some(4242),
            state: TaskState::Working,
            headline: "Running on claude:work".to_string(),
            created_at_secs: 1_765_000_000,
            updated_at_secs: 1_765_000_120,
            host_id: None,
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: BTreeMap::new(),
        };

        let dispatch_response = DispatchResponse {
            task: task_record.clone(),
        };

        let focus_task_response = FocusTaskResponse {
            focused_block: true,
            needs_app_activate: false,
            rex_session: "vapor".to_string(),
            rex_window: Some("ci".to_string()),
            rex_block: Some("blk-42".to_string()),
            rex_session_label: Some("vapor".to_string()),
        };

        let project_info = ProjectInfo {
            facets: Default::default(),
            facet_id: String::new(),
            name: "vapor".to_string(),
            path: "/Users/dev/src/vapor".to_string(),
            active_rex_session: true,
            host_id: None,
            worktree_of: None,
        };

        let events = [
            PoolEvent::Snapshot(pool_snapshot.clone()),
            PoolEvent::LeaseAcquired(lease.clone()),
            PoolEvent::LeaseReleased {
                token: LeaseToken(7),
                session_id: SessionId("sess-01".to_string()),
            },
            PoolEvent::AccountUpdated(held_account.clone()),
            PoolEvent::UsageObserved {
                account_id: AccountId("claude:work".to_string()),
                provider: ProviderKind::Claude,
                usage: ready_usage,
            },
            PoolEvent::SessionStarted {
                session_id: SessionId("sess-01".to_string()),
                account_id: AccountId("claude:work".to_string()),
                provider: ProviderKind::Claude,
                cwd: "/Users/dev/src/vapor".to_string(),
                started_at_secs: 1_765_000_000,
            },
            PoolEvent::SessionEnded {
                session_id: SessionId("sess-01".to_string()),
                account_id: AccountId("claude:work".to_string()),
                provider: ProviderKind::Claude,
                cwd: "/Users/dev/src/vapor".to_string(),
                exit_code: 0,
                transcript_path: Some(
                    "/Users/dev/.claude/projects/vapor/sess-01.jsonl".to_string(),
                ),
                duration_secs: 120,
            },
            PoolEvent::LimitHit {
                session_id: SessionId("sess-01".to_string()),
                account_id: AccountId("codex:team".to_string()),
                provider: ProviderKind::Codex,
                reason: "5h rate limit reached".to_string(),
                resolved_by_reset: false,
            },
            PoolEvent::HandoffCommitted(HandoffReceipt {
                session_id: SessionId("sess-01".to_string()),
                swap_epoch: SwapEpoch(1),
                from_account: AccountId("codex:team".to_string()),
                to_account: AccountId("claude:work".to_string()),
                to_provider: ProviderKind::Claude,
                committed_at_secs: 1_765_000_115,
                reason: None,
            }),
            PoolEvent::ResetEligible {
                account_id: AccountId("claude:work".to_string()),
                provider: ProviderKind::Claude,
                claim_url: Some("https://claude.ai/settings/usage".to_string()),
            },
            PoolEvent::TaskUpdated(task_record.clone()),
            PoolEvent::TaskRemoved {
                task_id: "task-01".to_string(),
            },
            PoolEvent::SessionStatus {
                session_id: SessionId("sess-01".to_string()),
                activity: SessionActivity::NeedsYou,
                attention: Some(TaskAttention {
                    kind: AttentionKind::Permission,
                    message: "Allow Bash: cargo test --workspace".to_string(),
                    since_secs: 1_765_000_118,
                }),
                detail: None,
            },
            PoolEvent::SessionTitle {
                session_id: SessionId("sess-01".to_string()),
                title: "Fix CI lint failure".to_string(),
            },
            PoolEvent::ApprovalUpdated(ApprovalRecord {
                approval_id: "sess-01/1".to_string(),
                session_id: SessionId("sess-01".to_string()),
                provider: ProviderKind::Claude,
                account_id: AccountId("claude:work".to_string()),
                kind: ApprovalActionKind::Command,
                summary: "cargo test --workspace".to_string(),
                client_reason: Some("Run the tests after the lint fix".to_string()),
                cwd: "/Users/dev/src/vapor".to_string(),
                state: ApprovalState::Approved,
                judge: Some(ApprovalJudge {
                    provider: ProviderKind::Claude,
                    model: "opus".to_string(),
                    account_id: AccountId("claude:home".to_string()),
                }),
                rationale: Some(
                    "Running the tests is part of the lint fix the person asked for.".to_string(),
                ),
                withdrawn_on: None,
                requested_at_secs: 1_765_000_116,
                decided_at_secs: Some(1_765_000_119),
            }),
        ];

        let mut pool_events = BTreeMap::new();
        for ev in events {
            let wire = serde_json::to_value(&ev).unwrap();
            let prev = pool_events.insert(wire["type"].as_str().unwrap().to_owned(), ev);
            assert!(prev.is_none(), "duplicate PoolEvent variant in fixture");
        }
        assert_eq!(
            pool_events.len(),
            15,
            "all 14 PoolEvent variants must be covered"
        );

        GoldenFixturesV1 {
            health_response: HealthResponse {
                status: "ok".to_string(),
                version: "0.1.0".to_string(),
            },
            pool_snapshot,
            claim_reset_response,
            import_accounts_response,
            task_record,
            dispatch_response,
            focus_task_response,
            project_info,
            pool_events,
        }
    }

    #[test]
    fn golden_json_fixtures_v1_match_byte_for_byte() {
        let fixtures = build_golden_fixtures_v1();
        let mut rendered =
            serde_json::to_string_pretty(&fixtures).expect("serialize golden fixtures");
        rendered.push('\n');

        let decoded: GoldenFixturesV1 =
            serde_json::from_str(&rendered).expect("round-trip golden fixtures");
        assert_eq!(decoded, fixtures);

        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1.json");
        if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
            if let Some(parent) = fixture_path.parent() {
                std::fs::create_dir_all(parent).expect("create fixtures dir");
            }
            std::fs::write(&fixture_path, &rendered).expect("write fixtures/v1.json");
            return;
        }

        let expected = std::fs::read_to_string(&fixture_path).unwrap_or_else(|err| {
            panic!(
                "failed to read {}: {err} (run `UPDATE_FIXTURES=1 cargo test -p vapor-proto` to generate)",
                fixture_path.display()
            )
        });
        assert_eq!(
            rendered,
            expected,
            "vapor-proto golden fixture drift detected in {}; run `UPDATE_FIXTURES=1 cargo test -p vapor-proto` if the schema change is intentional",
            fixture_path.display()
        );
    }

    #[test]
    fn host_summary_and_optional_host_id_round_trip_backward_compatible() {
        let summary = HostSummary {
            host_id: HostId("macbook-pro".to_string()),
            name: "MacBook Pro".to_string(),
            online: true,
            last_seen_secs: 1_765_000_500,
            project_count: 12,
            active_tasks: 3,
        };
        let encoded = serde_json::to_string(&summary).expect("serialize HostSummary");
        let decoded: HostSummary = serde_json::from_str(&encoded).expect("deserialize HostSummary");
        assert_eq!(decoded, summary);

        // Wire payloads without host_id deserialize to None, and None is omitted on serialization.
        let legacy_project = r#"{"name":"vapor","path":"/src/vapor","active_rex_session":false}"#;
        let project: ProjectInfo =
            serde_json::from_str(legacy_project).expect("deserialize legacy ProjectInfo");
        assert_eq!(project.host_id, None);
        let reencoded = serde_json::to_string(&project).expect("serialize ProjectInfo");
        assert!(!reencoded.contains("host_id"));

        let tagged_project = ProjectInfo {
            host_id: Some(HostId("mac-1".to_string())),
            ..project
        };
        let tagged_json = serde_json::to_string(&tagged_project).expect("serialize tagged project");
        assert!(tagged_json.contains(r#""host_id":"mac-1""#));

        let legacy_dispatch = r#"{"prompt":"fix lint"}"#;
        let dispatch: DispatchRequest =
            serde_json::from_str(legacy_dispatch).expect("deserialize legacy DispatchRequest");
        assert_eq!(dispatch.host_id, None);
        assert!(
            !serde_json::to_string(&dispatch)
                .unwrap()
                .contains("host_id")
        );

        let tagged_dispatch = DispatchRequest {
            host_id: Some(HostId("mac-2".to_string())),
            ..dispatch
        };
        let tagged_dispatch_json = serde_json::to_string(&tagged_dispatch).unwrap();
        let decoded_dispatch: DispatchRequest =
            serde_json::from_str(&tagged_dispatch_json).unwrap();
        assert_eq!(decoded_dispatch.host_id, Some(HostId("mac-2".to_string())));
    }

    #[test]
    fn landing_facet_and_inbox_wire_types_round_trip() {
        let mut task = build_golden_fixtures_v1().task_record;
        let facet = serde_json::json!({
            "repo": "vaportown/vapor", "pr": 84,
            "url": "https://github.com/vaportown/vapor/pull/84",
            "phase": "checking", "checks_passed": 3, "checks_total": 5, "merge": false
        });
        task.facets.insert(LANDING_FACET.to_string(), facet.clone());
        let landing = task.landing().unwrap();
        assert_eq!(landing.phase, LandingPhase::Checking);
        assert_eq!((landing.checks_passed, landing.checks_total), (3, 5));
        assert!(!landing.merge && !landing.merge_refused);
        let mut refused = facet.clone();
        refused["merge_refused"] = true.into();
        let read: TaskLanding = serde_json::from_value(refused.clone()).unwrap();
        assert!(read.merge_refused);
        assert_eq!(serde_json::to_value(&read).unwrap(), refused);
        // A facet from before the merge setting was sent is one that merges.
        let mut older = facet.clone();
        older.as_object_mut().unwrap().remove("merge");
        let older: TaskLanding = serde_json::from_value(older).unwrap();
        assert!(older.merge);
        assert_eq!(serde_json::to_value(&older).unwrap()["merge"], true);
        // An empty detail stays off the wire, so the facet reads back byte for byte.
        assert_eq!(serde_json::to_value(&landing).unwrap(), facet);
        let decoded: TaskRecord =
            serde_json::from_str(&serde_json::to_string(&task).unwrap()).unwrap();
        assert_eq!(decoded.landing(), Some(landing.clone()));

        for phase in [
            LandingPhase::Checking,
            LandingPhase::Failed,
            LandingPhase::Merging,
            LandingPhase::Merged,
            LandingPhase::Advisory,
            LandingPhase::Abandoned,
        ] {
            assert_eq!(
                serde_json::to_value(phase).unwrap(),
                serde_json::json!(phase.as_str())
            );
            assert_eq!(
                phase.is_final(),
                matches!(phase, LandingPhase::Merged | LandingPhase::Abandoned)
            );
        }
        // A facet this build cannot read is no landing, never a panic.
        task.facets.insert(
            LANDING_FACET.to_string(),
            serde_json::json!({"phase": "queued"}),
        );
        assert_eq!(task.landing(), None);

        let request: LandRequest = serde_json::from_value(serde_json::json!({
            "repo": "vaportown/vapor", "pr": 84,
            "url": "https://github.com/vaportown/vapor/pull/84",
            "session_id": "wrapper-1"
        }))
        .unwrap();
        assert!(!request.merge && !request.types_lines);
        assert_eq!(request.session_id, Some(SessionId("wrapper-1".into())));
        assert_eq!(request.task_id, None);
        assert_eq!(request.expected_head_sha, None);
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(encoded.get("task_id"), None);
        assert_eq!(encoded.get("types_lines"), None);
        assert_eq!(encoded.get("expected_head_sha"), None);
        assert_eq!(
            serde_json::from_value::<LandRequest>(encoded).unwrap(),
            request
        );

        let response = LandResponse {
            landing: LandingRecord {
                id: "land-1".into(),
                repo: landing.repo,
                pr: landing.pr,
                url: landing.url,
                phase: LandingPhase::Failed,
                checks_passed: 3,
                checks_total: 5,
                detail: "build failed".into(),
                merge: true,
                merge_method: MergeMethod::Squash,
                head_sha: Some("0123abcd".into()),
                sessions: vec!["record-1".into()],
                merge_queued: false,
                merge_recall: Some(MergeRecall::Recalled),
                cancelling: false,
                cannot_message: true,
                created_at_secs: 10,
                updated_at_secs: 20,
            },
            created: true,
        };
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["landing"]["merge_recall"], "recalled");
        assert_eq!(encoded["landing"]["cannot_message"], true);
        assert_eq!(encoded["landing"].get("merge_queued"), None);
        assert_eq!(encoded["landing"]["phase"], "failed");
        assert_eq!(encoded["landing"]["detail"], "build failed");
        assert_eq!(encoded["landing"]["pr"], 84);
        assert_eq!(
            serde_json::from_value::<LandResponse>(encoded).unwrap(),
            response
        );

        let message = InboxMessage {
            id: "landing/land-1/failed/0123abcd/1".into(),
            text: "A check failed.".into(),
            ..InboxMessage::default()
        };
        let encoded = serde_json::to_string(&Some(&message)).unwrap();
        assert_eq!(
            serde_json::from_str::<Option<InboxMessage>>(&encoded).unwrap(),
            Some(message)
        );
        assert_eq!(
            serde_json::from_str::<Option<InboxMessage>>("null").unwrap(),
            None
        );
        let settle: InboxSettle = serde_json::from_str(r#"{"outcome":"sent"}"#).unwrap();
        assert_eq!(settle.outcome, InboxSettle::SENT);
    }

    #[test]
    fn a_session_id_says_when_its_wrapper_began() {
        let id = SessionId::new(25047, 1_798_026_219);
        assert_eq!(id.0, "vapor-25047-1798026219");
        assert_eq!(id.began(), Some(1_798_026_219));
        for other in ["", "vapor-", "vapor-25047", "vapor-25047-", "mission-1-2"] {
            assert_eq!(SessionId(other.into()).began(), None);
        }
    }

    #[test]
    fn switch_attempt_rejected_has_a_stable_wire_shape() {
        let full = SwitchAttemptRejected {
            session_id: SessionId("sess-01".into()),
            swap_epoch: SwapEpoch(2),
            attempt: 3,
            from_account: AccountId("codex:work".into()),
            from_provider: ProviderKind::Codex,
            account_id: AccountId("codex:backup".into()),
            provider: ProviderKind::Codex,
            stage: SwitchAttemptStage::Admission,
            reason: SwitchAttemptReason::Asks,
            question: Some(SwitchStartQuestion::Folder),
            elapsed_ms: 4_250,
            at_secs: 1_800_000_001,
            same_conversation: Some(true),
            opening_history: Some(true),
            screen: Some(SwitchScreenState::WorkspaceTrustDialog),
            blocker: Some(SwitchAttemptBlocker::FolderQuestion),
            has_text: Some(true),
            frame_complete: Some(true),
            drawn_since_resize: Some(false),
            exit_code: Some(0),
        };
        let event = PoolEvent::SwitchAttemptRejected(full.clone());
        assert!(!event.is_host_local());
        let encoded = serde_json::to_value(&event).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "type": "switch_attempt_rejected",
                "session_id": "sess-01",
                "swap_epoch": 2,
                "attempt": 3,
                "from_account": "codex:work",
                "from_provider": "codex",
                "account_id": "codex:backup",
                "provider": "codex",
                "stage": "admission",
                "reason": "asks",
                "question": "folder",
                "elapsed_ms": 4250,
                "at_secs": 1800000001u64,
                "same_conversation": true,
                "opening_history": true,
                "screen": "workspace_trust_dialog",
                "blocker": "folder_question",
                "has_text": true,
                "frame_complete": true,
                "drawn_since_resize": false,
                "exit_code": 0
            })
        );
        assert_eq!(serde_json::from_value::<PoolEvent>(encoded).unwrap(), event);

        let minimal = SwitchAttemptRejected {
            session_id: SessionId("sess-01".into()),
            swap_epoch: SwapEpoch(0),
            attempt: 1,
            from_account: AccountId("claude:a".into()),
            from_provider: ProviderKind::Claude,
            account_id: AccountId("claude:b".into()),
            provider: ProviderKind::Claude,
            stage: SwitchAttemptStage::Select,
            reason: SwitchAttemptReason::SignedOut,
            question: None,
            elapsed_ms: 15,
            at_secs: 1_800_000_002,
            same_conversation: None,
            opening_history: None,
            screen: None,
            blocker: None,
            has_text: None,
            frame_complete: None,
            drawn_since_resize: None,
            exit_code: None,
        };
        let encoded_min = serde_json::to_value(&minimal).unwrap();
        for omitted in [
            "question",
            "same_conversation",
            "opening_history",
            "screen",
            "blocker",
            "has_text",
            "frame_complete",
            "drawn_since_resize",
            "exit_code",
        ] {
            assert_eq!(encoded_min.get(omitted), None, "{omitted}");
        }
        assert_eq!(
            serde_json::from_value::<SwitchAttemptRejected>(encoded_min).unwrap(),
            minimal
        );

        let future: SwitchAttemptRejected = serde_json::from_value(serde_json::json!({
            "session_id": "sess-01",
            "from_account": "codex:a",
            "from_provider": "codex",
            "account_id": "codex:b",
            "provider": "codex",
            "stage": "future_stage",
            "reason": "future_reason",
            "question": "future_question",
            "elapsed_ms": 10,
            "at_secs": 10,
            "screen": "future_screen",
            "blocker": "future_blocker"
        }))
        .unwrap();
        assert_eq!(future.stage, SwitchAttemptStage::Unknown);
        assert_eq!(future.reason, SwitchAttemptReason::Unknown);
        assert_eq!(future.question, Some(SwitchStartQuestion::Unknown));
        assert_eq!(future.screen, Some(SwitchScreenState::Other));
        assert_eq!(future.blocker, Some(SwitchAttemptBlocker::Unknown));
        assert_eq!(LiveActivity::Switching.label(), SWITCHING_LOGIN);
    }

    #[test]
    fn facets_round_trip() {
        let mut task = build_golden_fixtures_v1().task_record;
        task.facets.insert(
            "session-art".to_string(),
            serde_json::json!({
                "icon_sha256": "0123456789abcdef",
                "fallback_glyph": "󰚩",
                "accent_hex": "#e85d2a"
            }),
        );
        let encoded_task = serde_json::to_string(&task).unwrap();
        assert!(encoded_task.contains(r#""facets":{"session-art":"#));
        let decoded_task: TaskRecord = serde_json::from_str(&encoded_task).unwrap();
        assert_eq!(decoded_task, task);
        assert_eq!(task.landing(), None);
    }
}
