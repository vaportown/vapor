// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local measurements accept numbers and fixed outcomes only. Identity is a
//! separate, installation-scoped lookup key and never part of the payload.

use serde::{Deserialize, Serialize};
pub use vapor_proto::WithdrawalEvent;

#[derive(Default, Clone, Copy, Debug)]
pub struct Scope<'a> {
    pub session: Option<&'a str>,
    pub mission: Option<&'a str>,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
    pub client: Option<&'a str>,
}

impl Scope<'_> {
    // spec[impl health.sample.evidence]
    // The Mission is known at submission. Other filters can exclude failures
    // that happened before a wrapper attached or a client reported output.
    pub(super) fn covers_dispatch_failures(self) -> bool {
        self.session.is_none()
            && self.harness.is_none()
            && self.model.is_none()
            && self.client.is_none()
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccountOutcome {
    Verified,
    Refused,
    Failed,
    Unconfirmed,
    WrongAccount,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SwitchOutcome {
    Continued,
    Failed,
    Exhausted,
    Withdrawn,
    Unconfirmed,
}

/// Extra facts about an attempt. Keep the v1 timing payload readable
/// during an upgrade, including after a rollback.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SwitchDetails {
    pub startup_retry: bool,
    pub original: Option<OriginalChange>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OriginalChange {
    FailedAtLimit,
    Rewritten,
}

/// First actionable signal, before any retries or later corroboration.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum LimitSignal {
    Picker,
    Screen,
    Transcript,
}

/// Presence of verified fields, never their values. A first turn can hit
/// a limit before there is any answer to save.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SavedContext {
    RequestAndAnswer,
    RequestOnly,
    AnswerOnly,
    Neither,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryEvidence {
    Limit(LimitSignal),
    Handoff(SavedContext),
}

/// Automatic recovery has no free-text fields. An attempt and all its
/// retries share an operation key specific to this local capture interval.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    LimitCheck,
    Resume,
    Recap,
    Transient,
    Followup,
    RecapReview,
    Question,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryOutcome {
    Waiting,
    Retrying,
    Submitted,
    Verified,
    Started,
    Done,
    NeedsPerson,
    Cleared,
    Withdrawn,
    Withheld,
    Limited,
    Capped,
    Unconfirmed,
    Unavailable,
    TimedOut,
    Failed,
    AnswersTooLong,
}

impl RecoveryOutcome {
    /// Only observed technical failures and confirmed results have a rate.
    /// An exhausted login, safety stop or person taking over is separate.
    pub(super) fn problem(self) -> Option<bool> {
        match self {
            Self::Verified | Self::Started | Self::Done | Self::NeedsPerson => Some(false),
            Self::Unconfirmed | Self::TimedOut | Self::Unavailable | Self::Failed => Some(true),
            Self::Waiting
            | Self::Retrying
            | Self::Submitted
            | Self::Cleared
            | Self::Withdrawn
            | Self::Withheld
            | Self::AnswersTooLong
            | Self::Limited
            | Self::Capped => None,
        }
    }

    fn stage(self) -> i64 {
        match self {
            Self::Waiting => 1,
            Self::Retrying => 2,
            Self::Submitted => 3,
            // An exact response can arrive after a provisional miss. Keep
            // final outcomes above the miss so a replay cannot reverse it.
            Self::Unconfirmed => 4,
            _ => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    pub kind: RecoveryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<RecoveryEvidence>,
    pub outcome: RecoveryOutcome,
    pub retried: bool,
    /// The same submission was once unconfirmed. No additional Enter
    /// or retry is implied. Older samples have no such field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirmed_late: bool,
    pub elapsed_ms: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    Auto,
    Review,
    Off,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOutcome {
    Reviewing,
    Approved,
    Escalated,
    Answered,
    Declined,
    Withdrawn,
    Failed,
}

/// Why a request reached the person. No command, path, explanation, or
/// arbitrary reason leaves the approval state machine.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ReviewCause {
    Disabled,
    ReviewOnly,
    FixedRule,
    Unreadable,
    JudgeAsked,
    JudgeUnavailable,
    JudgeTimeout,
    DeliveryFailed,
    ClientIgnored,
    RepeatedRequest,
    PersonTookOver,
}

impl ReviewCause {
    pub(super) fn technical(self) -> bool {
        use ReviewCause::*;
        matches!(
            self,
            JudgeUnavailable | JudgeTimeout | DeliveryFailed | ClientIgnored
        )
    }
}

/// Why the wrapper could not verify what the client displayed.
/// Missing observations remain distinct from other observed limits.
// spec[impl health.sample.evidence]
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum UnreadableReason {
    WrapLimit,
    HiddenLines,
    Other,
    Unmeasured,
}

/// Where Vapor observed the request. A handoff can occur on either path.
#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSource {
    Terminal,
    NativeHook,
    #[default]
    Unmeasured,
}

#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewDetails {
    pub source: ReviewSource,
    pub startup: Option<vapor_proto::session_approval::ReviewerStartup>,
}

/// Keep only measured intervals. A stage that never ran has no duration.
// spec[impl health.sample.evidence]
#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewTiming {
    pub queue_ms: Option<u64>,
    pub lookup_ms: Option<u64>,
    pub judge_ms: Option<u64>,
    pub verdict_delivery_ms: Option<u64>,
    pub verdict_to_write_ms: Option<u64>,
    pub request_to_write_ms: Option<u64>,
    pub acceptance_ms: Option<u64>,
    pub withdrawn_ms: Option<u64>,
    pub answer_expired: bool,
    // Older clients read the timing JSON with deny_unknown_fields.
    #[serde(skip)]
    pub withdrawn_on: Option<WithdrawalEvent>,
    #[serde(skip)]
    pub unreadable_reason: Option<UnreadableReason>,
    #[serde(skip)]
    pub details: ReviewDetails,
}

