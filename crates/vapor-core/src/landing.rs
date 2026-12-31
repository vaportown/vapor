// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Landing: the decisions `vapord` takes while it watches a pushed pull request.
//!
//! [`step`] is a pure reducer. The daemon reads the forge, hands what it read to
//! `step` as an [`Observation`], carries out the [`Effect`]s it returns, and stores
//! the [`LandingState`]. Nothing here reads a clock, a file, or the network, so the
//! simulator replays any sequence of observations against the same code.
//!
//! The rules, in the order `step` applies them to a poll:
//!
//! 1. A final phase (`merged`, `abandoned`) changes nothing and returns no effects.
//! 2. A new head commit or base branch clears the previous checks and returns
//!    the landing to `checking`.
//! 3. A merged pull request is reported once. It is `advisory` while checks still
//!    run, for at most [`ADVISORY_SECS`], and `merged` after.
//! 4. A pull request closed without merging, or a landing older than
//!    [`MAX_AGE_SECS`], is `abandoned`.
//! 5. Any failed or cancelled check on the head commit, required or not, makes the
//!    landing `failed` until the head commit or base branch changes.
//! 6. A check that asks for action, or a workflow that needs it, keeps the watch
//!    open. Otherwise the landing allows [`NO_CHECKS_SECS`] for checks to appear on
//!    a new or unblocked head.
//! 7. The merge is queued once every member of the required set passed, and never
//!    for a draft, a blocking review, a pull request labelled [`HOLD_LABEL`],
//!    or a landing registered to watch only.
//!
//! A cancelled landing whose own queued merge the forge took returns
//! [`Effect::RecallMerge`] and stays open until the daemon reports what became
//! of the merge as [`Observation::Recall`]. The landing then ends: `merged` when
//! the pull request merged first, with the message a merge sends, and
//! `abandoned` otherwise.
//!
//! Every effect is safe to carry out twice, so the daemon carries the effects out
//! before it stores the state: a crash between the two repeats them.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use vapor_proto::{LandingPhase, MergeMethod, MergeRecall, TaskLanding};

/// A head commit with no check after this long is never merged.
pub const NO_CHECKS_SECS: u64 = 300;
/// A landing older than this is abandoned.
pub const MAX_AGE_SECS: u64 = 24 * 60 * 60;
/// How long to wait before retrying a failed landing step.
pub const RETRY_SECS: u64 = 30;
/// Time asleep or stopped consumes no withdrawal attempts.
pub const RECALL_LIMIT: u64 = 120;
pub const MERGE_QUEUE_WARNING: &str = "GitHub's merge queue already has this pull request. Take it out of the queue there to stop the merge.";
/// The longest a merged pull request is watched for checks that still run.
pub const ADVISORY_SECS: u64 = 3 * 60 * 60;
/// How many times one head commit's merge is queued before the landing gives up on it.
pub const MERGE_ATTEMPTS: u32 = 3;
/// The label that keeps a pull request from being merged.
pub const HOLD_LABEL: &str = "hold";
pub const HELD: &str = "held by the hold label";
/// A watch with passing checks and no merge request.
pub const CHECKS_PASSED: &str = "checks passed";
pub const DRAFT: &str = "draft";
pub const MERGE_REFUSED: &str = "the merge could not be queued";
pub const MERGE_MISSING: &str = "GitHub reports neither auto-merge nor a queue entry";
pub const MERGE_RECHECK: &str = "checking the merge request again";

/// The longest name [`sanitize_check_name`] returns, in bytes. A line typed into a
/// session carries the whole name, so the daemon's line budget counts on this.
pub const CHECK_NAME_MAX: usize = 80;

/// The latest results for a commit whose landing remains failed.
pub const RERUN_PENDING: &str = "checks running after a failure";
/// All reported checks passed or skipped, including a pass for the original failure.
pub const RERUN_PASSED: &str = "checks passed after a failure";
pub const RERUN_CONFLICT: &str =
    "checks passed after a failure, but the branch has merge conflicts";
pub const FAILED_WATCH: &str = "This watch cannot request a merge for that commit and base. Review any new commit or base before requesting a merge.";
/// [land.commit] Use the same conditions before and after checks complete.
pub const WATCH_NEXT: &str = "Resume the original request. CI notices leave its goal unchanged. Check project rules and `vapor land preference <url>`. For a requested merge, verify permission and review of this commit and base before marking a draft ready. Then run `vapor land --merge <url> --head <commit> --base <branch>` with the full URL and commit ID.";
/// Some results needed to confirm a recovery are missing.
pub const RERUN_INCOMPLETE: &str = "earlier failure · results incomplete";

const MERGED_KEY: &str = "merged";
const ADVISORY_FAILED_KEY: &str = "advisory_failed";
const NO_CHECKS_KEY: &str = "no_checks";
/// The detail of a landing whose pull request has merge conflicts.
pub const CONFLICTING: &str = "has merge conflicts";
/// GitHub may report this on a workflow before a check exists.
pub const WORKFLOW_ACTION: &str = "GitHub Actions reports action_required";
/// How the detail starts while a check asks a person for something.
pub const CHECK_ACTION: &str = "action requested by ";
/// The detail of a landing that ended because [`MAX_AGE_SECS`] passed.
const TIMED_OUT: &str = "timed out after 24 hours";

/// The forge's summary of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Pass,
    Fail,
    Pending,
    /// The check ended by asking a person for something, such as a sign-off or an
    /// approval.
    ActionRequired,
    Skipping,
    Cancel,
}

impl Bucket {
    /// Reads the forge's word. A word this build does not know counts as pending:
    /// it neither passes a check nor fails it.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "pass" => Self::Pass,
            "fail" => Self::Fail,
            "action_required" => Self::ActionRequired,
            "skipping" => Self::Skipping,
            "cancel" => Self::Cancel,
            _ => Self::Pending,
        }
    }

    /// Whether the check failed. A cancelled check counts as failed.
    #[must_use]
    pub fn failed(self) -> bool {
        matches!(self, Self::Fail | Self::Cancel)
    }

    fn passed_or_skipped(self) -> bool {
        matches!(self, Self::Pass | Self::Skipping)
    }
}

/// One check on the head commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub bucket: Bucket,
    /// The workflow the check belongs to, empty for a status another service posted.
    #[serde(default)]
    pub workflow: String,
    /// The forge's page for the check, empty when it has none.
    #[serde(default)]
    pub link: String,
}

/// The commit and its checks, including which ones GitHub requires for this pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitChecks {
    pub sha: String,
    pub checks: Vec<Check>,
    pub required: Vec<String>,
}

impl CommitChecks {
    /// Seeing the same head twice doesn't rule out an intervening push.
    #[must_use]
    pub fn into_poll(self, pr: PrView) -> Observation {
        if self.sha.is_empty() || self.sha != pr.head_sha {
            return Observation::ForgeError;
        }
        Observation::Poll {
            pr,
            checks: self.checks,
            required: self.required,
        }
    }
}

/// Why an open pull request still needs a reviewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBlock {
    ChangesRequested,
    Required,
}

impl ReviewBlock {
    #[must_use]
    pub fn detail(self) -> &'static str {
        match self {
            Self::ChangesRequested => "a reviewer requested changes",
            Self::Required => "GitHub requires an approving review",
        }
    }
}

/// Whether a pull request is open, closed without merging, or merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

/// What one read of the pull request found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrView {
    pub state: PrState,
    pub draft: bool,
    /// The case-sensitive destination branch on the forge.
    #[serde(default)]
    pub base_ref: String,
    /// The head commit. An empty one makes the poll count as a forge error.
    pub head_sha: String,
    /// Resulting commit reported by the forge after a merge. It may differ from the head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    /// The forge already holds a queued merge for this pull request.
    #[serde(default)]
    pub auto_merge: bool,
    /// GitHub can clear autoMergeRequest when the merge queue takes over.
    #[serde(default)]
    pub in_merge_queue: bool,
    /// Whether the branch has merge conflicts with its base. `None` while GitHub works it
    /// out, which it does again each time the base moves: that cannot clear a conflict on
    /// the same commit and base.
    #[serde(default)]
    pub conflicting: Option<bool>,
    /// An Actions run needs attention before GitHub publishes its checks.
    #[serde(default)]
    /// A missing read cannot clear a hold on the same commit and base.
    pub action_required: Option<bool>,
    /// A review decision that prevents a new merge request.
    #[serde(default)]
    pub review: Option<ReviewBlock>,
}

impl PrView {
    /// An enable reply must describe the commit we asked GitHub to merge.
    #[must_use]
    pub fn still_queued(&self, sha: &str) -> bool {
        self.state == PrState::Open && self.auto_merge && !sha.is_empty() && self.head_sha == sha
    }

    /// A push can keep the same request, and a person can replace it on
    /// the same commit. Only the saved enable event proves ownership.
    #[must_use]
    pub fn can_recall(&self, saved: Option<&str>, current: Option<&str>) -> bool {
        self.state != PrState::Merged
            && self.auto_merge
            && !self.in_merge_queue
            && saved.is_some_and(|id| !id.is_empty())
            && saved == current
    }
}

/// What the daemon learned since the last step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observation {
    /// One complete read: the pull request, the checks on its head commit, and the
    /// names the forge calls required (empty when the repository requires none).
    Poll {
        pr: PrView,
        checks: Vec<Check>,
        required: Vec<String>,
    },
    /// A withdrawal confirmed the merge, but the checks could not be read.
    MergeConfirmed { head_sha: String },
    /// The forge could not be read. Never a check failure.
    ForgeError,
    /// The forge refused the [`Effect::QueueMerge`] for `sha`.
    MergeFailed { sha: String },
    /// The person or the session cancelled the landing.
    Cancelled,
    /// What became of the merge an [`Effect::RecallMerge`] asked to withdraw.
    Recall(MergeRecall),
    /// GitHub reported a merge before cancellation took effect.
    RecallMerged { head_sha: String },
}

/// The kind of message a landing sends to its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyKind {
    /// A watch reached passing checks without a merge request.
    ChecksPassed,
    /// A hold or draft prevents a merge after checks pass.
    Prerequisite,
    /// A check failed on the head commit.
    Failed,
    /// Checks finished again on a commit that this watch cannot merge.
    Rerun,
    /// The pull request merged.
    Merged,
    /// A check failed after the pull request merged.
    AdvisoryFailed,
    /// The head commit has no checks, so the landing gave up.
    NoChecks,
    /// The forge refused the merge [`MERGE_ATTEMPTS`] times.
    MergeFailed,
    /// The pull request has merge conflicts with its base branch.
    Conflicting,
    /// The workflow needs attention and may resume on the same commit.
    WorkflowAction,
    /// A check asks a person for something and may pass on the same commit.
    CheckAction,
}

impl NotifyKind {
    /// The word message keys use.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChecksPassed => "checks_passed",
            Self::Prerequisite => "prerequisite",
            Self::Failed => "failed",
            Self::Rerun => "rerun",
            Self::Merged => MERGED_KEY,
            Self::AdvisoryFailed => ADVISORY_FAILED_KEY,
            Self::NoChecks => NO_CHECKS_KEY,
            Self::MergeFailed => "merge_failed",
            Self::Conflicting => "conflicting",
            Self::WorkflowAction => "workflow_action",
            Self::CheckAction => "check_action",
        }
    }
}

/// A response format for the same delivery. It grants no new work or permission.
pub const MERGE_SUMMARY: &str = " If this completes the whole request and your last answer left it open, give one short final summary with the result, links, and verification. Skip a recap you already gave.";

/// The line that reports pull requests as merged, each named by its label, such
/// as `owner/name#84`.
#[must_use]
pub fn merged_line(labels: &[String]) -> String {
    match labels {
        [] => String::new(),
        [one] => format!("Pull request {one} merged."),
        [one, two] => format!("Pull requests {one} and {two} merged."),
        [rest @ .., last] => format!("Pull requests {}, and {last} merged.", rest.join(", ")),
    }
}

/// Whether `line` is one that [`merged_line`] writes, and says nothing else. It
/// is written again from its labels, so a line that adds a failed check or a
/// task to the merge never passes.
#[must_use]
pub fn is_merged_line(line: &str) -> bool {
    let labels: Vec<String> = line
        .split([' ', ','])
        .filter(|word| word.contains('#'))
        .map(str::to_owned)
        .collect();
    !labels.is_empty() && merged_line(&labels) == line
}

/// The first segment of the key a landing's message is stored under in the
/// session inbox, which the inbox records as the message's source.
pub const MESSAGE_SOURCE: &str = "landing";

/// The key a landing's message is stored under in the session inbox:
/// `landing/<landing id>/<key>`, where `key` is the one [`Effect::Notify`] named.
#[must_use]
pub fn message_key(landing_id: &str, key: &str) -> String {
    format!("{MESSAGE_SOURCE}/{landing_id}/{key}")
}

/// Splits a key [`message_key`] made into the landing's id and the key of its line.
/// `None` for a key no landing made.
#[must_use]
pub fn split_message_key(id: &str) -> Option<(&str, &str)> {
    id.strip_prefix(MESSAGE_SOURCE)?
        .strip_prefix('/')?
        .split_once('/')
        .filter(|(landing, key)| !landing.is_empty() && !key.is_empty())
}

/// What a line reports, read back from the key [`Effect::Notify`] named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line<'a> {
    ChecksPassed {
        sha: &'a str,
    },
    Prerequisite {
        sha: &'a str,
    },
    /// A check failed on commit `sha`.
    Failed {
        sha: &'a str,
    },
    Rerun {
        sha: &'a str,
    },
    /// The forge refused or dropped this merge request on commit `sha`.
    MergeFailed {
        sha: &'a str,
        request: u64,
    },
    /// Commit `sha` has merge conflicts with its base branch.
    Conflicting {
        sha: &'a str,
    },
    WorkflowAction {
        sha: &'a str,
    },
    /// A check asks for action on commit `sha`.
    CheckAction {
        sha: &'a str,
    },
    Merged,
    AdvisoryFailed,
    NoChecks,
}

// Original keys have no counter. A counter only appears after a retarget.
fn notice_version(key: &str) -> Option<(&str, u64)> {
    match key.split_once("/base/") {
        Some((key, n)) => Some((key, n.parse().ok()?)),
        None => Some((key, 0)),
    }
}

impl<'a> Line<'a> {
    /// The line sent under `key`, or `None` for a key this build does not send.
    #[must_use]
    pub fn parse(key: &'a str) -> Option<Self> {
        let failed = NotifyKind::Failed.as_str();
        let merge_failed = NotifyKind::MergeFailed.as_str();
        let conflicting = NotifyKind::Conflicting.as_str();
        let (key, _) = notice_version(key)?;
        match key.split_once('/') {
            Some((kind, sha)) if kind == NotifyKind::ChecksPassed.as_str() => {
                Some(Self::ChecksPassed { sha })
            }
            Some((kind, sha)) if kind == NotifyKind::Prerequisite.as_str() => {
                Some(Self::Prerequisite { sha })
            }
            Some((kind, sha)) if kind == failed => Some(Self::Failed { sha }),
            Some(("rerun", rest)) => rest.split_once('/').map(|(sha, _)| Self::Rerun { sha }),
            Some((kind, rest)) if kind == NotifyKind::CheckAction.as_str() => rest
                .split_once('/')
                .map(|(sha, _)| Self::CheckAction { sha }),
            Some((kind, rest)) if kind == merge_failed => {
                let (sha, request) = match rest.split_once("/request/") {
                    Some((sha, n)) => (sha, n.parse().ok()?),
                    None => (rest, 0),
                };
                Some(Self::MergeFailed { sha, request })
            }
            Some((kind, sha)) if kind == conflicting => Some(Self::Conflicting { sha }),
            Some((kind, sha)) if kind == NotifyKind::WorkflowAction.as_str() => {
                Some(Self::WorkflowAction { sha })
            }
            Some(_) => None,
            None => match key {
                MERGED_KEY => Some(Self::Merged),
                ADVISORY_FAILED_KEY => Some(Self::AdvisoryFailed),
                NO_CHECKS_KEY => Some(Self::NoChecks),
                _ => None,
            },
        }
    }
}

/// What becomes of a queued line when its session's wrapper asks for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineFate {
    /// True as the landing stands, and the newest such line of its landing: type it.
    Type,
    /// The step that sent it is not stored yet, an unsettled poll cannot confirm a
    /// queued retry result or a conflict, or it is about a check that asked for action
    /// and no check asks at the moment. Leave it queued for a later ask.
    Wait,
    /// True, and a newer true line of the same landing says more. Never typed.
    Superseded,
    /// No longer true: its commit is not the head, the landing moved on or is
    /// gone, or the step that sent it will never be taken again. Never typed.
    Stale,
}

/// What the daemon knows, when a line is asked for, of the landing it came from.
#[derive(Debug, Clone, Copy)]
pub enum LandingNow<'a> {
    /// No landing has the id: it was pruned, or a new registration replaced it.
    Gone,
    /// The stored state is one this build cannot read, so no line can be judged.
    Unreadable,
    Stored(&'a LandingState),
}

/// Judges the lines one landing queued for one wrapper session, given in the
/// order they were queued by the key [`Effect::Notify`] named, and returns a fate
/// for each, in the same order.
///
/// A line is typed only when it is true of the stored state when it is asked
/// for. A failure names the head commit, and the landing is `failed` on it,
/// merged with that failure still present on the merged commit (the failure is
/// then the one report of a check that failed on the merged commit), or ended
/// on it when 24 hours passed. A pre-merge failure that was rerun and passed
/// before the merge is stale. A refused merge names the head commit of a
/// landing that is `checking`, or that ended on it when 24 hours passed. A
/// conflict names the head commit too, and was GitHub's last answer on it.
/// While GitHub works out again whether the branch merges, or holds it in a merge
/// queue, a line that names the conflict waits. Every other line was sent by a
/// step the state records.
/// Of the lines that are true, only the newest is typed: a merge says more than
/// a refused merge before it, and a failure after the merge says more than the
/// merge. A failure on the merged commit is the exception: the merge does not
/// say it, so both are typed. A check that asks for action and a held workflow are
/// two more: no other line says either, so each is typed beside the newest of the
/// rest. While no check asks, a request waits, since a check that asks once more
/// sends nothing new.
///
/// A line the stored state does not record as sent comes from a step that is
/// still being stored, or from one the daemon lost by stopping before it stored
/// it. Such a line waits while the landing runs, since the step that repeats it
/// sends nothing new under the same key, and is stale once the landing is over.
/// With unreadable state, passing checks wait for confirmation. Other lines
/// count as true. Once the landing is gone, only a merge can be typed.
/// A failure or its log may be out of date.
#[must_use]
pub fn judge_lines(keys: &[&str], now: LandingNow<'_>) -> Vec<LineFate> {
    let mut kept = None;
    let mut fates: Vec<LineFate> = match now {
        LandingNow::Gone => keys
            .iter()
            .map(|key| match Line::parse(key) {
                Some(Line::Merged) => LineFate::Type,
                _ => LineFate::Stale,
            })
            .collect(),
        LandingNow::Unreadable => keys
            .iter()
            .map(|key| match Line::parse(key) {
                Some(Line::ChecksPassed { .. } | Line::Prerequisite { .. }) => LineFate::Wait,
                _ => LineFate::Type,
            })
            .collect(),
        LandingNow::Stored(state) => {
            let merged = matches!(state.phase, LandingPhase::Merged | LandingPhase::Advisory);
            let timed_out = state.timed_out();
            // The daemon may append a delivery note to the detail.
            let unsettled = state.detail.starts_with(RERUN_INCOMPLETE)
                || state.detail.starts_with(RERUN_PENDING)
                || state.asks_for_action();
            keys.iter()
                .enumerate()
                .map(|(at, key)| {
                    let line = Line::parse(key);
                    if matches!(line, Some(Line::MergeFailed { request, .. }) if request < state.merge_renewals) {
                        return LineFate::Stale;
                    }
                    if !state.notified(key) {
                        return if state.phase.is_final() {
                            LineFate::Stale
                        } else {
                            LineFate::Wait
                        };
                    }
                    let on_head = |sha: &str| {
                        state.head_sha == sha
                            && notice_version(key).is_some_and(|(_, n)| n == state.retargets)
                    };
                    let holds = match line {
                        Some(Line::ChecksPassed { sha }) => {
                            let watching = on_head(sha)
                                && !state.merge
                                && state.phase == LandingPhase::Checking;
                            // A rerun or hold can end on the same head. The inbox
                            // owns the one message for this commit and base.
                            if watching && !state.watch_ready() {
                                return LineFate::Wait;
                            }
                            watching
                        }
                        Some(Line::Prerequisite { sha }) if on_head(sha) => {
                            return state.prerequisite_fate();
                        }
                        Some(Line::Prerequisite { .. }) => false,
                        Some(Line::Failed { sha }) if on_head(sha) && merged => {
                            if state.merged_with_failure() {
                                kept = Some(at);
                                true
                            } else {
                                false
                            }
                        }
                        Some(Line::Failed { sha }) => {
                            on_head(sha)
                                && ((state.phase == LandingPhase::Failed
                                    && (state.rerun_notice.is_none() || unsettled))
                                    || timed_out)
                        }
                        Some(Line::Rerun { sha }) => {
                            let current = on_head(sha)
                                && state.phase == LandingPhase::Failed
                                && state.rerun_notice.as_deref() == Some(*key);
                            let conflict = state.detail.starts_with(RERUN_CONFLICT);
                            if current && (unsettled || (conflict && state.conflict_unsettled)) {
                                return LineFate::Wait;
                            }
                            current
                        }
                        Some(Line::MergeFailed { sha, .. }) => {
                            // An action or conflict can keep the phase at
                            // Checking after GitHub restored the request.
                            if matches!(state.queue_status, Some(QueueStatus::Present | QueueStatus::Rechecking)) {
                                return LineFate::Stale;
                            }
                            if state.merge_missing() && !state.merge {
                                return LineFate::Stale;
                            }
                            if on_head(sha)
                                && state.phase == LandingPhase::Checking
                                && state.merge_missing()
                                && (state.errors > 0
                                    || !state.required_ready
                                    || !merge_retry_detail(&state.detail))
                            {
                                return LineFate::Wait;
                            }
                            on_head(sha) && (state.phase == LandingPhase::Checking || timed_out)
                        }
                        Some(Line::WorkflowAction { sha }) => {
                            on_head(sha)
                                && matches!(
                                    state.phase,
                                    LandingPhase::Checking | LandingPhase::Merging
                                )
                                && state.workflow_held
                        }
                        Some(Line::CheckAction { sha }) => {
                            let watched = on_head(sha)
                                && matches!(
                                    state.phase,
                                    LandingPhase::Checking
                                        | LandingPhase::Merging
                                        | LandingPhase::Failed
                                );
                            if watched && state.asks.is_empty() {
                                return LineFate::Wait;
                            }
                            watched
                        }
                        Some(Line::Conflicting { sha }) => {
                            // A failed status that has yet to settle leaves the phase of a
                            // merge that was queued before the conflict came back.
                            let watched = matches!(
                                state.phase,
                                LandingPhase::Checking | LandingPhase::Merging
                            );
                            let current = on_head(sha) && watched && state.conflict_known();
                            if current && state.conflict_unsettled {
                                return LineFate::Wait;
                            }
                            // A landing that an earlier daemon ended records no answer.
                            current
                                || (on_head(sha) && timed_out && state.conflicting != Some(false))
                        }
                        _ => true,
                    };
                    if holds {
                        LineFate::Type
                    } else {
                        LineFate::Stale
                    }
                })
                .collect()
        }
    };
    // Beside a failure on the merged commit, the newest line that reports the
    // merge is typed too, in whichever order the two were queued.
    let merge_line = kept.and_then(|_| {
        keys.iter().zip(&fates).rposition(|(key, fate)| {
            *fate == LineFate::Type
                && matches!(Line::parse(key), Some(Line::Merged | Line::AdvisoryFailed))
        })
    });
    let (mut request, mut hold, mut other) = (false, false, false);
    for (at, fate) in fates.iter_mut().enumerate().rev() {
        if *fate != LineFate::Type {
            continue;
        }
        let newer = match Line::parse(keys[at]) {
            Some(Line::CheckAction { .. }) => &mut request,
            Some(Line::WorkflowAction { .. }) => &mut hold,
            _ => &mut other,
        };
        if *newer && kept != Some(at) && merge_line != Some(at) {
            *fate = LineFate::Superseded;
        }
        *newer = true;
    }
    fates
}

/// What the daemon does after a step. Each is safe to carry out twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Queue the squash merge, bound to this head commit.
    QueueMerge { sha: String },
    /// Save the failed log of this check, which [`job_ref`] can address. Always
    /// followed by the [`Effect::Notify`] that names the check.
    FetchLog { check: Check },
    /// Send the session one message. `key` is unique within the landing, so a
    /// message stored under it is sent once.
    Notify { key: String, kind: NotifyKind },
    /// Withdraw the merge this landing queued, so the pull request does not merge
    /// after the landing was cancelled, and answer with [`Observation::Recall`].
    /// The landing stays open until that answer.
    RecallMerge,
    /// The landing is over: stop polling.
    Stop,
}

/// The names that gate a merge, and whether the repository named them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredSet {
    pub names: BTreeSet<String>,
    /// The forge named no required check, so the names were chosen here and the
    /// landing is the only gate before the merge.
    pub fallback: bool,
}

/// The required set for one read of a head commit.
///
/// The forge's own list wins when it has any name. Without one the set is every
/// check that is not skipped and belongs to a workflow; when no check does, every
/// check that is not skipped.
#[must_use]
pub fn required_set(checks: &[Check], required: &[String]) -> RequiredSet {
    let named: BTreeSet<String> = required
        .iter()
        .filter(|name| !name.is_empty())
        .cloned()
        .collect();
    if !named.is_empty() {
        return RequiredSet {
            names: named,
            fallback: false,
        };
    }
    let live = || checks.iter().filter(|c| c.bucket != Bucket::Skipping);
    let mut names: BTreeSet<String> = live()
        .filter(|c| !c.workflow.is_empty())
        .map(|c| c.name.clone())
        .collect();
    if names.is_empty() {
        names = live().map(|c| c.name.clone()).collect();
    }
    RequiredSet {
        names,
        fallback: true,
    }
}

