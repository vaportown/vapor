// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Automatic follow-up supervision after a wrapped client finishes a turn.
//!
//! When a session returns to an idle, empty prompt with
//! automatic follow-ups enabled, [`AutoFollowup`] inspects the completed turn, asks the
//! mid-tier tool-free judge whether concrete remaining work from the person's request
//! should be continued, checks the fixed-code safety floor, pastes the `Vapor follow-up:`
//! prompt, verifies the exact echoed draft on a later frame, and submits it with Enter.
//!
//! Safety invariants:
//! - Yields immediately on any person keystroke (ignoring terminal focus reports),
//!   modal dialog, approval request, policy toggle, or inbox/continuation/reminder write.
//! - Caps consecutive automatic follow-up turns without a person's turn in between,
//!   preserving both the cap and evaluated turn IDs across harness switches.
//! - Never evaluates a turn predating the active client launch or a turn with active
//!   background subagents/shells.
//! - Re-verifies the latest turn identity and fixed-code floor immediately before pasting.

mod deferred;
mod finished;
mod request;
mod revisions;
pub(crate) use finished::FinishCheck;

use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use vapor_core::followup::{
    FollowupContext, FollowupTurn, FollowupVerdict, followup_prompt, format_followup_line,
    is_vapor_automated_prompt,
};
use vapor_proto::{LiveActivity, ProviderKind, PublicTurn};
use vapor_providers::completed_turn::{CompletedTurn, can_follow};
use vapor_providers::judge::FollowupReviewResult;

use crate::autopilot::{Observed, Pace, TermModes, enter_pause};
use crate::session_approval::Policy;

/// How many evaluated turn IDs are remembered so a settled turn is never judged twice.
const MAX_REMEMBERED_TURNS: usize = 256;

/// Result of querying the wrapper's conversation reader for the latest completed turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnRead {
    /// A verified completed turn (or own-PTY redacted screen tail when no transcript exists).
    Ready(TurnSnapshot),
    /// An asynchronous conversation discovery probe (e.g., Codex rollout FD scan) is in flight;
    /// re-check as soon as it wakes the loop without applying the idle recheck backoff.
    Pending,
    /// No completed turn is currently available.
    None,
}

/// Snapshot of the latest completed turn supplied by the wrapper's conversation reader
/// (or own-PTY redacted screen tail fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnSnapshot {
    pub id: String,
    pub at_ms: u64,
    pub earlier_requests: Vec<String>,
    pub user_prompt: Option<String>,
    pub assistant_response: String,
    pub recent_turns: Vec<PublicTurn>,
    pub from_screen_tail: bool,
    pub has_active_background: bool,
    pub has_pending_question: bool,
}

impl From<CompletedTurn> for TurnSnapshot {
    fn from(turn: CompletedTurn) -> Self {
        Self {
            id: turn.id,
            at_ms: turn.at_ms,
            earlier_requests: turn.earlier_requests,
            user_prompt: turn.user_prompt,
            assistant_response: turn.assistant_response,
            recent_turns: turn.recent_turns,
            from_screen_tail: false,
            has_active_background: turn.has_active_background,
            has_pending_question: turn.has_pending_question,
        }
    }
}

impl TurnSnapshot {
    /// A client may append text to the same message ID. Bind a decision to
    /// its request and answer, including any change in the context reviewed.
    /// This digest stays in memory and expires with the review.
    fn evidence(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.at_ms.to_le_bytes());
        hash.update(self.earlier_requests.len().to_le_bytes());
        hash.update([u8::from(self.has_pending_question)]);
        hash.update([
            u8::from(self.from_screen_tail),
            u8::from(self.user_prompt.is_some()),
        ]);
        for text in [
            self.id.as_str(),
            self.user_prompt.as_deref().unwrap_or(""),
            &self.assistant_response,
        ]
        .into_iter()
        .chain(self.earlier_requests.iter().map(String::as_str))
        .chain(
            self.recent_turns
                .iter()
                .flat_map(|t| [t.role.as_str(), t.text.as_str()]),
        ) {
            hash.update(text.len().to_le_bytes());
            hash.update(text.as_bytes());
        }
        hash.finalize().into()
    }
}

/// Terminal and policy observations for one supervision tick.
#[derive(Clone, Copy)]
pub(crate) struct FollowupFrame {
    /// Time of the flushed Enter paired with this key generation.
    pub person_submit_ms: Option<u64>,
    pub seen: Observed,
    pub policy: Policy,
    /// Counts the person's keys (`router.typing().generation`). A look at the pane, such as
    /// a mouse movement or a focus report, leaves it alone.
    pub selection_generation: u64,
    /// True when any modal, approval, folder question, account copy, model change,
    /// Codex dialog, blocked handoff, paid-usage prompt, human draft, reminder,
    /// continuation, inbox write, or exit request blocks the composer.
    pub blocked: bool,
    /// True when no modal, approval, or limit menu is visible at an idle prompt.
    pub idle_non_modal: bool,
    /// True when the screen is redrawn since resize, frame-complete, and caught up with
    /// PTY reader output.
    pub screen_settled: bool,
    pub screen_epoch: u64,
}

/// What [`AutoFollowup::tick`] wants the wrapper loop to do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FollowupAction {
    Nothing,
    /// Dispatch the follow-up judge off-thread and register its receiver via
    /// [`AutoFollowup::set_pending_judge`].
    StartJudge {
        turn_id: String,
        prompt: String,
        selection_generation: u64,
        policy: Policy,
    },
    /// Paste `bytes` (for `line`) into the empty composer. [`AutoFollowup::written`] hears
    /// what became of it.
    Paste {
        bytes: Vec<u8>,
        line: String,
    },
    /// Press Enter (`\r`) to submit the verified draft in the composer.
    Enter,
}

struct PendingJudge {
    turn_id: String,
    selection_generation: u64,
    policy: Policy,
    rx: mpsc::Receiver<FollowupReviewResult>,
    ready: Option<FollowupVerdict>,
    recheck_at: Option<Instant>,
    deadline: Instant,
}

/// Whether an answer had nothing to do but to hear about a merge. News can also come in while
/// the agent works on a request, or before that request is tried again.
fn only_news(request: Option<&str>, earlier: &[String]) -> bool {
    use vapor_core::messaging::is_notice;
    request.is_some_and(is_notice) && earlier.iter().all(|text| is_notice(text))
}

/// A recap is a new turn for delivery checks. The decision about
/// unfinished work belongs to the answer that preceded the switch.
struct Recap {
    prompt: String,
    source: Option<CompletedTurn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteStep {
    /// The draft could not go in yet, because the screen moved.
    Draft,
    /// Draft was pasted; waiting for echo on a later screen epoch before sending Enter.
    Enter,
    /// Wait for the client to acknowledge the one Enter sent for this draft.
    Started {
        /// Once the grace period elapses the observer owns no input.
        until: Option<Instant>,
        sent_ms: u64,
        check_at: Instant,
        /// From then on, a client that has left the words in its editor gets another Enter.
        again: Instant,
    },
}

/// Words that Vapor typed, and since when all of them have stood in the editor.
struct Typed {
    line: String,
    /// The person has pressed a key since when this isn't the newest number.
    selection_generation: u64,
    since: Option<Instant>,
    /// Whether the client has drawn them at all.
    drawn: bool,
}

struct PendingPaste {
    request: Option<Box<request::Request>>,
    line: String,
    transcript: Option<[u8; 32]>,
    // Only a last-moment inbox claim, before the first byte, can return
    // the review to the inbox and release this attempt.
    deferred: Option<Box<deferred::Deferred>>,
    previous_ms: Option<u64>,
    selection_generation: u64,
    policy: Policy,
    paste_epoch: u64,
    enter_due: Instant,
    /// Last instant to start a paste that the writer refused.
    paste_by: Instant,
    enters: usize,
    step: PasteStep,
}

/// State machine driving automatic response follow-ups inside the PTY wrapper loop.
pub(crate) struct AutoFollowup {
    enabled: bool,
    max_consecutive: u8,
    pace: Pace,
    min_gap_ms: u64,
    person_quiet_ms: u64,
    client_started_ms: u64,
    consecutive: u8,
    evaluated: VecDeque<String>,
    revisions: revisions::Revisions,
    review_request: Option<Box<request::Request>>,
    sent_request: Option<request::Sent>,
    last_followup_ms: Option<u64>,
    turn_seen: bool,
    /// A confirmed draft submission can finish between frames. Until
    /// the log catches up this is permission to read only.
    submitted_at: Option<(u64, Instant)>,
    /// Only a verdict for the same turn can ask for input. The judge's words
    /// stay private, and this flag gives no authority to type.
    needs_input: Option<[u8; 32]>,
    /// An idle explanation, never a question. No review text leaves the wrapper.
    stopped: Option<([u8; 32], LiveActivity)>,
    answers: deferred::Answers,
    finished: finished::Finished,
    deferred: Option<Box<deferred::Deferred>>,
    progress_lines: VecDeque<[u8; 32]>,
    inbox_read_until: Option<Instant>,
    last_selection_generation: Option<u64>,
    /// A trailing partial sequence can hide a submitted Enter until
    /// the next read identifies it as a passive terminal report.
    can_confirm_submit: bool,
    human_typed_idle: bool,
    idle_since: Option<Instant>,
    next_check: Option<Instant>,
    pending_judge: Option<PendingJudge>,
    review_evidence: Option<[u8; 32]>,
    /// Only a verified turn is eligible for one more review. The timestamp
    /// survives cursor movement, redraws and the ordinary idle polling cadence.
    retry: Option<(String, Instant)>,
    recap: Option<Recap>,
    pending_paste: Option<PendingPaste>,
    typed: Option<Typed>,
}

impl AutoFollowup {
    /// Vapor typed `line`, and it still needs its Enter.
    pub(crate) fn watch(&mut self, line: &str, selection_generation: u64) {
        self.revisions.retire();
        self.finished.cancel();
        self.typed = Some(Typed {
            line: line.to_owned(),
            selection_generation,
            since: None,
            drawn: false,
        });
    }

    /// Whether all of the words that Vapor typed have waited in the editor for a while.
    pub(crate) fn text_waits(&self, now: Instant) -> bool {
        (self.typed.as_ref())
            .and_then(|typed| typed.since)
            .is_some_and(|since| now.saturating_duration_since(since) >= self.pace.text_waits)
    }

    /// Whether no review, retry, recap, or typed follow-up is under way.
    pub(crate) fn is_quiet(&self) -> bool {
        self.pending_judge.is_none()
            && self.pending_paste.is_none()
            && self.retry.is_none()
            && self.recap.is_none()
            && self.deferred.is_none()
    }

    #[must_use]
    pub(crate) fn new(
        enabled: bool,
        max_consecutive: u8,
        client_started_ms: u64,
        pace: Pace,
    ) -> Self {
        // Scale quiet/cooldown waits cleanly with `pace.idle_settle` so production sessions
        // wait calmly (~2-5s) while mock-PTY tests with short `Pace` finish in milliseconds.
        let settle_ms = u64::try_from(pace.idle_settle.as_millis()).unwrap_or(2_000);
        let person_quiet_ms = settle_ms.saturating_add(settle_ms / 2).min(3_000);
        let min_gap_ms = settle_ms.saturating_mul(2).min(5_000);
        Self {
            enabled: enabled && max_consecutive > 0,
            max_consecutive,
            pace,
            min_gap_ms,
            person_quiet_ms,
            client_started_ms,
            consecutive: 0,
            evaluated: VecDeque::new(),
            revisions: revisions::Revisions::default(),
            review_request: None,
            sent_request: None,
            last_followup_ms: None,
            turn_seen: false,
            submitted_at: None,
            needs_input: None,
            stopped: None,
            answers: deferred::Answers::default(),
            finished: finished::Finished::default(),
            deferred: None,
            progress_lines: VecDeque::new(),
            inbox_read_until: None,
            last_selection_generation: None,
            can_confirm_submit: false,
            human_typed_idle: false,
            idle_since: None,
            next_check: None,
            pending_judge: None,
            review_evidence: None,
            retry: None,
            recap: None,
            pending_paste: None,
            typed: None,
        }
    }

    /// True while a follow-up draft is pasted in the composer awaiting Enter confirmation.
    /// Other automatic typers (`Continuation`, `Inbox`, `InboxWatch`)
    /// must yield while this returns `true`.
    #[must_use]
    pub(crate) fn typing(&self) -> bool {
        self.pending_paste.is_some() && !self.awaiting_receipt()
    }

    /// Includes the grace period while this draft still owns the editor.
    pub(crate) fn submitted(&self) -> bool {
        self.pending_paste
            .as_ref()
            .is_some_and(|paste| matches!(paste.step, PasteStep::Started { .. }))
    }