impl ReviewOutcome {
    // spec[impl health.review.outcomes]
    /// In Auto, count a handoff once, even if a later update records approval.
    /// A request that disappeared before either event has no decision.
    pub(super) fn intervention(self, reached_person: bool) -> Option<bool> {
        if reached_person {
            Some(true)
        } else if self == Self::Approved {
            Some(false)
        } else {
            None
        }
    }

    /// Compare requests with a recorded closure. An open handoff or a
    /// legacy failure without a final answer tells us nothing about withdrawal.
    pub(super) fn withdrawal(self) -> Option<bool> {
        match self {
            Self::Withdrawn => Some(true),
            Self::Approved | Self::Answered | Self::Declined => Some(false),
            Self::Reviewing | Self::Escalated | Self::Failed => None,
        }
    }

    /// An escalation can be correct. A failed attempt stays a failure even
    /// after someone else answers the request. An unattempted review cannot
    /// contribute a success to the denominator.
    pub(super) fn technical_failure(
        self,
        mode: ReviewMode,
        cause: Option<ReviewCause>,
    ) -> Option<bool> {
        use ReviewCause::*;
        if mode == ReviewMode::Off || self == Self::Reviewing {
            return None;
        }
        if self == Self::Failed {
            return Some(true);
        }
        match cause {
            Some(reason) if reason.technical() => Some(true),
            Some(JudgeAsked | ReviewOnly) if self != Self::Withdrawn => Some(false),
            Some(Disabled | FixedRule | Unreadable | RepeatedRequest | PersonTookOver) => None,
            None if matches!(self, Self::Approved | Self::Declined) => Some(false),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DispatchOutcome {
    Rejected,
    Failed,
    Unconfirmed,
    Attached,
    Output,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    User,
    System,
    Unknown,
}

/// Bounds within which a measured event occurred. The native time
/// source may have coarser precision than the reported duration.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Interval {
    pub lower: u64,
    pub upper: u64,
}

/// Only durations. Never store call IDs, names, arguments, or results.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TurnClock {
    pub tool_ms: u64,
    pub overlap_ms: u64,
    pub turn_ms: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
// Keep the tag outside the payload. Decoding up to a full observation
// window can go directly into each variant without a generic value tree.
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Sample {
    Recovery(Recovery),
    AccountChange {
        outcome: AccountOutcome,
        elapsed_ms: u64,
        check_ms: Option<u64>,
        authentication_ms: Option<u64>,
        verification_ms: Option<u64>,
    },
    ClientTurn {
        first_token_at_ms: Option<Interval>,
        /// A response attributed to the Codex reviewer, never a decision.
        #[serde(skip)]
        codex_review: bool,
        first_token_ms: Option<u64>,
        api_ms: Option<u64>,
        output_tokens: Option<u64>,
    },
    Switch {
        outcome: SwitchOutcome,
        elapsed_ms: u64,
        selection_ms: Option<u64>,
        preparation_ms: Option<u64>,
        admission_ms: Option<u64>,
        attempts: u64,
        #[serde(skip)]
        details: SwitchDetails,
    },
    Approval {
        outcome: ReviewOutcome,
        mode: ReviewMode,
        reached_person: bool,
        #[serde(default)]
        cause: Option<ReviewCause>,
        review_ms: Option<u64>,
        person_ms: Option<u64>,
        // Stored beside the v1 payload because older readers reject unknown fields.
        #[serde(skip)]
        timing: Option<ReviewTiming>,
    },
    Dispatch {
        outcome: DispatchOutcome,
        admission_ms: Option<u64>,
        pane_ms: Option<u64>,
        wrapper_ms: Option<u64>,
        received_at_ms: Option<u64>,
        client_to_host_ms: Option<u64>,
        first_model_output_ms: Option<Interval>,
    },
    Work {
        tool_ms: u64,
        model_ms: u64,
        unknown_ms: u64,
    },
    Generation {
        output_tokens: u64,
        generation_ms: u64,
        // Keep the strict v1 payload readable by older clients.
        #[serde(skip)]
        clock: Option<TurnClock>,
    },
    Fuel {
        purpose: Purpose,
        microfuel: u64,
    },
}

impl Sample {
    /// Only advance a request. Replayed initial events and repeated endings
    /// must never overwrite a decision or increase the denominator.
    pub(super) fn stage(&self) -> (&'static str, i64) {
        match self {
            Self::Recovery(progress) => ("recovery", progress.outcome.stage()),
            Self::AccountChange { .. } => ("account", 1),
            Self::ClientTurn { .. } => ("client_turn", 1),
            Self::Switch { outcome, .. } => (
                "switch",
                if *outcome == SwitchOutcome::Unconfirmed {
                    1
                } else {
                    2
                },
            ),
            Self::Approval { outcome, .. } => (
                "approval",
                match outcome {
                    ReviewOutcome::Reviewing => 1,
                    ReviewOutcome::Escalated => 2,
                    _ => 3,
                },
            ),
            Self::Dispatch { outcome, .. } => (
                "dispatch",
                match outcome {
                    DispatchOutcome::Unconfirmed => 1,
                    DispatchOutcome::Attached => 2,
                    _ => 3,
                },
            ),
            Self::Work { .. } => ("work", 1),
            Self::Generation { .. } => ("generation", 1),
            Self::Fuel { .. } => ("fuel", 1),
        }
    }
}