/// The daemon can append a note about delivery to the displayed reason.
#[must_use]
pub fn merge_retry_detail(detail: &str) -> bool {
    matches!(
        detail.split("; ").next(),
        Some(MERGE_REFUSED | MERGE_MISSING)
    )
}

/// Queue observations outlive the displayed phase. A conflict can take
/// precedence while the same request enters or leaves GitHub's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum QueueStatus {
    Present,
    Rechecking,
    Missing,
}

/// Everything a landing remembers between polls. Stored as JSON beside the landing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingState {
    /// `owner/name`.
    pub repo: String,
    pub pr: u64,
    pub url: String,
    /// Whether to queue the merge. The daemon may change it between steps.
    pub merge: bool,
    /// Merge strategy to pass to the forge when queueing a merge.
    #[serde(default)]
    pub merge_method: MergeMethod,
    /// Whether the forge took a merge this landing queued. The daemon sets it
    /// from what it stored when the forge answered.
    #[serde(default)]
    pub merge_queued: bool,
    /// A cancellation must check the queue even if Vapor never held an enable event.
    #[serde(default)]
    pub in_merge_queue: bool,
    /// What became of that merge when the landing was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall: Option<MergeRecall>,
    /// The landing was cancelled and waits to hear what became of its merge.
    #[serde(default)]
    recalling: bool,
    pub phase: LandingPhase,
    /// When the landing was registered, in seconds.
    pub created: u64,
    /// The head commit the rest describes, empty before the first poll.
    #[serde(default)]
    pub head_sha: String,
    /// Destination branch observed alongside the checks. Empty before the
    /// first poll and on a watch stored before this field was recorded.
    #[serde(default)]
    pub base_ref: String,
    /// Distinguish pending notices for different bases of the same commit,
    /// including a move back to a branch that failed earlier.
    #[serde(default)]
    retargets: u64,
    /// Number of completed forge observations, even when the result is
    /// unchanged. A waiter can distinguish a stored pass from a fresh one.
    #[serde(default)]
    pub observations: u64,
    /// The head on the first observation of a merge. Older cancellations
    /// could leave the queued commit in `head_sha`, so never infer this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    /// The latest workflow result on this commit and base.
    #[serde(default)]
    workflow_held: bool,
    /// Whether GitHub's last answer on this commit and base was a conflict. `None` before
    /// the first poll and in a state an earlier daemon stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conflicting: Option<bool>,
    /// The latest poll found GitHub working that out again, so it did not confirm the
    /// conflict.
    #[serde(default)]
    conflict_unsettled: bool,
    /// When the head appeared or a held workflow resumed.
    #[serde(default)]
    pub sha_since: u64,
    #[serde(default)]
    pub checks_passed: u32,
    #[serde(default)]
    pub checks_total: u32,
    /// A merge was confirmed without a complete check read for the merged head.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    merge_checks_pending: bool,
    #[serde(default)]
    pub detail: String,
    /// The check the last failure message names.
    #[serde(default)]
    pub failed_check: Option<Check>,
    /// Name for a later failed job on this head. The saved log and URL
    /// remain with `failed_check`. Older stored rows have only that job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_failure_name: Option<String>,
    /// A later check can fail after the original one passes. Follow its
    /// retries without overwriting the job whose log the session received.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    downstream_failure: Option<Check>,
    /// The watched job ran again. Keep this evidence across incomplete polls.
    #[serde(default)]
    rerun_pending: bool,
    /// A status can reuse its URL across multiple attempts on one commit.
    #[serde(default)]
    rerun_attempt: u32,
    /// Only the latest result is eligible when a busy session reads its inbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rerun_notice: Option<String>,
    /// The checks that ask for action on the latest poll, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<Check>,
    /// The names of those a message on this head and base has covered. Only another
    /// one is news.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    asked: BTreeSet<String>,
    /// Every name the forge called required on `head_sha`.
    #[serde(default)]
    required_seen: BTreeSet<String>,
    /// Whether every member of the required set passed on the latest poll of `head_sha`.
    #[serde(default)]
    pub required_ready: bool,
    /// Earlier head commits observed on this landing before `head_sha`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    seen_heads: BTreeSet<String>,
    /// The fallback set that was complete on the previous poll.
    #[serde(default)]
    stable: Option<BTreeSet<String>>,
    /// A failure with no log was seen once and waits for the next poll to confirm it.
    #[serde(default)]
    unconfirmed_failure: bool,
    #[serde(default)]
    merge_attempts: u32,
    /// A new request can fail on the same head and base. Keep its warning
    /// distinct from a receipt already delivered for an earlier request.
    #[serde(default)]
    merge_renewals: u64,
    /// The forge refused the request repeatedly or dropped it after accepting it.
    #[serde(default)]
    merge_blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_status: Option<QueueStatus>,
    #[serde(default)]
    merged_at: Option<u64>,
    /// The key of every message sent, so none is sent twice.
    #[serde(default)]
    notified: BTreeSet<String>,
    /// Forge errors in a row.
    #[serde(default)]
    errors: u32,
}

impl LandingState {
    /// A landing registered at `now`, before its first poll.
    #[must_use]
    pub fn new(repo: &str, pr: u64, url: &str, merge: bool, now: u64) -> Self {
        Self {
            repo: repo.to_owned(),
            pr,
            url: url.to_owned(),
            merge,
            merge_method: MergeMethod::default(),
            merge_queued: false,
            in_merge_queue: false,
            recall: None,
            recalling: false,
            phase: LandingPhase::Checking,
            created: now,
            head_sha: String::new(),
            base_ref: String::new(),
            retargets: 0,
            observations: 0,
            merged_head: None,
            merge_commit: None,
            sha_since: now,
            workflow_held: false,
            conflicting: None,
            conflict_unsettled: false,
            checks_passed: 0,
            checks_total: 0,
            merge_checks_pending: false,
            detail: String::new(),
            failed_check: None,
            rerun_failure_name: None,
            downstream_failure: None,
            rerun_pending: false,
            rerun_attempt: 0,
            rerun_notice: None,
            asks: Vec::new(),
            asked: BTreeSet::new(),
            required_seen: BTreeSet::new(),
            required_ready: false,
            seen_heads: BTreeSet::new(),
            stable: None,
            unconfirmed_failure: false,
            merge_attempts: 0,
            merge_renewals: 0,
            merge_blocked: false,
            queue_status: None,
            merged_at: None,
            notified: BTreeSet::new(),
            errors: 0,
        }
    }

    /// Whether the landing ended because [`MAX_AGE_SECS`] passed, on its head
    /// commit as it stood.
    #[must_use]
    pub fn timed_out(&self) -> bool {
        self.phase == LandingPhase::Abandoned && self.detail == TIMED_OUT
    }

    /// Whether a message was sent under `key`.
    #[must_use]
    pub fn notified(&self, key: &str) -> bool {
        self.notified.contains(key)
    }

    /// [land.commit] The answer must predate the first merge observation.
    /// A later check read must never make a newer answer look out of date.
    #[must_use]
    pub fn settled_merge_after(&self, answer: u64) -> bool {
        self.phase == LandingPhase::Merged
            && self.merged_at.is_some_and(|at| at > answer)
            && self.merged_head.as_deref() == Some(&self.head_sha)
            && valid_sha(&self.head_sha)
            && self.merge_commit.as_deref().is_some_and(valid_sha)
            && !self.merge_checks_pending
            && self.failed_check.is_none()
            && self.checks_total == self.checks_passed
            && self.notified(MERGED_KEY)
    }

    /// Whether a pre-merge failure on the head commit stayed failed on the merged commit.
    ///
    /// Returns `false` when the check was rerun and passed before merging (including for
    /// states saved by earlier daemons that kept `failed_check` populated when every live
    /// check passed), or when a later post-merge `advisory_failed` notification took over.
    #[must_use]
    pub fn merged_with_failure(&self) -> bool {
        self.failed_check.is_some()
            && !self.notified(ADVISORY_FAILED_KEY)
            && !(self.checks_total > 0 && self.checks_passed == self.checks_total)
    }

    /// Whether a line on this commit and base said that the failed check passed on retry.
    fn told_passed(&self) -> bool {
        let passed = format!("rerun/{}/passed/", self.head_sha);
        self.notified.iter().any(|key| {
            key.starts_with(&passed)
                && notice_version(key).is_some_and(|(_, base)| base == self.retargets)
        })
    }

    /// Whether the landing was cancelled and waits for [`Observation::Recall`].
    #[must_use]
    pub fn recalling(&self) -> bool {
        self.recalling
    }

    /// Whether the landing keeps a conflict that the latest poll did not confirm, since
    /// GitHub works out again whether the branch merges or holds it in a merge queue.
    #[must_use]
    pub fn conflict_unsettled(&self) -> bool {
        self.conflict_unsettled
    }

    /// Whether GitHub's last answer on this commit and base was a conflict. An earlier
    /// daemon recorded that in the detail alone.
    fn conflict_known(&self) -> bool {
        self.conflicting.unwrap_or_else(|| {
            self.detail.starts_with(CONFLICTING) || self.detail.starts_with(RERUN_CONFLICT)
        })
    }

    /// Whether this landing is on `sha` or previously observed `sha`.
    #[must_use]
    pub fn seen_sha(&self, sha: &str) -> bool {
        !sha.is_empty()
            && (self.head_sha == sha
                || self.seen_heads.contains(sha)
                || self.notified.iter().any(|key| {
                    matches!(
                        Line::parse(key),
                        Some(
                            Line::Failed { sha: s }
                                | Line::ChecksPassed { sha: s }
                                | Line::Prerequisite { sha: s }
                                | Line::MergeFailed { sha: s, .. }
                                | Line::Conflicting { sha: s }
                                | Line::WorkflowAction { sha: s }
                                | Line::CheckAction { sha: s }
                        ) if s == sha
                    )
                }))
    }

    /// Two reads of the open pull request confirmed the request was absent.
    #[must_use]
    pub fn merge_missing(&self) -> bool {
        self.queue_status == Some(QueueStatus::Missing)
    }

    /// A check rerun or a hold can take the place of the displayed reason.
    #[must_use]
    pub fn blocked_merge_request(&self) -> Option<u64> {
        (self.phase == LandingPhase::Checking
            && (self.merge_blocked || merge_retry_detail(&self.detail)))
        .then_some(self.merge_renewals)
    }

    /// Clears a blocked merge on the current head commit so the next passing poll
    /// queues the merge again without resetting [`Self::created`] or commit history.
    pub fn retry_merge(&mut self) {
        (self.merge_attempts, self.merge_blocked) = (0, false);
        self.queue_status = None;
        if merge_retry_detail(&self.detail) {
            self.detail.clear();
        }
        if !self.head_sha.is_empty() {
            let key = self.head_notice(NotifyKind::MergeFailed);
            self.notified.remove(&key);
        }
        self.merge_renewals = self.merge_renewals.saturating_add(1);
    }

    // A check from before the merge cannot attest to a failure or pass
    // on the merged commit. Keep the fact that the result is outstanding.
    fn await_merge_checks(&mut self) {
        self.merge_checks_pending = true;
        self.checks_total = 0;
        self.checks_passed = 0;
        self.required_ready = false;
        self.failed_check = None;
        self.rerun_failure_name = None;
        self.downstream_failure = None;
        self.rerun_pending = false;
        self.rerun_notice = None;
        self.asks.clear();
    }

    /// Ends a cancelled landing once its merge was recalled, or was not. A pull
    /// request that merged first is merged, and says so as any merge does.
    fn recalled(
        &mut self,
        outcome: MergeRecall,
        head: Option<String>,
        now: u64,
        out: &mut Vec<Effect>,
    ) {
        self.recalling = false;
        self.in_merge_queue = false;
        self.recall = Some(outcome);
        match outcome {
            MergeRecall::Merged => {
                let sha = head.unwrap_or_default();
                if sha != self.head_sha {
                    self.new_head(sha, now);
                }
                self.await_merge_checks();
                if !self.head_sha.is_empty() {
                    self.merged_head = Some(self.head_sha.clone());
                }
                self.merged_at.get_or_insert(now);
                self.notify(MERGED_KEY.to_owned(), NotifyKind::Merged, out);
                let detail = "cancelled; the pull request merged first";
                self.finish(LandingPhase::Merged, detail, out);
            }
            MergeRecall::Recalled => {
                self.finish(LandingPhase::Abandoned, "cancelled; merge recalled", out);
            }
            MergeRecall::Failed => {
                let detail = "cancelled; the merge could not be recalled";
                self.finish(LandingPhase::Abandoned, detail, out);
            }
        }
    }

    fn finish(&mut self, phase: LandingPhase, detail: &str, out: &mut Vec<Effect>) {
        if phase == LandingPhase::Abandoned {
            self.required_ready = false;
        }
        self.phase = phase;
        self.detail = detail.to_owned();
        out.push(Effect::Stop);
    }

    /// Sends a message unless one went out under `key`. Returns whether it is new.
    fn notify(&mut self, key: String, kind: NotifyKind, out: &mut Vec<Effect>) -> bool {
        if !self.notified.insert(key.clone()) {
            return false;
        }
        out.push(Effect::Notify { key, kind });
        true
    }

    /// Like [`Self::notify`] for a failed check, with its log fetched first.
    fn notify_failure(
        &mut self,
        key: String,
        kind: NotifyKind,
        check: &Check,
        out: &mut Vec<Effect>,
    ) -> bool {
        if self.notified.contains(&key) {
            return false;
        }
        if job_ref(&check.link).is_some() {
            out.push(Effect::FetchLog {
                check: check.clone(),
            });
        }
        self.failed_check = Some(check.clone());
        self.notify(key, kind, out)
    }

    /// Ends a landing that outlived its limit. Returns whether it ended.
    fn expire(&mut self, now: u64, out: &mut Vec<Effect>) -> bool {
        if self.phase == LandingPhase::Advisory {
            let since = self.merged_at.unwrap_or(self.created);
            if now.saturating_sub(since) >= ADVISORY_SECS {
                self.finish(LandingPhase::Merged, "", out);
                return true;
            }
            return false;
        }
        if now.saturating_sub(self.created) > MAX_AGE_SECS {
            self.finish(LandingPhase::Abandoned, TIMED_OUT, out);
            return true;
        }
        false
    }

    fn head_notice(&self, kind: NotifyKind) -> String {
        let mut key = format!("{}/{}", kind.as_str(), self.head_sha);
        if kind == NotifyKind::MergeFailed && self.merge_renewals > 0 {
            key.push_str(&format!("/request/{}", self.merge_renewals));
        }
        self.version_notice(key)
    }

    fn version_notice(&self, mut key: String) -> String {
        if self.retargets > 0 {
            key.push_str(&format!("/base/{}", self.retargets));
        }
        key
    }

    fn new_head(&mut self, sha: String, now: u64) {
        if sha != self.head_sha && !self.head_sha.is_empty() && self.seen_heads.len() < 32 {
            self.seen_heads.insert(self.head_sha.clone());
        }
        self.head_sha = sha;
        self.sha_since = now;
        self.workflow_held = false;
        self.conflicting = None;
        self.conflict_unsettled = false;
        self.required_seen.clear();
        self.required_ready = false;
        self.stable = None;
        self.unconfirmed_failure = false;
        self.failed_check = None;
        self.rerun_failure_name = None;
        self.downstream_failure = None;
        self.rerun_pending = false;
        self.rerun_attempt = 0;
        self.rerun_notice = None;
        self.asks.clear();
        self.asked.clear();
        self.merge_attempts = 0;
        self.merge_blocked = false;
        self.queue_status = None;
        self.detail.clear();
        // A merged pull request stays merged whatever its head reads afterwards.
        if self.phase != LandingPhase::Advisory {
            self.phase = LandingPhase::Checking;
        }
    }

    // [land.commit] A retarget can change every required check without
    // changing the commit. Preserve the evidence on a legacy watch until
    // the first observation establishes its base.
    fn follow_target(&mut self, head: &str, base: String, now: u64) {
        let moved = !self.base_ref.is_empty() && base != self.base_ref;
        if moved {
            self.retargets = self.retargets.saturating_add(1);
        }
        if moved || head != self.head_sha {
            self.new_head(head.to_owned(), now);
        }
        self.base_ref = base;
    }

    /// [land.commit] The daemon recorded a write for this target, but a
    /// crash may have lost the poll that requested it. Keep that attempt
    /// when the forge reports an empty queue. Only a poll counts as a read.
    pub fn recover_merge_attempt(&mut self, head: &str, base: &str, now: u64) {
        self.follow_target(head, base.to_owned(), now);
        self.merge_queued = false;
        self.in_merge_queue = false;
        if self.phase == LandingPhase::Checking
            && !self.merge_blocked
            && self.queue_status.is_none()
        {
            self.merge_attempts = self.merge_attempts.max(1);
            self.phase = LandingPhase::Merging;
            self.conflicting = Some(self.conflict_known());
            self.detail.clear();
        }
    }

    /// [land.commit] GitHub's merge queue holds a pull request whose merge the daemon
    /// withdraws, so the landing waits until it leaves. A conflict known from before it
    /// entered waits for the next poll.
    pub fn wait_in_queue(&mut self) {
        let conflicting = self.conflict_known();
        self.conflicting = Some(conflicting);
        self.conflict_unsettled = conflicting;
        self.phase = LandingPhase::Merging;
        self.detail = MERGE_QUEUE_WARNING.to_owned();
        self.in_merge_queue = true;
    }

    fn poll(
        &mut self,
        pr: PrView,
        checks: &[Check],
        required: Vec<String>,
        now: u64,
        out: &mut Vec<Effect>,
    ) {
        // [land.commit] An advisory result belongs to the confirmed head.
        // A conflicting read cannot replace it or finish its checks.
        if self.phase == LandingPhase::Advisory
            && self
                .merged_head
                .as_ref()
                .is_some_and(|head| *head != pr.head_sha)
        {
            self.expire(now, out);
            return;
        }
        self.observations = self.observations.saturating_add(1);
        self.follow_target(&pr.head_sha, pr.base_ref, now);
        self.in_merge_queue = pr.in_merge_queue && pr.state == PrState::Open;
        if pr.state == PrState::Open && (pr.auto_merge || pr.in_merge_queue) {
            self.queue_status = Some(QueueStatus::Present);
            self.merge_blocked = false;
        }
        // Every read of this head adds to its required names, whatever comes of it.
        self.required_seen
            .extend(required.into_iter().filter(|name| !name.is_empty()));
        let live = checks.iter().filter(|c| c.bucket != Bucket::Skipping);
        self.checks_total = clamp(live.count());
        self.checks_passed = clamp(checks.iter().filter(|c| c.bucket == Bucket::Pass).count());
        self.asks = asking(checks);

        match pr.state {
            PrState::Merged => {
                // A merge can be known before checks return. Accept the
                // first valid receipt for the original merged head only.
                if self.merge_commit.is_none()
                    && match &self.merged_head {
                        Some(head) => *head == self.head_sha,
                        None => self.merged_at.is_none(),
                    }
                {
                    self.merge_commit = pr.merge_commit.filter(|sha| valid_sha(sha));
                }
                // The receipt proves the merge even if the forge returned
                // only a subset of the jobs, or held a workflow before it ran.
                self.merge_checks_pending = pr.action_required.unwrap_or(self.workflow_held)
                    || !self.has_required_names(checks);
                return self.merged(checks, now, out);
            }
            PrState::Closed if self.phase != LandingPhase::Advisory => {
                return self.finish(LandingPhase::Abandoned, "closed without merging", out);
            }
            PrState::Closed | PrState::Open => {}
        }
        // Even the poll that ends the watch settles whether a queued conflict line is true.
        let conflicting = pr.conflicting.unwrap_or_else(|| self.conflict_known());
        self.conflict_unsettled = conflicting && pr.conflicting.is_none();
        self.conflicting = Some(conflicting);
        // The forge said merged before and says otherwise: keep what was reported
        // and let the advisory limit end it.
        if self.expire(now, out) || self.phase == LandingPhase::Advisory {
            return;
        }
        let held = pr.action_required.unwrap_or(self.workflow_held);
        if self.workflow_held && !held {
            self.sha_since = now;
        }
        self.workflow_held = held;
        let failure = worst(checks);
        if self.phase == LandingPhase::Failed {
            // Keep the original notification and log for this head and base.
            self.required_ready = false;
            self.rerun_failure_name = failure
                .filter(|check| self.failed_check.as_ref() != Some(*check))
                .map(|check| sanitize_check_name(&check.name));
            let asked = failure.is_none() && !self.asks.is_empty();
            self.detail = match failure {
                Some(check) => failure_detail(check, checks),
                None if asked => self.request_detail(),
                None => self.rerun_detail(checks, conflicting).to_owned(),
            };
            self.report_rerun(checks, failure, out);
            if asked {
                self.report_request(out);
            }
            return;
        }
        if let Some(check) = failure {
            self.stable = None;
            self.required_ready = false;
            // A failure with no log to read may be a status that is still settling:
            // it has to be there on two polls in a row.
            if job_ref(&check.link).is_none() && !self.unconfirmed_failure {
                self.detail.clear();
                self.unconfirmed_failure = true;
                return;
            }
            self.phase = LandingPhase::Failed;
            self.detail = failure_detail(check, checks);
            let key = self.head_notice(NotifyKind::Failed);
            if !self.notify_failure(key, NotifyKind::Failed, check, out) {
                self.failed_check = Some(check.clone());
            }
            return;
        }
        self.unconfirmed_failure = false;

        // [land.commit] Auto-merge may briefly disappear as GitHub hands
        // off to its queue. Confirm an absence twice, across restarts and
        // changes to check or conflict status, before reporting it.
        if !pr.auto_merge && !pr.in_merge_queue {
            if self.queue_status == Some(QueueStatus::Rechecking) {
                self.phase = LandingPhase::Checking;
                self.merge_blocked = self.merge;
                self.queue_status = self.merge.then_some(QueueStatus::Missing);
            } else if self.phase == LandingPhase::Merging
                || self.queue_status == Some(QueueStatus::Present)
            {
                self.queue_status = Some(QueueStatus::Rechecking);
            }
        }

        if conflicting {
            self.stable = None;
            self.required_ready = false;
            self.phase = LandingPhase::Checking;
            self.detail = CONFLICTING.to_owned();
            if !self.conflict_unsettled {
                let key = self.head_notice(NotifyKind::Conflicting);
                self.notify(key, NotifyKind::Conflicting, out);
            }
            return;
        }

        // A sign-off or an approval can make the check pass on this commit. Keep the
        // watch and its merge grant, and tell the session what is asked of it.
        if !self.asks.is_empty() {
            self.stable = None;
            self.required_ready = false;
            self.detail = self.request_detail();
            self.report_request(out);
            return;
        }

        // A held workflow may have no checks for longer than the startup
        // grace period. Keep the watch's original deadline and merge grant.
        if self.workflow_held {
            self.stable = None;
            self.required_ready = false;
            self.detail = WORKFLOW_ACTION.to_owned();
            let key = self.head_notice(NotifyKind::WorkflowAction);
            self.notify(key, NotifyKind::WorkflowAction, out);
            return;
        }

        if checks.is_empty()
            && self.phase == LandingPhase::Checking
            && now.saturating_sub(self.sha_since) >= NO_CHECKS_SECS
        {
            self.notify(NO_CHECKS_KEY.to_owned(), NotifyKind::NoChecks, out);
            return self.finish(LandingPhase::Abandoned, "no checks ran", out);
        }
        let ready = self.ready(checks);
        self.required_ready = ready;
        if pr.auto_merge || pr.in_merge_queue {
            self.phase = LandingPhase::Merging;
            self.detail = pr.review.map_or("", ReviewBlock::detail).to_owned();
            return;
        }
        if self.queue_status == Some(QueueStatus::Rechecking) {
            self.detail = pr
                .review
                .map_or(MERGE_RECHECK, ReviewBlock::detail)
                .to_owned();
            return;
        }
        let hold = pr
            .labels
            .iter()
            .any(|label| label.eq_ignore_ascii_case(HOLD_LABEL));
        let wait = if let Some(reason) = pr.review {
            reason.detail()
        } else if hold {
            HELD
        } else if pr.draft {
            DRAFT
        } else if !ready {
            ""
        } else if !self.merge && self.merge_attempts > 0 {
            // The checks already passed for the request that was withdrawn.
            // Leave that choice in place without a prompt to reconsider it.
            ""
        } else if !self.merge {
            CHECKS_PASSED
        } else if self.merge_missing() {
            MERGE_MISSING
        } else if self.merge_blocked {
            MERGE_REFUSED
        } else {
            self.merge_attempts = self.merge_attempts.saturating_add(1);
            self.queue_status = None;
            self.phase = LandingPhase::Merging;
            self.detail.clear();
            out.push(Effect::QueueMerge {
                sha: self.head_sha.clone(),
            });
            return;
        };
        self.detail = wait.to_owned();
        if self.watch_ready() {
            let kind = NotifyKind::ChecksPassed;
            self.notify(self.head_notice(kind), kind, out);
        } else if self.prerequisite_fate() == LineFate::Type {
            let kind = NotifyKind::Prerequisite;
            self.notify(self.head_notice(kind), kind, out);
        } else if wait == MERGE_MISSING {
            let kind = NotifyKind::MergeFailed;
            self.notify(self.head_notice(kind), kind, out);
        }
    }

    // [land.commit] A review or action can hide the hold. Keep the one
    // queued notice until a poll shows what happened to the prerequisite.
    fn prerequisite_fate(&self) -> LineFate {
        if self.phase != LandingPhase::Checking || self.merge_attempts != 0 {
            return LineFate::Stale;
        }
        let detail = self.detail.split("; ").next().unwrap_or_default();
        if detail == HELD || (self.merge && detail == DRAFT) {
            return if self.errors == 0 && self.required_ready {
                LineFate::Type
            } else {
                LineFate::Wait
            };
        }
        if detail == WORKFLOW_ACTION
            || self.asks_for_action()
            || detail == ReviewBlock::Required.detail()
            || detail == ReviewBlock::ChangesRequested.detail()
        {
            LineFate::Wait
        } else {
            LineFate::Stale
        }
    }