    fn awaiting_receipt(&self) -> bool {
        self.pending_paste
            .as_ref()
            .is_some_and(|paste| matches!(paste.step, PasteStep::Started { until: None, .. }))
    }

    pub(crate) fn waiting_for_transcript(&self) -> bool {
        self.awaiting_receipt()
            || (self.next_check.is_some()
                && self.pending_judge.is_none()
                && self.pending_paste.is_none()
                && self.retry.is_none())
    }

    /// A transcript write can shorten an idle read delay. It cannot
    /// authorize input, change a retry deadline or revive a retired turn.
    pub(crate) fn transcript_changed(&mut self, now: Instant) {
        self.finished.cancel();
        if let Some(PendingPaste {
            step:
                PasteStep::Started {
                    until: None,
                    check_at,
                    ..
                },
            ..
        }) = &mut self.pending_paste
        {
            *check_at = now;
        } else if self.waiting_for_transcript() {
            self.next_check = None;
        }
    }

    // [sessions.live] Idle is not evidence of a successful review.
    pub(crate) fn idle_detail(&self, now: Instant) -> Option<LiveActivity> {
        self.turn_end(now)
            .map(LiveActivity::TurnEnd)
            .or_else(|| self.stopped.map(|(_, reason)| reason))
    }

    /// What the screen can say while the client is at its prompt.
    pub(crate) fn turn_end(&self, now: Instant) -> Option<vapor_proto::home::TurnEnd> {
        use vapor_proto::home::TurnEnd;
        if !self.enabled {
            return None;
        }
        // A new prompt has to settle before the review can start. Bound
        // that indication too, in case no complete transcript ever arrives.
        let settling = self.next_check.is_none()
            && self.idle_since.is_some_and(|since| {
                now.saturating_duration_since(since) < self.pace.idle_settle * 2
            });
        if self.judging()
            || self.retry.is_some()
            || self.typing()
            || settling && self.needs_input.is_none()
        {
            Some(TurnEnd::Checking)
        } else if self.needs_input.is_some() {
            Some(TurnEnd::Input)
        } else {
            None
        }
    }

    /// True while a background follow-up judge is running for the current idle prompt.
    #[must_use]
    pub(crate) fn judging(&self) -> bool {
        self.pending_judge.is_some()
    }

    /// Consecutive automatic follow-ups submitted since the last person-authored turn.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn consecutive_sent(&self) -> u8 {
        self.consecutive
    }

    /// A new client replaced the previous one (harness switch). Cancels in-flight work and
    /// requires a fresh turn on the new client, while preserving the consecutive follow-up
    /// cap and already-evaluated turn IDs.
    pub(crate) fn client_replaced(&mut self, client_started_ms: u64, selection_generation: u64) {
        self.review_request = None;
        self.sent_request = None;
        self.revisions.retire();
        self.submitted_at = None;
        self.stopped = None;
        self.finished.cancel();
        // The original prompt can fail before the next supervision tick. Anchor
        // intervention to the selection that actually admitted this replacement.
        self.last_selection_generation = Some(selection_generation);
        self.can_confirm_submit = false;
        self.needs_input = None;
        self.deferred = None;
        self.inbox_read_until = None;
        self.recap = None;
        self.review_evidence = None;
        self.retry = None;
        self.client_started_ms = client_started_ms;
        self.turn_seen = false;
        self.human_typed_idle = false;
        self.idle_since = None;
        self.next_check = None;
        self.pending_judge = None;
        self.pending_paste = None;
        self.typed = None;
    }

    pub(crate) fn expect_recap(&mut self, prompt: String, source: Option<CompletedTurn>) {
        if self.enabled {
            // Delivery observed the new turn start, possibly before the
            // first supervision tick on this client.
            self.turn_seen = true;
            self.recap = Some(Recap { prompt, source });
        }
    }

    /// Only an outstanding recap can transfer its original answer. A decision,
    /// policy change or intervention retires it before a later switch.
    pub(crate) fn interrupted_recap(&self, tail: &str) -> Option<CompletedTurn> {
        let recap = self.recap.as_ref()?;
        let source = recap.source.as_ref()?;
        (self.review_evidence.is_none()
            && !self.is_evaluated(&source.id)
            && vapor_providers::interrupted::codex_interrupted_recap(
                tail,
                &recap.prompt,
                self.client_started_ms,
            ))
        .then(|| source.clone())
    }

    /// Turning follow-ups back on starts with the next turn. Keep the attempt count.
    pub(crate) fn set_limit(&mut self, limit: u8, now_ms: u64) {
        self.enabled = limit > 0;
        self.max_consecutive = limit;
        self.policy_changed(now_ms);
    }

    /// Vapor Approve policy changed mid-session; cancel any in-flight evaluation or paste
    /// and advance the client launch floor so turns finished while Approve was disabled are
    /// never evaluated retroactively when Approve is re-enabled.
    pub(crate) fn policy_changed(&mut self, now_ms: u64) {
        self.can_confirm_submit = false;
        self.review_request = None;
        self.sent_request = None;
        self.revisions.retire();
        self.submitted_at = None;
        self.stopped = None;
        self.finished.cancel();
        self.needs_input = None;
        self.deferred = None;
        self.inbox_read_until = None;
        self.recap = None;
        self.review_evidence = None;
        self.retry = None;
        self.client_started_ms = self.client_started_ms.max(now_ms);
        self.turn_seen = false;
        self.human_typed_idle = false;
        self.idle_since = None;
        self.next_check = None;
        self.pending_judge = None;
        self.pending_paste = None;
    }

    /// What became of the last write. A refused one put nothing in, so the next look tries it
    /// again.
    pub(crate) fn written(&mut self, sent: Option<std::io::Result<bool>>, elapsed: Duration) {
        match sent {
            Some(Ok(true)) => {
                // Give the client the full pause after the bytes arrive.
                // The transcript and input guards keep the original observation.
                if let Some(paste) = &mut self.pending_paste {
                    paste.enter_due += elapsed;
                    if let PasteStep::Started {
                        until,
                        check_at,
                        again,
                        sent_ms,
                    } = &mut paste.step
                    {
                        if paste.enters == 1 {
                            self.sent_request = paste
                                .request
                                .take()
                                .map(|request| request.submitted(paste.line.clone(), *sent_ms));
                        }
                        *check_at += elapsed;
                        *again += elapsed;
                        if let Some(until) = until {
                            *until += elapsed;
                        }
                    }
                }
            }
            Some(Ok(false)) => {
                if let Some(paste) = &mut self.pending_paste {
                    match &mut paste.step {
                        // The client can still take an earlier Enter.
                        PasteStep::Started {
                            again, check_at, ..
                        } if paste.enters > 1 => *again = *check_at,
                        PasteStep::Started { .. } => paste.step = PasteStep::Enter,
                        PasteStep::Draft | PasteStep::Enter => paste.step = PasteStep::Draft,
                    }
                    paste.enters = paste.enters.saturating_sub(1);
                }
            }
            // The settings changed, or a part of the text can be in the editor.
            None | Some(Err(_)) => self.withheld(),
        }
    }

    /// Release the composer after an interrupted write or an unconfirmed submission.
    /// The consecutive attempt remains charged and the turn ID stays marked evaluated.
    pub(crate) fn withheld(&mut self) {
        self.pending_paste = None;
        self.idle_since = None;
        self.next_check = None;
    }

    /// Registers the background judge receiver returned for [`FollowupAction::StartJudge`].
    pub(crate) fn set_pending_judge(
        &mut self,
        turn_id: String,
        selection_generation: u64,
        policy: Policy,
        rx: mpsc::Receiver<FollowupReviewResult>,
    ) {
        self.pending_judge = Some(PendingJudge {
            turn_id,
            selection_generation,
            policy,
            rx,
            ready: None,
            recheck_at: None,
            deadline: Instant::now() + vapor_providers::judge::REVIEW_LIMIT,
        });
    }

    fn clear_review(&mut self) {
        self.review_request = None;
        self.finished.cancel();
        self.deferred = None;
        self.review_evidence = None;
        if let Some(pending) = self.pending_judge.take() {
            self.remember_evaluated(pending.turn_id);
        }
        if let Some((turn_id, _)) = self.retry.take() {
            self.remember_evaluated(turn_id);
        }
        if let Some(source) = self.recap.take().and_then(|r| r.source) {
            self.remember_evaluated(source.id);
        }
        self.idle_since = None;
    }

    /// A lost review is not a verdict. Allow one retry after a full recheck
    /// interval. The next attempt must read the same turn from the transcript.
    fn review_failed(&mut self, now: Instant) {
        let due = now + self.pace.idle_recheck;
        self.next_check = Some(due);
        let pending = self.pending_judge.as_ref().expect("review in flight");
        if self.retry.is_some() || pending.turn_id.starts_with("screen:") {
            self.stopped = self
                .review_evidence
                .map(|key| (key, LiveActivity::ReviewUnavailable));
            self.clear_review();
        } else {
            self.retry = self
                .pending_judge
                .take()
                .map(|pending| (pending.turn_id, due));
            self.idle_since = None;
        }
    }

    fn is_evaluated(&self, turn_id: &str) -> bool {
        self.evaluated.iter().any(|seen| seen == turn_id)
    }

    fn remember_evaluated(&mut self, turn_id: String) {
        if self.is_evaluated(&turn_id) {
            return;
        }
        if self.evaluated.len() >= MAX_REMEMBERED_TURNS {
            self.evaluated.pop_front();
        }
        self.evaluated.push_back(turn_id);
    }