    // [land.commit] A held change or outstanding review keeps its own
    // stopping point. A draft can finish its checks before it gets a review.
    fn watch_ready(&self) -> bool {
        !self.merge
            && self.merge_attempts == 0
            && self.errors == 0
            && self.required_ready
            && matches!(self.detail.split("; ").next(), Some(CHECKS_PASSED | DRAFT))
    }

    fn report_rerun(&mut self, checks: &[Check], failure: Option<&Check>, out: &mut Vec<Effect>) {
        let Some(watched) = self
            .downstream_failure
            .as_ref()
            .or(self.failed_check.as_ref())
        else {
            return;
        };
        let mut matching = checks
            .iter()
            .filter(|check| check.name == watched.name && check.workflow == watched.workflow);
        let current = matching.next();
        // Tied jobs can belong to distinct events. Their order proves nothing
        // about which one replaced the failed job.
        let unique = matching.next().is_none();
        let restarted = unique && current.is_some_and(|job| job.bucket == Bucket::Pending);
        // A partial poll, a late sibling job, or a check that asks for action cannot
        // disprove a queued result. Only a new attempt of the watched job supersedes it.
        if self.detail == RERUN_INCOMPLETE
            || ((self.detail == RERUN_PENDING || self.asks_for_action()) && !restarted)
        {
            return;
        }
        let previous = self.rerun_notice.take();
        let Some(current) = current else {
            return;
        };
        if restarted && !self.rerun_pending {
            self.rerun_attempt = self.rerun_attempt.saturating_add(1);
            self.rerun_pending = true;
        }
        let passed = matches!(self.detail.as_str(), RERUN_PASSED | RERUN_CONFLICT);
        if !passed
            && (failure.is_none()
                || !unique
                || matches!(
                    current.bucket,
                    Bucket::Pending | Bucket::ActionRequired | Bucket::Skipping
                ))
        {
            return;
        }
        // Once this check passes, a retry of only the remaining failed jobs
        // will leave its job id unchanged.
        let downstream = failure.filter(|_| current.bucket == Bucket::Pass);
        let job = unique
            .then(|| job_ref(&downstream.unwrap_or(current).link))
            .flatten();
        let outcome = if passed { "passed" } else { "failed" };
        let (run, id) = job.unwrap_or_default();
        let key = self.version_notice(format!(
            "rerun/{}/{outcome}/{run}/{id}/{}",
            self.head_sha, self.rerun_attempt
        ));
        // A quick retry may finish between two polls. A different Actions job
        // proves a retry even if the outcome is another failure. A sibling
        // finishing on the first attempt does not.
        let replaced = job
            .zip(job_ref(&watched.link))
            .is_some_and(|(new, old)| new != old);
        if !passed
            && downstream.is_none()
            && !self.rerun_pending
            && !replaced
            && previous.as_ref() != Some(&key)
        {
            return;
        }
        if let Some(check) = downstream {
            self.downstream_failure = Some(check.clone());
        }
        self.rerun_pending = false;
        self.rerun_notice = Some(key.clone());
        self.notify(key, NotifyKind::Rerun, out);
    }

    /// Whether the detail is that a check asks for action. A failed check, or a
    /// conflict before any check failed, comes first.
    #[must_use]
    pub fn asks_for_action(&self) -> bool {
        !self.asks.is_empty() && self.detail.starts_with(CHECK_ACTION)
    }

    fn request_detail(&self) -> String {
        let first = self.asks.first().map_or("", |c| c.name.as_str());
        match self.asks.len().saturating_sub(1) {
            0 => format!("{CHECK_ACTION}{}", label(first)),
            more => format!("{CHECK_ACTION}{} and {more} more", label(first)),
        }
    }

    /// Sends one message for all the checks that ask for action, unless earlier ones
    /// on this head and base named each of them.
    fn report_request(&mut self, out: &mut Vec<Effect>) {
        let told = self.asked.len();
        self.asked.extend(self.asks.iter().map(|c| c.name.clone()));
        if self.asked.len() > told {
            let kind = NotifyKind::CheckAction;
            let key = format!("{}/{}/{}", kind.as_str(), self.head_sha, self.asked.len());
            self.notify(self.version_notice(key), kind, out);
        }
    }

    /// A poll with no failures can be partial, even when both counts match.
    /// A workflow that GitHub holds has no check yet, so nothing has passed for it.
    /// A rerun can change the job URL but keeps its workflow and check name.
    fn rerun_detail(&self, checks: &[Check], conflicting: bool) -> &'static str {
        if checks.iter().any(|c| c.bucket == Bucket::Pending) {
            return RERUN_PENDING;
        }
        let passed = |failed: &Check| {
            checks.iter().any(|c| {
                c.bucket == Bucket::Pass && c.name == failed.name && c.workflow == failed.workflow
            })
        };
        if !self.workflow_held
            && self.failed_check.as_ref().is_some_and(passed)
            && self.downstream_failure.as_ref().is_none_or(passed)
            && self.has_required_names(checks)
        {
            if conflicting {
                RERUN_CONFLICT
            } else {
                RERUN_PASSED
            }
        } else {
            RERUN_INCOMPLETE
        }
    }

    fn has_required_names(&self, checks: &[Check]) -> bool {
        self.required_seen
            .iter()
            .all(|name| checks.iter().any(|c| c.name == *name))
    }

    /// Whether every member of the required set passed on this poll. Without a
    /// required check named by the forge, the same complete set has to be there on
    /// two polls in a row.
    fn ready(&mut self, checks: &[Check]) -> bool {
        let named: Vec<String> = self.required_seen.iter().cloned().collect();
        let set = required_set(checks, &named);
        let complete = !set.names.is_empty()
            && set.names.iter().all(|name| {
                let mut members = checks.iter().filter(|c| c.name == *name).peekable();
                members.peek().is_some() && members.all(|c| c.bucket.passed_or_skipped())
            });
        if !set.fallback {
            self.stable = None;
            return complete;
        }
        if !complete {
            self.stable = None;
            return false;
        }
        let same = self.stable.as_ref() == Some(&set.names);
        self.stable = Some(set.names);
        same
    }

    fn record_merge(&mut self, now: u64, out: &mut Vec<Effect>) -> u64 {
        self.rerun_failure_name = None;
        match self.merged_at {
            Some(at) => at,
            None => {
                self.merged_at = Some(now);
                self.merged_head = Some(self.head_sha.clone());
                self.notify(MERGED_KEY.to_owned(), NotifyKind::Merged, out);
                now
            }
        }
    }

    fn merged(&mut self, checks: &[Check], now: u64, out: &mut Vec<Effect>) {
        let since = self.record_merge(now, out);
        if let Some(check) = worst(checks) {
            // While the failed check the session heard about on this head still fails, that
            // line says enough. Any other failure is news, and so is one after a line said
            // that the check passed.
            let still = self.failed_check.as_ref().is_some_and(|told| {
                checks.iter().any(|c| {
                    c.bucket.failed() && c.name == told.name && c.workflow == told.workflow
                })
            });
            if still && !self.told_passed() {
                return self.finish(LandingPhase::Merged, "", out);
            }
            let key = ADVISORY_FAILED_KEY.to_owned();
            self.notify_failure(key, NotifyKind::AdvisoryFailed, check, out);
            let detail = format!("{} failed on the merged commit", label(&check.name));
            return self.finish(LandingPhase::Merged, &detail, out);
        }
        // No check is failing on the merged commit, so any earlier failure on this head
        // passed on rerun and must not be reported as a failure on the merged commit.
        self.failed_check = None;
        let running = checks
            .iter()
            .any(|c| matches!(c.bucket, Bucket::Pending | Bucket::ActionRequired));
        if running && now.saturating_sub(since) < ADVISORY_SECS {
            self.phase = LandingPhase::Advisory;
            self.detail.clear();
            return;
        }
        self.finish(LandingPhase::Merged, "", out);
    }
}