    /// Advances the automatic follow-up state machine by one wrapper tick.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick(
        &mut self,
        frame: FollowupFrame,
        provider: ProviderKind,
        cwd: &str,
        task: Option<&str>,
        modes: &TermModes,
        read_turn: &mut dyn FnMut() -> TurnRead,
        check_floor: &mut dyn FnMut(&str) -> Option<&'static str>,
        draft_shown: &mut dyn FnMut(&str) -> bool,
    ) -> FollowupAction {
        let FollowupFrame {
            person_submit_ms,
            seen,
            policy,
            selection_generation,
            blocked,
            idle_non_modal,
            screen_settled,
            screen_epoch,
        } = frame;

        // The screen says whether the client has taken the words, whoever typed them and whatever
        // became of that. A person who types has seen them.
        self.typed
            .take_if(|typed| typed.selection_generation != selection_generation);
        if let Some(typed) = &mut self.typed {
            if seen.working {
                typed.since = None;
            } else if screen_settled && draft_shown(&typed.line) {
                typed.since.get_or_insert(seen.now);
                typed.drawn = true;
            } else if screen_settled {
                typed.since = None;
                if seen.at_empty_prompt && typed.drawn {
                    self.typed = None;
                }
            }
        }
        let stands = screen_settled
            && (self.typed.as_ref().zip(self.pending_paste.as_ref()))
                .is_some_and(|(typed, paste)| typed.since.is_some() && typed.line == paste.line);

        if !self.enabled && !self.answers.enabled {
            return FollowupAction::Nothing;
        }

        // Observe person-only input changes (terminal focus reports do not bump this).
        let previous = self.last_selection_generation.replace(selection_generation);
        let new_keys = previous.is_some_and(|prev| prev != selection_generation);
        if previous != Some(selection_generation) {
            self.can_confirm_submit = selection_generation != 0;
        }
        if blocked || !idle_non_modal || seen.working {
            self.can_confirm_submit = false;
        }
        let confirmed = self.can_confirm_submit && person_submit_ms.is_some();
        if confirmed {
            self.can_confirm_submit = false;
        }
        let person_intervened = new_keys || confirmed;
        if person_intervened && idle_non_modal && !seen.working {
            self.human_typed_idle = true;
        }

        if !policy.enabled
            && (!self.answers.enabled || !self.is_quiet() || self.needs_input.is_some())
        {
            self.policy_changed(seen.now_ms);
            return FollowupAction::Nothing;
        }

        if person_intervened || (seen.working && self.deferred.is_none()) {
            self.needs_input = None;
            self.revisions.retire();
        }
        if person_intervened || seen.working {
            self.stopped = None;
        }
        if person_intervened {
            self.sent_request = None;
            self.clear_review();
            self.submitted_at = person_submit_ms
                .filter(|at| {
                    confirmed
                        && *at >= self.client_started_ms
                        && seen.now_ms.saturating_sub(*at) < 30_000
                })
                .map(|at| (at, seen.now));
            if self.human_typed_idle {
                self.turn_seen = false;
            }
            if self.pending_paste.is_some() {
                self.withheld();
            }
            self.idle_since = None;
            self.next_check = None;
        }

        // A busy or sleeping host can skip the entire grace period.
        // Expire it before interpreting the first frame after the gap.
        if let Some(PendingPaste {
            step: PasteStep::Started { until, .. },
            ..
        }) = &mut self.pending_paste
            && until.is_some_and(|deadline| seen.now >= deadline)
        {
            *until = None;
        }

        // Track working transitions and confirm submitted follow-ups.
        if seen.working && !self.awaiting_receipt() {
            self.submitted_at = None;
            self.turn_seen = true;
            self.idle_since = None;
            self.next_check = None;
            if self.pending_judge.is_some() || self.retry.is_some() {
                self.clear_review();
            }
            if let Some(paste) = self.pending_paste.take() {
                if matches!(paste.step, PasteStep::Started { .. }) {
                    // Our submitted follow-up started a new turn.
                    self.human_typed_idle = false;
                }
            } else if self.human_typed_idle {
                // A person-started turn resets the consecutive follow-up streak.
                self.consecutive = 0;
                self.human_typed_idle = false;
            }
            return FollowupAction::Nothing;
        }

        // Phase 2. Verify the pasted draft before each Enter.
        if let Some(paste) = &mut self.pending_paste {
            let still_valid = !blocked
                && policy == paste.policy
                && selection_generation == paste.selection_generation;

            let pasted = paste.step != PasteStep::Draft;
            match &mut paste.step {
                PasteStep::Draft | PasteStep::Enter => {
                    // A verdict awaiting a write has its own short deadline.
                    // Once pasted, allow the same echo delay as an inbox message.
                    let expired = if pasted {
                        seen.now >= paste.enter_due + self.pace.echo_grace()
                            && !stands
                            && screen_settled
                    } else {
                        seen.now >= paste.paste_by
                    };
                    if !still_valid
                        || !seen.clear_to_submit
                        || expired
                        || !pasted && screen_settled && !seen.at_empty_prompt
                    {
                        self.withheld();
                        return FollowupAction::Nothing;
                    }
                    if !screen_settled
                        || pasted
                            && (seen.now < paste.enter_due
                                || screen_epoch == paste.paste_epoch
                                || !stands)
                    {
                        return FollowupAction::Nothing;
                    }
                    // During the echo delay a newer command can invalidate the
                    // response even if the editor text has not changed.
                    if let Some(expected) = paste.transcript {
                        match read_turn() {
                            TurnRead::Pending | TurnRead::None => return FollowupAction::Nothing,
                            TurnRead::Ready(turn)
                                if !turn.has_active_background && turn.evidence() == expected => {}
                            _ => {
                                self.withheld();
                                return FollowupAction::Nothing;
                            }
                        }
                    }
                    if !pasted {
                        let Ok(bytes) = modes.typed_text(&paste.line) else {
                            self.withheld();
                            return FollowupAction::Nothing;
                        };
                        paste.step = PasteStep::Enter;
                        paste.paste_epoch = screen_epoch;
                        paste.enter_due = seen.now + self.pace.enter_delay;
                        let line = paste.line.clone();
                        return FollowupAction::Paste { bytes, line };
                    }
                    self.turn_seen = false;
                    // If this one is refused, the next look that tries it comes later.
                    paste.enter_due = seen.now + self.pace.enter_delay;
                    paste.step = PasteStep::Started {
                        until: Some(seen.now + self.pace.answer_grace),
                        sent_ms: seen.now_ms,
                        check_at: seen.now + self.pace.enter_delay,
                        again: seen.now + enter_pause(paste.enters),
                    };
                    paste.enters += 1;
                    return FollowupAction::Enter;
                }
                PasteStep::Started {
                    until,
                    sent_ms,
                    check_at,
                    again,
                } => {
                    // A short answer might finish between frames. The exact
                    // submitted line in a fresh transcript can prove it.
                    // Neither a blank editor nor a changed footer can.
                    if !still_valid || (!seen.clear_to_submit && !seen.working) {
                        self.withheld();
                        return FollowupAction::Nothing;
                    }
                    // The words still stand there, so the client didn't take the last Enter.
                    // Its log says when it did, and when another turn has ended since.
                    if stands && !seen.working && seen.now >= *again {
                        *again = seen.now + enter_pause(paste.enters);
                        let read = paste.transcript.map(|before| (before, read_turn()));
                        let same = match read {
                            None => true,
                            Some((_, TurnRead::Pending)) => {
                                *again = seen.now + self.pace.enter_delay;
                                false
                            }
                            Some((before, TurnRead::Ready(turn))) => {
                                !turn.has_active_background && turn.evidence() == before
                            }
                            Some((_, TurnRead::None)) => false,
                        };
                        if same {
                            *until = Some(seen.now + self.pace.answer_grace);
                            *check_at = seen.now + self.pace.enter_delay;
                            paste.enters += 1;
                            return FollowupAction::Enter;
                        }
                    }
                    // Past the grace period, work alone cannot identify the
                    // request. Wait for an exact match at the next idle prompt.
                    if !seen.working
                        && seen.at_empty_prompt
                        && screen_settled
                        && seen.now >= *check_at
                    {
                        let result = read_turn();
                        // A background read wakes the PTY when it is done.
                        // Do not back off as if that read had found nothing.
                        *check_at = seen.now
                            + if until.is_none() && !matches!(result, TurnRead::Pending) {
                                self.pace.idle_recheck
                            } else {
                                self.pace.enter_delay
                            };
                        if let TurnRead::Ready(turn) = result
                            && !turn.from_screen_tail
                            && can_follow(turn.at_ms, *sent_ms)
                            && turn.earlier_requests.is_empty()
                            && turn.user_prompt.as_ref() == Some(&paste.line)
                            && !turn.assistant_response.trim().is_empty()
                        {
                            self.turn_seen = true;
                            self.idle_since = None;
                            self.next_check = None;
                            self.pending_paste = None;
                        }
                    }
                    return FollowupAction::Nothing;
                }
            }
        }

        // An incomplete repaint has no trustworthy composer. Keep the
        // verdict through the repaint, but never through input or a modal.
        if let Some(pending) = &mut self.pending_judge {
            if blocked
                || policy != pending.policy
                || selection_generation != pending.selection_generation
                || (screen_settled && (!seen.at_empty_prompt || !seen.clear_to_submit))
            {
                self.clear_review();
                return FollowupAction::Nothing;
            }
            if seen.now >= pending.deadline {
                if pending.ready.is_none() {
                    self.review_failed(seen.now);
                } else {
                    self.clear_review();
                }
                return FollowupAction::Nothing;
            }
            if !screen_settled || pending.recheck_at.is_some_and(|at| seen.now < at) {
                return FollowupAction::Nothing;
            }
            if pending.ready.is_none() {
                match pending.rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return FollowupAction::Nothing,
                    Err(mpsc::TryRecvError::Disconnected) | Ok(Err(_)) => {
                        self.review_failed(seen.now);
                        return FollowupAction::Nothing;
                    }
                    Ok(Ok((verdict, _))) => {
                        pending.ready = Some(verdict);
                        pending.deadline = seen.now + self.pace.answer_grace * 2;
                    }
                }
            }
            // A temporarily unavailable transcript is not proof of a new
            // turn. Keep the verdict for a short, bounded reread window.
            let latest = match read_turn() {
                TurnRead::Pending => return FollowupAction::Nothing,
                TurnRead::None => {
                    pending.recheck_at = Some(seen.now + self.pace.enter_delay);
                    return FollowupAction::Nothing;
                }
                TurnRead::Ready(latest)
                    if latest.id == pending.turn_id
                        && !latest.has_active_background
                        && self.review_evidence == Some(latest.evidence()) =>
                {
                    latest
                }
                _ => {
                    self.clear_review();
                    return FollowupAction::Nothing;
                }
            };
            let verdict = pending.ready.take().expect("ready verdict");
            let reviewed = self.review_evidence;
            let transcript = (!latest.from_screen_tail).then_some(reviewed).flatten();
            let direct = self.recap.is_none() && self.deferred.is_none();
            let request = self.review_request.take();
            let deferred = self.deferred.take();
            self.clear_review();
            self.next_check = Some(seen.now + self.pace.idle_recheck);
            let prompt = match verdict {
                FollowupVerdict::Done { .. } => return FollowupAction::Nothing,
                FollowupVerdict::Finished { rationale } => {
                    if direct
                        && self.verified(&latest)
                        && vapor_core::completion::safe_reply(&rationale)
                    {
                        self.finished.review(frame, &latest);
                    }
                    return FollowupAction::Nothing;
                }
                FollowupVerdict::NeedsPerson { .. } => {
                    if self.verified(&latest) {
                        self.needs_input = transcript;
                    }
                    return FollowupAction::Nothing;
                }
                FollowupVerdict::Followup { prompt, .. } => prompt,
            };
            if check_floor(&prompt).is_some() {
                return FollowupAction::Nothing;
            }
            let Ok(line) = format_followup_line(&prompt) else {
                return FollowupAction::Nothing;
            };
            let Ok(bytes) = modes.typed_text(&line) else {
                return FollowupAction::Nothing;
            };
            self.consecutive = self.consecutive.saturating_add(1);
            let previous_ms = self.last_followup_ms.replace(seen.now_ms);
            self.human_typed_idle = false;
            self.watch(&line, selection_generation);
            self.pending_paste = Some(PendingPaste {
                request,
                line: line.clone(),
                transcript,
                deferred,
                previous_ms,
                selection_generation,
                policy,
                paste_epoch: screen_epoch,
                enter_due: seen.now + self.pace.enter_delay,
                paste_by: seen.now + self.pace.enter_delay + self.pace.answer_grace * 2,
                enters: 0,
                step: PasteStep::Enter,
            });
            return FollowupAction::Paste { bytes, line };
        }

        // Do not resurrect a review after a dialog or a long sleep.
        if let Some((_, due)) = self.retry.as_ref() {
            if blocked || (screen_settled && (!seen.at_empty_prompt || !seen.clear_to_submit)) {
                self.clear_review();
                return FollowupAction::Nothing;
            }
            if seen.now >= *due + self.pace.idle_recheck.max(self.pace.answer_grace * 3) {
                self.clear_review();
                return FollowupAction::Nothing;
            }
        }

        // Phase 1a: Idle empty prompt check before dispatching the judge.
        let recently_typed = seen
            .last_typed_ms
            .is_some_and(|at| seen.now_ms.saturating_sub(at) <= self.person_quiet_ms);
        self.submitted_at.take_if(|(_, start)| {
            blocked
                || !idle_non_modal
                || seen.now.saturating_duration_since(*start) >= Duration::from_secs(30)
        });
        if (!self.turn_seen && self.submitted_at.is_none())
            || self.retry.as_ref().is_some_and(|(_, due)| seen.now < *due)
            || blocked
            || !seen.at_empty_prompt
            || !seen.clear_to_submit
            || !screen_settled
            || recently_typed
        {
            self.idle_since = None;
            self.next_check = None;
            return FollowupAction::Nothing;
        }

        let idle_since = *self.idle_since.get_or_insert(seen.now);
        if seen.now.duration_since(idle_since) < self.pace.idle_settle {
            return FollowupAction::Nothing;
        }
        if self.expire_message(seen.now.duration_since(idle_since)) {
            return FollowupAction::Nothing;
        }
        if self.next_check.is_some_and(|at| seen.now < at) {
            return FollowupAction::Nothing;
        }

        let mut turn = match read_turn() {
            TurnRead::Pending => {
                self.finished.cancel();
                return FollowupAction::Nothing;
            }
            TurnRead::None => {
                self.finished.cancel();
                self.next_check = Some(seen.now + self.pace.idle_recheck);
                return FollowupAction::Nothing;
            }
            TurnRead::Ready(turn) => {
                self.next_check = Some(seen.now + self.pace.idle_recheck);
                turn
            }
        };
        if let Some((sent, _)) = self.submitted_at {
            // The transcript clock must distinguish this answer from the
            // previous one. Never use screen text or a notification here.
            if !self.verified(&turn)
                || turn.at_ms <= sent
                || self.is_evaluated(&turn.id)
                || !turn.user_prompt.as_deref().is_some_and(|p| {
                    !p.trim().is_empty()
                        && !is_vapor_automated_prompt(p)
                        && !vapor_core::followup::is_question_reply(p)
                })
            {
                return FollowupAction::Nothing;
            }
            self.submitted_at = None;
            self.turn_seen = true;
            self.human_typed_idle = false;
        }
        self.finished.observe(&turn);
        self.stopped
            .take_if(|(key, _)| turn.has_active_background || *key != turn.evidence());
        // A client can append to the same message without another busy frame.
        // A verified inbox reply has its own check in resume_message.
        if self.deferred.is_none()
            && self.needs_input.is_some()
            && (turn.has_active_background || self.needs_input != Some(turn.evidence()))
        {
            self.needs_input = None;
            // Withdraw the stale question before a new review. The next
            // idle read must confirm any amendment to that same answer.
            if self.verified(&turn) && self.revisions.can_review(&turn) {
                self.observe_answer(&turn);
                self.next_check = Some(seen.now + self.pace.idle_settle);
                return FollowupAction::Nothing;
            }
        }
        if let Some((expected, _)) = &self.retry
            && (turn.id != *expected
                || turn.has_active_background
                || turn.from_screen_tail
                || self.review_evidence != Some(turn.evidence()))
        {
            self.clear_review();
            return FollowupAction::Nothing;
        }
        if turn.has_active_background {
            // Do not permanently mark evaluated; background agents may still be running.
            return FollowupAction::Nothing;
        }
        self.observe_answer(&turn);
        // Local Work suggestions never grant permission to ask a model or type.
        if !self.enabled || !policy.enabled {
            return FollowupAction::Nothing;
        }
        if turn.from_screen_tail && (self.recap.is_some() || self.deferred.is_some()) {
            // The summary can reach the screen before its transcript. Only
            // the latter can bind the new turn to the exact handoff.
            return FollowupAction::Nothing;
        }
        // An exact retry was verified above, including for an amended ID.
        if self.retry.is_none()
            && self.is_evaluated(&turn.id)
            && !(self.verified(&turn) && self.revisions.can_review(&turn))
        {
            return FollowupAction::Nothing;
        }
        // Transcript evidence must be at least as new as this launch and
        // the most recent change to automatic approval. A screen snapshot
        // belongs to this PTY and has no transcript timestamp.
        if !turn.from_screen_tail && (turn.at_ms == 0 || turn.at_ms < self.client_started_ms) {
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }

        // Reset the consecutive streak when the transcript proves a fresh person-authored turn.
        if let Some(user_prompt) = turn.user_prompt.as_deref()
            && !is_vapor_automated_prompt(user_prompt)
        {
            self.consecutive = 0;
        }

        if self.consecutive >= self.max_consecutive {
            if self.verified(&turn) {
                self.stopped = Some((turn.evidence(), LiveActivity::FollowupLimit));
            }
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }
        if let Some(last) = self.last_followup_ms
            && let Some(remaining) = self
                .min_gap_ms
                .checked_sub(seen.now_ms.saturating_sub(last))
            && remaining > 0
        {
            // A fast reply can finish inside the minimum gap. The log
            // may never change again after it closes.
            self.next_check = Some(seen.now + Duration::from_millis(remaining));
            return FollowupAction::Nothing;
        }
        // For own-PTY screen-tail snapshots, allow at most one evaluation per working -> idle
        // cycle so dynamic status bar clocks, hints, or resizes cannot cause repeated judging.
        if turn.from_screen_tail {
            self.turn_seen = false;
        }
        if turn.assistant_response.trim().is_empty() {
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }

        let evidence = turn.evidence();
        let Some(progress) = self.resume_message(&mut turn, evidence) else {
            return FollowupAction::Nothing;
        };
        // A merge alone has no work of its own.
        if only_news(turn.user_prompt.as_deref(), &turn.earlier_requests) {
            self.clear_review();
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }
        if let Some(recap) = &self.recap {
            let Some(source) = recap.source.as_ref().filter(|source| {
                turn.earlier_requests.is_empty()
                    && turn.user_prompt.as_deref() == Some(&recap.prompt)
                    && source.user_prompt.as_deref().is_some_and(|request| {
                        !request.trim().is_empty()
                            && !only_news(Some(request), &source.earlier_requests)
                            && !vapor_providers::stage::is_recap_prompt(request)
                    })
                    && !source.has_active_background
                    && !self.is_evaluated(&source.id)
            }) else {
                self.recap = None;
                self.remember_evaluated(turn.id);
                return FollowupAction::Nothing;
            };
            // The recap's identity guards delivery. Retain the original for
            // a bounded retry until a decision or an intervention settles it.
            turn.has_pending_question |= source.has_pending_question;
            // A person can answer a form during the recap. Keep their
            // verified choices after the original context, without copying
            // progress or the recap itself into the review.
            request::restore_history(&source.recent_turns, &mut turn.recent_turns);
            turn.earlier_requests.clone_from(&source.earlier_requests);
            turn.user_prompt.clone_from(&source.user_prompt);
            turn.assistant_response
                .clone_from(&source.assistant_response);
        } else if turn
            .user_prompt
            .as_deref()
            .is_some_and(vapor_providers::stage::is_recap_prompt)
        {
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }
        // An explicit, unanswered form outranks any interpretation of
        // the final text. Keep this a local observation. The client owns it.
        if turn.has_pending_question {
            self.clear_review();
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }
        // Retain the original turn for the revision key. An automatic
        // request can acquire context only from its matching submission.
        if self.deferred.is_none() && self.recap.is_none() && self.verified(&turn) {
            self.revisions.observe(&turn);
        } else {
            self.revisions.retire();
        }
        if self.deferred.is_none()
            && let Some(sent) = &mut self.sent_request
        {
            sent.include(&mut turn);
        }
        let recent: Vec<FollowupTurn<'_>> = turn
            .recent_turns
            .iter()
            .map(|t| FollowupTurn {
                role: t.role.as_str(),
                text: t.text.as_str(),
            })
            .collect();
        let Some(prompt) = followup_prompt(&FollowupContext {
            client: provider.as_str(),
            cwd,
            task,
            earlier_requests: &turn.earlier_requests,
            recent_turns: &recent,
            user_prompt: turn.user_prompt.as_deref(),
            assistant_response: &turn.assistant_response,
            progress: &progress,
            from_screen_tail: turn.from_screen_tail,
            auto_followups_so_far: self.consecutive,
            max_auto_followups: self.max_consecutive,
        }) else {
            self.stopped = Some((evidence, LiveActivity::ReviewTooLong));
            self.clear_review();
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        };
        self.needs_input = None;
        self.stopped = None;
        self.review_evidence = Some(evidence);
        self.review_request = request::Request::capture(&turn);
        FollowupAction::StartJudge {
            turn_id: turn.id,
            prompt,
            selection_generation,
            policy,
        }
    }
}

/// Helper constructor for tests and callers creating a synthetic [`ApprovalJudge`] badge.
#[cfg(test)]
fn sample_judge() -> vapor_proto::ApprovalJudge {
    vapor_proto::ApprovalJudge {
        provider: ProviderKind::Claude,
        model: "opus".into(),
        account_id: vapor_proto::AccountId("claude:judge".into()),
    }
}

#[cfg(test)]
mod tests {
    mod deferred;
    mod finished;
    mod revisions;
    use super::*;
    use vapor_core::approval::FloorFacts;
    use vapor_core::followup::followup_floor;

    fn fast_pace() -> Pace {
        Pace {
            idle_settle: Duration::from_millis(20),
            idle_recheck: Duration::from_millis(10),
            enter_delay: Duration::from_millis(10),
            answer_grace: Duration::from_millis(30),
            ..Pace::default()
        }
    }

    fn sample_facts() -> FloorFacts<'static> {
        FloorFacts {
            cwd: "/Users/dev/src/vapor",
            home: Some("/Users/dev"),
            branch: Some("feat/auto-followup"),
            links: None,
        }
    }

    fn tick_turn(
        af: &mut AutoFollowup,
        frame: FollowupFrame,
        facts: &FloorFacts<'_>,
        modes: &TermModes,
        turn: TurnRead,
        draft_shown: &mut dyn FnMut(&str) -> bool,
    ) -> FollowupAction {
        let mut read = || turn.clone();
        let mut floor = |prompt: &str| followup_floor(prompt, facts);
        af.tick(
            frame,
            ProviderKind::Claude,
            facts.cwd,
            None,
            modes,
            &mut read,
            &mut floor,
            draft_shown,
        )
    }

    fn base_frame(now: Instant, now_ms: u64) -> FollowupFrame {
        FollowupFrame {
            person_submit_ms: None,
            seen: Observed {
                now,
                now_ms,
                at_empty_prompt: true,
                working: false,
                last_typed_ms: None,
                clear_to_submit: true,
            },
            policy: Policy {
                known: true,
                enabled: true,
                revision: 1,
            },
            selection_generation: 0,
            blocked: false,
            idle_non_modal: true,
            screen_settled: true,
            screen_epoch: 1,
        }
    }

    fn sample_turn(id: &str, at_ms: u64, user: Option<&str>, reply: &str) -> TurnSnapshot {
        TurnSnapshot {
            id: id.into(),
            at_ms,
            user_prompt: user.map(str::to_owned),
            assistant_response: reply.into(),
            earlier_requests: Vec::new(),
            recent_turns: Vec::new(),
            from_screen_tail: false,
            has_active_background: false,
            has_pending_question: false,
        }
    }

    // [sessions.live] [settings.now]
    #[test]
    fn only_a_verified_request_waits_for_the_person_and_never_types() {
        use crate::autopilot::{Status, StatusTracker};
        use vapor_proto::home::TurnEnd;
        for case in [
            "done",
            "input",
            "busy",
            "changed",
            "amended",
            "screen",
            "replaced",
            "setting",
            "interrupted",
        ] {
            let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
            let mut frame = base_frame(Instant::now(), 12_000);
            let mut tracker = StatusTracker::new(
                vapor_proto::SessionId("s".into()),
                frame.seen.now,
                fast_pace(),
            );
            tracker.set_base(Status::idle());
            let mut turn = sample_turn(
                "t",
                12_000,
                Some("Check both builds."),
                "Which build should I use?",
            );
            turn.from_screen_tail = case == "screen";
            let tick = |af: &mut AutoFollowup, frame, turn: &TurnSnapshot| {
                tick_turn(
                    af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |_| false,
                )
            };
            frame.seen.working = true;
            assert_eq!(tick(&mut af, frame, &turn), FollowupAction::Nothing);
            frame.seen.working = false;
            assert_eq!(tick(&mut af, frame, &turn), FollowupAction::Nothing);
            assert_eq!(af.turn_end(frame.seen.now), Some(TurnEnd::Checking));
            frame.seen.now += Duration::from_millis(25);
            let FollowupAction::StartJudge {
                turn_id,
                selection_generation,
                policy,
                ..
            } = tick(&mut af, frame, &turn)
            else {
                panic!("expected a review")
            };
            let (tx, rx) = mpsc::channel();
            af.set_pending_judge(turn_id, selection_generation, policy, rx);
            assert_eq!(af.turn_end(frame.seen.now), Some(TurnEnd::Checking));
            tracker.idle_detail(af.idle_detail(frame.seen.now));
            assert!(matches!(tracker.poll(frame.seen.now, 12, false),
               Some(vapor_proto::PoolEvent::SessionStatus { activity: vapor_proto::SessionActivity::Idle,
                    attention: None, detail: Some(label), .. }) if label == TurnEnd::Checking.label()));
            let verdict = if case == "done" {
                FollowupVerdict::Done {
                    rationale: "Tested".into(),
                }
            } else {
                FollowupVerdict::NeedsPerson {
                    rationale: "Private reasoning".into(),
                }
            };
            tx.send(Ok((verdict, sample_judge()))).unwrap();
            if case == "changed" {
                turn.id = "later".into();
            }
            if case == "interrupted" {
                frame.selection_generation += 1;
            }
            assert_eq!(tick(&mut af, frame, &turn), FollowupAction::Nothing);
            if matches!(case, "done" | "changed" | "interrupted" | "screen") {
                assert_eq!(af.turn_end(frame.seen.now), None);
                continue;
            }
            assert_eq!(af.turn_end(frame.seen.now), Some(TurnEnd::Input));
            tracker.idle_detail(af.idle_detail(frame.seen.now));
            // [queue.unsure] Expose the decision without a control that
            // could submit the judge's own words to the client.
            let held = fast_pace().needs_you_hold;
            assert!(tracker.poll(frame.seen.now, 13, false).is_none());
            frame.seen.now += held;
            assert!(matches!(tracker.poll(frame.seen.now, 13, false),
               Some(vapor_proto::PoolEvent::SessionStatus { activity: vapor_proto::SessionActivity::NeedsYou,
                    attention: Some(a), .. }) if a.kind == vapor_proto::AttentionKind::Question
                       && !a.message.contains("Private reasoning")));
            assert!(tracker.is_idle());
            assert!(tracker.poll(frame.seen.now, 13, false).is_none());
            match case {
                "busy" => frame.seen.working = true,
                "amended" => {
                    // The first idle tick after the verdict starts a fresh settle period.
                    assert_eq!(tick(&mut af, frame, &turn), FollowupAction::Nothing);
                    frame.seen.now += fast_pace().idle_settle;
                    turn.assistant_response = "Both builds passed.".into();
                }
                "setting" => frame.policy.enabled = false,
                "replaced" => af.client_replaced(14_000, 0),
                _ => frame.selection_generation += 1,
            }
            assert_eq!(tick(&mut af, frame, &turn), FollowupAction::Nothing);
            assert_eq!(af.turn_end(frame.seen.now), None, "{case}");
            tracker.idle_detail(af.idle_detail(frame.seen.now));
            assert!(matches!(
                tracker.poll(frame.seen.now, 14, false),
                Some(vapor_proto::PoolEvent::SessionStatus { detail: None, .. })
            ));
            assert!(!af.typing());
        }
    }

    #[test]
    fn recap_observes_only_input_after_admission() {
        for (previous_tick, later_input) in
            [(true, false), (false, true), (false, false), (true, true)]
        {
            let mut af = AutoFollowup::new(true, 2, 9_000, fast_pace());
            let mut frame = base_frame(Instant::now(), 12_000);
            let prompt = "You are continuing an active coding session in the saved project after Vapor switched this session to another harness. Recap the last final answer for the person, including results, links, pending work, and any question.";
            let turn = sample_turn("summary", 12_000, Some(prompt), "Recapped.");
            let tick = |af: &mut AutoFollowup, frame| {
                tick_turn(
                    af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |_| false,
                )
            };
            if previous_tick {
                assert_eq!(tick(&mut af, frame), FollowupAction::Nothing);
            }
            // The person submitted a request, and the refusal and switch
            // arrived before another ordinary supervision tick.
            frame.selection_generation = 3;
            af.client_replaced(10_000, frame.selection_generation);
            af.expect_recap(
                prompt.to_owned(),
                Some(CompletedTurn {
                    id: "original".into(),
                    at_ms: 9_600,
                    user_prompt: Some("Check both builds.".into()),
                    assistant_response: "Checked one. The other remains.".into(),
                    earlier_requests: Vec::new(),
                    recent_turns: vec![],
                    has_active_background: false,
                    has_pending_question: false,
                }),
            );
            frame.selection_generation += u64::from(later_input);
            assert_eq!(tick(&mut af, frame), FollowupAction::Nothing);
            frame.seen.now += Duration::from_millis(25);
            let action = tick(&mut af, frame);
            assert_eq!(
                matches!(action, FollowupAction::StartJudge { .. }),
                !later_input,
                "previous tick {previous_tick}, later input {later_input}"
            );
        }
    }

    #[test]
    fn a_recap_requires_the_same_handoff_and_a_reviewable_original() {
        let prompt = "You are continuing an active coding session in demo after Vapor switched this session to another harness. Recap the last final answer for the person, including results, links, pending work, and any question. Stop after the recap.";
        for case in [
            "done",
            "needs person",
            "wrong handoff",
            "extra request",
            "input",
            "missing source",
            "missing request",
            "open question",
            "new choice",
            "retained choice",
            "choices too long",
            "over budget",
            "background",
            "already reviewed",
            "disabled",
            "cap",
            "policy",
        ] {
            let mut af = AutoFollowup::new(case != "disabled", 2, 10_000, fast_pace());
            let mut frame = base_frame(Instant::now(), 12_000);
            let source = CompletedTurn {
                id: "original".into(),
                at_ms: 9_000,
                user_prompt: (case != "missing request").then(|| "Check both builds.".into()),
                assistant_response: "Builds passed.".into(),
                earlier_requests: Vec::new(),
                recent_turns: if matches!(case, "over budget" | "retained choice") {
                    vec![vapor_proto::PublicTurn {
                        role: "user".into(),
                        text: format!(
                            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
                            "?".repeat(if case == "over budget" { 6100 } else { 3100 })
                        ),
                    }]
                } else {
                    vec![]
                },
                has_active_background: case == "background",
                has_pending_question: case == "open question",
            };
            let mut turn = sample_turn("summary", 12_000, Some(prompt), "Recapped.");
            match case {
                "retained choice" => turn.recent_turns.clone_from(&source.recent_turns),
                "new choice" | "choices too long" => turn.recent_turns.push(PublicTurn{
                    role:"user".into(),
                    text:format!("<send_user_message_question_reply>Skip smoke tests. {}</send_user_message_question_reply>",if case=="choices too long" {"?".repeat(6100)}else{String::new()})
                }),
                "extra request" => turn.earlier_requests.push("Stop here.".into()),
                "wrong handoff" => turn.user_prompt = Some(format!("{prompt} Different path.")),
                "already reviewed" => af.remember_evaluated(source.id.clone()),
                "cap" => af.consecutive = 2,
                "policy" => frame.policy.enabled = false,
                _ => {}
            }
            af.expect_recap(prompt.into(), (case != "missing source").then_some(source));
            let tick = |af: &mut AutoFollowup, frame| {
                tick_turn(
                    af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |_| false,
                )
            };
            assert_eq!(tick(&mut af, frame), FollowupAction::Nothing);
            if case == "input" {
                frame.selection_generation += 1;
            }
            frame.seen.now += Duration::from_millis(30);
            let action = tick(&mut af, frame);
            if matches!(
                case,
                "done" | "needs person" | "new choice" | "retained choice"
            ) {
                let FollowupAction::StartJudge {
                    turn_id,
                    prompt,
                    selection_generation,
                    policy,
                } = action
                else {
                    panic!("missing review for {case}");
                };
                assert_eq!(turn_id, "summary");
                assert!(prompt.contains("Check both builds.") && prompt.contains("Builds passed."));
                assert!(!prompt.contains("Recapped."));
                assert_eq!(prompt.contains("Skip smoke tests."), case == "new choice");
                let (tx, rx) = mpsc::channel();
                af.set_pending_judge(turn_id, selection_generation, policy, rx);
                let verdict = if case == "done" {
                    FollowupVerdict::Done {
                        rationale: "Both passed.".into(),
                    }
                } else {
                    FollowupVerdict::NeedsPerson {
                        rationale: "Await a choice.".into(),
                    }
                };
                tx.send(Ok((verdict, sample_judge()))).unwrap();
            } else {
                assert_eq!(action, FollowupAction::Nothing, "{case}");
            }
            for _ in 0..3 {
                frame.seen.now += Duration::from_millis(30);
                assert_eq!(tick(&mut af, frame), FollowupAction::Nothing, "{case}");
                assert!(!af.typing());
            }
        }
    }

    #[test]
    fn recovery_retries_a_lost_recap_review_only_on_the_same_turn() {
        use vapor_providers::judge::ReviewFailure;
        for case in [
            "unavailable",
            "deadline",
            "disconnect",
            "twice",
            "input",
            "different",
            "off",
            "modal",
            "gap",
        ] {
            let prompt = "You are continuing an active coding session in demo after Vapor switched this session to another harness. Recap the last final answer for the person, including results, links, pending work, and any question. Stop after the recap.";
            let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
            let mut frame = base_frame(Instant::now(), 12_000);
            let mut turn = sample_turn("summary", 12_000, Some(prompt), "Recap text.");
            af.expect_recap(
                prompt.into(),
                Some(CompletedTurn {
                    id: "original".into(),
                    at_ms: 9_000,
                    user_prompt: Some("Verify both builds.".into()),
                    assistant_response: "One remaining build.".into(),
                    earlier_requests: Vec::new(),
                    recent_turns: vec![],
                    has_active_background: false,
                    has_pending_question: false,
                }),
            );
            let mut count = 0;
            let mut pasted = false;
            for _ in 0..24 {
                let step = tick_turn(
                    &mut af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |_| false,
                );
                frame.seen.now += Duration::from_millis(30);
                frame.seen.now_ms += 30;
                match step {
                    FollowupAction::StartJudge {
                        turn_id,
                        prompt,
                        selection_generation,
                        policy,
                    } => {
                        count += 1;
                        assert!(count <= 2, "unbounded retries for {case}");
                        assert!(
                            prompt.contains("One remaining build.")
                                && prompt.contains("Verify both builds.")
                        );
                        assert!(!prompt.contains("Recap text."));
                        let (tx, rx) = mpsc::channel();
                        af.set_pending_judge(turn_id, selection_generation, policy, rx);
                        if count == 2 && case != "twice" {
                            tx.send(Ok((
                                FollowupVerdict::Followup {
                                    prompt: "Verify the second build.".into(),
                                    rationale: "Requested.".into(),
                                },
                                sample_judge(),
                            )))
                            .unwrap();
                        } else if case != "disconnect" {
                            let error = if case == "deadline" {
                                ReviewFailure::Deadline("late".into())
                            } else {
                                ReviewFailure::Unavailable("busy".into())
                            };
                            tx.send(Err(error)).unwrap();
                        }
                        drop(tx);
                        if count == 2 {
                            continue;
                        }
                        assert_eq!(
                            tick_turn(
                                &mut af,
                                frame,
                                &sample_facts(),
                                &TermModes::default(),
                                TurnRead::Ready(turn.clone()),
                                &mut |_| false
                            ),
                            FollowupAction::Nothing
                        );
                        if count == 1 {
                            match case {
                                "input" => frame.selection_generation += 1,
                                "different" => {
                                    turn.id = "other".into();
                                    turn.has_active_background = true;
                                }
                                "off" => frame.policy.enabled = false,
                                "modal" => {
                                    frame.blocked = true;
                                    tick_turn(
                                        &mut af,
                                        frame,
                                        &sample_facts(),
                                        &TermModes::default(),
                                        TurnRead::None,
                                        &mut |_| false,
                                    );
                                    frame.blocked = false;
                                }
                                "gap" => frame.seen.now += Duration::from_secs(180),
                                _ => {}
                            }
                        }
                    }
                    FollowupAction::Paste { line, .. } => {
                        assert!(!pasted);
                        assert!(line.contains("Verify the second build."));
                        pasted = true;
                    }
                    FollowupAction::Nothing => {}
                    FollowupAction::Enter => panic!("no echo"),
                }
            }
            let retry = !matches!(case, "input" | "different" | "off" | "modal" | "gap");
            assert_eq!(count, 1 + usize::from(retry), "{case}");
            assert_eq!(pasted, retry && case != "twice", "{case}");
        }
    }

    #[test]
    fn recovery_keeps_a_ready_review_through_an_incomplete_redraw() {
        let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
        let mut frame = base_frame(Instant::now(), 12_000);
        let turn = sample_turn("turn", 12_000, Some("Check the build."), "Pending.");
        let tick = |af: &mut AutoFollowup, frame| {
            tick_turn(
                af,
                frame,
                &sample_facts(),
                &TermModes::default(),
                TurnRead::Ready(turn.clone()),
                &mut |_| false,
            )
        };
        af.turn_seen = true;
        tick(&mut af, frame);
        frame.seen.now += Duration::from_millis(30);
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick(&mut af, frame)
        else {
            panic!("no review")
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Finish checking the build.".into(),
                rationale: "Requested.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        let mut redraw = frame;
        redraw.screen_settled = false;
        redraw.seen.at_empty_prompt = false;
        assert_eq!(tick(&mut af, redraw), FollowupAction::Nothing);
        assert!(matches!(tick(&mut af, frame), FollowupAction::Paste { .. }));
    }

    #[test]
    fn review_evidence_is_checked_again_before_both_keys_even_with_a_stable_turn_id() {
        for change in [
            "answer",
            "request",
            "correction",
            "background",
            "question",
            "before enter",
            "late log",
        ] {
            let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
            let mut f = base_frame(Instant::now(), 12_000);
            let original = sample_turn(
                "same",
                12_000,
                Some("Check the build."),
                "Checking. Should I continue?",
            );
            let tick = |af: &mut AutoFollowup, f, read| {
                tick_turn(
                    af,
                    f,
                    &sample_facts(),
                    &TermModes::default(),
                    read,
                    &mut |_| true,
                )
            };
            af.turn_seen = true;
            tick(&mut af, f, TurnRead::Ready(original.clone()));
            f.seen.now += Duration::from_millis(25);
            let FollowupAction::StartJudge {
                turn_id,
                selection_generation,
                policy,
                ..
            } = tick(&mut af, f, TurnRead::Ready(original.clone()))
            else {
                panic!("no review")
            };
            let (tx, rx) = mpsc::channel();
            af.set_pending_judge(turn_id, selection_generation, policy, rx);
            tx.send(Ok((
                FollowupVerdict::Followup {
                    prompt: "Check the remaining build.".into(),
                    rationale: "Tests requested.".into(),
                },
                sample_judge(),
            )))
            .unwrap();
            let mut updated = original.clone();
            match change {
                "answer" => updated.assistant_response = "The build passed.".into(),
                "request" => updated.user_prompt = Some("Wait for my answer.".into()),
                "correction" => updated.earlier_requests.push("Hold the release.".into()),
                "background" => updated.has_active_background = true,
                "question" => updated.has_pending_question = true,
                "before enter" => {
                    assert!(matches!(
                        tick(&mut af, f, TurnRead::Ready(original)),
                        FollowupAction::Paste { .. }
                    ));
                    f.screen_epoch += 1;
                    f.seen.at_empty_prompt = false;
                    f.seen.now += Duration::from_millis(15);
                    updated.id = "new-turn".into();
                }
                "late log" => {
                    assert_eq!(tick(&mut af, f, TurnRead::None), FollowupAction::Nothing);
                    f.seen.now += Duration::from_millis(20);
                    assert!(matches!(
                        tick(&mut af, f, TurnRead::Ready(original)),
                        FollowupAction::Paste { .. }
                    ));
                    continue;
                }
                _ => unreachable!(),
            }
            assert_eq!(
                tick(&mut af, f, TurnRead::Ready(updated)),
                FollowupAction::Nothing,
                "{change}"
            );
            assert!(!af.typing() && !af.judging(), "{change}");
        }
    }

    #[test]
    fn a_task_from_vapor_is_checked_for_work_left_and_news_of_a_merge_is_not() {
        let news = "Vapor: Pull request example/repo#7 merged.";
        for (earlier, line, checked) in [
            (None, news, false),
            (
                Some("Vapor: Pull request example/repo#6 merged."),
                news,
                false,
            ),
            // The news came in while the agent worked, or before a server error was over.
            (Some("Move the parser."), news, true),
            (
                None,
                "Vapor: The check build failed on pull request example/repo#7 at commit 358e171. Fix it and push.",
                true,
            ),
            (None, "Vapor: [from manager] Move the parser.", true),
        ] {
            let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
            let mut f = base_frame(Instant::now(), 12_000);
            af.turn_seen = true;
            let mut turn = sample_turn("message", 12_000, Some(line), "Should I publish?");
            turn.earlier_requests.extend(earlier.map(str::to_owned));
            let mut judged = false;
            for _ in 0..4 {
                let action = tick_turn(
                    &mut af,
                    f,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |_| false,
                );
                judged |= action != FollowupAction::Nothing;
                f.seen.now += Duration::from_secs(2);
            }
            assert_eq!(judged, checked, "{earlier:?}, {line}");
        }
    }

    #[test]
    fn stale_turns_do_not_cross_a_launch_or_an_approval_boundary_in_the_same_second() {
        for at_ms in [0, 10_111, 10_899] {
            let mut follow = AutoFollowup::new(true, 2, 10_900, fast_pace());
            follow.turn_seen = true;
            let mut frame = base_frame(Instant::now(), 12_000);
            let stale = sample_turn("old", at_ms, Some("Run checks"), "One more to run.");
            for _ in 0..4 {
                assert_eq!(
                    tick_turn(
                        &mut follow,
                        frame,
                        &sample_facts(),
                        &TermModes::default(),
                        TurnRead::Ready(stale.clone()),
                        &mut |_| false
                    ),
                    FollowupAction::Nothing,
                    "at_ms {at_ms}"
                );
                frame.seen.now += Duration::from_secs(2);
            }
        }
    }

    // Exhaust all pairs of short writer and screen gaps against each point
    // where input, a panel or a new turn can race a review or its retry.
    // Time advances in the model. This test never sleeps or opens a PTY.
    #[test]
    fn followup_schedules_never_send_twice_or_after_takeover() {
        for lost in [false, true] {
            for log_gap in [0, 2, 5, 8] {
                for draw_gap in [0, 1, 4, 7] {
                    for interrupt in 0..=12 {
                        for fault in ["keys", "panel", "log", "policy", "settings"] {
                            let case = (lost, log_gap, draw_gap, interrupt, fault);
                            let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
                            af.turn_seen = true;
                            let mut f = base_frame(Instant::now(), 12_000);
                            let mut turn =
                                sample_turn("t", 11_000, Some("Check both."), "One left.");
                            let (mut reviews, mut pastes, mut enters) = (0, 0, 0);
                            let mut stopped = false;
                            for step in 1..=24 {
                                f.seen.now += Duration::from_millis(12);
                                f.seen.now_ms += 12;
                                f.screen_settled = step != draw_gap;
                                f.blocked = false;
                                f.seen.at_empty_prompt = pastes == enters;
                                if f.screen_settled {
                                    f.screen_epoch += 1;
                                }
                                if step == interrupt && reviews > 0 {
                                    stopped = true;
                                    match fault {
                                        "keys" => f.selection_generation += 1,
                                        "panel" => f.blocked = true,
                                        "log" => turn.has_pending_question = true,
                                        "settings" => {
                                            af.set_limit(0, f.seen.now_ms);
                                            af.set_limit(3, f.seen.now_ms);
                                        }
                                        _ => {
                                            f.policy.revision += 1;
                                            af.policy_changed(f.seen.now_ms);
                                        }
                                    }
                                }
                                let read = if step == log_gap {
                                    TurnRead::Pending
                                } else {
                                    TurnRead::Ready(turn.clone())
                                };
                                let action = tick_turn(
                                    &mut af,
                                    f,
                                    &sample_facts(),
                                    &TermModes::default(),
                                    read,
                                    &mut |_| true,
                                );
                                if action != FollowupAction::Nothing {
                                    assert!(
                                        !stopped && f.screen_settled && step != log_gap,
                                        "unexpected action {action:?} at step {step} of {case:?}"
                                    );
                                }
                                match action {
                                    FollowupAction::StartJudge {
                                        turn_id,
                                        selection_generation,
                                        policy,
                                        ..
                                    } => {
                                        reviews += 1;
                                        let (tx, rx) = mpsc::channel();
                                        af.set_pending_judge(
                                            turn_id,
                                            selection_generation,
                                            policy,
                                            rx,
                                        );
                                        if !lost || reviews == 2 {
                                            tx.send(Ok((
                                                FollowupVerdict::Followup {
                                                    prompt: "Verify the second build.".into(),
                                                    rationale: "Requested.".into(),
                                                },
                                                sample_judge(),
                                            )))
                                            .unwrap();
                                        }
                                    }
                                    FollowupAction::Paste { .. } => pastes += 1,
                                    FollowupAction::Enter => enters += 1,
                                    FollowupAction::Nothing => {}
                                }
                                assert!(
                                    reviews <= 1 + u8::from(lost)
                                        && enters <= pastes
                                        && pastes <= 1,
                                    "{case:?}"
                                );
                            }
                            if !stopped {
                                assert_eq!((pastes, enters), (1, 1), "stalled {case:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A draft that Vapor pasted, in the frame that it was pasted into.
    fn first_followup_paste() -> (AutoFollowup, FollowupFrame, TurnSnapshot, String) {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();
        let turn = sample_turn(
            "turn-1",
            12_000,
            Some("Implement parser and tests."),
            "Parser done. Remaining: write tests. Proceed?",
        );

        // Must observe a working turn before acting.
        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );

        // Idle settles after 20ms -> starts judge.
        f.seen.working = false;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        f.seen.now = t0 + Duration::from_millis(25);
        f.seen.now_ms = 12_025;
        let action = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = action
        else {
            panic!("expected StartJudge, got {action:?}");
        };
        assert_eq!(turn_id, "turn-1");

        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Write the remaining tests\r\nand run cargo test.".into(),
                rationale: "Tests were requested and listed as remaining.".into(),
            },
            sample_judge(),
        )))
        .unwrap();

        let paste = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        let FollowupAction::Paste { line, bytes } = paste else {
            panic!("expected Paste, got {paste:?}");
        };
        assert_eq!(
            line,
            "Vapor follow-up: Write the remaining tests and run cargo test."
        );
        assert_eq!(bytes, line.as_bytes());
        assert!(af.typing());
        assert!(!af.submitted());
        (af, f, turn, line)
    }

    fn first_followup_enter() -> (AutoFollowup, FollowupFrame, TurnSnapshot, String) {
        let (mut af, mut f, turn, line) = first_followup_paste();
        let modes = TermModes::default();
        let facts = sample_facts();

        // Same screen epoch cannot send Enter even after enter_delay.
        f.seen.now += Duration::from_millis(15);
        f.seen.now_ms = 12_040;
        f.seen.at_empty_prompt = false;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |text| { text == line }
            ),
            FollowupAction::Nothing
        );

        // Later screen epoch with exact draft shown -> sends Enter.
        f.screen_epoch = 2;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |text| { text == line }
            ),
            FollowupAction::Enter
        );

        assert!(af.submitted());
        assert!(af.typing());
        (af, f, turn, line)
    }

    #[test]
    fn a_followup_waits_after_each_delayed_write() {
        for paste in [false, true] {
            let (mut af, mut frame, turn, line) = if paste {
                first_followup_paste()
            } else {
                first_followup_enter()
            };
            frame.seen.at_empty_prompt = false;
            frame.screen_epoch += 1;
            let elapsed = Duration::from_secs(4);
            frame.seen.now += elapsed;
            af.written(Some(Ok(true)), elapsed);
            let look = |af: &mut AutoFollowup, frame| {
                tick_turn(
                    af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |text| text == line,
                )
            };
            assert_eq!(look(&mut af, frame), FollowupAction::Nothing);
            frame.seen.now += if paste {
                fast_pace().enter_delay
            } else {
                enter_pause(0)
            };
            assert_eq!(look(&mut af, frame), FollowupAction::Enter);
        }
    }

    #[test]
    fn a_slow_echo_keeps_the_followup_until_the_turn_is_rechecked() {
        for same in [true, false] {
            let (mut af, mut frame, mut turn, line) = first_followup_paste();
            af.written(Some(Ok(true)), Duration::ZERO);
            frame.seen.at_empty_prompt = false;
            let look = |af: &mut AutoFollowup, frame, turn: &TurnSnapshot, shown| {
                tick_turn(
                    af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn.clone()),
                    &mut |draft| shown && draft == line,
                )
            };
            frame.screen_epoch += 1;
            frame.seen.now += Duration::from_secs(8);
            assert_eq!(look(&mut af, frame, &turn, false), FollowupAction::Nothing);
            assert!(af.typing());
            if !same {
                turn.id = "other".into();
            }
            frame.screen_epoch += 1;
            frame.seen.now += Duration::from_secs(1);
            assert_eq!(
                look(&mut af, frame, &turn, true),
                if same {
                    FollowupAction::Enter
                } else {
                    FollowupAction::Nothing
                }
            );
        }
    }

    #[test]
    fn happy_path_judges_pastes_verifies_echo_and_sends_enter_once() {
        let (af, f, turn, _) = first_followup_enter();
        assert_followup_acknowledged(af, f, turn);
    }

    fn assert_followup_acknowledged(
        mut af: AutoFollowup,
        mut f: FollowupFrame,
        turn: TurnSnapshot,
    ) {
        let modes = TermModes::default();
        let facts = sample_facts();
        // A spinner can confirm only during the grace period. After that,
        // confirmation still needs a matching entry in the transcript.
        let overdue = af.awaiting_receipt();
        f.seen.working = true;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        assert!(!af.typing());
        assert_eq!(af.consecutive_sent(), 1);
        assert_eq!(af.submitted(), overdue);

        // Returning to idle on the same turn-1 NEVER evaluates or pastes it again.
        f.seen.working = false;
        f.seen.at_empty_prompt = true;
        f.seen.now += Duration::from_millis(160);
        f.seen.now_ms += 160;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
    }

    #[test]
    fn a_fast_followup_can_finish_without_a_spinner_only_with_its_own_transcript() {
        for case in [
            "confirmed",
            "stale",
            "other",
            "draft",
            "tail",
            "empty",
            "blocked",
            "input",
        ] {
            let (mut af, mut f, _, line) = first_followup_enter();
            f.seen.at_empty_prompt = case != "draft";
            f.seen.now += Duration::from_millis(24);
            f.seen.now_ms += 24;
            f.blocked = case == "blocked";
            if case == "input" {
                f.selection_generation += 1;
            }
            let prompt = if case == "other" {
                "A different task"
            } else {
                &line
            };
            let at = if case == "stale" {
                11_990
            } else {
                f.seen.now_ms
            };
            let mut turn = sample_turn("second", at, Some(prompt), "Verified the change.");
            turn.from_screen_tail = case == "tail";
            if case == "empty" {
                turn.assistant_response.clear();
            }
            let step = tick_turn(
                &mut af,
                f,
                &sample_facts(),
                &TermModes::default(),
                TurnRead::Ready(turn),
                &mut |_| false,
            );
            assert_eq!(step, FollowupAction::Nothing);
            assert_eq!(
                !af.typing(),
                matches!(case, "confirmed" | "blocked" | "input"),
                "{case}"
            );
            assert_eq!(af.turn_seen, case == "confirmed", "{case}");
        }
    }

    #[test]
    fn a_slow_followup_receipt_releases_the_editor_and_can_resume_only_its_own_turn() {
        for case in [
            "exact",
            "whole second",
            "other",
            "stale",
            "input",
            "policy",
            "new client",
            "extra request",
            "late spinner",
            "late work",
            "screen",
            "empty",
            "panel",
        ] {
            let (mut af, mut f, before, line) = first_followup_enter();
            let sent = f.seen.now;
            let sent_ms = f.seen.now_ms;
            f.seen.at_empty_prompt = true;
            let tick = |af: &mut AutoFollowup, frame, turn| {
                tick_turn(
                    af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    TurnRead::Ready(turn),
                    &mut |_| false,
                )
            };
            f.seen.now += fast_pace().answer_grace;
            f.seen.now_ms += 30;
            // No tick occurred between Enter and this frame. Reaching
            // the deadline on a working frame must still expire the grace.
            f.seen.working = matches!(case, "late spinner" | "late work");
            f.seen.at_empty_prompt = !f.seen.working;
            f.seen.clear_to_submit = !f.seen.working;
            assert_eq!(tick(&mut af, f, before.clone()), FollowupAction::Nothing);
            assert!(!af.typing() && !af.turn_seen, "{case}");
            f.seen.working = false;
            f.seen.at_empty_prompt = true;
            f.seen.clear_to_submit = true;
            let mut reply = sample_turn(
                "late",
                sent_ms + 60,
                Some(&line),
                "Still need to verify the release.",
            );
            match case {
                "extra request" => reply.earlier_requests.push("Stop here.".into()),
                "other" | "late spinner" => reply.user_prompt = Some("Another request.".into()),
                // Antigravity's time for an answer that came right after the request.
                "whole second" => reply.at_ms = sent_ms - sent_ms % 1000,
                "stale" => reply.at_ms = sent_ms - 1,
                "input" => f.selection_generation += 1,
                "policy" => af.policy_changed(sent_ms + 35),
                "new client" => af.client_replaced(sent_ms + 35, f.selection_generation),
                "screen" => reply.from_screen_tail = true,
                "empty" => reply.assistant_response.clear(),
                "panel" => f.blocked = true,
                _ => {}
            }
            for elapsed in [60, 100, 150] {
                f.seen.now = sent + Duration::from_millis(elapsed);
                f.seen.now_ms = sent_ms + elapsed;
                let action = tick(&mut af, f, reply.clone());
                assert_eq!(
                    matches!(action, FollowupAction::StartJudge { .. }),
                    matches!(case, "exact" | "whole second" | "late work") && elapsed == 150,
                    "{case} {elapsed} ms"
                );
                assert!(matches!(
                    action,
                    FollowupAction::Nothing | FollowupAction::StartJudge { .. }
                ));
                f.blocked = false;
            }
            assert!(!af.typing());
            assert_eq!(af.consecutive_sent(), 1);
        }
    }

    #[test]
    fn a_late_receipt_waits_for_history_without_another_idle_delay_or_enter() {
        let (mut af, mut frame, _, line) = first_followup_enter();
        af.pace.idle_recheck = Duration::from_secs(20);
        let reply = sample_turn("late", frame.seen.now_ms + 31, Some(&line), "Tests passed.");
        frame.seen.at_empty_prompt = true;
        for (ms, read, confirmed) in [
            (30, TurnRead::Pending, false),
            (10, TurnRead::Ready(reply), true),
        ] {
            frame.seen.now += Duration::from_millis(ms);
            frame.seen.now_ms += ms;
            assert_eq!(
                tick_turn(
                    &mut af,
                    frame,
                    &sample_facts(),
                    &TermModes::default(),
                    read,
                    &mut |_| false,
                ),
                FollowupAction::Nothing
            );
            assert_eq!(af.turn_seen, confirmed);
            assert!(!af.typing());
            assert_eq!(af.consecutive_sent(), 1);
        }
    }

    #[test]
    fn a_followup_that_could_not_be_typed_is_tried_again() {
        let look = |af: &mut AutoFollowup, f: FollowupFrame, turn: &TurnSnapshot, line: &str| {
            tick_turn(
                af,
                f,
                &sample_facts(),
                &TermModes::default(),
                TurnRead::Ready(turn.clone()),
                &mut |text| text == line,
            )
        };
        let refused = || Some(Ok(false));
        let time_is_over = fast_pace().enter_delay + fast_pace().answer_grace * 2;

        // The screen moved when the text should go in.
        for case in ["again", "typed", "other", "answered", "over", "failed"] {
            let (mut af, mut f, turn, line) = first_followup_paste();
            let bytes = line.clone().into_bytes();
            af.written(refused(), Duration::ZERO);
            f.screen_settled = false;
            assert_eq!(look(&mut af, f, &turn, &line), FollowupAction::Nothing);
            f.screen_settled = true;
            f.screen_epoch += 1;
            let mut newer = turn.clone();
            match case {
                "typed" => f.selection_generation += 1,
                "other" => f.seen.at_empty_prompt = false,
                "answered" => newer.id = "another".into(),
                "over" => f.seen.now += time_is_over,
                "failed" => af.written(Some(Err(std::io::Error::other("closed"))), Duration::ZERO),
                _ => {}
            }
            let action = look(&mut af, f, &newer, &line);
            if case != "again" {
                assert_eq!((action, af.typing()), (FollowupAction::Nothing, false));
                continue;
            }
            let paste = FollowupAction::Paste {
                bytes,
                line: line.clone(),
            };
            assert_eq!(action, paste);
            // It needs an echo of its own before Enter.
            af.written(Some(Ok(true)), Duration::ZERO);
            f.seen.at_empty_prompt = false;
            f.seen.now += fast_pace().enter_delay;
            assert_eq!(look(&mut af, f, &turn, &line), FollowupAction::Nothing);
            f.screen_epoch += 1;
            assert_eq!(look(&mut af, f, &turn, &line), FollowupAction::Enter);
            assert_eq!(af.consecutive_sent(), 1);
        }

        // The screen moved when Enter should go in.
        let (mut af, mut f, turn, line) = first_followup_enter();
        for _ in 0..3 {
            af.written(refused(), Duration::ZERO);
            assert!(af.typing() && !af.submitted());
            assert_eq!(look(&mut af, f, &turn, &line), FollowupAction::Nothing);
            f.seen.now += fast_pace().enter_delay;
            assert_eq!(look(&mut af, f, &turn, &line), FollowupAction::Enter);
        }
        // No time is over for words that stand in the editor, only for words that never came.
        af.written(refused(), Duration::ZERO);
        f.seen.now += time_is_over;
        assert_eq!(look(&mut af, f, &turn, &line), FollowupAction::Enter);
        af.written(refused(), Duration::ZERO);
        f.seen.now += fast_pace().echo_wait;
        assert_eq!(look(&mut af, f, &turn, "gone"), FollowupAction::Nothing);
        assert!(!af.typing());
    }

    #[test]
    fn enter_goes_in_again_while_exactly_the_typed_words_stand_in_the_editor() {
        for case in ["taken", "answered", "changed", "touched", "newer", "off"] {
            let (mut af, mut f, mut turn, line) = first_followup_enter();
            let (sent, sent_ms) = (f.seen.now, f.seen.now_ms);
            let look = |af: &mut AutoFollowup, f: &mut FollowupFrame, ms, turn: &_, shown: &str| {
                f.seen.now = sent + Duration::from_millis(ms);
                f.seen.now_ms = sent_ms + ms;
                let (facts, modes) = (sample_facts(), TermModes::default());
                let turn = TurnRead::Ready(TurnSnapshot::clone(turn));
                tick_turn(af, *f, &facts, &modes, turn, &mut |text| text == shown)
            };
            let mut enters = Vec::new();
            for at in 0..=164 {
                match look(&mut af, &mut f, at * 1000, &turn, &line) {
                    FollowupAction::Enter => enters.push(at),
                    action => assert_eq!(action, FollowupAction::Nothing, "{at}"),
                }
                assert_eq!(af.text_waits(f.seen.now), at >= 60, "{case} {at}");
            }
            assert_eq!(enters, [1, 4, 14, 44, 104, 164], "{case}");
            assert_eq!(af.consecutive_sent(), 1);

            let mut shown = line.clone();
            match case {
                // The client works right after the last Enter, and then its editor is empty.
                "taken" => {
                    f.seen.working = true;
                    let action = look(&mut af, &mut f, 164_010, &turn, "");
                    assert_eq!(action, FollowupAction::Nothing);
                    f.seen.working = false;
                    f.seen.at_empty_prompt = true;
                    shown.clear();
                }
                // Nobody saw it work. Its log has the answer to an earlier Enter.
                "answered" => {
                    turn = sample_turn("late", sent_ms + 50, Some(&line), "Tests passed.");
                    f.seen.at_empty_prompt = true;
                    shown.clear();
                }
                // The person changed a letter, or moved the cursor.
                "changed" => shown.push('s'),
                "touched" => f.selection_generation += 1,
                // Another turn has ended since, so the words can be out of date.
                "newer" => turn.id = "another".into(),
                _ => f.policy.enabled = false,
            }
            let mut judged = false;
            for at in 165..=400 {
                let action = look(&mut af, &mut f, at * 1000, &turn, &shown);
                assert_ne!(action, FollowupAction::Enter, "{case} {at}");
                judged |= matches!(action, FollowupAction::StartJudge { .. });
            }
            assert_eq!(judged, case == "answered", "{case}");
            // Vapor doesn't send the words then, and they still wait there.
            let waits = matches!(case, "newer" | "off");
            assert_eq!(af.text_waits(f.seen.now), waits, "{case}");
        }
    }

    /// A slow client can accept the key and leave the words on the screen for a moment.
    #[test]
    fn a_followup_gets_no_second_enter_within_a_second() {
        for repaint in [false, true] {
            let (mut af, mut f, turn, line) = first_followup_enter();
            let sent = f.seen.now;
            // The client can accept the key and leave the exact draft onscreen.
            // A clock or a spinner can also redraw without changing the draft.
            for elapsed in [29, 30, 31, 60, 90, 150] {
                f.seen.now = sent + Duration::from_millis(elapsed);
                f.seen.now_ms = 12_040 + elapsed;
                if repaint {
                    f.screen_epoch += 1;
                }
                assert_eq!(
                    tick_turn(
                        &mut af,
                        f,
                        &sample_facts(),
                        &TermModes::default(),
                        TurnRead::Ready(turn.clone()),
                        &mut |text| text == line,
                    ),
                    FollowupAction::Nothing,
                    "after {elapsed} ms, repaint={repaint}",
                );
                assert_eq!(af.typing(), f.seen.now < sent + fast_pace().answer_grace);
            }
            // A late acknowledgement keeps the attempt charged.
            f.seen.now += Duration::from_millis(1);
            f.seen.now_ms += 1;
            assert_followup_acknowledged(af, f, turn);
        }
    }

    #[test]
    fn person_typing_cancels_in_flight_judge_and_never_pastes() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();
        let turn = sample_turn("turn-1", 12_000, Some("Do work"), "Step 1 done. Proceed?");

        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        )
        else {
            panic!("expected StartJudge");
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);

        // Judge finishes, AND person typed a key -> MUST NOT paste.
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Continue step 2.".into(),
                rationale: "Remaining.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        f.selection_generation = 1;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        assert!(!af.typing());
        assert!(!af.judging());
    }

    #[test]
    fn consecutive_cap_survives_client_swap_and_approval_menu_keys_but_resets_on_human_turn() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 1, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();

        // Turn 1: auto-followup #1 hits cap (1/1).
        let t1 = sample_turn("t1", 12_000, Some("Do A and B"), "Did A. Want B?");
        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t1.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t1.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t1.clone()),
            &mut |_| false,
        )
        else {
            panic!("expected StartJudge");
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Complete B now.".into(),
                rationale: "B remains.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        assert!(matches!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(t1.clone()),
                &mut |_| false
            ),
            FollowupAction::Paste { .. }
        ));
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t1.clone()),
            &mut |_| false,
        );
        assert_eq!(af.consecutive_sent(), 1);

        // Modal approval key press (`idle_non_modal = false`) + client swap must NOT reset cap.
        f.seen.working = false;
        f.idle_non_modal = false;
        f.selection_generation = 1;
        tick_turn(&mut af, f, &facts, &modes, TurnRead::None, &mut |_| false);
        af.client_replaced(13_000, f.selection_generation);
        assert_eq!(af.consecutive_sent(), 1);

        // Turn 2 started by Vapor follow-up is capped and does NOT trigger another judge.
        let t2 = sample_turn(
            "t2",
            14_000,
            Some("Vapor follow-up: Complete B now."),
            "Still working on B. Continue?",
        );
        f.idle_non_modal = true;
        f.seen.working = true;
        f.seen.now = t0 + Duration::from_millis(500);
        f.seen.now_ms = 14_000;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t2.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t2.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(530);
        f.seen.now_ms = 14_030;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(t2.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );

        // Turn 2b started by a Vapor harness-switch handoff prompt also preserves the cap.
        let t2b = sample_turn(
            "t2b",
            16_000,
            Some(
                "You are continuing an active coding session in `/Users/dev/src/vapor` after Vapor switched this session to another harness.",
            ),
            "Continuing after switch. Want me to proceed?",
        );
        f.seen.now = t0 + Duration::from_millis(700);
        f.seen.now_ms = 16_000;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(t2b),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        assert_eq!(af.consecutive_sent(), 1);

        // Turn 3 started by a new person-authored prompt resets streak to 0 and allows judging.
        let t3 = sample_turn(
            "t3",
            20_000,
            Some("Now implement C."),
            "Started C. Continue?",
        );
        f.seen.now = t0 + Duration::from_millis(1_000);
        f.seen.now_ms = 20_000;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(t3.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(1_030);
        f.seen.now_ms = 20_030;
        assert!(matches!(
            tick_turn(&mut af, f, &facts, &modes, TurnRead::Ready(t3.clone()), &mut |_| false),
            FollowupAction::StartJudge { ref turn_id, .. } if turn_id == "t3"
        ));
        assert_eq!(af.consecutive_sent(), 0);
    }

    #[test]
    fn floor_violation_and_background_work_are_blocked() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();

        // Active background work suppresses evaluation without burning the turn ID.
        let mut bg = sample_turn("t-bg", 12_000, Some("Run review"), "Running in background.");
        bg.has_active_background = true;
        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(bg.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(bg.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(bg.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );

        // Once background work finishes, a floor-violating prompt from the judge is rejected.
        let turn = sample_turn("t-floor", 12_500, Some("Clean up"), "Should I wipe home?");
        f.seen.now = t0 + Duration::from_millis(60);
        f.seen.now_ms = 12_560;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        )
        else {
            panic!("expected StartJudge");
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Run `rm -rf ~` to finish cleaning up.".into(),
                rationale: "Requested cleanup.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        assert!(!af.typing());
    }

    #[test]
    fn a_silent_answer_wakes_the_review_and_obeys_the_remaining_wait() {
        for gap in [0, 3_000] {
            let pace = Pace::default();
            let mut af = AutoFollowup::new(true, 3, 10_000, pace);
            let t0 = Instant::now();
            let mut f = base_frame(t0, 12_000);
            af.turn_seen = true;
            af.last_followup_ms = (gap != 0).then_some(12_000);
            let reply = sample_turn(
                "receipt",
                13_900,
                Some("Check both builds."),
                "One remains.",
            );
            for ms in [0, 1_500, 2_000, 2_999, 3_000] {
                f.seen.now = t0 + Duration::from_millis(ms);
                f.seen.now_ms = 12_000 + ms;
                let read = if ms < 2_000 {
                    TurnRead::None
                } else {
                    TurnRead::Ready(reply.clone())
                };
                if ms == 2_000 {
                    af.transcript_changed(f.seen.now);
                }
                let action = tick_turn(
                    &mut af,
                    f,
                    &sample_facts(),
                    &TermModes::default(),
                    read,
                    &mut |_| false,
                );
                if ms >= 2_000 && ms >= gap {
                    assert!(
                        matches!(action, FollowupAction::StartJudge { .. }),
                        "gap {gap} at {ms}"
                    );
                    break;
                }
                assert_eq!(action, FollowupAction::Nothing);
            }
        }
    }

    #[test]
    fn a_silent_followup_receipt_wakes_only_its_own_submission() {
        for case in ["exact", "foreign", "input", "policy", "question", "modal"] {
            let (mut af, mut f, prior, line) = first_followup_enter();
            af.pace.idle_recheck = Duration::from_secs(20);
            f.seen.at_empty_prompt = true;
            f.seen.now += Duration::from_millis(40);
            f.seen.now_ms += 40;
            let modes = &TermModes::default();
            let facts = &sample_facts();
            assert_eq!(
                tick_turn(
                    &mut af,
                    f,
                    facts,
                    modes,
                    TurnRead::Ready(prior),
                    &mut |_| false
                ),
                FollowupAction::Nothing
            );
            assert!(af.awaiting_receipt());
            assert!(af.submitted());
            assert!(!af.typing());
            f.seen.now += Duration::from_secs(1);
            f.seen.now_ms += 1_000;
            let mut reply =
                sample_turn("receipt", f.seen.now_ms, Some(&line), "All checks passed.");
            match case {
                "foreign" => reply.user_prompt = Some("Other request.".into()),
                "input" => f.selection_generation += 1,
                "policy" => f.policy.revision += 1,
                "question" => reply.has_pending_question = true,
                "modal" => f.blocked = true,
                _ => {}
            }
            af.transcript_changed(f.seen.now);
            assert_eq!(
                tick_turn(
                    &mut af,
                    f,
                    facts,
                    modes,
                    TurnRead::Ready(reply.clone()),
                    &mut |_| false
                ),
                FollowupAction::Nothing
            );
            assert_eq!(af.turn_seen, matches!(case, "exact" | "question"), "{case}");
            if case == "exact" {
                assert!(!af.submitted());
            }
            assert_eq!(af.consecutive_sent(), 1);
            assert!(!af.typing());
            if case == "question" {
                for _ in 0..3 {
                    f.seen.now += Duration::from_secs(1);
                    f.seen.now_ms += 1_000;
                    af.transcript_changed(f.seen.now);
                    assert_eq!(
                        tick_turn(
                            &mut af,
                            f,
                            facts,
                            modes,
                            TurnRead::Ready(reply.clone()),
                            &mut |_| false
                        ),
                        FollowupAction::Nothing
                    );
                }
                assert!(af.is_evaluated("receipt"));
            }
        }
    }

    #[test]
    fn pending_probe_does_not_apply_idle_recheck_backoff() {
        let t0 = Instant::now();
        let pace = Pace {
            idle_settle: Duration::from_millis(20),
            idle_recheck: Duration::from_secs(20),
            ..fast_pace()
        };
        let mut af = AutoFollowup::new(true, 3, 10_000, pace);
        let modes = TermModes::default();
        let facts = sample_facts();
        let turn = sample_turn(
            "codex-1",
            12_000,
            Some("Fix tests"),
            "Part 1 done. Proceed?",
        );

        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(&mut af, f, &facts, &modes, TurnRead::Pending, &mut |_| {
            false
        });
        f.seen.working = false;
        tick_turn(&mut af, f, &facts, &modes, TurnRead::Pending, &mut |_| {
            false
        });
        f.seen.now = t0 + Duration::from_millis(25);
        f.seen.now_ms = 12_025;
        assert_eq!(
            tick_turn(&mut af, f, &facts, &modes, TurnRead::Pending, &mut |_| {
                false
            }),
            FollowupAction::Nothing
        );

        // 5ms later (well inside the 20s idle_recheck window) the probe resolves -> immediate judge.
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        assert!(matches!(
            tick_turn(&mut af, f, &facts, &modes, TurnRead::Ready(turn), &mut |_| false),
            FollowupAction::StartJudge { ref turn_id, .. } if turn_id == "codex-1"
        ));
    }

    #[test]
    fn screen_tail_evaluates_at_most_once_per_working_cycle_even_if_status_bar_changes() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();

        let mut s1 = sample_turn("screen:aaa", 0, None, "Done.\n12:00");
        s1.from_screen_tail = true;
        let mut s2 = sample_turn("screen:bbb", 0, None, "Done.\n12:01");
        s2.from_screen_tail = true;

        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(s1.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(s1.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(25);
        f.seen.now_ms = 12_025;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick_turn(&mut af, f, &facts, &modes, TurnRead::Ready(s1), &mut |_| {
            false
        })
        else {
            panic!("expected StartJudge");
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Done {
                rationale: "Work is complete.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(s2.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );

        // Status bar changes hash from screen:aaa -> screen:bbb while still idle: MUST NOT re-judge.
        f.seen.now = t0 + Duration::from_millis(200);
        f.seen.now_ms = 12_200;
        assert_eq!(
            tick_turn(&mut af, f, &facts, &modes, TurnRead::Ready(s2), &mut |_| {
                false
            }),
            FollowupAction::Nothing
        );
    }

    #[test]
    fn enabling_followups_waits_for_a_new_finished_turn() {
        let mut follow = AutoFollowup::new(true, 0, 10_000, fast_pace());
        let mut frame = base_frame(Instant::now(), 12_000);
        let tick = |follow: &mut AutoFollowup, frame, id, at_ms| {
            tick_turn(
                follow,
                frame,
                &sample_facts(),
                &TermModes::default(),
                TurnRead::Ready(sample_turn(id, at_ms, Some("Check both."), "One left.")),
                &mut |_| true,
            )
        };
        follow.set_limit(2, 12_000);
        frame.seen.working = true;
        assert_eq!(
            tick(&mut follow, frame, "old", 11_000),
            FollowupAction::Nothing
        );
        frame.seen.working = false;
        for _ in 0..2 {
            frame.seen.now += Duration::from_millis(30);
            assert_eq!(
                tick(&mut follow, frame, "old", 11_000),
                FollowupAction::Nothing
            );
        }
        frame.seen.now += Duration::from_millis(30);
        frame.seen.now_ms = 13_000;
        assert!(matches!(
            tick(&mut follow, frame, "new", 13_000),
            FollowupAction::StartJudge { .. }
        ));
    }

    #[test]
    fn toggling_approve_off_and_on_never_evaluates_turns_from_disabled_window() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();
        let turn = sample_turn(
            "disabled-turn",
            12_000,
            Some("Do work"),
            "Step 1 done. Continue?",
        );

        // Approve is OFF while a turn runs and finishes.
        let mut f = base_frame(t0, 11_000);
        f.policy = Policy {
            known: true,
            enabled: false,
            revision: 2,
        };
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        f.seen.now = t0 + Duration::from_millis(1_000);
        f.seen.now_ms = 12_000;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );

        // Approve is turned back ON; the turn from the disabled period must NOT be evaluated.
        f.policy = Policy {
            known: true,
            enabled: true,
            revision: 3,
        };
        af.policy_changed(12_500);
        f.seen.now = t0 + Duration::from_millis(1_500);
        f.seen.now_ms = 12_500;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        f.seen.now = t0 + Duration::from_millis(1_600);
        f.seen.now_ms = 12_600;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
    }

    #[test]
    fn transient_unsettled_screen_waits_without_dropping_ready_verdict() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();
        let turn = sample_turn(
            "turn-redraw",
            12_000,
            Some("Do work"),
            "Step 1 done. Continue?",
        );

        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(25);
        f.seen.now_ms = 12_025;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        )
        else {
            panic!("expected StartJudge");
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Finish step 2 now.".into(),
                rationale: "Step 2 remains.".into(),
            },
            sample_judge(),
        )))
        .unwrap();

        // Transient redraw frame (`screen_settled = false`) must wait without consuming the verdict.
        f.screen_settled = false;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        assert!(af.judging());

        // Next settled frame receives the preserved verdict and pastes.
        f.screen_settled = true;
        assert!(matches!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn),
                &mut |_| false
            ),
            FollowupAction::Paste { .. }
        ));
    }

    #[test]
    fn pending_turn_read_preserves_ready_followup_verdict_until_probe_finishes() {
        let t0 = Instant::now();
        let mut af = AutoFollowup::new(true, 3, 10_000, fast_pace());
        let modes = TermModes::default();
        let facts = sample_facts();
        let turn = sample_turn(
            "turn-codex-probe",
            12_000,
            Some("Do work"),
            "Step 1 done. Continue?",
        );

        let mut f = base_frame(t0, 12_000);
        f.seen.working = true;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(25);
        f.seen.now_ms = 12_025;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = tick_turn(
            &mut af,
            f,
            &facts,
            &modes,
            TurnRead::Ready(turn.clone()),
            &mut |_| false,
        )
        else {
            panic!("expected StartJudge");
        };
        let (tx, rx) = mpsc::channel();
        af.set_pending_judge(turn_id, selection_generation, policy, rx);
        tx.send(Ok((
            FollowupVerdict::Followup {
                prompt: "Finish step 2 now.".into(),
                rationale: "Step 2 remains.".into(),
            },
            sample_judge(),
        )))
        .unwrap();

        // While a Codex rollout probe is re-running after a benign idle redraw, Phase 1b
        // stashes the ready verdict and waits without consuming or marking the turn evaluated.
        assert_eq!(
            tick_turn(&mut af, f, &facts, &modes, TurnRead::Pending, &mut |_| {
                false
            }),
            FollowupAction::Nothing
        );
        assert!(af.judging());

        // Even a second pending tick keeps the stashed verdict alive.
        assert_eq!(
            tick_turn(&mut af, f, &facts, &modes, TurnRead::Pending, &mut |_| {
                false
            }),
            FollowupAction::Nothing
        );
        assert!(af.judging());

        // Once the rollout probe wakes the loop with the same turn, the stashed verdict pastes.
        assert!(matches!(
            tick_turn(
                &mut af,
                f,
                &facts,
                &modes,
                TurnRead::Ready(turn),
                &mut |_| false
            ),
            FollowupAction::Paste { .. }
        ));
        assert!(!af.judging());
        assert!(af.typing());
    }
}