fn clamp(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// The failed check a message names: one whose log can be fetched when there is
/// one, and the first by name among equals.
fn worst(checks: &[Check]) -> Option<&Check> {
    checks
        .iter()
        .filter(|c| c.bucket.failed())
        .min_by_key(|c| (job_ref(&c.link).is_none(), c.name.as_str()))
}

/// The checks that ask a person for something, one of each name.
fn asking(checks: &[Check]) -> Vec<Check> {
    let mut asks: Vec<Check> = checks
        .iter()
        .filter(|c| c.bucket == Bucket::ActionRequired)
        .cloned()
        .collect();
    asks.sort_by(|a, b| a.name.cmp(&b.name));
    asks.dedup_by(|a, b| a.name == b.name);
    asks
}

/// A check name as interface text: no control characters, at most 60 characters.
fn label(name: &str) -> String {
    let text: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    let text = text.trim();
    if text.is_empty() {
        "a check".to_owned()
    } else {
        text.to_owned()
    }
}

fn failure_detail(check: &Check, checks: &[Check]) -> String {
    let name = &check.name;
    let count = checks.iter().filter(|c| c.bucket.failed()).count();
    match count.saturating_sub(1) {
        0 => format!("{} failed", label(name)),
        more => format!("{} and {more} more failed", label(name)),
    }
}

/// Applies one observation at `now` (seconds) and returns what the daemon does next.
///
/// Total: every observation in every state returns, and a final phase absorbs
/// everything.
pub fn step(state: &mut LandingState, seen: Observation, now: u64) -> Vec<Effect> {
    let mut out = Vec::new();
    if state.phase.is_final() {
        return out;
    }
    if state.recalling {
        match seen {
            Observation::Recall(outcome) => state.recalled(outcome, None, now, &mut out),
            Observation::RecallMerged { head_sha } => {
                state.recalled(MergeRecall::Merged, Some(head_sha), now, &mut out);
            }
            // The answer never came: ask again, and act on nothing else.
            _ => out.push(Effect::RecallMerge),
        }
        return out;
    }
    match seen {
        // A pull request that merged stays merged: cancelling only ends the watch.
        Observation::Cancelled if state.phase == LandingPhase::Advisory => {
            state.finish(LandingPhase::Merged, "", &mut out);
        }
        // Only its own merge: one somebody else queued is theirs to withdraw.
        Observation::Cancelled if state.merge_queued => {
            state.recalling = true;
            out.push(Effect::RecallMerge);
        }
        Observation::Cancelled => state.finish(LandingPhase::Abandoned, "cancelled", &mut out),
        // No recall is under way.
        Observation::Recall(_) | Observation::RecallMerged { .. } => {}
        Observation::Poll {
            pr,
            checks,
            required,
        } if !pr.head_sha.is_empty() => {
            state.errors = 0;
            state.poll(pr, &checks, required, now, &mut out);
        }
        // [land.commit] A missing check read cannot undo a confirmed merge.
        // Keep the advisory watch until the checks arrive or it expires.
        Observation::MergeConfirmed { head_sha } if !head_sha.is_empty() => {
            if state.phase == LandingPhase::Advisory {
                state.expire(now, &mut out);
            } else {
                if state.head_sha != head_sha {
                    state.new_head(head_sha, now);
                }
                state.await_merge_checks();
                state.record_merge(now, &mut out);
                state.in_merge_queue = false;
                state.detail.clear();
                state.phase = LandingPhase::Advisory;
            }
        }
        Observation::Poll { .. } | Observation::MergeConfirmed { .. } | Observation::ForgeError => {
            state.errors = state.errors.saturating_add(1);
            state.expire(now, &mut out);
        }
        Observation::MergeFailed { sha } => {
            if state.phase == LandingPhase::Merging && sha == state.head_sha {
                state.phase = LandingPhase::Checking;
                state.queue_status = None;
                state.stable = None;
                if state.merge_attempts >= MERGE_ATTEMPTS {
                    state.merge_blocked = true;
                    state.detail = MERGE_REFUSED.to_owned();
                    let key = state.head_notice(NotifyKind::MergeFailed);
                    state.notify(key, NotifyKind::MergeFailed, &mut out);
                }
            }
        }
    }
    out
}

/// Seconds until the next poll, or `None` when the landing is over.
///
/// A head commit is polled every 20 s for its first 5 minutes, every 30 s until
/// 20 minutes, and every 60 s after. A checks-only watch on a draft or held change
/// then polls every 5 minutes once all jobs pass or skip. Merged PRs and held
/// workflows poll every 120 s. Forge errors double a 30 s wait up to 10 minutes.
#[must_use]
pub fn next_poll_secs(state: &LandingState, now: u64) -> Option<u64> {
    if state.phase.is_final() {
        return None;
    }
    if state.errors > 0 {
        return Some((30u64 << (state.errors - 1).min(5)).min(600));
    }
    if state.phase == LandingPhase::Advisory || state.detail.starts_with(WORKFLOW_ACTION) {
        return Some(120);
    }
    Some(match now.saturating_sub(state.sha_since) {
        0..300 => 20,
        300..1200 => 30,
        _ if state.phase == LandingPhase::Checking
            && !state.merge
            && !state.merge_queued
            && state.merge_attempts == 0
            && state.required_ready
            && state.checks_total == state.checks_passed
            && matches!(state.detail.split("; ").next(), Some(HELD | DRAFT)) =>
        {
            // Keep the watch's deadline and the minimum poll interval.
            MAX_AGE_SECS
                .saturating_sub(now.saturating_sub(state.created))
                .clamp(20, 300)
        }
        _ => 60,
    })
}

/// The run and job a check link of the form `.../actions/runs/<run>/job/<job>`
/// names. Any other link has no log to fetch.
#[must_use]
pub fn job_ref(link: &str) -> Option<(u64, u64)> {
    let path = link.split(['?', '#']).next().unwrap_or(link);
    let mut parts = path.trim_end_matches('/').rsplit('/');
    let job = number(parts.next()?)?;
    if parts.next()? != "job" {
        return None;
    }
    let run = number(parts.next()?)?;
    (parts.next()? == "runs" && parts.next()? == "actions").then_some((run, job))
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A check name reduced to ASCII letters, digits, `.`, `_`, and `-`, at most
/// [`CHECK_NAME_MAX`] bytes, for a file name or a line typed into a session.
/// Never empty.
#[must_use]
pub fn sanitize_check_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if out.len() >= CHECK_NAME_MAX {
            break;
        }
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches(['-', '.']);
    if out.is_empty() {
        "check".to_owned()
    } else {
        out.to_owned()
    }
}

pub use vapor_proto::targets::valid_repo;

/// The saved stopping point describes the person's request. It never queues a merge.
pub const LANDING_PREFERENCES: &[&str] = &["local", "draft", "review", "checks", "merge"];

/// One GitHub repository URL, with no credentials, query, or pull request suffix.
#[must_use]
pub fn landing_repository_url(url: &str) -> Option<String> {
    let url = url.strip_suffix('/').unwrap_or(url);
    let (host, repo) = url.strip_prefix("https://")?.split_once('/')?;
    (host == host.trim()
        && crate::forge::valid_forge_host(host)
        && valid_repo(repo)
        && !repo.to_ascii_lowercase().ends_with(".git"))
    .then(|| {
        format!(
            "https://{}/{}",
            host.strip_suffix(":443").unwrap_or(host),
            repo
        )
        .to_ascii_lowercase()
    })
}

/// An exact git branch name. Reject ref patterns and revision expressions.
#[must_use]
pub fn valid_base_ref(base: &str) -> bool {
    !matches!(base, "" | "@" | "HEAD")
        && base.len() <= 1024
        && !base.starts_with('-')
        && !base.ends_with('.')
        && !base.contains("..")
        && !base.contains("@{")
        && !base.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || "~^:?*[\\".contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && base
            .split('/')
            .all(|s| !s.is_empty() && !s.starts_with('.') && !s.ends_with(".lock"))
}

/// Whether `sha` is a full commit id: 40 or 64 lowercase hex digits.
#[must_use]
pub fn valid_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The facet value session records carry for this landing.
#[must_use]
pub fn facet(state: &LandingState) -> TaskLanding {
    TaskLanding {
        repo: state.repo.clone(),
        pr: state.pr,
        url: state.url.clone(),
        phase: state.phase,
        checks_passed: state.checks_passed,
        checks_total: state.checks_total,
        detail: state.detail.clone(),
        merge: state.merge,
        merge_refused: state.merge_blocked && !state.merge_missing(),
    }
}

/// Checks one step against the landing invariants: `before` and `after` are the
/// state around `step(state, seen, _)` and `effects` is what it returned.
///
/// Property tests and the simulator call this after every step. It reads the
/// observation itself, so it does not trust the decision it checks.
pub fn verify_step(
    before: &LandingState,
    seen: &Observation,
    after: &LandingState,
    effects: &[Effect],
) -> Result<(), String> {
    use LandingPhase::{Advisory, Checking, Failed, Merged, Merging};

    if before.phase.is_final() {
        if after != before || !effects.is_empty() {
            return Err("a final phase changed or returned effects".into());
        }
        return Ok(());
    }
    let poll = match seen {
        Observation::Poll { pr, checks, .. } => Some((pr, checks)),
        _ => None,
    };
    let failing = poll.is_some_and(|(_, checks)| checks.iter().any(|c| c.bucket.failed()));
    // Without an answer, the last one on the same commit and base stands. A state from
    // before Vapor recorded the base names none.
    let same = |pr: &PrView| {
        before.head_sha == pr.head_sha
            && (before.base_ref.is_empty() || before.base_ref == pr.base_ref)
    };
    let held = poll.is_some_and(|(pr, _)| {
        pr.action_required
            .unwrap_or(same(pr) && before.workflow_held)
    });
    let conflicts = poll.is_some_and(|(pr, _)| {
        pr.conflicting
            .unwrap_or(same(pr) && before.conflict_known())
    });
    let requests = || {
        poll.into_iter()
            .flat_map(|(_, checks)| checks)
            .filter(|c| c.bucket == Bucket::ActionRequired)
    };
    let asks = requests().next().is_some();
    let mut merges = 0;
    let mut stops = 0;
    let mut recalls = 0;
    let mut keys = BTreeSet::new();
    for (index, effect) in effects.iter().enumerate() {
        match effect {
            Effect::QueueMerge { sha } => {
                merges += 1;
                let Some((pr, _)) = poll else {
                    return Err("a merge was queued without a poll".into());
                };
                if held {
                    return Err("a merge was queued while a workflow needed attention".into());
                }
                if failing {
                    return Err("a merge was queued with a failed check on the head".into());
                }
                if asks {
                    return Err("a merge was queued while a check asked for action".into());
                }
                if pr.review.is_some() {
                    return Err("a merge was queued while a review blocked it".into());
                }
                if !before.merge || !after.merge {
                    return Err("a merge was queued for a landing that only watches".into());
                }
                if *sha != pr.head_sha || *sha != after.head_sha || sha.is_empty() {
                    return Err("a merge was queued for a stale head commit".into());
                }
                if pr.state != PrState::Open
                    || pr.draft
                    || pr.labels.iter().any(|l| l.eq_ignore_ascii_case(HOLD_LABEL))
                    || pr.auto_merge
                    || pr.in_merge_queue
                    || conflicts
                {
                    return Err("a merge was queued for a pull request that takes none".into());
                }
                if (matches!(before.phase, Failed | Merging)
                    || before.merge_blocked
                    || before.queue_status.is_some())
                    && before.head_sha == *sha
                    && before.base_ref == pr.base_ref
                {
                    return Err("a merge was repeated on the same head and base".into());
                }
                if after.phase != Merging {
                    return Err("a queued merge did not enter merging".into());
                }
            }
            Effect::FetchLog { check } => {
                if !check.bucket.failed() || job_ref(&check.link).is_none() {
                    return Err("a log was fetched for a check that has none".into());
                }
                if !matches!(
                    effects.get(index + 1),
                    Some(Effect::Notify {
                        kind: NotifyKind::Failed | NotifyKind::AdvisoryFailed,
                        ..
                    })
                ) {
                    return Err("a fetched log has no failure message after it".into());
                }
            }
            Effect::Notify { key, kind } => {
                if before.notified.contains(key) || !keys.insert(key) {
                    return Err(format!("the message {key} was sent twice"));
                }
                if !after.notified.contains(key) {
                    return Err(format!("the message {key} was not recorded"));
                }
                if !key.starts_with(kind.as_str()) {
                    return Err(format!("the message {key} is not of its kind"));
                }
                let fits = match kind {
                    NotifyKind::ChecksPassed | NotifyKind::Prerequisite => {
                        after.phase == Checking
                            && after.merge_attempts == 0
                            && after.required_ready
                            && !failing
                            && !held
                            && !asks
                            && !conflicts
                            && poll.is_some_and(|(pr, _)| {
                                let hold =
                                    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(HOLD_LABEL));
                                let eligible = if *kind == NotifyKind::Prerequisite {
                                    hold || (pr.draft && after.merge)
                                } else {
                                    !hold && !after.merge
                                };
                                pr.state == PrState::Open
                                    && !pr.auto_merge
                                    && !pr.in_merge_queue
                                    && pr.review.is_none()
                                    && eligible
                            })
                    }
                    NotifyKind::Failed => after.phase == Failed && failing,
                    NotifyKind::Rerun => {
                        before.phase == Failed
                            && before.head_sha == after.head_sha
                            && after.phase == Failed
                            && after.rerun_notice.as_ref() == Some(key)
                            && poll.is_some_and(|(pr, _)| pr.state == PrState::Open)
                            && (failing
                                || (!held
                                    && !asks
                                    && matches!(
                                        after.detail.as_str(),
                                        RERUN_PASSED | RERUN_CONFLICT
                                    )))
                    }
                    NotifyKind::AdvisoryFailed => after.phase == Merged && failing,
                    NotifyKind::Merged => {
                        matches!(after.phase, Merged | Advisory)
                            && (poll.is_some_and(|(pr, _)| pr.state == PrState::Merged)
                                || matches!(
                                    seen,
                                    Observation::Recall(MergeRecall::Merged)
                                        | Observation::MergeConfirmed { .. }
                                        | Observation::RecallMerged { .. }
                                ))
                    }
                    NotifyKind::NoChecks => {
                        after.phase == LandingPhase::Abandoned
                            && !conflicts
                            && poll.is_some_and(|(_, checks)| checks.is_empty())
                    }
                    NotifyKind::MergeFailed => {
                        matches!(seen, Observation::MergeFailed { .. })
                            || (matches!(
                                before.queue_status,
                                Some(QueueStatus::Rechecking | QueueStatus::Missing)
                            ) && after.merge_missing()
                                && after.merge_blocked
                                && after.phase == Checking
                                && after.merge
                                && after.required_ready
                                && !held
                                && !asks
                                && !failing
                                && !conflicts
                                && poll.is_some_and(|(pr, _)| {
                                    pr.state == PrState::Open
                                        && !pr.auto_merge
                                        && !pr.in_merge_queue
                                        && !pr.draft
                                        && pr.review.is_none()
                                        && !pr
                                            .labels
                                            .iter()
                                            .any(|l| l.eq_ignore_ascii_case(HOLD_LABEL))
                                }))
                    }
                    NotifyKind::WorkflowAction => {
                        matches!(after.phase, Checking | Merging)
                            && after.detail == WORKFLOW_ACTION
                            && !after.required_ready
                            && held
                            && !asks
                            && poll.is_some_and(|(pr, _)| pr.state == PrState::Open)
                    }
                    NotifyKind::CheckAction => {
                        matches!(after.phase, Checking | Merging | Failed)
                            && after.asks_for_action()
                            && !after.required_ready
                            && asks
                            && !failing
                            && poll.is_some_and(|(pr, _)| pr.state == PrState::Open)
                    }
                    NotifyKind::Conflicting => {
                        after.phase == Checking
                            && poll.is_some_and(|(pr, _)| {
                                pr.state == PrState::Open && pr.conflicting == Some(true)
                            })
                    }
                };
                if !fits {
                    return Err(format!("the message {key} does not fit what was seen"));
                }
            }
            Effect::RecallMerge => {
                recalls += 1;
                if !before.merge_queued || !after.recalling || after.phase.is_final() {
                    return Err("a merge was recalled that this open landing does not own".into());
                }
            }
            Effect::Stop => stops += 1,
        }
    }
    if merges > 1 {
        return Err("one step queued more than one merge".into());
    }
    // A cancel recalls the landing's own queued merge unless the pull request
    // already merged, and asks again until it hears what became of it.
    let answer = match seen {
        Observation::Recall(outcome) => Some(*outcome),
        Observation::RecallMerged { .. } => Some(MergeRecall::Merged),
        _ => None,
    };
    let owed = if before.recalling {
        answer.is_none()
    } else {
        matches!(seen, Observation::Cancelled) && before.merge_queued && before.phase != Advisory
    };
    if recalls != usize::from(owed) {
        return Err("a cancel recalls the landing's queued merge exactly once".into());
    }
    if after.merge_queued != before.merge_queued {
        return Err("a step changed what only the daemon records about the merge".into());
    }
    match (before.recalling, answer) {
        // The answer ends the landing: merged when the pull request merged first.
        (true, Some(outcome)) => {
            let phase = if outcome == MergeRecall::Merged {
                Merged
            } else {
                LandingPhase::Abandoned
            };
            if after.phase != phase || after.recall != Some(outcome) || after.recalling {
                return Err("a recall's answer did not end the landing as it says".into());
            }
        }
        (true, None) => {
            if after != before || effects.len() != 1 {
                return Err("a landing that waits on a recall did something else".into());
            }
        }
        (false, Some(_)) => {
            if after != before || !effects.is_empty() {
                return Err("an answer to no recall changed the landing".into());
            }
        }
        (false, None) => {
            if after.recall != before.recall {
                return Err("a recall was answered without an answer".into());
            }
        }
    }
    if stops != usize::from(after.phase.is_final()) {
        return Err("a landing stops exactly when it reaches a final phase".into());
    }
    if matches!(after.phase, Merged | Advisory) && !after.notified.contains(MERGED_KEY) {
        return Err("a merged landing sent no merged message".into());
    }
    if after.merge_commit != before.merge_commit
        && !matches!(seen,Observation::Poll{pr,..} if before.merge_commit.is_none()
            && pr.state==PrState::Merged && after.merge_commit==pr.merge_commit
            && after.merged_head.as_deref()==Some(pr.head_sha.as_str()))
    {
        return Err("a merge commit must come from the same observation as the merged head".into());
    }
    if after.merged_head != before.merged_head {
        let observed = match seen {
            Observation::Poll { pr, .. } if pr.state == PrState::Merged => &pr.head_sha,
            Observation::RecallMerged { head_sha } | Observation::MergeConfirmed { head_sha } => {
                head_sha
            }
            _ => return Err("the merged head changed without a merge observation".into()),
        };
        if before.merged_head.is_some() || after.merged_head.as_ref() != Some(observed) {
            return Err("the landing recorded the wrong merged head".into());
        }
    }
    if before.phase == Failed
        && matches!(after.phase, Checking | Merging)
        && after.head_sha == before.head_sha
        && after.base_ref == before.base_ref
    {
        return Err("failed was left without a new head commit or base".into());
    }
    if before.phase == Advisory && !matches!(after.phase, Advisory | Merged) {
        return Err("a merged pull request left the merged phases".into());
    }
    if after.phase == Failed && !(failing || before.phase == Failed) {
        return Err("a landing failed with no failed check".into());
    }
    // Once nothing comes before it, a request reaches the session.
    if let Some((pr, _)) = poll
        && pr.state == PrState::Open
        && !pr.head_sha.is_empty()
        && !before.recalling
        && !failing
        && (after.phase == Failed || (matches!(after.phase, Checking | Merging) && !conflicts))
        && requests().any(|c| !after.asked.contains(&c.name))
    {
        return Err("a check asks for action and the session did not hear of it".into());
    }
    if poll.is_none() && after.phase == Merging && before.phase != Merging {
        return Err("merging was entered without a poll".into());
    }
    // A check that fails on the merged commit has a line of its own, unless the last the
    // session heard is that this same check failed.
    if let Some((pr, _)) = poll
        && pr.state == PrState::Merged
        && pr.head_sha == after.head_sha
        && after.phase == Merged
        && failing
        && !after.notified.contains(ADVISORY_FAILED_KEY)
        && (before.told_passed()
            || !before.failed_check.as_ref().is_some_and(|told| {
                after.failed_check.as_ref().is_some_and(|c| {
                    c.bucket.failed() && c.name == told.name && c.workflow == told.workflow
                })
            }))
    {
        return Err("a merged commit fails a check that no message names".into());
    }
    if !before.notified.is_subset(&after.notified) {
        return Err("a sent message was forgotten".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use LandingPhase::{Abandoned, Advisory, Checking, Failed, Merged, Merging};

    const A: &str = "aaaaaaa1";
    const B: &str = "bbbbbbb2";
    const JOB: &str = "https://github.com/o/r/actions/runs/11/job/22";

    fn check(name: &str, bucket: Bucket) -> Check {
        Check {
            name: name.into(),
            bucket,
            workflow: "CI".into(),
            link: JOB.into(),
        }
    }

    fn status(name: &str, bucket: Bucket) -> Check {
        Check {
            name: name.into(),
            bucket,
            workflow: String::new(),
            link: "https://ci.example/build/7".into(),
        }
    }

    fn open(sha: &str) -> PrView {
        PrView {
            base_ref: "main".into(),
            state: PrState::Open,
            draft: false,
            merge_commit: None,
            head_sha: sha.into(),
            labels: Vec::new(),
            auto_merge: false,
            in_merge_queue: false,
            conflicting: Some(false),
            action_required: Some(false),
            review: None,
        }
    }

    fn poll(pr: PrView, checks: &[Check], required: &[&str]) -> Observation {
        Observation::Poll {
            pr,
            checks: checks.to_vec(),
            required: required.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn new() -> LandingState {
        LandingState::new("o/r", 84, "https://github.com/o/r/pull/84", true, 1_000)
    }

    /// Steps and checks the invariants on the way.
    fn go(state: &mut LandingState, seen: Observation, now: u64) -> Vec<Effect> {
        let before = state.clone();
        let effects = step(state, seen.clone(), now);
        verify_step(&before, &seen, state, &effects).unwrap();
        effects
    }

    fn queue(sha: &str) -> Effect {
        Effect::QueueMerge { sha: sha.into() }
    }

    fn notify(key: &str, kind: NotifyKind) -> Effect {
        Effect::Notify {
            key: key.into(),
            kind,
        }
    }

    // [land.commit] Keep a verified merge while its check results are unavailable.
    #[test]
    fn a_confirmed_merge_waits_for_checks_and_keeps_the_first_head() {
        let mut state = new();
        go(
            &mut state,
            poll(open(A), &[check("build", Bucket::Pending)], &[]),
            1_000,
        );
        state.in_merge_queue = true;
        let confirmed = |sha: &str| {
            serde_json::from_value::<Observation>(
                serde_json::json!({"merge_confirmed": {"head_sha": sha}}),
            )
            .unwrap()
        };
        assert_eq!(
            go(&mut state, confirmed(B), 1_010),
            [notify("merged", NotifyKind::Merged)]
        );
        assert_eq!(state.phase, Advisory);
        assert_eq!(state.merged_head.as_deref(), Some(B));
        assert_eq!((state.checks_passed, state.checks_total), (0, 0));
        assert!(!state.in_merge_queue && !state.required_ready);
        let mut state =
            serde_json::from_str::<LandingState>(&serde_json::to_string(&state).unwrap()).unwrap();
        assert!(go(&mut state, confirmed(A), 1_020).is_empty());
        assert_eq!(state.merged_head.as_deref(), Some(B));
        assert_eq!(state.head_sha, B);
        assert_eq!(
            go(&mut state, Observation::ForgeError, 1_010 + ADVISORY_SECS),
            [Effect::Stop]
        );
        assert_eq!(state.phase, Merged);
        let mut invalid = new();
        assert!(go(&mut invalid, confirmed(""), 1_000).is_empty());
        assert_eq!(invalid.phase, Checking);
        assert!(invalid.merged_head.is_none());
    }

    // [land.commit] A later poll can supply the missing merge commit
    // only for the head recorded with the first merge.
    #[test]
    fn a_confirmed_merge_accepts_only_a_matching_receipt_once() {
        let mut state = new();
        let head = "b".repeat(40);
        let commit = "c".repeat(40);
        let other = "d".repeat(40);
        go(
            &mut state,
            Observation::MergeConfirmed {
                head_sha: head.clone(),
            },
            1_010,
        );
        let update = |sha: &str, receipt: &str| {
            let mut pr = open(sha);
            pr.state = PrState::Merged;
            pr.merge_commit = Some(receipt.to_owned());
            poll(pr, &[check("docs", Bucket::Pending)], &[])
        };
        for (at, pr, receipt) in [(1_020, A, other.as_str()), (1_030, head.as_str(), "bad")] {
            go(&mut state, update(pr, receipt), at);
            assert!(state.merge_commit.is_none());
        }
        go(&mut state, update(&head, &commit), 1_040);
        assert_eq!(state.merge_commit.as_ref(), Some(&commit));
        go(&mut state, update(&head, &other), 1_050);
        assert_eq!(state.merge_commit.as_ref(), Some(&commit));
        assert_eq!(state.merged_head.as_ref(), Some(&head));
    }

    // [land.commit] A different commit cannot supply a passing or failing
    // result for the already confirmed merge.
    #[test]
    fn advisory_ignores_results_for_another_merged_head() {
        for bucket in [Bucket::Pass, Bucket::Fail, Bucket::Pending] {
            let mut state = new();
            go(
                &mut state,
                Observation::MergeConfirmed { head_sha: A.into() },
                1_010,
            );
            let mut other = open(B);
            other.state = PrState::Merged;
            let wrong = poll(other, &[check("docs", bucket)], &[]);
            assert!(go(&mut state, wrong.clone(), 1_020).is_empty());
            assert_eq!(state.phase, Advisory);
            assert_eq!(state.head_sha, A);
            assert!(state.failed_check.is_none());
            assert_eq!(go(&mut state, wrong, 1_010 + ADVISORY_SECS), [Effect::Stop]);
            assert_eq!(state.phase, Merged);
        }
    }

    // [land.commit] Neither a cancellation nor an incomplete merge read
    // proves that a previously failed check failed on the merged commit.
    #[test]
    fn a_merge_without_checks_does_not_repeat_a_failure_from_before_the_merge() {
        for cancel in [true, false] {
            let mut state = new();
            go(
                &mut state,
                poll(open(A), &[check("build", Bucket::Fail)], &[]),
                1_001,
            );
            go(
                &mut state,
                poll(
                    open(A),
                    &[check("build", Bucket::Pass), check("docs", Bucket::Pending)],
                    &[],
                ),
                1_002,
            );
            assert!(state.failed_check.is_some());
            if cancel {
                state.merge_queued = true;
                go(&mut state, Observation::Cancelled, 1_003);
                go(
                    &mut state,
                    Observation::RecallMerged { head_sha: A.into() },
                    1_004,
                );
            } else {
                go(
                    &mut state,
                    Observation::MergeConfirmed { head_sha: A.into() },
                    1_004,
                );
            }
            assert!(!state.merged_with_failure());
            assert!(state.failed_check.is_none());
            assert_eq!((state.checks_passed, state.checks_total), (0, 0));
        }
    }

    // [land.commit]
    #[test]
    fn changing_the_base_restarts_checks_on_the_same_commit() {
        let mut state = new();
        go(
            &mut state,
            poll(open(A), &[check("old", Bucket::Fail)], &["old"]),
            1_001,
        );
        assert_eq!(state.phase, Failed);
        let mut state: LandingState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        state.merge = false;
        let release = PrView {
            base_ref: "release".into(),
            ..open(A)
        };
        let checks = [check("release", Bucket::Pass)];
        assert_eq!(
            go(
                &mut state,
                poll(release.clone(), &checks, &["release"]),
                1_002
            ),
            [notify(
                &format!("checks_passed/{A}/base/1"),
                NotifyKind::ChecksPassed
            )]
        );
        assert!(state.required_ready && state.failed_check.is_none());
        assert_eq!(state.phase, Checking);
        state.merge = true;
        assert_eq!(
            go(&mut state, poll(release, &checks, &["release"]), 1_003),
            [queue(A)]
        );
    }

    // [land.commit]
    #[test]
    fn a_retry_follows_the_current_base_even_if_the_head_and_job_repeat() {
        let mut state = new();
        let mut keys = Vec::new();
        for branch in ["main", "release", "main"] {
            let pr = PrView {
                base_ref: branch.into(),
                ..open(A)
            };
            go(
                &mut state,
                poll(pr.clone(), &[check("test", Bucket::Fail)], &["test"]),
                1_010,
            );
            let effects = go(
                &mut state,
                poll(pr, &[check("test", Bucket::Pass)], &["test"]),
                1_030,
            );
            let [
                Effect::Notify {
                    key,
                    kind: NotifyKind::Rerun,
                },
            ] = &effects[..]
            else {
                panic!("missing retry notice for {branch}");
            };
            assert_eq!(Line::parse(key), Some(Line::Rerun { sha: A }));
            keys.push(key.clone());
        }
        let messages: Vec<_> = keys.iter().map(String::as_str).collect();
        assert_eq!(
            judge_lines(&messages, LandingNow::Stored(&state)),
            [LineFate::Stale, LineFate::Stale, LineFate::Type]
        );
    }

    // [land.commit]
    #[test]
    fn a_retarget_reports_its_own_failure_and_retires_the_old_line() {
        let mut state = new();
        let mut keys = Vec::new();
        for (branch, check_name) in [("main", "lint"), ("release", "build"), ("main", "unit")] {
            let pr = PrView {
                base_ref: branch.into(),
                ..open(A)
            };
            let failed = check(check_name, Bucket::Fail);
            let effects = go(&mut state, poll(pr, &[failed], &[check_name]), 1_001);
            let Some(Effect::Notify {
                key,
                kind: NotifyKind::Failed,
            }) = effects.last()
            else {
                panic!("missing notice for {branch}");
            };
            assert_eq!(Line::parse(key), Some(Line::Failed { sha: A }));
            keys.push(key.clone());
        }
        let messages: Vec<_> = keys.iter().map(String::as_str).collect();
        assert_eq!(
            judge_lines(&messages, LandingNow::Stored(&state)),
            [LineFate::Stale, LineFate::Stale, LineFate::Type]
        );
    }

    #[test]
    fn landing_preferences_name_one_exact_destination() {
        assert_eq!(
            landing_repository_url("https://Git.Example:443/Org/Name/").as_deref(),
            Some("https://git.example/org/name")
        );
        for bad in [
            "https://git.example/org/name/pull/1",
            "https://git.example/org/name.git",
            "http://git.example/org/name",
            "https://user@git.example/org/name",
            "https://git.example/a/b?x",
            "https://git.example/a//b",
        ] {
            assert_eq!(landing_repository_url(bad), None, "{bad}");
        }
        assert!(valid_base_ref("release/v1.0"));
        for bad in [
            "",
            "-",
            "HEAD",
            "*",
            "release/*",
            "@{x}",
            "a..b",
            "a/b.lock",
            ".hide",
            "a\nb",
            "a//b",
        ] {
            assert!(!valid_base_ref(bad), "{bad}");
        }
    }

    #[test]
    fn a_repository_name_and_a_commit_id_never_read_as_a_flag_or_a_path() {
        for good in [
            "vaportown/vapor",
            "vaportown/.github",
            "a-b/c_d.e",
            "A/B",
            "o/n-",
        ] {
            assert!(valid_repo(good), "{good}");
        }
        let long_owner = format!("{}/n", "o".repeat(40));
        let long_name = format!("o/{}", "n".repeat(101));
        for bad in [
            "",
            "vapor",
            "/",
            "o/",
            "/n",
            "o/n/x",
            "-o/n",
            "o/-n",
            "o/.",
            "o/..",
            "o_x/n",
            "o/n n",
            "o/n;id",
            "o/$(id)",
            "o/n\n",
            "o\u{e9}/n",
            "o/n?x",
            "--repo/x",
            long_owner.as_str(),
            long_name.as_str(),
        ] {
            assert!(!valid_repo(bad), "{bad}");
        }
        assert!(valid_sha(&"a1".repeat(20)) && valid_sha(&"0f".repeat(32)));
        for bad in [
            "",
            "main",
            "--admin",
            &"A1".repeat(20),
            &"a".repeat(39),
            &"g".repeat(40),
        ] {
            assert!(!valid_sha(bad), "{bad}");
        }
    }

    #[test]
    fn the_required_set_is_the_forges_list_or_a_fallback() {
        let checks = [
            check("build", Bucket::Pass),
            check("lint", Bucket::Skipping),
            status("deploy", Bucket::Pending),
        ];
        let named = required_set(&checks, &["Required".into(), String::new()]);
        assert!(!named.fallback);
        assert_eq!(named.names, BTreeSet::from(["Required".to_owned()]));

        // No required name: the checks of a workflow that are not skipped.
        let fallback = required_set(&checks, &[]);
        assert!(fallback.fallback);
        assert_eq!(fallback.names, BTreeSet::from(["build".to_owned()]));

        // No check of a workflow: every check that is not skipped.
        let statuses = [
            status("deploy", Bucket::Pending),
            status("old", Bucket::Skipping),
        ];
        let all = required_set(&statuses, &[]);
        assert_eq!(all.names, BTreeSet::from(["deploy".to_owned()]));
        assert!(required_set(&[], &[]).names.is_empty());
    }

    #[test]
    fn required_checks_pass_then_the_merge_is_queued_and_reported_once() {
        let mut s = new();
        let pending = [check("build", Bucket::Pending), check("docs", Bucket::Pass)];
        assert!(go(&mut s, poll(open(A), &pending, &["build"]), 1_010).is_empty());
        assert_eq!((s.phase, s.checks_passed, s.checks_total), (Checking, 1, 2));
        assert_eq!(s.head_sha, A);

        // A check that is not required and still runs does not hold the merge.
        let passed = [check("build", Bucket::Pass), check("docs", Bucket::Pending)];
        assert_eq!(
            go(&mut s, poll(open(A), &passed, &["build"]), 1_030),
            [queue(A)]
        );
        assert_eq!(s.phase, Merging);
        // While merging nothing is queued again.
        let queued = PrView {
            auto_merge: true,
            ..open(A)
        };
        assert!(go(&mut s, poll(queued, &passed, &["build"]), 1_050).is_empty());
        assert!(go(&mut s, poll(open(A), &passed, &["build"]), 1_055).is_empty());

        let merged = PrView {
            state: PrState::Merged,
            ..open(A)
        };
        let done = [check("build", Bucket::Pass), check("docs", Bucket::Pass)];
        assert_eq!(
            go(&mut s, poll(merged.clone(), &done, &["build"]), 1_070),
            [notify("merged", NotifyKind::Merged), Effect::Stop]
        );
        assert_eq!(s.phase, Merged);
        assert_eq!(next_poll_secs(&s, 1_070), None);
        // Final: nothing more happens, whatever is seen.
        let frozen = s.clone();
        assert!(go(&mut s, poll(merged, &done, &["build"]), 1_090).is_empty());
        assert!(go(&mut s, Observation::Cancelled, 1_091).is_empty());
        assert!(go(&mut s, Observation::ForgeError, 999_999).is_empty());
        assert_eq!(s, frozen);
    }

    #[test]
    fn a_required_check_that_is_missing_or_skipped_is_handled() {
        let mut s = new();
        // `build` is required and has not reported yet.
        let docs = [check("docs", Bucket::Pass)];
        assert!(go(&mut s, poll(open(A), &docs, &["build"]), 1_010).is_empty());
        // A name required on this head stays required when a later read omits it.
        assert!(go(&mut s, poll(open(A), &docs, &[]), 1_030).is_empty());
        assert!(go(&mut s, poll(open(A), &docs, &[]), 1_050).is_empty());
        assert_eq!(s.phase, Checking);
        // A skipped required check counts as passed.
        let skipped = [
            check("docs", Bucket::Pass),
            check("build", Bucket::Skipping),
        ];
        assert_eq!(go(&mut s, poll(open(A), &skipped, &[]), 1_070), [queue(A)]);

        // Two checks share a required name: both have to pass.
        let mut s = new();
        let twins = [
            check("build", Bucket::Pass),
            check("build", Bucket::Pending),
        ];
        assert!(go(&mut s, poll(open(A), &twins, &["build"]), 1_010).is_empty());
    }

    #[test]
    fn a_new_head_forgets_the_required_names_of_the_old_one() {
        let mut s = new();
        let docs = [check("docs", Bucket::Pass)];
        assert!(go(&mut s, poll(open(A), &docs, &["build"]), 1_010).is_empty());
        // On the new head the forge names `docs`, and `build` is gone.
        assert_eq!(
            go(&mut s, poll(open(B), &docs, &["docs"]), 1_030),
            [queue(B)]
        );
    }

    #[test]
    fn without_required_checks_the_same_complete_set_is_needed_twice() {
        let mut s = new();
        let one = [check("build", Bucket::Pass)];
        assert!(go(&mut s, poll(open(A), &one, &[]), 1_010).is_empty());
        // A second workflow check appears: the set changed, so the count restarts.
        let two = [check("build", Bucket::Pass), check("test", Bucket::Pass)];
        assert!(go(&mut s, poll(open(A), &two, &[]), 1_030).is_empty());
        // One of them runs again: not complete.
        let rerun = [check("build", Bucket::Pass), check("test", Bucket::Pending)];
        assert!(go(&mut s, poll(open(A), &rerun, &[]), 1_050).is_empty());
        assert!(go(&mut s, poll(open(A), &two, &[]), 1_070).is_empty());
        // A status with no workflow is outside the set and does not hold it.
        let with_status = [
            check("build", Bucket::Pass),
            check("test", Bucket::Pass),
            status("deploy", Bucket::Pending),
        ];
        assert_eq!(
            go(&mut s, poll(open(A), &with_status, &[]), 1_090),
            [queue(A)]
        );

        // Only statuses: every one that is not skipped has to pass, twice.
        let mut s = new();
        let statuses = [status("ci", Bucket::Pass), status("old", Bucket::Skipping)];
        assert!(go(&mut s, poll(open(A), &statuses, &[]), 1_010).is_empty());
        assert_eq!(go(&mut s, poll(open(A), &statuses, &[]), 1_030), [queue(A)]);

        // Every check skipped: the set is empty and nothing is ever merged.
        let mut s = new();
        let skipped = [check("build", Bucket::Skipping)];
        for at in [1_010, 1_030, 1_500, 5_000] {
            assert!(go(&mut s, poll(open(A), &skipped, &[]), at).is_empty());
        }
        assert_eq!(s.phase, Checking);
    }

    #[test]
    fn a_head_with_no_checks_after_five_minutes_is_abandoned_with_one_message() {
        let mut s = new();
        assert!(go(&mut s, poll(open(A), &[], &[]), 1_010).is_empty());
        assert!(go(&mut s, poll(open(A), &[], &[]), 1_309).is_empty());
        // A new head restarts the five minutes.
        assert!(go(&mut s, poll(open(B), &[], &[]), 1_320).is_empty());
        assert!(go(&mut s, poll(open(B), &[], &[]), 1_619).is_empty());
        assert_eq!(s.phase, Checking);
        assert_eq!(
            go(&mut s, poll(open(B), &[], &[]), 1_620),
            [notify("no_checks", NotifyKind::NoChecks), Effect::Stop]
        );
        assert_eq!((s.phase, s.detail.as_str()), (Abandoned, "no checks ran"));
    }

    #[test]
    fn a_failed_check_with_a_log_fails_the_landing_at_once() {
        let mut s = new();
        // `docs` is not required, and its failure still counts.
        let checks = [check("build", Bucket::Pass), check("docs", Bucket::Fail)];
        let effects = go(&mut s, poll(open(A), &checks, &["build"]), 1_010);
        assert_eq!(
            effects,
            [
                Effect::FetchLog {
                    check: checks[1].clone()
                },
                notify(&format!("failed/{A}"), NotifyKind::Failed),
            ]
        );
        assert_eq!((s.phase, s.detail.as_str()), (Failed, "docs failed"));
        assert_eq!(s.failed_check.as_ref(), Some(&checks[1]));
        assert!(s.notified(&format!("failed/{A}")));

        // A cancelled check counts as failed, and the message names one check.
        let mut s = new();
        let checks = [
            check("zeta", Bucket::Cancel),
            check("alpha", Bucket::Fail),
            status("deploy", Bucket::Fail),
        ];
        let effects = go(&mut s, poll(open(A), &checks, &[]), 1_010);
        assert_eq!(effects.len(), 2);
        assert_eq!(s.detail, "alpha and 2 more failed");
        let mut s = new();
        let cancelled = [check("build", Bucket::Cancel)];
        assert_eq!(go(&mut s, poll(open(A), &cancelled, &[]), 1_010).len(), 2);
        assert_eq!(s.phase, Failed);
    }

    #[test]
    fn the_first_failing_status_clears_the_previous_pass() {
        let mut state = new();
        state.merge = false;
        for (time, bucket, ready) in [
            (1_010, Bucket::Pass, true),
            (1_030, Bucket::Fail, false),
            (1_050, Bucket::Pass, true),
        ] {
            let seen = poll(open(A), &[status("deploy", bucket)], &["deploy"]);
            let effects = go(&mut state, seen, time);
            if time == 1_010 {
                assert_eq!(
                    effects,
                    [notify(
                        &format!("checks_passed/{A}"),
                        NotifyKind::ChecksPassed
                    )]
                );
            } else {
                assert!(effects.is_empty());
            }
            assert_eq!(state.phase, Checking);
            assert_eq!(state.required_ready, ready);
            assert_eq!(state.detail, if ready { "checks passed" } else { "" });
        }
    }

    #[test]
    fn a_failure_with_no_log_has_to_be_seen_twice() {
        let mut s = new();
        let failing = [check("build", Bucket::Pass), status("deploy", Bucket::Fail)];
        assert!(go(&mut s, poll(open(A), &failing, &["build"]), 1_010).is_empty());
        // Unconfirmed, and no merge is queued although `build` passed.
        assert_eq!(s.phase, Checking);
        // It cleared before the next poll: no message, and the merge goes ahead.
        let settled = [check("build", Bucket::Pass), status("deploy", Bucket::Pass)];
        assert_eq!(
            go(&mut s, poll(open(A), &settled, &["build"]), 1_030),
            [queue(A)]
        );

        let mut s = new();
        assert!(go(&mut s, poll(open(A), &failing, &["build"]), 1_010).is_empty());
        // Still failing: a message with no log to fetch.
        assert_eq!(
            go(&mut s, poll(open(A), &failing, &["build"]), 1_030),
            [notify(&format!("failed/{A}"), NotifyKind::Failed)]
        );
        assert_eq!(s.phase, Failed);
    }

    // [land.commit]
    #[test]
    fn a_rerun_wakes_the_session_once_without_requesting_a_merge() {
        for bucket in [Bucket::Fail, Bucket::Pass] {
            let mut state = new();
            let original = check("test", Bucket::Fail);
            go(&mut state, poll(open(A), &[original], &["test"]), 1_010);
            // Even a fast rerun can finish between polls.
            let next = Check {
                link: "https://github.com/o/r/actions/runs/11/job/99".into(),
                ..check("test", bucket)
            };
            let seen = poll(open(A), &[next], &["test"]);
            let effects = go(&mut state, seen.clone(), 1_030);
            let [Effect::Notify { key, .. }] = &effects[..] else {
                panic!("{bucket:?} rerun should send one notice, got {effects:?}");
            };
            assert_eq!(state.phase, Failed);
            assert!(!state.required_ready);
            let mut state = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
            assert!(go(&mut state, seen, 1_050).is_empty());
            assert_eq!(
                judge_lines(&[&format!("failed/{A}"), key], LandingNow::Stored(&state)),
                [LineFate::Stale, LineFate::Type]
            );
            go(&mut state, poll(open(B), &[], &[]), 1_070);
            assert_eq!(
                judge_lines(&[key], LandingNow::Stored(&state)),
                [LineFate::Stale]
            );
        }
    }

    // [land.commit]
    #[test]
    fn a_retry_follows_the_downstream_failure_and_keeps_the_first_log() {
        let mut state = new();
        let original = check("lint", Bucket::Fail);
        go(
            &mut state,
            poll(open(A), std::slice::from_ref(&original), &[]),
            1_010,
        );
        let retry = |id, bucket| {
            poll(
                open(A),
                &[
                    Check {
                        link: "https://github.com/o/r/actions/runs/7/job/101".into(),
                        ..check("lint", Bucket::Pass)
                    },
                    Check {
                        link: format!("https://github.com/o/r/actions/runs/7/job/{id}"),
                        ..check("deploy", bucket)
                    },
                ],
                &[],
            )
        };
        for (at, id) in [(1_030, 102), (1_110, 103), (1_190, 104)] {
            if id == 103 {
                assert!(go(&mut state, retry(id, Bucket::Pending), at - 20).is_empty());
            }
            let result = go(&mut state, retry(id, Bucket::Fail), at);
            let [
                Effect::Notify {
                    key,
                    kind: NotifyKind::Rerun,
                },
            ] = &result[..]
            else {
                panic!("missing downstream result {id}");
            };
            assert!(go(&mut state, retry(id, Bucket::Fail), at + 20).is_empty());
            assert_eq!(
                judge_lines(&[key], LandingNow::Stored(&state)),
                [LineFate::Type]
            );
            assert_eq!(state.failed_check.as_ref(), Some(&original));
        }
        assert_eq!(go(&mut state, retry(105, Bucket::Pass), 1_230).len(), 1);
        assert_eq!(state.detail, RERUN_PASSED);
    }

    // [land.commit]
    #[test]
    fn each_observed_retry_of_the_same_status_wakes_the_session_once() {
        let mut state = new();
        let failing = poll(open(A), &[status("test", Bucket::Fail)], &["test"]);
        let pending = poll(open(A), &[status("test", Bucket::Pending)], &["test"]);
        // A status without an Actions job has to fail twice to be confirmed.
        assert!(go(&mut state, failing.clone(), 1_010).is_empty());
        assert_eq!(go(&mut state, failing.clone(), 1_030).len(), 1);
        for at in [1_050, 1_150] {
            assert!(go(&mut state, pending.clone(), at).is_empty());
            assert!(go(&mut state, pending.clone(), at + 20).is_empty());
            let result = go(&mut state, failing.clone(), at + 40);
            assert!(matches!(
                result.as_slice(),
                [Effect::Notify {
                    kind: NotifyKind::Rerun,
                    ..
                }]
            ));
            assert!(go(&mut state, failing.clone(), at + 60).is_empty());
        }
    }

    // [land.commit]
    #[test]
    fn a_sibling_failure_or_an_ambiguous_job_is_not_a_retry() {
        let mut state = new();
        let failed = check("lint", Bucket::Fail);
        let sibling = check("test", Bucket::Fail);
        go(
            &mut state,
            poll(open(A), std::slice::from_ref(&failed), &[]),
            1_010,
        );
        let other = Check {
            link: "https://github.com/o/r/actions/runs/11/job/99".into(),
            ..failed.clone()
        };
        for checks in [
            vec![sibling, failed.clone()],
            vec![other.clone(), failed],
            vec![Check {
                workflow: "other".into(),
                ..other.clone()
            }],
            vec![Check {
                link: "unreadable".into(),
                ..other.clone()
            }],
        ] {
            assert!(go(&mut state, poll(open(A), &checks, &[]), 1_030).is_empty());
        }
        let result = go(&mut state, poll(open(A), &[other], &[]), 1_050);
        let [Effect::Notify { key, .. }] = &result[..] else {
            panic!("missing retry result")
        };
        let pending = [check("lint", Bucket::Pending)];
        assert!(go(&mut state, poll(open(A), &pending, &[]), 1_060).is_empty());
        assert_eq!(
            judge_lines(&[key], LandingNow::Stored(&state)),
            [LineFate::Stale]
        );
    }

    #[test]
    fn rerun_updates_the_visible_checks_without_rearming_the_merge() {
        let mut state = new();
        let fail = check("tests", Bucket::Fail);
        let pass = Check {
            link: "https://github.com/o/r/actions/runs/7/job/42".into(),
            ..check("tests", Bucket::Pass)
        };
        let lint = check("lint", Bucket::Pass);
        let start = poll(open(A), &[fail.clone(), lint.clone()], &["lint"]);
        assert_eq!(go(&mut state, start, 1_010).len(), 2);
        let mut state = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        let running = [check("tests", Bucket::Pending), lint.clone()];
        assert!(go(&mut state, poll(open(A), &running, &[]), 1_030).is_empty());
        assert_eq!(facet(&state).detail, "checks running after a failure");
        let passed = [pass.clone(), lint.clone(), check("docs", Bucket::Skipping)];
        let result = go(&mut state, poll(open(A), &passed, &[]), 1_050);
        let [Effect::Notify { key, .. }] = &result[..] else {
            panic!("missing retry result");
        };
        assert_eq!(facet(&state).detail, "checks passed after a failure");
        assert_eq!((state.checks_passed, state.checks_total), (2, 2));
        assert!(go(&mut state, Observation::ForgeError, 1_060).is_empty());
        assert_eq!(facet(&state).detail, "checks passed after a failure");

        // A partial result set can also have equal counts. The original check
        // and every required name must be accounted for before reporting success.
        for checks in [
            vec![],
            vec![pass.clone()],
            vec![lint.clone()],
            vec![lint.clone(), status("tests", Bucket::Pass)],
            vec![lint, check("tests", Bucket::Skipping)],
        ] {
            assert!(go(&mut state, poll(open(A), &checks, &[]), 1_070).is_empty());
            assert_eq!(facet(&state).detail, "earlier failure · results incomplete");
            assert_eq!(
                judge_lines(&[key], LandingNow::Stored(&state)),
                [LineFate::Wait]
            );
        }
        assert!(go(&mut state, poll(open(A), &passed, &[]), 1_080).is_empty());
        assert_eq!(
            judge_lines(&[key], LandingNow::Stored(&state)),
            [LineFate::Type]
        );
        let mut waiting = passed.to_vec();
        waiting.push(check("later", Bucket::Pending));
        assert!(go(&mut state, poll(open(A), &waiting, &[]), 1_081).is_empty());
        assert_eq!(
            judge_lines(&[key], LandingNow::Stored(&state)),
            [LineFate::Wait]
        );
        waiting.last_mut().unwrap().bucket = Bucket::Pass;
        assert!(go(&mut state, poll(open(A), &waiting, &[]), 1_082).is_empty());
        assert_eq!(
            judge_lines(&[key], LandingNow::Stored(&state)),
            [LineFate::Type]
        );
        let next = [pass, check("lint", Bucket::Fail)];
        let effects = go(&mut state, poll(open(A), &next, &[]), 1_090);
        assert!(matches!(
            effects.as_slice(),
            [Effect::Notify {
                kind: NotifyKind::Rerun,
                ..
            }]
        ));
        assert_eq!(facet(&state).detail, "lint failed");
        assert_eq!(state.rerun_failure_name.as_deref(), Some("lint"));
        let mut replay = state.clone();
        assert_eq!(go(&mut replay, poll(open(A), &passed, &[]), 1_100).len(), 1);
        assert!(go(&mut replay, poll(open(A), &passed, &[]), 1_105).is_empty());
        assert_eq!(replay.rerun_failure_name, None);
        assert_eq!(state.failed_check.as_ref(), Some(&fail));
        assert_eq!(state.phase, Failed);
        assert!(!state.required_ready);
        assert_eq!(
            go(&mut state, poll(open(B), &passed, &["lint"]), 1_110),
            [queue(B)]
        );
        assert!(facet(&state).detail.is_empty());
        assert_eq!(state.rerun_failure_name, None);
    }

    #[test]
    fn failed_is_left_only_by_a_new_head_and_each_head_is_reported_once() {
        let mut s = new();
        let failing = [check("build", Bucket::Fail)];
        let passing = [check("build", Bucket::Pass)];
        assert_eq!(
            go(&mut s, poll(open(A), &failing, &["build"]), 1_010).len(),
            2
        );
        // The check was run again and passed on the same head: the landing stays failed.
        for at in [1_030, 1_050, 1_070] {
            let effects = go(&mut s, poll(open(A), &passing, &["build"]), at);
            assert_eq!(effects.len(), usize::from(at == 1_030));
            assert!(
                effects
                    .iter()
                    .all(|effect| matches!(effect, Effect::Notify { .. }))
            );
            assert!(go(&mut s, poll(open(A), &failing, &["build"]), at + 5).is_empty());
            assert_eq!(s.phase, Failed);
        }
        let queued = PrView {
            auto_merge: true,
            ..open(A)
        };
        assert!(go(&mut s, poll(queued, &passing, &["build"]), 1_100).is_empty());
        assert!(go(&mut s, Observation::ForgeError, 1_110).is_empty());
        assert!(go(&mut s, Observation::MergeFailed { sha: A.into() }, 1_120).is_empty());
        assert_eq!(s.phase, Failed);

        // A new head returns to checking with nothing carried over.
        let pending = [check("build", Bucket::Pending)];
        assert!(go(&mut s, poll(open(B), &pending, &["build"]), 1_200).is_empty());
        assert_eq!((s.phase, s.detail.as_str()), (Checking, ""));
        assert_eq!(s.failed_check, None);
        assert_eq!(next_poll_secs(&s, 1_200), Some(20));
        // The new head fails too: its own message.
        assert_eq!(
            go(&mut s, poll(open(B), &failing, &["build"]), 1_220)[1],
            notify(&format!("failed/{B}"), NotifyKind::Failed)
        );
        // Back on the first head, which still fails: failed again, no second message.
        assert!(go(&mut s, poll(open(A), &failing, &["build"]), 1_240).is_empty());
        assert_eq!(s.phase, Failed);
        assert_eq!(s.failed_check.as_ref(), Some(&failing[0]));
    }

    #[test]
    fn a_check_that_fails_while_merging_fails_the_landing() {
        let mut s = new();
        let passed = [check("build", Bucket::Pass), check("docs", Bucket::Pending)];
        assert_eq!(
            go(&mut s, poll(open(A), &passed, &["build"]), 1_010),
            [queue(A)]
        );
        let late = [check("build", Bucket::Pass), check("docs", Bucket::Fail)];
        assert_eq!(go(&mut s, poll(open(A), &late, &["build"]), 1_030).len(), 2);
        assert_eq!(s.phase, Failed);
    }

    #[test]
    fn passing_checks_cannot_override_a_blocking_review() {
        let passing = [check("build", Bucket::Pass)];
        for reason in [ReviewBlock::ChangesRequested, ReviewBlock::Required] {
            let mut s = new();
            let blocked = poll(
                PrView {
                    review: Some(reason),
                    ..open(A)
                },
                &passing,
                &["build"],
            );
            let before = s.clone();
            assert!(go(&mut s, blocked.clone(), 1_010).is_empty());
            assert_eq!((s.phase, s.detail.as_str()), (Checking, reason.detail()));
            assert!(s.required_ready);
            let mut wrong = s.clone();
            wrong.phase = Merging;
            assert!(verify_step(&before, &blocked, &wrong, &[queue(A)]).is_err());

            // The reviewer can approve the same commit.
            assert_eq!(
                go(&mut s, poll(open(A), &passing, &["build"]), 1_030),
                [queue(A)]
            );
            assert!(s.detail.is_empty());
        }
    }

    // [land.commit] A session can wait on a review-only watch overnight.
    #[test]
    fn a_watch_reports_ready_once_and_rechecks_the_commit_before_delivery() {
        use LineFate::{Stale, Type, Wait};
        let mut s = new();
        s.merge = false;
        let passing = [check("build", Bucket::Pass)];
        let pending = [check("build", Bucket::Pending)];
        let seen = |pr| poll(pr, &passing, &["build"]);
        let key = format!("checks_passed/{A}");
        let fate = |s: &LandingState| judge_lines(&[&key], LandingNow::Stored(s))[0];
        let before = s.clone();
        let effects = go(&mut s, seen(open(A)), 1_010);
        assert!(matches!(&effects[..], [Effect::Notify { key: k, .. }] if k == &key));
        assert_eq!(fate(&before), Wait);
        assert_eq!(fate(&s), Type);
        let mut s: LandingState =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(go(&mut s, Observation::ForgeError, 1_020).is_empty());
        assert_eq!(fate(&s), Wait);
        assert!(go(&mut s, seen(open(A)), 1_030).is_empty());
        assert_eq!(fate(&s), Type);
        go(&mut s, poll(open(A), &pending, &["build"]), 1_050);
        assert_eq!(fate(&s), Wait);
        assert!(go(&mut s, seen(open(A)), 1_070).is_empty());
        assert_eq!(fate(&s), Type);
        for pr in [
            PrView {
                state: PrState::Merged,
                ..open(A)
            },
            PrView {
                auto_merge: true,
                ..open(A)
            },
            PrView {
                base_ref: "other".into(),
                ..open(A)
            },
            open(B),
        ] {
            let mut later = s.clone();
            go(&mut later, seen(pr), 1_090);
            assert_eq!(fate(&later), Stale);
        }
        s.merge = true;
        assert_eq!(fate(&s), Stale);
        assert_eq!(go(&mut s, seen(open(A)), 1_090), [queue(A)]);
    }

    // [land.commit] A release hold and a review can end on the same commit.
    #[test]
    fn a_draft_waits_for_holds_and_reviews_before_reporting_its_checks() {
        let mut s = new();
        s.merge = false;
        let pr = PrView {
            draft: true,
            ..open(A)
        };
        let pass = |pr| poll(pr, &[check("build", Bucket::Pass)], &["build"]);
        let held = PrView {
            labels: vec!["HOLD".into()],
            ..pr.clone()
        };
        let blocker = format!("prerequisite/{A}");
        let fate = |s: &LandingState| judge_lines(&[&blocker], LandingNow::Stored(s))[0];
        let pending = poll(held.clone(), &[check("build", Bucket::Pending)], &["build"]);
        assert!(go(&mut s, pending.clone(), 1_005).is_empty());
        assert_eq!(
            go(&mut s, pass(held.clone()), 1_010),
            [notify(&blocker, NotifyKind::Prerequisite)]
        );
        assert_eq!(fate(&s), LineFate::Type);
        assert_eq!(
            judge_lines(&[&blocker], LandingNow::Unreadable),
            [LineFate::Wait]
        );
        let mut s: LandingState =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(go(&mut s, Observation::ForgeError, 1_011).is_empty());
        assert_eq!(fate(&s), LineFate::Wait);
        assert!(go(&mut s, pending, 1_013).is_empty());
        assert_eq!(fate(&s), LineFate::Wait);
        assert!(go(&mut s, pass(held.clone()), 1_015).is_empty());
        assert_eq!(fate(&s), LineFate::Type);
        // An idle reader can return while a review or action hides the hold.
        for reason in [ReviewBlock::Required, ReviewBlock::ChangesRequested] {
            let review = PrView {
                review: Some(reason),
                ..held.clone()
            };
            assert!(go(&mut s, pass(review), 1_020).is_empty());
            assert_eq!(fate(&s), LineFate::Wait);
        }
        let workflow = PrView {
            action_required: Some(true),
            ..held.clone()
        };
        go(&mut s, pass(workflow), 1_021);
        assert_eq!(fate(&s), LineFate::Wait);
        let asks = [check("build", Bucket::ActionRequired)];
        go(&mut s, poll(held.clone(), &asks, &["build"]), 1_022);
        assert_eq!(fate(&s), LineFate::Wait);
        assert!(go(&mut s, pass(held.clone()), 1_025).is_empty());
        assert_eq!(fate(&s), LineFate::Type);
        let key = format!("checks_passed/{A}");
        assert_eq!(
            go(&mut s, pass(pr.clone()), 1_030),
            [notify(&key, NotifyKind::ChecksPassed)]
        );
        let waiting = |s: &LandingState| judge_lines(&[&key], LandingNow::Stored(s))[0];
        assert_eq!(fate(&s), LineFate::Stale);
        assert_eq!(waiting(&s), LineFate::Type);
        assert_eq!(
            judge_lines(&[&key], LandingNow::Unreadable),
            [LineFate::Wait]
        );
        assert_eq!(judge_lines(&[&key], LandingNow::Gone), [LineFate::Stale]);
        assert!(go(&mut s, pass(held.clone()), 1_040).is_empty());
        assert_eq!(waiting(&s), LineFate::Wait);
        assert!(go(&mut s, pass(pr), 1_050).is_empty());
        assert_eq!(waiting(&s), LineFate::Type);
        let moved = PrView {
            base_ref: "other".into(),
            ..held
        };
        let new_key = format!("{blocker}/base/1");
        assert_eq!(
            go(&mut s, pass(moved), 1_060),
            [notify(&new_key, NotifyKind::Prerequisite)]
        );
        assert_eq!(
            judge_lines(&[&new_key], LandingNow::Stored(&s)),
            [LineFate::Type]
        );
        assert_eq!(fate(&s), LineFate::Stale);
        assert_eq!(waiting(&s), LineFate::Stale);
    }

    // [land.commit] [sessions.open]
    #[test]
    fn a_missing_or_partial_merge_receipt_cannot_trigger_a_summary() {
        let mut s = new();
        let merged = PrView {
            state: PrState::Merged,
            head_sha: "a".repeat(40),
            merge_commit: Some("b".repeat(40)),
            ..open(A)
        };
        let seen = |bucket| poll(merged.clone(), &[check("build", bucket)], &["build"]);
        go(&mut s, seen(Bucket::Pending), 1_010);
        assert!(!s.settled_merge_after(1_000));
        for partial in [
            poll(merged.clone(), &[check("docs", Bucket::Pass)], &["build"]),
            poll(
                PrView {
                    action_required: Some(true),
                    ..merged.clone()
                },
                &[check("build", Bucket::Pass)],
                &["build"],
            ),
        ] {
            let mut missing = s.clone();
            go(&mut missing, partial, 1_030);
            assert!(!missing.settled_merge_after(1_000));
        }
        let mut failed = s.clone();
        go(&mut failed, seen(Bucket::Fail), 1_030);
        assert!(!failed.settled_merge_after(1_000));
        go(&mut s, seen(Bucket::Pass), 1_030);
        assert!(s.settled_merge_after(1_000));
        assert!(!s.settled_merge_after(1_010));
        assert!(!s.settled_merge_after(1_020));
        for receipt in [None, Some(String::from("bad"))] {
            let mut partial = s.clone();
            partial.merge_commit = receipt;
            assert!(!partial.settled_merge_after(1_000));
        }
        s.merged_head = Some("c".repeat(40));
        assert!(!s.settled_merge_after(1_000));
    }

    #[test]
    fn nothing_is_queued_for_a_watch_only_landing_a_draft_or_a_held_pull_request() {
        let passing = [check("build", Bucket::Pass)];
        let mut s = LandingState::new("o/r", 84, "u", false, 1_000);
        assert_eq!(
            go(&mut s, poll(open(A), &passing, &["build"]), 1_010),
            [notify(
                &format!("checks_passed/{A}"),
                NotifyKind::ChecksPassed
            )]
        );
        for at in [1_030, 1_050] {
            assert!(go(&mut s, poll(open(A), &passing, &["build"]), at).is_empty());
        }
        assert_eq!((s.phase, s.detail.as_str()), (Checking, "checks passed"));
        // [sessions.live] A watch alone must keep a release hold visible.
        let held = PrView {
            labels: vec!["hold".into()],
            ..open(A)
        };
        let key = format!("prerequisite/{A}");
        assert_eq!(
            go(&mut s, poll(held, &passing, &["build"]), 1_060),
            [notify(&key, NotifyKind::Prerequisite)]
        );
        assert_eq!(s.detail, "held by the hold label");
        // The daemon turns merging on: the next poll queues it.
        s.merge = true;
        assert_eq!(
            go(&mut s, poll(open(A), &passing, &["build"]), 1_070),
            [queue(A)]
        );

        let mut s = new();
        let draft = PrView {
            draft: true,
            ..open(A)
        };
        assert_eq!(
            go(&mut s, poll(draft, &passing, &["build"]), 1_010),
            [notify(&key, NotifyKind::Prerequisite)]
        );
        assert_eq!(s.detail, "draft");
        for label in ["hold", "Hold"] {
            let held = PrView {
                labels: vec!["bug".into(), label.into()],
                ..open(A)
            };
            assert!(go(&mut s, poll(held, &passing, &["build"]), 1_030).is_empty());
            assert_eq!(
                (s.phase, s.detail.as_str()),
                (Checking, "held by the hold label")
            );
            assert_eq!(
                judge_lines(&[&key], LandingNow::Stored(&s)),
                [LineFate::Type]
            );
        }
        // A label that only contains the word does not hold.
        let other = PrView {
            labels: vec!["on-hold".into()],
            ..open(A)
        };
        assert_eq!(
            go(&mut s, poll(other, &passing, &["build"]), 1_050),
            [queue(A)]
        );
        assert_eq!(
            judge_lines(&[&key], LandingNow::Stored(&s)),
            [LineFate::Stale]
        );

        // A merge the forge already holds is not queued again.
        let mut s = new();
        let queued = PrView {
            auto_merge: true,
            ..open(A)
        };
        let pending = [check("build", Bucket::Pending)];
        assert!(go(&mut s, poll(queued, &pending, &["build"]), 1_010).is_empty());
        assert_eq!(s.phase, Merging);
    }

    // [land.commit] GitHub can drop an entry after it accepted auto-merge.
    // A transient read must not requeue it or report a lost request.
    #[test]
    fn a_disappearing_merge_needs_two_reads_and_a_new_request() {
        let mut s = new();
        let passing = |pr| poll(pr, &[check("build", Bucket::Pass)], &["build"]);
        let auto = PrView {
            auto_merge: true,
            ..open(A)
        };
        let queue_entry = PrView {
            in_merge_queue: true,
            ..open(A)
        };
        assert_eq!(go(&mut s, passing(open(A)), 1_010), [queue(A)]);
        for (at, pr) in [
            (1_020, auto),
            (1_040, open(A)),
            (1_060, queue_entry),
            (1_080, open(A)),
        ] {
            assert!(go(&mut s, passing(pr), at).is_empty());
            assert_eq!(s.phase, Merging);
        }
        assert!(go(&mut s, Observation::ForgeError, 1_100).is_empty());
        let mut s: LandingState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        let key = format!("merge_failed/{A}");
        assert_eq!(
            go(&mut s, passing(open(A)), 1_160),
            [notify(&key, NotifyKind::MergeFailed)]
        );
        assert_eq!(s.phase, Checking);
        assert!(s.detail.contains("queue"));
        assert!(!facet(&s).merge_refused);
        assert_eq!(
            judge_lines(&[&key], LandingNow::Stored(&s)),
            [LineFate::Type]
        );
        assert!(go(&mut s, passing(open(A)), 1_160 + 12 * 3600).is_empty());
        let mut action = s.clone();
        let restored_with_action = poll(
            PrView {
                in_merge_queue: true,
                ..open(A)
            },
            &[check("build", Bucket::ActionRequired)],
            &["build"],
        );
        let action_key = format!("check_action/{A}/1");
        assert_eq!(
            go(&mut action, restored_with_action, 45_000),
            [notify(&action_key, NotifyKind::CheckAction)]
        );
        assert_eq!(
            judge_lines(&[&key, &action_key], LandingNow::Stored(&action)),
            [LineFate::Stale, LineFate::Type]
        );
        let mut restored = s.clone();
        assert!(
            go(
                &mut restored,
                passing(PrView {
                    auto_merge: true,
                    ..open(A)
                }),
                45_000
            )
            .is_empty()
        );
        assert_eq!(
            judge_lines(&[&key], LandingNow::Stored(&restored)),
            [LineFate::Stale]
        );
        assert!(!restored.merge_blocked);
        let conflict = PrView {
            conflicting: Some(true),
            ..open(A)
        };
        let conflict_key = format!("conflicting/{A}");
        assert_eq!(
            go(&mut restored, passing(conflict), 45_020),
            [notify(&conflict_key, NotifyKind::Conflicting)]
        );
        assert_eq!(
            judge_lines(&[&conflict_key], LandingNow::Stored(&restored)),
            [LineFate::Type]
        );
        assert!(go(&mut restored, passing(open(A)), 45_040).is_empty());
        assert!(restored.merge_blocked);
        assert_eq!(s.blocked_merge_request(), Some(0));
        let first = s.clone();
        s.retry_merge();
        assert_eq!(s.blocked_merge_request(), None);
        assert_eq!(
            judge_lines(&[&key], LandingNow::Stored(&s)),
            [LineFate::Stale]
        );
        assert_eq!(go(&mut s, passing(open(A)), 45_000), [queue(A)]);
        let mut s: LandingState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert!(go(&mut s, passing(open(A)), 45_020).is_empty());
        let next = format!("merge_failed/{A}/request/1");
        assert_eq!(
            go(&mut s, passing(open(A)), 45_040),
            [notify(&next, NotifyKind::MergeFailed)]
        );
        assert_eq!(s.blocked_merge_request(), Some(1));
        assert_eq!(
            judge_lines(&[&next], LandingNow::Stored(&first)),
            [LineFate::Wait]
        );
        assert_eq!(
            judge_lines(&[&key, &next], LandingNow::Stored(&s)),
            [LineFate::Stale, LineFate::Type]
        );
    }

    #[test]
    fn a_refused_merge_is_tried_three_times_per_head_then_reported_once() {
        let mut s = new();
        let passing = [check("build", Bucket::Pass)];
        let refused = || Observation::MergeFailed { sha: A.into() };
        let mut at = 1_010;
        for attempt in 1..=MERGE_ATTEMPTS {
            assert_eq!(
                go(&mut s, poll(open(A), &passing, &["build"]), at),
                [queue(A)]
            );
            // A refusal for another head is not this one's.
            assert!(go(&mut s, Observation::MergeFailed { sha: B.into() }, at + 1).is_empty());
            assert_eq!(s.phase, Merging);
            let effects = go(&mut s, refused(), at + 2);
            assert_eq!(s.phase, Checking);
            if attempt < MERGE_ATTEMPTS {
                assert!(effects.is_empty());
            } else {
                assert_eq!(
                    effects,
                    [notify(
                        &format!("merge_failed/{A}"),
                        NotifyKind::MergeFailed
                    )]
                );
            }
            at += 20;
        }
        for _ in 0..3 {
            assert!(go(&mut s, poll(open(A), &passing, &["build"]), at).is_empty());
            assert!(go(&mut s, refused(), at + 1).is_empty());
            at += 20;
        }
        assert_eq!(s.detail, "the merge could not be queued");
        assert!(facet(&s).merge_refused);
        // A new head is tried again.
        assert_eq!(
            go(&mut s, poll(open(B), &passing, &["build"]), at),
            [queue(B)]
        );
    }

    #[test]
    fn a_merged_pull_request_is_advisory_while_checks_run() {
        let merged = PrView {
            state: PrState::Merged,
            ..open(A)
        };
        let running = [check("build", Bucket::Pass), check("docs", Bucket::Pending)];
        let done = [check("build", Bucket::Pass), check("docs", Bucket::Pass)];

        let mut s = new();
        assert_eq!(
            go(&mut s, poll(merged.clone(), &running, &["build"]), 1_010),
            [notify("merged", NotifyKind::Merged)]
        );
        assert_eq!(s.phase, Advisory);
        assert_eq!(next_poll_secs(&s, 1_010), Some(120));
        assert!(go(&mut s, poll(merged.clone(), &running, &["build"]), 1_130).is_empty());
        // Nothing runs any more: merged, with no second message.
        assert_eq!(
            go(&mut s, poll(merged.clone(), &done, &["build"]), 1_250),
            [Effect::Stop]
        );
        assert_eq!((s.phase, s.detail.as_str()), (Merged, ""));

        // A failure after the merge: one message, with the log, and the landing ends.
        let mut s = new();
        go(&mut s, poll(merged.clone(), &running, &["build"]), 1_010);
        let failed = [check("build", Bucket::Pass), check("docs", Bucket::Fail)];
        assert_eq!(
            go(&mut s, poll(merged.clone(), &failed, &["build"]), 1_130),
            [
                Effect::FetchLog {
                    check: failed[1].clone()
                },
                notify("advisory_failed", NotifyKind::AdvisoryFailed),
                Effect::Stop,
            ]
        );
        assert_eq!(
            (s.phase, s.detail.as_str()),
            (Merged, "docs failed on the merged commit")
        );

        // Three hours: merged, by a poll or while the forge cannot be read.
        for seen in [
            poll(merged.clone(), &running, &["build"]),
            Observation::ForgeError,
        ] {
            let mut s = new();
            go(&mut s, poll(merged.clone(), &running, &["build"]), 1_010);
            assert!(go(&mut s, Observation::ForgeError, 1_010 + ADVISORY_SECS - 1).is_empty());
            assert_eq!(s.phase, Advisory);
            assert_eq!(go(&mut s, seen, 1_010 + ADVISORY_SECS), [Effect::Stop]);
            assert_eq!(s.phase, Merged);
        }

        // Cancelling the watch does not undo the merge.
        let mut s = new();
        go(&mut s, poll(merged.clone(), &running, &["build"]), 1_010);
        assert_eq!(go(&mut s, Observation::Cancelled, 1_020), [Effect::Stop]);
        assert_eq!((s.phase, s.detail.as_str()), (Merged, ""));

        // The forge reads open again: the merge stays reported.
        let mut s = new();
        go(&mut s, poll(merged, &running, &["build"]), 1_010);
        assert!(go(&mut s, poll(open(B), &done, &["build"]), 1_130).is_empty());
        assert_eq!(s.phase, Advisory);
        let closed = PrView {
            state: PrState::Closed,
            ..open(B)
        };
        assert!(go(&mut s, poll(closed, &done, &["build"]), 1_250).is_empty());
        assert_eq!(s.phase, Advisory);
        assert_eq!(s.merged_head.as_deref(), Some(A));
    }

    #[test]
    fn a_failure_reported_before_the_merge_is_not_reported_after_it() {
        let mut s = new();
        let failed = [check("build", Bucket::Pass), check("docs", Bucket::Fail)];
        assert_eq!(
            go(&mut s, poll(open(A), &failed, &["build"]), 1_010).len(),
            2
        );
        let merged = PrView {
            state: PrState::Merged,
            ..open(A)
        };
        assert_eq!(
            go(&mut s, poll(merged, &failed, &["build"]), 1_030),
            [notify("merged", NotifyKind::Merged), Effect::Stop]
        );
        assert_eq!((s.phase, s.detail.as_str()), (Merged, ""));
    }

    // [land.commit] The line about a failed check covers the merge while that check fails
    // on the merged commit. Another check that fails there is news.
    #[test]
    fn a_merge_names_a_check_that_fails_on_its_commit() {
        use LineFate::{Stale, Superseded, Type};
        let failed = format!("failed/{A}");
        let lines = [failed.as_str(), MERGED_KEY, ADVISORY_FAILED_KEY];
        let nightly = Check {
            workflow: "Nightly".into(),
            ..check("lint", Bucket::Fail)
        };
        let merged = |checks: &[Check]| {
            let mut s = new();
            let before = [
                check("lint", Bucket::Fail),
                check("deploy", Bucket::Pending),
            ];
            assert_eq!(go(&mut s, poll(open(A), &before, &[]), 1_010).len(), 2);
            let pr = PrView {
                state: PrState::Merged,
                ..open(A)
            };
            let effects = go(&mut s, poll(pr, checks, &[]), 1_030);
            (s, effects)
        };
        let told = notify(MERGED_KEY, NotifyKind::Merged);
        for (lint, fails) in [
            (Bucket::Pass, check("deploy", Bucket::Fail)),
            (Bucket::Pending, check("deploy", Bucket::Fail)),
            (Bucket::Pass, nightly),
        ] {
            let (s, effects) = merged(&[check("lint", lint), fails.clone()]);
            let log = Effect::FetchLog {
                check: fails.clone(),
            };
            let news = notify(ADVISORY_FAILED_KEY, NotifyKind::AdvisoryFailed);
            assert_eq!(effects, [told.clone(), log, news, Effect::Stop]);
            let detail = format!("{} failed on the merged commit", fails.name);
            assert_eq!((s.phase, &s.detail), (Merged, &detail));
            assert_eq!(
                judge_lines(&lines, LandingNow::Stored(&s)),
                [Stale, Superseded, Type]
            );
        }

        // A line said that the retry passed, so the check's next failure is news. After a
        // retry that failed too, or on a commit or base whose failure was told, it is not.
        let lint = |bucket, job| Check {
            link: JOB.replace("22", job),
            ..check("lint", bucket)
        };
        for (retry, head, base, last, news) in [
            (Bucket::Pass, A, "main", Bucket::Pending, true),
            (Bucket::Fail, A, "main", Bucket::Pending, false),
            (Bucket::Pass, B, "main", Bucket::Fail, false),
            (Bucket::Pass, A, "release", Bucket::Fail, false),
        ] {
            let mut s = new();
            go(
                &mut s,
                poll(open(A), &[lint(Bucket::Fail, "22")], &[]),
                1_010,
            );
            go(&mut s, poll(open(A), &[lint(retry, "23")], &[]), 1_030);
            let mut pr = PrView {
                base_ref: base.into(),
                ..open(head)
            };
            go(&mut s, poll(pr.clone(), &[lint(last, "24")], &[]), 1_050);
            pr.state = PrState::Merged;
            let effects = go(&mut s, poll(pr, &[lint(Bucket::Fail, "24")], &[]), 1_070);
            let line = notify(ADVISORY_FAILED_KEY, NotifyKind::AdvisoryFailed);
            assert_eq!(effects.contains(&line), news, "{retry:?} {head} {base}");
        }

        // The check that the session heard about still fails, though another one sorts first.
        let checks = [check("deploy", Bucket::Fail), check("lint", Bucket::Fail)];
        let (s, effects) = merged(&checks);
        assert_eq!(effects, [told, Effect::Stop]);
        assert_eq!(s.failed_check.as_ref(), Some(&checks[1]));
        assert_eq!(
            judge_lines(&lines[..2], LandingNow::Stored(&s)),
            [Type, Type]
        );
    }

    #[test]
    fn closing_timing_out_and_cancelling_abandon_the_landing() {
        let pending = [check("build", Bucket::Pending)];
        let mut s = new();
        go(&mut s, poll(open(A), &pending, &["build"]), 1_010);
        let closed = PrView {
            state: PrState::Closed,
            ..open(A)
        };
        assert_eq!(
            go(&mut s, poll(closed, &pending, &["build"]), 1_030),
            [Effect::Stop]
        );
        assert_eq!(
            (s.phase, s.detail.as_str()),
            (Abandoned, "closed without merging")
        );

        for seen in [poll(open(A), &pending, &["build"]), Observation::ForgeError] {
            let mut s = new();
            go(&mut s, poll(open(A), &pending, &["build"]), 1_010);
            assert!(go(&mut s, seen.clone(), 1_000 + MAX_AGE_SECS).is_empty());
            assert_eq!(go(&mut s, seen, 1_001 + MAX_AGE_SECS), [Effect::Stop]);
            assert_eq!(s.phase, Abandoned);
            assert_eq!(s.detail, "timed out after 24 hours");
        }

        // Cancelling works from every phase that is not final.
        let mut failed = new();
        go(
            &mut failed,
            poll(open(A), &[check("build", Bucket::Fail)], &[]),
            1_010,
        );
        for mut s in [new(), failed] {
            assert_eq!(go(&mut s, Observation::Cancelled, 1_020), [Effect::Stop]);
            assert_eq!((s.phase, s.detail.as_str()), (Abandoned, "cancelled"));
        }
    }

    #[test]
    fn cancelling_recalls_the_merge_the_landing_queued_and_no_other() {
        let passing = [check("build", Bucket::Pass)];
        let pending = [check("build", Bucket::Pending)];
        let failing = [check("build", Bucket::Fail)];
        let answer = |outcome| Observation::Recall(outcome);
        // The landing queued the merge and the forge took it.
        let mut s = new();
        assert_eq!(
            go(&mut s, poll(open(A), &passing, &["build"]), 1_010),
            [queue(A)]
        );
        s.merge_queued = true;
        let merging = s.clone();
        // The cancel asks for the recall and waits for its answer.
        assert_eq!(
            go(&mut s, Observation::Cancelled, 1_020),
            [Effect::RecallMerge]
        );
        assert!(s.recalling() && s.phase == Merging);
        let waiting = s.clone();
        // Until the answer comes, everything asks again and changes nothing.
        for seen in [
            Observation::Cancelled,
            Observation::ForgeError,
            poll(open(B), &failing, &["build"]),
            Observation::MergeFailed { sha: A.into() },
        ] {
            assert_eq!(go(&mut s, seen, 99_999_999), [Effect::RecallMerge]);
            assert_eq!(s, waiting);
        }
        assert_eq!(
            go(&mut s, answer(MergeRecall::Recalled), 1_021),
            [Effect::Stop]
        );
        assert_eq!(
            (s.phase, s.detail.as_str(), s.recall),
            (
                Abandoned,
                "cancelled; merge recalled",
                Some(MergeRecall::Recalled)
            )
        );
        assert!(go(&mut s, Observation::Cancelled, 1_022).is_empty());

        let mut s = waiting.clone();
        assert_eq!(
            go(&mut s, answer(MergeRecall::Failed), 1_021),
            [Effect::Stop]
        );
        assert_eq!(
            (s.phase, s.detail.as_str()),
            (Abandoned, "cancelled; the merge could not be recalled")
        );
        // The pull request merged first: the landing is merged and says so once.
        let mut s = waiting.clone();
        assert_eq!(
            go(&mut s, answer(MergeRecall::Merged), 1_021),
            [notify("merged", NotifyKind::Merged), Effect::Stop]
        );
        assert_eq!(
            (s.phase, s.detail.as_str(), s.recall),
            (
                Merged,
                "cancelled; the pull request merged first",
                Some(MergeRecall::Merged)
            )
        );
        assert!(s.head_sha.is_empty() && s.merged_head.is_none());

        let mut s = waiting.clone();
        let merged = Observation::RecallMerged { head_sha: B.into() };
        assert_eq!(
            go(&mut s, merged, 1_021),
            [notify("merged", NotifyKind::Merged), Effect::Stop]
        );
        assert_eq!(s.head_sha, B);
        assert_eq!(s.merged_head.as_deref(), Some(B));
        assert_eq!((s.checks_passed, s.checks_total), (0, 0));
        assert!(!s.required_ready);

        // A new commit, or a check that failed after, leaves the merge on the forge.
        for (pr, checks, phase) in [(open(B), &pending, Checking), (open(A), &failing, Failed)] {
            let mut s = merging.clone();
            go(&mut s, poll(pr, checks, &["build"]), 1_030);
            assert_eq!(s.phase, phase);
            assert_eq!(
                go(&mut s, Observation::Cancelled, 1_040),
                [Effect::RecallMerge]
            );
        }

        // The forge refused the merge, so the daemon recorded none.
        let mut s = new();
        go(&mut s, poll(open(A), &passing, &["build"]), 1_010);
        go(&mut s, Observation::MergeFailed { sha: A.into() }, 1_011);
        // An answer to no recall changes nothing.
        assert!(go(&mut s, answer(MergeRecall::Merged), 1_012).is_empty());
        assert_eq!(go(&mut s, Observation::Cancelled, 1_020), [Effect::Stop]);
        assert_eq!((s.phase, s.detail.as_str()), (Abandoned, "cancelled"));
        // Somebody else queued the merge: it is theirs.
        let mut s = new();
        let theirs = PrView {
            auto_merge: true,
            ..open(A)
        };
        go(&mut s, poll(theirs, &passing, &["build"]), 1_010);
        assert_eq!(s.phase, Merging);
        assert_eq!(go(&mut s, Observation::Cancelled, 1_020), [Effect::Stop]);
        // The pull request merged: nothing is left to recall.
        let mut s = merging.clone();
        let merged = PrView {
            state: PrState::Merged,
            ..open(A)
        };
        let running = [check("build", Bucket::Pass), check("docs", Bucket::Pending)];
        go(&mut s, poll(merged, &running, &["build"]), 1_030);
        assert_eq!(go(&mut s, Observation::Cancelled, 1_040), [Effect::Stop]);
        assert_eq!(s.phase, Merged);

        // The invariant check refuses a cancel that forgets the merge, a recall
        // nobody asked for, and an answer that leaves the landing open.
        let cancel = Observation::Cancelled;
        let recall = [Effect::RecallMerge];
        let mut ended = merging.clone();
        ended.phase = Abandoned;
        assert!(verify_step(&merging, &cancel, &ended, &[Effect::Stop]).is_err());
        assert!(verify_step(&merging, &cancel, &waiting, &recall).is_ok());
        assert!(verify_step(&merging, &Observation::ForgeError, &waiting, &recall).is_err());
        let mut unqueued = merging.clone();
        unqueued.merge_queued = false;
        let mut asked = unqueued.clone();
        asked.recalling = true;
        assert!(verify_step(&unqueued, &cancel, &asked, &recall).is_err());
        let failed = answer(MergeRecall::Failed);
        assert!(verify_step(&waiting, &failed, &waiting, &[]).is_err());
        let mut wrong = waiting.clone();
        wrong.recalling = false;
        wrong.recall = Some(MergeRecall::Failed);
        wrong.phase = Merged;
        assert!(verify_step(&waiting, &failed, &wrong, &[Effect::Stop]).is_err());
    }

    #[test]
    fn forge_errors_back_off_and_never_fail_a_landing() {
        let mut s = new();
        let pending = [check("build", Bucket::Pending)];
        go(&mut s, poll(open(A), &pending, &["build"]), 1_010);
        let mut waits = Vec::new();
        for _ in 0..8 {
            assert!(go(&mut s, Observation::ForgeError, 1_020).is_empty());
            waits.push(next_poll_secs(&s, 1_020).unwrap());
        }
        assert_eq!(waits, [30, 60, 120, 240, 480, 600, 600, 600]);
        assert_eq!((s.phase, s.head_sha.as_str()), (Checking, A));
        // A read with no head commit is an error too.
        let before = s.clone();
        assert!(go(&mut s, poll(open(""), &[], &[]), 1_030).is_empty());
        assert_eq!(s.head_sha, before.head_sha);
        assert_eq!(next_poll_secs(&s, 1_030), Some(600));
        // One good read ends the backoff.
        go(&mut s, poll(open(A), &pending, &["build"]), 1_040);
        assert_eq!(next_poll_secs(&s, 1_040), Some(20));
        // Errors without end stay bounded.
        s.errors = u32::MAX;
        go(&mut s, Observation::ForgeError, 1_050);
        assert_eq!(next_poll_secs(&s, 1_050), Some(600));
    }

    #[test]
    fn a_head_is_polled_less_often_as_it_ages() {
        let mut s = new();
        let pending = [check("build", Bucket::Pending)];
        go(&mut s, poll(open(A), &pending, &["build"]), 2_000);
        for (age, wait) in [(0, 20), (299, 20), (300, 30), (1_199, 30), (1_200, 60)] {
            assert_eq!(next_poll_secs(&s, 2_000 + age), Some(wait), "{age}");
        }
        // A clock that steps back reads as a new head, never a panic.
        assert_eq!(next_poll_secs(&s, 0), Some(20));
        assert!(go(&mut s, poll(open(A), &pending, &["build"]), 0).is_empty());
        go(&mut s, poll(open(B), &pending, &["build"]), 9_000);
        assert_eq!(next_poll_secs(&s, 9_000), Some(20));
    }

    // [land.commit] A blocked watch can spend a day on one green commit.
    #[test]
    fn only_a_settled_checks_only_draft_or_hold_polls_every_five_minutes() {
        let day = |state: &LandingState| {
            let mut now = state.created;
            let mut polls = 0;
            while now - state.created < MAX_AGE_SECS {
                now += next_poll_secs(state, now).unwrap();
                polls += 1;
            }
            polls
        };
        for draft in [true, false] {
            let pr = PrView {
                draft,
                labels: if draft { vec![] } else { vec!["hold".into()] },
                ..open(A)
            };
            let mut s = new();
            s.merge = false;
            let passing = [check("build", Bucket::Pass)];
            go(&mut s, poll(pr.clone(), &passing, &["build"]), 1_000);
            assert_eq!(day(&s), 329);
            assert_eq!(next_poll_secs(&s, 2_199), Some(30));
            assert_eq!(next_poll_secs(&s, 2_200), Some(300));
            assert_eq!(next_poll_secs(&s, 900 + MAX_AGE_SECS), Some(100));
            s.merge = true;
            assert_eq!(day(&s), 1_465);
            s.merge = false;
            let mut withdrawn = s.clone();
            withdrawn.merge_attempts = 1;
            assert_eq!(next_poll_secs(&withdrawn, 2_200), Some(60));
            let pending = [
                check("build", Bucket::Pass),
                check("extra", Bucket::Pending),
            ];
            go(&mut s, poll(pr, &pending, &["build"]), 2_200);
            assert!(s.required_ready);
            assert_eq!(next_poll_secs(&s, 2_200), Some(60));
        }
    }

    #[test]
    fn job_links_are_read_by_hand() {
        assert_eq!(job_ref(JOB), Some((11, 22)));
        assert_eq!(
            job_ref("https://github.com/o/r/actions/runs/11/job/22?pr=84#step:3:1"),
            Some((11, 22))
        );
        assert_eq!(job_ref("/actions/runs/1/job/2/"), Some((1, 2)));
        for link in [
            "",
            "https://github.com/o/r/runs/22",
            "https://github.com/o/r/actions/runs/11",
            "https://github.com/o/r/actions/runs/11/job/",
            "https://github.com/o/r/actions/runs/x/job/22",
            "https://github.com/o/r/actions/runs/11/jobs/22",
            "https://github.com/o/r/pulls/runs/11/job/22",
            "https://github.com/o/r/actions/runs/11/job/+22",
            "https://github.com/o/r/actions/runs/11/job/99999999999999999999999",
            "runs/11/job/22",
            "https://ci.example/build/7",
        ] {
            assert_eq!(job_ref(link), None, "{link}");
        }
    }

    #[test]
    fn check_names_are_reduced_for_file_names_and_typed_lines() {
        assert_eq!(sanitize_check_name("Required"), "Required");
        assert_eq!(
            sanitize_check_name("build (ubuntu-latest, 1.80)"),
            "build-ubuntu-latest-1.80"
        );
        assert_eq!(sanitize_check_name("../../etc/passwd"), "etc-passwd");
        assert_eq!(
            sanitize_check_name("a\u{1b}[31m\nb; rm -rf /"),
            "a-31m-b-rm-rf"
        );
        assert_eq!(sanitize_check_name("测试"), "check");
        assert_eq!(sanitize_check_name(""), "check");
        assert_eq!(sanitize_check_name("..."), "check");
        let long = sanitize_check_name(&"x".repeat(500));
        assert_eq!(long.len(), CHECK_NAME_MAX);
        // The name of this repository's longest check comes through whole.
        assert_eq!(
            sanitize_check_name("Fast (Linux fmt + clippy + unit + PBT + DST + budgets)"),
            "Fast-Linux-fmt-clippy-unit-PBT-DST-budgets"
        );
        assert_eq!(label("\u{1b}\n"), "a check");
        assert_eq!(label(&"y".repeat(100)).len(), 60);
    }

    #[test]
    fn unknown_forge_words_count_as_pending() {
        for (word, bucket) in [
            ("pass", Bucket::Pass),
            ("fail", Bucket::Fail),
            ("pending", Bucket::Pending),
            ("skipping", Bucket::Skipping),
            ("cancel", Bucket::Cancel),
            ("queued", Bucket::Pending),
            ("", Bucket::Pending),
        ] {
            assert_eq!(Bucket::parse(word), bucket);
        }
        assert!(Bucket::Cancel.failed() && Bucket::Fail.failed());
        assert!(!Bucket::Pending.failed() && !Bucket::Skipping.failed());
    }

    #[test]
    fn the_state_reloads_from_json_and_gives_the_facet() {
        let mut s = new();
        let checks = [
            check("build", Bucket::Pass),
            check("docs", Bucket::Fail),
            check("old", Bucket::Skipping),
        ];
        go(&mut s, poll(open(A), &checks, &["build"]), 1_010);
        let stored = serde_json::to_string(&s).unwrap();
        let loaded: LandingState = serde_json::from_str(&stored).unwrap();
        assert_eq!(loaded, s);
        assert_eq!(
            serde_json::to_value(facet(&loaded)).unwrap(),
            serde_json::json!({
                "repo": "o/r", "pr": 84, "url": "https://github.com/o/r/pull/84",
                "phase": "failed", "checks_passed": 1, "checks_total": 2,
                "detail": "docs failed", "merge": true
            })
        );
        assert!(!facet(&loaded).merge_refused);
        // A state an earlier build stored, with only what it knew, still loads.
        let minimal: LandingState = serde_json::from_value(serde_json::json!({
            "repo": "o/r", "pr": 84, "url": "u", "merge": true,
            "phase": "checking", "created": 5
        }))
        .unwrap();
        assert_eq!(
            minimal,
            LandingState::new("o/r", 84, "u", true, 5).tap_since(0)
        );
    }

    impl LandingState {
        fn tap_since(mut self, since: u64) -> Self {
            self.sha_since = since;
            self
        }
    }

    #[test]
    fn the_invariant_check_refuses_a_wrong_decision() {
        let before = new();
        let failing = poll(open(A), &[check("build", Bucket::Fail)], &[]);
        let mut after = before.clone();
        after.head_sha = A.into();
        after.phase = Merging;
        assert!(verify_step(&before, &failing, &after, &[queue(A)]).is_err());
        let passing = poll(open(A), &[check("build", Bucket::Pass)], &["build"]);
        assert!(verify_step(&before, &passing, &after, &[queue(A)]).is_ok());
        assert!(verify_step(&before, &passing, &after, &[queue(B)]).is_err());
        assert!(verify_step(&before, &Observation::ForgeError, &after, &[queue(A)]).is_err());
        let mut watching = before.clone();
        watching.merge = false;
        let mut watched = after.clone();
        watched.merge = false;
        assert!(verify_step(&watching, &passing, &watched, &[queue(A)]).is_err());
        let merged = notify("merged", NotifyKind::Merged);
        assert!(verify_step(&before, &passing, &after, &[merged]).is_err());
        assert!(verify_step(&before, &passing, &after, &[Effect::Stop]).is_err());
        let mut done = after.clone();
        done.phase = Merged;
        assert!(verify_step(&before, &passing, &done, &[Effect::Stop]).is_err());

        // A check that asks for action holds the merge, and the session hears of it.
        let asks = status("DCO", Bucket::ActionRequired);
        let asking = poll(open(A), &[check("build", Bucket::Pass), asks], &["build"]);
        let mut merging = after.clone();
        merging.asked.insert("DCO".into());
        assert_eq!(
            verify_step(&before, &asking, &merging, &[queue(A)]),
            Err("a merge was queued while a check asked for action".into())
        );
        let mut told = before.clone();
        let effects = step(&mut told, asking.clone(), 1_010);
        assert!(verify_step(&before, &asking, &told, &effects).is_ok());
        assert!(verify_step(&before, &asking, &told, &[]).is_ok());
        assert!(verify_step(&before, &passing, &told, &effects).is_err());
        told.asked.clear();
        assert!(verify_step(&before, &asking, &told, &[]).is_err());

        // Until GitHub answers that the branch merges, a conflict holds the merge, keeps a
        // watch without checks, and holds back the lines about passing checks and a lost
        // request. Only an answer that confirms it is announced.
        let build = [check("build", Bucket::Pass)];
        let mut known = before.clone();
        step(&mut known, answer(Some(true), &build), 1_010);
        let mut unsaid = known.clone();
        unsaid.notified.clear();
        let mut merging = known.clone();
        merging.phase = Merging;
        let mut ended = known.clone();
        ended.phase = Abandoned;
        ended.notified.insert(NO_CHECKS_KEY.into());
        let end = [notify(NO_CHECKS_KEY, NotifyKind::NoChecks), Effect::Stop];
        let say = [notify(&format!("conflicting/{A}"), NotifyKind::Conflicting)];
        let mut alone = known.clone();
        alone.merge = false;
        let mut asked = known.clone();
        asked.queue_status = Some(QueueStatus::Rechecking);
        let mut lost = asked.clone();
        (lost.queue_status, lost.merge_blocked) = (Some(QueueStatus::Missing), true);
        let tell = |mut after: LandingState, kind| {
            let key = after.head_notice(kind);
            after.required_ready = true;
            after.notified.insert(key.clone());
            (after, [notify(&key, kind)])
        };
        let (green, green_line) = tell(alone.clone(), NotifyKind::ChecksPassed);
        let (lost, lost_line) = tell(lost, NotifyKind::MergeFailed);
        for (conflicting, fits) in [
            (None, [false, false, false, false, false]),
            (Some(false), [true, true, false, true, true]),
            (Some(true), [false, false, true, false, false]),
        ] {
            let seen = answer(conflicting, &build);
            let checked = [
                verify_step(&known, &seen, &merging, &[queue(A)]),
                verify_step(&known, &answer(conflicting, &[]), &ended, &end),
                verify_step(&unsaid, &seen, &known, &say),
                verify_step(&alone, &seen, &green, &green_line),
                verify_step(&asked, &seen, &lost, &lost_line),
            ];
            assert_eq!(checked.map(|step| step.is_ok()), fits, "{conflicting:?}");
        }

        // A check that fails on the merged commit is named, unless the last the session
        // heard is that it failed.
        let checks = |lint, deploy| [check("lint", lint), check("deploy", deploy)];
        let mut failed = before.clone();
        let first = poll(open(A), &checks(Bucket::Fail, Bucket::Pending), &[]);
        step(&mut failed, first, 1_010);
        let mut passed = failed.clone();
        passed.notified.insert(format!("rerun/{A}/passed/11/23/0"));
        let unnamed = "a merged commit fails a check that no message names";
        for (heard, lint, deploy, silent) in [
            (&failed, Bucket::Fail, Bucket::Fail, Ok(())),
            (&failed, Bucket::Pass, Bucket::Fail, Err(unnamed.to_owned())),
            (&passed, Bucket::Fail, Bucket::Pass, Err(unnamed.to_owned())),
        ] {
            let pr = PrView {
                state: PrState::Merged,
                ..open(A)
            };
            let seen = poll(pr, &checks(lint, deploy), &[]);
            let mut after = heard.clone();
            step(&mut after, seen.clone(), 1_030);
            after.notified.remove(ADVISORY_FAILED_KEY);
            let effects = [notify(MERGED_KEY, NotifyKind::Merged), Effect::Stop];
            assert_eq!(verify_step(heard, &seen, &after, &effects), silent);
        }
    }

    #[test]
    fn a_message_key_names_its_landing_and_its_line() {
        let key = message_key("l-1", &format!("failed/{A}"));
        assert_eq!(key, format!("landing/l-1/failed/{A}"));
        assert_eq!(split_message_key(&key), Some(("l-1", &key[12..])));
        assert_eq!(
            split_message_key("landing/l-1/merged"),
            Some(("l-1", "merged"))
        );
        for other in [
            "landing/l-1",
            "landing//merged",
            "landing/l-1/",
            "mission/l-1/x",
            "",
        ] {
            assert_eq!(split_message_key(other), None, "{other}");
        }
        assert_eq!(
            Line::parse(&format!("failed/{A}")),
            Some(Line::Failed { sha: A })
        );
        assert_eq!(
            Line::parse(&format!("merge_failed/{B}")),
            Some(Line::MergeFailed { sha: B, request: 0 })
        );
        assert_eq!(
            Line::parse(&format!("merge_failed/{B}/request/2/base/3")),
            Some(Line::MergeFailed { sha: B, request: 2 })
        );
        assert_eq!(Line::parse(&format!("merge_failed/{B}/request/bad")), None);
        for key in [
            format!("check_action/{A}/1"),
            format!("check_action/{A}/2/base/3"),
        ] {
            assert_eq!(
                Line::parse(&key),
                Some(Line::CheckAction { sha: A }),
                "{key}"
            );
        }
        assert_eq!(Line::parse("merged"), Some(Line::Merged));
        assert_eq!(Line::parse("advisory_failed"), Some(Line::AdvisoryFailed));
        assert_eq!(Line::parse("no_checks"), Some(Line::NoChecks));
        assert_eq!(Line::parse("later/x"), None);
        assert_eq!(Line::parse("later"), None);
    }

    #[test]
    fn only_the_newest_line_that_is_still_true_is_typed() {
        use LineFate::{Stale, Superseded, Type, Wait};
        let fail_a = format!("failed/{A}");
        let fail_b = format!("failed/{B}");
        let failing = |sha| poll(open(sha), &[check("build", Bucket::Fail)], &[]);
        let mut s = new();
        go(&mut s, failing(A), 1_010);
        // The step that sent the failure on B is not stored yet: the line waits.
        assert_eq!(
            judge_lines(&[&fail_a, &fail_b], LandingNow::Stored(&s)),
            [Type, Wait]
        );
        go(&mut s, failing(B), 1_030);
        // The failure on A names a commit that is no longer the head.
        assert_eq!(
            judge_lines(&[&fail_a, &fail_b], LandingNow::Stored(&s)),
            [Stale, Type]
        );
        let merged = PrView {
            state: PrState::Merged,
            ..open(B)
        };
        go(
            &mut s,
            poll(merged.clone(), &[check("build", Bucket::Fail)], &[]),
            1_050,
        );
        assert_eq!(s.phase, Merged);
        // After the merge the failure on a replaced commit is not true. The one
        // on the merged commit is, and the merge line does not say it: both are
        // typed, the failure first.
        assert_eq!(
            judge_lines(&[&fail_a, &fail_b, "merged"], LandingNow::Stored(&s)),
            [Stale, Type, Type]
        );
        assert_eq!(
            judge_lines(&[&fail_b, "merged"], LandingNow::Stored(&s)),
            [Type, Type]
        );
        // A failure after the merge says more than the merge.
        let mut s = new();
        go(
            &mut s,
            poll(open(A), &[check("build", Bucket::Pending)], &[]),
            1_010,
        );
        go(
            &mut s,
            poll(
                PrView {
                    state: PrState::Merged,
                    ..open(A)
                },
                &[check("build", Bucket::Pending)],
                &[],
            ),
            1_030,
        );
        assert_eq!(s.phase, Advisory);
        let after = PrView {
            state: PrState::Merged,
            ..open(A)
        };
        go(
            &mut s,
            poll(after, &[check("build", Bucket::Fail)], &[]),
            1_150,
        );
        assert_eq!(
            judge_lines(&["merged", "advisory_failed"], LandingNow::Stored(&s)),
            [Superseded, Type]
        );
        // A landing that is over never sends what it did not store, and a landing
        // that is gone makes every line stale.
        assert_eq!(judge_lines(&["no_checks"], LandingNow::Stored(&s)), [Stale]);
        // A landing that is gone keeps only its merge: that stays true.
        assert_eq!(
            judge_lines(&["merged", &fail_a, "advisory_failed"], LandingNow::Gone),
            [Type, Stale, Stale]
        );
        // A state this build cannot read: only the newest line, as it was sent.
        assert_eq!(
            judge_lines(&[&fail_a, "merged", "later"], LandingNow::Unreadable),
            [Superseded, Superseded, Type]
        );
    }

    #[test]
    fn a_refused_merge_is_true_only_while_its_commit_is_checked() {
        use LineFate::{Stale, Type};
        let mut s = new();
        let passing = poll(open(A), &[check("build", Bucket::Pass)], &["build"]);
        go(&mut s, passing.clone(), 1_010);
        for at in 0..MERGE_ATTEMPTS {
            go(
                &mut s,
                Observation::MergeFailed { sha: A.into() },
                1_020 + u64::from(at) * 40,
            );
            go(&mut s, passing.clone(), 1_040 + u64::from(at) * 40);
        }
        let refused = format!("merge_failed/{A}");
        assert!(s.notified(&refused) && s.phase == Checking, "{s:?}");
        assert_eq!(judge_lines(&[&refused], LandingNow::Stored(&s)), [Type]);
        go(
            &mut s,
            poll(open(B), &[check("build", Bucket::Pending)], &[]),
            1_300,
        );
        assert_eq!(judge_lines(&[&refused], LandingNow::Stored(&s)), [Stale]);
    }

    #[test]
    fn a_line_on_the_head_stays_true_when_the_landing_times_out() {
        use LineFate::{Stale, Type};
        let fail_a = format!("failed/{A}");
        let mut s = new();
        go(
            &mut s,
            poll(open(A), &[check("build", Bucket::Fail)], &[]),
            1_010,
        );
        go(&mut s, Observation::ForgeError, 1_000 + MAX_AGE_SECS + 1);
        assert!(s.timed_out(), "{s:?}");
        assert_eq!(judge_lines(&[&fail_a], LandingNow::Stored(&s)), [Type]);
        // A cancel is not a timeout: its failure is stale.
        let mut s = new();
        go(
            &mut s,
            poll(open(A), &[check("build", Bucket::Fail)], &[]),
            1_010,
        );
        go(&mut s, Observation::Cancelled, 1_030);
        assert!(!s.timed_out() && s.phase == Abandoned);
        assert_eq!(judge_lines(&[&fail_a], LandingNow::Stored(&s)), [Stale]);
    }

    #[test]
    // [land.commit] GitHub can hold a fork workflow before it creates any checks.
    fn workflow_action_keeps_the_watch_and_respects_the_merge_request() {
        use LineFate::{Stale, Type};
        let key = format!("workflow_action/{A}");
        for merge in [false, true] {
            let mut s = new();
            s.merge = merge;
            let mut pr = open(A);
            pr.action_required = Some(true);
            let passed = [check("build", Bucket::Pass)];
            assert_eq!(
                go(&mut s, poll(pr.clone(), &[], &[]), 1_000),
                [notify(&key, NotifyKind::WorkflowAction)]
            );
            let later = 1_000 + NO_CHECKS_SECS + 60;
            assert!(go(&mut s, poll(pr.clone(), &[], &[]), later).is_empty());
            assert_eq!(next_poll_secs(&s, later), Some(120));
            assert_eq!(s.checks_total, 0);
            // A restart and an unavailable workflow lookup cannot make a
            // separate passing check clear this hold.
            s = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            pr.action_required = None;
            // A single logless failure needs confirmation. Its disappearance
            // does not clear the workflow.
            let transient = status("external", Bucket::Fail);
            assert!(go(&mut s, poll(pr.clone(), &[transient], &[]), later).is_empty());
            assert!(go(&mut s, poll(pr, &passed, &["build"]), later + 1).is_empty());
            assert_eq!(s.phase, Checking);
            assert!(!s.required_ready);
            assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Type]);
            // Approval can precede the first check by a poll.
            assert!(go(&mut s, poll(open(A), &[], &[]), later + 2).is_empty());
            assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Stale]);
            let actions = go(&mut s, poll(open(A), &passed, &["build"]), later + 3);
            let ready = notify(&format!("checks_passed/{A}"), NotifyKind::ChecksPassed);
            assert_eq!(actions, [if merge { queue(A) } else { ready }]);
            assert!(s.required_ready);
        }
    }

    #[test]
    fn a_held_workflow_expires_and_cannot_move_with_a_new_base() {
        let mut s = new();
        let fork = PrView {
            action_required: Some(true),
            ..open(A)
        };
        let key = format!("workflow_action/{A}");
        assert_eq!(
            go(&mut s, poll(fork, &[], &[]), 1_000),
            [notify(&key, NotifyKind::WorkflowAction)]
        );
        let mut expired = s.clone();
        go(&mut expired, Observation::ForgeError, 1_001 + MAX_AGE_SECS);
        assert!(expired.timed_out());
        assert_eq!(
            judge_lines(&[&key], LandingNow::Stored(&expired)),
            [LineFate::Stale]
        );
        let other = PrView {
            base_ref: "other".into(),
            action_required: None,
            ..open(A)
        };
        go(&mut s, poll(other, &[], &[]), 1_010);
        assert!(!s.workflow_held);
        assert_eq!(
            judge_lines(&[&key], LandingNow::Stored(&s)),
            [LineFate::Stale]
        );
    }

    // [land.commit] A sign-off or an approval can make the check pass on the same commit.
    #[test]
    fn a_check_that_asks_for_action_is_named_once_and_holds_the_merge_until_it_passes() {
        use LineFate::{Type, Wait};
        let key = format!("check_action/{A}/1");
        for merge in [false, true] {
            let mut s = new();
            s.merge = merge;
            let build = check("build", Bucket::Pass);
            let asks = [status("DCO", Bucket::ActionRequired), build.clone()];
            let asks = poll(open(A), &asks, &["build"]);
            assert_eq!(
                go(&mut s, asks.clone(), 1_010),
                [notify(&key, NotifyKind::CheckAction)]
            );
            assert_eq!(s.detail, "action requested by DCO");
            assert_eq!(next_poll_secs(&s, 1_010), Some(20));
            // Neither a restart, a failed read, nor a long wait repeats the line.
            s = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            assert!(go(&mut s, Observation::ForgeError, 1_030).is_empty());
            assert!(go(&mut s, asks, 40_000).is_empty());
            assert!(s.phase == Checking && !s.required_ready, "{s:?}");
            assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Type]);

            let passed = [status("DCO", Bucket::Pass), build];
            let effects = go(&mut s, poll(open(A), &passed, &["build"]), 40_020);
            let ready = notify(&format!("checks_passed/{A}"), NotifyKind::ChecksPassed);
            assert_eq!(effects, [if merge { queue(A) } else { ready }]);
            assert!(s.required_ready);
            assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Wait]);
        }
    }

    // [land.commit] A check can run again before a busy session reads the request, and a
    // check that asks once more is no news.
    #[test]
    fn a_request_stays_queued_while_its_check_runs_again() {
        use LineFate::{Stale, Type, Wait};
        let key = format!("check_action/{A}/1");
        let dco = |bucket| [status("DCO", bucket)];
        let asks = poll(open(A), &dco(Bucket::ActionRequired), &["DCO"]);
        for merge in [false, true] {
            let mut s = new();
            s.merge = merge;
            assert_eq!(
                go(&mut s, asks.clone(), 1_010),
                [notify(&key, NotifyKind::CheckAction)]
            );
            let mut now = 1_010;
            for bucket in [Bucket::Pending, Bucket::Pass] {
                go(&mut s, poll(open(A), &dco(bucket), &["DCO"]), now + 20);
                assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Wait]);
                now += 40;
                assert!(go(&mut s, asks.clone(), now).is_empty());
                assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Type]);
            }
            // A commit, a base, or a merge that comes meanwhile settles it.
            let pending = dco(Bucket::Pending);
            let moved = PrView {
                base_ref: "release".into(),
                ..open(A)
            };
            let merged = PrView {
                state: PrState::Merged,
                ..open(A)
            };
            for pr in [open(B), moved, merged] {
                let mut later = s.clone();
                go(&mut later, poll(pr, &pending, &["DCO"]), now + 20);
                assert_eq!(judge_lines(&[&key], LandingNow::Stored(&later)), [Stale]);
            }
        }
    }

    // [land.commit] Two apps can ask at once, and another can join them later.
    #[test]
    fn each_check_that_asks_for_action_is_news_once_per_commit_and_base() {
        use LineFate::{Stale, Superseded, Type};
        let mut s = new();
        let mut asks = |base: &str, sha: &str, names: &[&str], now| {
            let checks: Vec<Check> = names
                .iter()
                .map(|name| status(name, Bucket::ActionRequired))
                .collect();
            let pr = PrView {
                base_ref: base.into(),
                ..open(sha)
            };
            let effects = go(&mut s, poll(pr, &checks, &[]), now);
            (effects, s.clone())
        };
        let told = |key: &str| vec![notify(key, NotifyKind::CheckAction)];
        // One line covers both, whatever order the forge lists them in.
        let both = format!("check_action/{A}/2");
        let (effects, state) = asks("main", A, &["DCO", "Cloud Build", "DCO"], 1_010);
        assert_eq!(effects, told(&both));
        assert_eq!(state.detail, "action requested by Cloud Build and 1 more");
        for (now, names) in [
            (1_030, &["DCO"][..]),
            (1_050, &["Cloud Build"]),
            (1_070, &[]),
            (1_090, &["Cloud Build", "DCO"]),
        ] {
            assert!(asks("main", A, names, now).0.is_empty(), "{names:?}");
        }
        let third = format!("check_action/{A}/3");
        let (effects, state) = asks("main", A, &["Cloud Build", "DCO", "Travis CI"], 1_110);
        assert_eq!(effects, told(&third));
        assert_eq!(
            judge_lines(&[&both, &third], LandingNow::Stored(&state)),
            [Superseded, Type]
        );
        // Another base or commit starts over.
        let moved = format!("check_action/{A}/1/base/1");
        let (effects, state) = asks("release", A, &["DCO"], 1_130);
        assert_eq!(effects, told(&moved));
        assert_eq!(
            judge_lines(&[&third, &moved], LandingNow::Stored(&state)),
            [Stale, Type]
        );
        let pushed = format!("check_action/{B}/1/base/1");
        let (effects, state) = asks("release", B, &["DCO"], 1_150);
        assert_eq!(effects, told(&pushed));
        assert_eq!(
            judge_lines(&[&moved, &pushed], LandingNow::Stored(&state)),
            [Stale, Type]
        );
        // One check can ask as another one passes.
        let next = format!("check_action/{B}/2/base/1");
        let (effects, state) = asks("release", B, &["Cloud Build"], 1_170);
        assert_eq!(effects, told(&next));
        assert_eq!(state.detail, "action requested by Cloud Build");
    }

    // [land.commit] Only a maintainer can give an approval. The session hears first of
    // what it can fix, and of the request once nothing else fails.
    #[test]
    fn a_conflict_or_a_failure_comes_before_a_check_that_asks_for_action() {
        use LineFate::{Type, Wait};
        let asks = status("Approval", Bucket::ActionRequired);
        let request = format!("check_action/{A}/1");
        let told = [notify(&request, NotifyKind::CheckAction)];
        let mut s = new();
        let conflict = PrView {
            conflicting: Some(true),
            ..open(A)
        };
        let alone = std::slice::from_ref(&asks);
        let key = format!("conflicting/{A}");
        assert_eq!(
            go(&mut s, poll(conflict, alone, &[]), 1_010),
            [notify(&key, NotifyKind::Conflicting)]
        );
        assert_eq!(go(&mut s, poll(open(A), alone, &[]), 1_030), told);

        let failed = format!("failed/{A}");
        for fails in [
            check("lint", Bucket::Fail),
            check("lint", Bucket::Cancel),
            status("cla/google", Bucket::Fail),
        ] {
            let mut s = new();
            let seen = [asks.clone(), fails.clone()];
            // A failure with no log has to be there twice.
            go(&mut s, poll(open(A), &seen, &[]), 1_010);
            go(&mut s, poll(open(A), &seen, &[]), 1_030);
            assert!(s.notified(&failed) && !s.notified(&request), "{s:?}");
            assert_eq!(s.failed_check.as_ref(), Some(&fails));
            let passed = Check {
                bucket: Bucket::Pass,
                ..fails.clone()
            };
            let left = [asks.clone(), passed.clone()];
            assert_eq!(go(&mut s, poll(open(A), &left, &[]), 1_050), told);
            assert_eq!(s.detail, "action requested by Approval");
            assert_eq!(
                judge_lines(&[&request], LandingNow::Stored(&s)),
                [Type],
                "{fails:?}"
            );
            // The result of the retry is news once no check asks for action.
            let effects = go(&mut s, poll(open(A), &[passed], &[]), 1_070);
            let [
                Effect::Notify {
                    key,
                    kind: NotifyKind::Rerun,
                },
            ] = &effects[..]
            else {
                panic!("the retry passed: {effects:?}")
            };
            assert_eq!(
                judge_lines(&[&request, key], LandingNow::Stored(&s)),
                [Wait, Type]
            );
        }
    }

    // [land.commit] A session can be busy for hours. It reads each thing it has to act on.
    #[test]
    fn a_check_that_asks_for_action_hides_no_other_line() {
        use LineFate::{Stale, Type, Wait};
        let asks = status("Approval", Bucket::ActionRequired);
        let request = format!("check_action/{A}/1");
        let mut s = new();
        let running = [asks.clone(), check("lint", Bucket::Pending)];
        go(&mut s, poll(open(A), &running, &[]), 1_010);
        let fails = [asks.clone(), check("lint", Bucket::Fail)];
        let effects = go(&mut s, poll(open(A), &fails, &[]), 1_030);
        let failed = format!("failed/{A}");
        assert_eq!(effects.last(), Some(&notify(&failed, NotifyKind::Failed)));
        assert_eq!(
            judge_lines(&[&request, &failed], LandingNow::Stored(&s)),
            [Type, Type]
        );

        // The retry passes, and then a check asks for action.
        let mut s = new();
        let lint = |bucket| check("lint", bucket);
        go(&mut s, poll(open(A), &[lint(Bucket::Fail)], &[]), 1_010);
        let passed = [lint(Bucket::Pass)];
        let effects = go(&mut s, poll(open(A), &passed, &[]), 1_030);
        let [Effect::Notify { key: retry, .. }] = &effects[..] else {
            panic!("the retry passed: {effects:?}")
        };
        let left = [lint(Bucket::Pass), asks.clone()];
        go(&mut s, poll(open(A), &left, &[]), 1_050);
        assert_eq!(
            judge_lines(&[retry, &request], LandingNow::Stored(&s)),
            [Wait, Type]
        );
        assert!(go(&mut s, poll(open(A), &passed, &[]), 1_070).is_empty());
        assert_eq!(
            judge_lines(&[retry, &request], LandingNow::Stored(&s)),
            [Type, Wait]
        );
        // The job runs again beside the request.
        let again = [lint(Bucket::Pending), asks.clone()];
        assert!(go(&mut s, poll(open(A), &again, &[]), 1_090).is_empty());
        assert_eq!(
            judge_lines(&[retry, &request], LandingNow::Stored(&s)),
            [Stale, Type]
        );

        // The forge refused the merge before.
        let mut s = new();
        let build = check("build", Bucket::Pass);
        let passing = poll(open(A), std::slice::from_ref(&build), &["build"]);
        for at in 0..u64::from(MERGE_ATTEMPTS) {
            go(&mut s, passing.clone(), 1_010 + at * 40);
            go(
                &mut s,
                Observation::MergeFailed { sha: A.into() },
                1_020 + at * 40,
            );
        }
        go(&mut s, poll(open(A), &[build, asks], &["build"]), 1_200);
        let refused = format!("merge_failed/{A}");
        assert_eq!(
            judge_lines(&[&refused, &request], LandingNow::Stored(&s)),
            [Type, Type]
        );
    }

    // [land.commit] A base that moves can end a conflict for a while. A poll then reports
    // the held workflow instead. Neither line is sent twice.
    #[test]
    fn a_held_workflow_hides_no_other_line() {
        use LineFate::Type;
        let fork = |conflicting, held| PrView {
            conflicting: Some(conflicting),
            action_required: Some(held),
            ..open(A)
        };
        let conflict = format!("conflicting/{A}");
        let workflow = format!("workflow_action/{A}");
        let mut s = new();
        let mut told = Vec::new();
        for (now, conflicting) in [(1_010, true), (1_030, false), (1_050, true)] {
            told.extend(go(&mut s, poll(fork(conflicting, true), &[], &[]), now));
        }
        assert_eq!(
            told,
            [
                notify(&conflict, NotifyKind::Conflicting),
                notify(&workflow, NotifyKind::WorkflowAction)
            ]
        );
        assert_eq!(s.detail, CONFLICTING);
        for queued in [[&conflict, &workflow], [&workflow, &conflict]] {
            let queued = queued.map(String::as_str);
            assert_eq!(judge_lines(&queued, LandingNow::Stored(&s)), [Type, Type]);
        }

        // The forge refused the merge before.
        let mut s = new();
        let build = [check("build", Bucket::Pass)];
        for at in 0..u64::from(MERGE_ATTEMPTS) {
            let passing = poll(fork(false, false), &build, &["build"]);
            go(&mut s, passing, 1_010 + at * 40);
            let refused = Observation::MergeFailed { sha: A.into() };
            go(&mut s, refused, 1_020 + at * 40);
        }
        go(&mut s, poll(fork(false, true), &build, &["build"]), 1_200);
        let refused = format!("merge_failed/{A}");
        assert_eq!(
            judge_lines(&[&refused, &workflow], LandingNow::Stored(&s)),
            [Type, Type]
        );
    }

    // [land.commit] Vapor 0.8.21 stored such a check as a held workflow, and GitHub can
    // hold a workflow of the same commit. Neither message stands in for the other.
    #[test]
    fn a_check_that_asks_for_action_and_a_held_workflow_have_their_own_messages() {
        use LineFate::{Stale, Type, Wait};
        let asks = [status("DCO", Bucket::ActionRequired)];
        let passed = [status("DCO", Bucket::Pass)];
        let request = format!("check_action/{A}/1");
        let workflow = format!("workflow_action/{A}");
        let fork = |action_required| PrView {
            action_required,
            ..open(A)
        };
        let mut s = new();
        assert_eq!(
            go(&mut s, poll(fork(Some(true)), &asks, &[]), 1_010),
            [notify(&request, NotifyKind::CheckAction)]
        );
        // The runs can't be read once the check passed. The workflow is held as before.
        assert_eq!(
            go(&mut s, poll(fork(None), &passed, &[]), 1_030),
            [notify(&workflow, NotifyKind::WorkflowAction)]
        );
        assert_eq!(
            judge_lines(&[&request, &workflow], LandingNow::Stored(&s)),
            [Wait, Type]
        );

        for held in [Some(true), Some(false), None] {
            let mut s = new();
            go(&mut s, poll(fork(Some(true)), &[], &[]), 1_010);
            assert_eq!(
                go(&mut s, poll(fork(held), &asks, &["DCO"]), 1_030),
                [notify(&request, NotifyKind::CheckAction)]
            );
            // The hold is no news later, so a session that was busy reads both.
            let first = if held == Some(false) { Stale } else { Type };
            assert_eq!(
                judge_lines(&[&workflow, &request], LandingNow::Stored(&s)),
                [first, Type]
            );
            let effects = go(&mut s, poll(fork(Some(false)), &passed, &["DCO"]), 1_050);
            assert_eq!(effects, [queue(A)]);
        }
    }

    // [land.commit]
    #[test]
    fn a_request_for_action_ends_with_the_watch() {
        use LineFate::{Stale, Type};
        let request = format!("check_action/{A}/1");
        let mut s = new();
        let asks = [status("Approval", Bucket::ActionRequired)];
        go(&mut s, poll(open(A), &asks, &[]), 1_010);
        let mut expired = s.clone();
        go(&mut expired, Observation::ForgeError, 1_001 + MAX_AGE_SECS);
        assert!(expired.timed_out());
        assert_eq!(
            judge_lines(&[&request], LandingNow::Stored(&expired)),
            [Stale]
        );

        // A person can merge past it.
        let merged = PrView {
            state: PrState::Merged,
            ..open(A)
        };
        let merged = poll(merged, &asks, &[]);
        assert_eq!(
            go(&mut s, merged.clone(), 1_030),
            [notify("merged", NotifyKind::Merged)]
        );
        assert_eq!(
            judge_lines(&[&request, "merged"], LandingNow::Stored(&s)),
            [Stale, Type]
        );
        assert_eq!(go(&mut s, merged, 1_030 + ADVISORY_SECS), [Effect::Stop]);
    }

    // [land.commit] A check can fail while GitHub holds a workflow of the same
    // commit, and a maintainer can set it to pass before anyone approves the workflow.
    #[test]
    fn checks_have_not_passed_on_retry_while_a_workflow_is_held() {
        let failed = [status("DCO", Bucket::Fail)];
        let passed = [status("DCO", Bucket::Pass)];
        // The hold can come before the failed check or with it.
        for held_first in [true, false] {
            let mut s = new();
            let mut fork = open(A);
            fork.action_required = Some(true);
            if held_first {
                let told = go(&mut s, poll(fork.clone(), &[], &[]), 1_000);
                let key = format!("workflow_action/{A}");
                assert_eq!(told, [notify(&key, NotifyKind::WorkflowAction)]);
            }
            assert!(go(&mut s, poll(fork.clone(), &failed, &[]), 1_020).is_empty());
            assert_eq!(
                go(&mut s, poll(fork.clone(), &failed, &[]), 1_040),
                [notify(&format!("failed/{A}"), NotifyKind::Failed)]
            );
            // A failed read of the workflow runs cannot clear the hold.
            for (now, held) in [(1_050, None), (1_070, Some(true)), (1_090, None)] {
                fork.action_required = held;
                assert!(go(&mut s, poll(fork.clone(), &passed, &[]), now).is_empty());
                assert_eq!(s.detail, RERUN_INCOMPLETE);
            }
            fork.action_required = Some(false);
            let told = go(&mut s, poll(fork, &passed, &[]), 1_110);
            assert!(
                matches!(
                    &told[..],
                    [Effect::Notify {
                        kind: NotifyKind::Rerun,
                        ..
                    }]
                ),
                "{told:?}"
            );
            assert_eq!(s.detail, RERUN_PASSED);
        }
    }

    // [land.commit] A check can fail once and pass on the next poll. If the workflow
    // runs can't be read then, the hold from the first poll keeps the merge back.
    #[test]
    fn a_failure_that_passes_does_not_release_a_held_workflow() {
        let mut s = new();
        s.merge = true;
        let mut fork = open(A);
        fork.action_required = Some(true);
        let failed = [status("DCO", Bucket::Fail)];
        assert!(go(&mut s, poll(fork.clone(), &failed, &["DCO"]), 1_000).is_empty());
        fork.action_required = None;
        let passed = [status("DCO", Bucket::Pass)];
        assert_eq!(
            go(&mut s, poll(fork, &passed, &["DCO"]), 1_020),
            [notify(
                &format!("workflow_action/{A}"),
                NotifyKind::WorkflowAction
            )]
        );
        assert_eq!(s.phase, Checking);
    }

    // [land.commit] The first read of a fork's workflow runs can fail. That says nothing about
    // them, and the session hears of a held workflow from the first poll that reads them.
    #[test]
    fn a_held_workflow_is_told_once_its_runs_can_be_read() {
        let fork = |action_required| PrView {
            action_required,
            ..open(A)
        };
        for checks in [vec![], vec![status("DCO", Bucket::Pending)]] {
            let mut s = new();
            for now in [1_010, 1_030] {
                assert!(go(&mut s, poll(fork(None), &checks, &[]), now).is_empty());
                assert_ne!(s.detail, WORKFLOW_ACTION);
            }
            let told = go(&mut s, poll(fork(Some(true)), &checks, &[]), 1_050);
            let key = format!("workflow_action/{A}");
            assert_eq!(told, [notify(&key, NotifyKind::WorkflowAction)]);
            assert_eq!(s.detail, WORKFLOW_ACTION);
        }
    }

    /// A poll with GitHub's answer about conflicts, or none while it works them out.
    fn answer(conflicting: Option<bool>, checks: &[Check]) -> Observation {
        let pr = PrView {
            conflicting,
            ..open(A)
        };
        poll(pr, checks, &[])
    }

    /// What becomes of the queued line about a conflict of commit `A`.
    fn conflict_line(state: &LandingState) -> LineFate {
        let key = format!("conflicting/{A}");
        judge_lines(&[&key], LandingNow::Stored(state))[0]
    }

    // [land.commit] GitHub works out again whether a branch merges each time its base
    // moves. Until it answers, the conflict stands and the line about it waits.
    #[test]
    fn a_conflict_stands_until_github_answers_again() {
        use LineFate::{Stale, Type, Wait};
        let told = [notify(&format!("conflicting/{A}"), NotifyKind::Conflicting)];
        let passed = [check("build", Bucket::Pass)];
        for checks in [&passed[..], &[]] {
            let mut s = new();
            assert_eq!(go(&mut s, answer(Some(true), checks), 1_010), told);
            // No merge is requested, and the watch does not end for want of checks.
            for now in [1_030, 1_050, 1_050 + NO_CHECKS_SECS] {
                assert!(go(&mut s, answer(None, checks), now).is_empty());
                s = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
                assert_eq!((s.phase, s.detail.as_str()), (Checking, CONFLICTING));
                assert!(s.conflict_unsettled());
                assert_eq!(conflict_line(&s), Wait);
            }
            let mut confirmed = s.clone();
            assert!(go(&mut confirmed, answer(Some(true), checks), 1_370).is_empty());
            assert_eq!(conflict_line(&confirmed), Type);
            go(&mut s, answer(Some(false), checks), 1_370);
            assert_eq!(conflict_line(&s), Stale);
            // With no conflict known, a poll without an answer holds nothing back.
            if !checks.is_empty() {
                assert_eq!(go(&mut s, answer(None, checks), 1_390), [queue(A)]);
            }
        }
    }

    // [land.commit] A watch says that its checks passed, and a landing that GitHub dropped
    // its request, once the branch merges.
    #[test]
    fn passing_checks_and_a_lost_request_wait_until_a_conflict_clears() {
        let seen = |conflicting, auto_merge| {
            let pr = PrView {
                conflicting,
                auto_merge,
                ..open(A)
            };
            poll(pr, &[check("build", Bucket::Pass)], &["build"])
        };
        for (merge, kind) in [
            (false, NotifyKind::ChecksPassed),
            (true, NotifyKind::MergeFailed),
        ] {
            let mut s = LandingState::new("o/r", 84, "u", merge, 1_000);
            go(&mut s, seen(Some(true), merge), 1_010);
            for now in [1_030, 1_050, 1_070] {
                assert!(go(&mut s, seen(None, false), now).is_empty(), "{kind:?}");
            }
            let line = notify(&s.head_notice(kind), kind);
            assert_eq!(go(&mut s, seen(Some(false), false), 1_090), [line]);
        }
    }

    // [land.commit]
    #[test]
    fn a_conflict_belongs_to_its_commit_and_its_base() {
        let passed = [check("build", Bucket::Pass)];
        for (sha, base) in [(B, "main"), (A, "release")] {
            let mut s = new();
            go(&mut s, answer(Some(true), &passed), 1_010);
            let next = |conflicting| {
                let pr = PrView {
                    base_ref: base.into(),
                    conflicting,
                    ..open(sha)
                };
                poll(pr, &passed, &["build"])
            };
            // One that conflicts as well has its own line.
            let mut both = s.clone();
            let effects = go(&mut both, next(Some(true)), 1_030);
            let key = both.head_notice(NotifyKind::Conflicting);
            assert_eq!(effects, [notify(&key, NotifyKind::Conflicting)]);
            assert_eq!(conflict_line(&both), LineFate::Stale);
            let effects = go(&mut s, next(None), 1_030);
            assert_eq!(effects, [queue(sha)]);
            assert!(!s.conflict_unsettled() && s.detail.is_empty());
            assert_eq!(conflict_line(&s), LineFate::Stale);
        }
    }

    // [land.commit] The line about a passed retry names the conflict, so it waits too.
    #[test]
    fn a_passed_retry_waits_to_name_a_conflict() {
        use LineFate::{Type, Wait};
        let mut s = new();
        go(
            &mut s,
            answer(Some(false), &[check("build", Bucket::Fail)]),
            1_010,
        );
        let passed = [Check {
            link: JOB.replace("22", "23"),
            ..check("build", Bucket::Pass)
        }];
        let told = go(&mut s, answer(Some(true), &passed), 1_030);
        let [
            Effect::Notify {
                key,
                kind: NotifyKind::Rerun,
            },
        ] = &told[..]
        else {
            panic!("{told:?}");
        };
        let line = |s: &LandingState| judge_lines(&[key], LandingNow::Stored(s))[0];
        assert_eq!((s.detail.as_str(), line(&s)), (RERUN_CONFLICT, Type));
        for (now, conflicting, detail, fate) in [
            (1_050, None, RERUN_CONFLICT, Wait),
            (1_070, Some(true), RERUN_CONFLICT, Type),
            (1_090, None, RERUN_CONFLICT, Wait),
            (1_110, Some(false), RERUN_PASSED, Type),
            (1_130, None, RERUN_PASSED, Type),
        ] {
            assert!(go(&mut s, answer(conflicting, &passed), now).is_empty());
            assert_eq!((s.detail.as_str(), line(&s)), (detail, fate), "{now}");
        }

        // The line about a retry that failed does not name the conflict.
        let failed = [Check {
            link: JOB.replace("22", "24"),
            ..check("build", Bucket::Fail)
        }];
        let told = go(&mut s, answer(Some(true), &failed), 1_150);
        let [Effect::Notify { key, .. }] = &told[..] else {
            panic!("{told:?}");
        };
        assert!(go(&mut s, answer(None, &failed), 1_170).is_empty());
        assert!(s.conflict_unsettled());
        assert_eq!(judge_lines(&[key], LandingNow::Stored(&s)), [Type]);
    }

    // [land.commit] A status can fail on one poll and pass on the next. Neither poll says
    // that the branch merges.
    #[test]
    fn a_status_that_fails_once_does_not_end_a_conflict() {
        use LineFate::{Stale, Type, Wait};
        let told = [notify(&format!("conflicting/{A}"), NotifyKind::Conflicting)];
        let failed = [status("deploy", Bucket::Fail)];
        let passed = [status("deploy", Bucket::Pass)];
        let mut s = new();
        assert_eq!(go(&mut s, answer(Some(true), &passed), 1_010), told);
        assert!(go(&mut s, answer(Some(true), &failed), 1_030).is_empty());
        assert_eq!(conflict_line(&s), Type);
        assert!(go(&mut s, answer(None, &passed), 1_050).is_empty());
        assert_eq!((s.detail.as_str(), conflict_line(&s)), (CONFLICTING, Wait));

        // A conflict first seen beside that status is news once GitHub confirms it.
        let mut s = new();
        assert!(go(&mut s, answer(Some(true), &failed), 1_010).is_empty());
        assert!(go(&mut s, answer(None, &passed), 1_030).is_empty());
        assert_eq!(s.detail, CONFLICTING);
        assert_eq!(go(&mut s, answer(Some(true), &passed), 1_050), told);

        // Nor does it end one that came back while the pull request was in a merge queue.
        let queued = PrView {
            in_merge_queue: true,
            conflicting: Some(false),
            ..open(A)
        };
        let mut s = new();
        for (seen, now, fate) in [
            (answer(Some(true), &passed), 1_010, Type),
            (poll(queued, &passed, &[]), 1_030, Stale),
            (answer(Some(true), &failed), 1_050, Type),
            (answer(None, &failed[..0]), 1_070, Wait),
        ] {
            go(&mut s, seen, now);
            assert_eq!(conflict_line(&s), fate, "{now}");
        }
    }

    // [land.commit] The daemon can ask for the merge again, find the request it lost in a
    // crash, or find the pull request in a merge queue. None of them answers whether the
    // branch merges.
    #[test]
    fn a_conflict_outlasts_a_new_request_and_a_merge_queue() {
        use LineFate::{Stale, Type, Wait};
        type Change = fn(&mut LandingState);
        let passed = [check("build", Bucket::Pass)];
        let changes: [(Change, LineFate); 3] = [
            (LandingState::retry_merge, Type),
            (|s| s.recover_merge_attempt(A, "main", 1_020), Type),
            (LandingState::wait_in_queue, Wait),
        ];
        for (at, (change, fate)) in changes.into_iter().enumerate() {
            for alone in [false, true] {
                let mut s = new();
                go(&mut s, answer(Some(true), &passed), 1_010);
                if alone {
                    s = in_detail_alone(&s, CONFLICTING);
                }
                change(&mut s);
                assert_eq!(conflict_line(&s), fate, "{at} {alone}");
                assert!(go(&mut s, answer(None, &passed), 1_030).is_empty());
                assert_eq!(conflict_line(&s), Wait, "{at} {alone}");
                assert!(go(&mut s, answer(Some(true), &passed), 1_050).is_empty());
                assert_eq!(conflict_line(&s), Type, "{at} {alone}");
                go(&mut s, answer(Some(false), &passed), 1_070);
                assert_eq!(conflict_line(&s), Stale, "{at} {alone}");
            }
        }
    }

    // [land.commit] A watch that ends after 24 hours reports the conflict it last knew.
    #[test]
    fn a_watch_that_times_out_drops_a_conflict_only_if_the_branch_merges() {
        use LineFate::{Stale, Type};
        for (last, fate) in [
            (Observation::ForgeError, Type),
            (answer(Some(true), &[]), Type),
            (answer(None, &[]), Type),
            (answer(Some(false), &[]), Stale),
        ] {
            let mut s = new();
            go(&mut s, answer(Some(true), &[]), 1_010);
            go(&mut s, last.clone(), 1_001 + MAX_AGE_SECS);
            assert!(s.timed_out());
            assert_eq!(conflict_line(&s), fate, "{last:?}");
        }
    }

    /// The state as an earlier daemon stored it, which recorded a conflict in the detail
    /// alone.
    fn in_detail_alone(state: &LandingState, detail: &str) -> LandingState {
        let mut stored = serde_json::to_value(state).unwrap();
        let fields = stored.as_object_mut().unwrap();
        assert!(fields.remove("conflicting").is_some());
        assert!(fields.remove("conflict_unsettled").is_some());
        fields["detail"] = detail.into();
        serde_json::from_value(stored).unwrap()
    }

    // [land.commit]
    #[test]
    fn a_conflict_that_an_earlier_daemon_stored_stands_too() {
        use LineFate::{Stale, Type, Wait};
        let mut first = new();
        go(&mut first, answer(Some(true), &[]), 1_010);
        for detail in [
            CONFLICTING,
            "has merge conflicts; no live session to message",
        ] {
            let mut s = in_detail_alone(&first, detail);
            assert_eq!(conflict_line(&s), Type);
            assert!(go(&mut s, answer(None, &[]), 1_010 + NO_CHECKS_SECS).is_empty());
            assert_eq!((s.detail.as_str(), conflict_line(&s)), (CONFLICTING, Wait));
            go(&mut s, answer(Some(false), &[]), 1_400);
            assert_eq!(conflict_line(&s), Stale);
        }

        // A still earlier one did not record the base.
        let mut stored = serde_json::to_value(&first).unwrap();
        stored["base_ref"] = "".into();
        let mut s: LandingState = serde_json::from_value(stored).unwrap();
        let asks = [status("DCO", Bucket::ActionRequired)];
        go(&mut s, answer(None, &asks), 1_030);
        assert_eq!(conflict_line(&s), Wait);

        go(&mut first, Observation::ForgeError, 1_001 + MAX_AGE_SECS);
        assert_eq!(conflict_line(&in_detail_alone(&first, TIMED_OUT)), Type);

        // The line about a passed retry names the conflict too.
        let mut s = new();
        let failed = [check("build", Bucket::Fail)];
        go(&mut s, answer(Some(false), &failed), 1_010);
        let passed = [Check {
            link: JOB.replace("22", "23"),
            ..check("build", Bucket::Pass)
        }];
        let told = go(&mut s, answer(Some(true), &passed), 1_030);
        let [Effect::Notify { key, .. }] = &told[..] else {
            panic!("{told:?}");
        };
        let mut s = in_detail_alone(&s, RERUN_CONFLICT);
        assert!(go(&mut s, answer(None, &passed), 1_050).is_empty());
        assert_eq!(s.detail, RERUN_CONFLICT);
        assert_eq!(judge_lines(&[key], LandingNow::Stored(&s)), [Wait]);
    }

    #[test]
    fn a_conflicting_pull_request_notifies_once_without_merging_or_abandoning() {
        use LineFate::{Stale, Type};
        let mut s = new();
        let conflicting = PrView {
            conflicting: Some(true),
            ..open(A)
        };
        let key = format!("conflicting/{A}");
        // Even with passing checks or no checks past NO_CHECKS_SECS, conflicts alert once
        // and never queue a merge or abandon as "no checks ran".
        assert_eq!(
            go(
                &mut s,
                poll(
                    conflicting.clone(),
                    &[check("build", Bucket::Pass)],
                    &["build"]
                ),
                1_010
            ),
            [notify(&key, NotifyKind::Conflicting)]
        );
        assert_eq!((s.phase, s.detail.as_str()), (Checking, CONFLICTING));
        assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Type]);
        assert!(
            go(
                &mut s,
                poll(conflicting, &[], &[]),
                1_010 + NO_CHECKS_SECS + 60
            )
            .is_empty()
        );
        assert_eq!((s.phase, s.detail.as_str()), (Checking, CONFLICTING));

        // A rebased head commit clears the conflict state and marks the old line stale.
        assert!(
            go(
                &mut s,
                poll(open(B), &[check("build", Bucket::Pending)], &["build"]),
                1_400
            )
            .is_empty()
        );
        assert_eq!((s.phase, s.detail.as_str()), (Checking, ""));
        assert_eq!(judge_lines(&[&key], LandingNow::Stored(&s)), [Stale]);
    }

    #[test]
    fn required_ready_seen_sha_and_retry_merge_track_commits_and_preserve_created() {
        let mut s = new();
        assert!(!s.required_ready);
        assert!(!s.seen_sha(""));
        assert!(!s.seen_sha(A));

        // External `auto_merge` enters `Merging` while checks are still pending:
        // `required_ready` stays false until required checks pass, then flips true.
        let mut auto = open(A);
        auto.auto_merge = true;
        assert!(
            go(
                &mut s,
                poll(auto.clone(), &[check("build", Bucket::Pending)], &["build"]),
                1_010
            )
            .is_empty()
        );
        assert_eq!(s.phase, Merging);
        assert!(!s.required_ready);
        assert!(s.seen_sha(A));

        assert!(
            go(
                &mut s,
                poll(auto, &[check("build", Bucket::Pass)], &["build"]),
                1_030
            )
            .is_empty()
        );
        assert_eq!(s.phase, Merging);
        assert!(s.required_ready);

        // Moving to commit B resets `required_ready` while remembering that commit A was seen.
        assert!(
            go(
                &mut s,
                poll(open(B), &[check("build", Bucket::Pending)], &["build"]),
                1_050
            )
            .is_empty()
        );
        assert!(!s.required_ready);
        assert!(s.seen_sha(A));
        assert!(s.seen_sha(B));

        // Exhausting merge attempts blocks merging; `retry_merge` unblocks without resetting `created`.
        for (idx, at) in [1_070, 1_090, 1_110].into_iter().enumerate() {
            assert_eq!(
                go(
                    &mut s,
                    poll(open(B), &[check("build", Bucket::Pass)], &["build"]),
                    at
                ),
                [queue(B)]
            );
            let effects = go(&mut s, Observation::MergeFailed { sha: B.into() }, at + 1);
            if idx == 2 {
                assert_eq!(
                    effects,
                    [notify(
                        &format!("merge_failed/{B}"),
                        NotifyKind::MergeFailed
                    )]
                );
            } else {
                assert!(effects.is_empty());
            }
        }
        assert_eq!(s.detail, "the merge could not be queued");
        assert_eq!(s.created, 1_000);
        s.detail.push_str("; no live session to message");
        s.retry_merge();
        assert_eq!(s.created, 1_000);
        assert_eq!(s.head_sha, B);
        assert_eq!(s.detail, "");
        assert!(!s.notified(&format!("merge_failed/{B}")));
        assert_eq!(
            go(
                &mut s,
                poll(open(B), &[check("build", Bucket::Pass)], &["build"]),
                1_150
            ),
            [queue(B)]
        );
    }

    #[test]
    fn a_pre_merge_failure_that_passed_on_rerun_is_stale_after_merge() {
        let mut s = new();
        let fail_key = format!("failed/{A}");
        let failing = check("Native CLI, library, and compatibility", Bucket::Fail);
        let effects = go(&mut s, poll(open(A), &[failing], &["Required"]), 1_020);
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Notify { key, kind: NotifyKind::Failed } if key == &fail_key
        )));
        assert_eq!(s.phase, Failed);
        assert!(s.failed_check.is_some());

        // The flaky check is rerun on the same commit, passes, and the PR merges cleanly.
        let passed = check("Native CLI, library, and compatibility", Bucket::Pass);
        let mut merged_pr = open(A);
        merged_pr.state = PrState::Merged;
        let effects = go(&mut s, poll(merged_pr, &[passed], &["Required"]), 1_100);
        assert_eq!(
            effects,
            [notify(MERGED_KEY, NotifyKind::Merged), Effect::Stop]
        );
        assert_eq!(s.phase, Merged);
        assert_eq!(s.failed_check, None);
        assert_eq!(
            judge_lines(&[&fail_key, MERGED_KEY], LandingNow::Stored(&s)),
            [LineFate::Stale, LineFate::Type]
        );
    }

    #[test]
    fn a_pre_merge_failure_stored_with_all_checks_passed_is_stale_after_merge() {
        let mut s = new();
        let fail_key = format!("failed/{A}");
        let failing = check("Fast", Bucket::Fail);
        let _ = go(&mut s, poll(open(A), &[failing], &["Required"]), 1_020);
        // Simulate state_json stored by an older daemon that kept `failed_check` populated
        // even after every check on the merged commit passed.
        let mut legacy = s.clone();
        legacy.phase = Merged;
        legacy.checks_passed = 9;
        legacy.checks_total = 9;
        legacy.merged_at = Some(1_100);
        legacy.notified.insert(MERGED_KEY.to_owned());
        assert!(legacy.failed_check.is_some());
        assert_eq!(
            judge_lines(&[&fail_key, MERGED_KEY], LandingNow::Stored(&legacy)),
            [LineFate::Stale, LineFate::Type]
        );
    }

    #[test]
    fn a_post_merge_advisory_failure_after_a_cleared_pre_merge_failure_is_reported() {
        let mut s = new();
        let fail_key = format!("failed/{A}");
        let check_a_fail = check("Required", Bucket::Fail);
        let check_b_pending = check("Advisory", Bucket::Pending);
        let _ = go(
            &mut s,
            poll(
                open(A),
                &[check_a_fail, check_b_pending.clone()],
                &["Required"],
            ),
            1_020,
        );
        assert_eq!(s.phase, Failed);

        // Required reruns and passes; PR merges while Advisory is still pending.
        let check_a_pass = check("Required", Bucket::Pass);
        let mut merged_pr = open(A);
        merged_pr.state = PrState::Merged;
        let effects = go(
            &mut s,
            poll(
                merged_pr.clone(),
                &[check_a_pass.clone(), check_b_pending],
                &["Required"],
            ),
            1_100,
        );
        assert_eq!(effects, [notify(MERGED_KEY, NotifyKind::Merged)]);
        assert_eq!(s.phase, Advisory);
        assert_eq!(s.failed_check, None);
        assert_eq!(
            judge_lines(&[&fail_key, MERGED_KEY], LandingNow::Stored(&s)),
            [LineFate::Stale, LineFate::Type]
        );

        // Advisory then fails after the merge: must emit AdvisoryFailed and supersede Merged,
        // while keeping the cleared pre-merge failure stale.
        let check_b_fail = check("Advisory", Bucket::Fail);
        let effects = go(
            &mut s,
            poll(merged_pr, &[check_a_pass, check_b_fail], &["Required"]),
            1_220,
        );
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Notify {
                key,
                kind: NotifyKind::AdvisoryFailed
            } if key == ADVISORY_FAILED_KEY
        )));
        assert_eq!(s.phase, Merged);
        assert_eq!(
            judge_lines(
                &[&fail_key, MERGED_KEY, ADVISORY_FAILED_KEY],
                LandingNow::Stored(&s)
            ),
            [LineFate::Stale, LineFate::Superseded, LineFate::Type]
        );
    }
}
