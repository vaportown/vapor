// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Automatic follow-up supervision after a wrapped client finishes a turn.
//!
//! When a session returns to an idle, empty prompt under `--approvals auto` with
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

use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::Instant;

use vapor_core::approval::FloorFacts;
use vapor_core::followup::{
    FollowupContext, FollowupTurn, FollowupVerdict, followup_floor, followup_prompt,
    format_followup_line, is_vapor_automated_prompt,
};
use vapor_proto::{ProviderKind, PublicTurn};
use vapor_providers::judge::FollowupReviewResult;

use crate::autopilot::{Observed, Pace, TermModes};
use crate::session_approval::Policy;

/// How many evaluated turn IDs are remembered so a settled turn is never judged twice.
const MAX_REMEMBERED_TURNS: usize = 256;

/// Maximum Enter presses for one pasted follow-up draft before leaving it in the editor.
const FOLLOWUP_ENTER_ATTEMPTS: u32 = 3;

/// Clock-skew slack between monotonic paste time and Unix `last_typed_ms` checks.
const TYPED_SLACK_MS: u64 = 150;

/// Snapshot of the latest completed turn supplied by the wrapper's conversation reader
/// (or own-PTY redacted screen tail fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnSnapshot {
    pub id: String,
    pub at_ms: u64,
    pub user_prompt: Option<String>,
    pub assistant_response: String,
    pub recent_turns: Vec<PublicTurn>,
    pub from_screen_tail: bool,
    pub has_active_background: bool,
}

/// Terminal and policy observations for one supervision tick.
#[derive(Clone, Copy)]
pub(crate) struct FollowupFrame {
    pub seen: Observed,
    pub policy: Policy,
    /// Person-only input counter (`router.selection().generation`), unaffected by terminal
    /// focus reports (`\x1b[I` / `\x1b[O`).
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
    /// Paste `bytes` (for `line`) into the empty composer. Call [`AutoFollowup::withheld`]
    /// if the PTY write was refused or failed.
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteStep {
    /// Draft was pasted; waiting for echo on a later screen epoch before sending Enter.
    Enter,
    /// Enter was sent; waiting for the client to start working or retrying Enter if echoed.
    Started { until: Instant },
}

struct PendingPaste {
    line: String,
    selection_generation: u64,
    policy: Policy,
    paste_epoch: u64,
    typed_ms: u64,
    enter_due: Instant,
    enter_by: Instant,
    enters: u32,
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
    last_followup_ms: Option<u64>,
    turn_seen: bool,
    last_selection_generation: Option<u64>,
    human_typed_idle: bool,
    idle_since: Option<Instant>,
    next_check: Option<Instant>,
    pending_judge: Option<PendingJudge>,
    pending_paste: Option<PendingPaste>,
}

impl AutoFollowup {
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
            last_followup_ms: None,
            turn_seen: false,
            last_selection_generation: None,
            human_typed_idle: false,
            idle_since: None,
            next_check: None,
            pending_judge: None,
            pending_paste: None,
        }
    }

    /// True while a follow-up draft is pasted in the composer awaiting Enter confirmation.
    /// Other automatic typers (`Continuation`, `Inbox`, `checkpoint_reminder`, `InboxWatch`)
    /// must yield while this returns `true`.
    #[must_use]
    pub(crate) fn typing(&self) -> bool {
        self.pending_paste.is_some()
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
    pub(crate) fn client_replaced(&mut self, client_started_ms: u64) {
        self.client_started_ms = client_started_ms;
        self.turn_seen = false;
        self.human_typed_idle = false;
        self.idle_since = None;
        self.next_check = None;
        self.pending_judge = None;
        self.pending_paste = None;
    }

    /// Vapor Approve policy changed mid-session; cancel any in-flight evaluation or paste.
    pub(crate) fn policy_changed(&mut self) {
        self.idle_since = None;
        self.next_check = None;
        self.pending_judge = None;
        self.pending_paste = None;
    }

    /// Discards the planned Enter when writing paste/Enter bytes was refused or failed.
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
        });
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
        facts: &FloorFacts<'_>,
        modes: &TermModes,
        read_turn: &mut dyn FnMut() -> Option<TurnSnapshot>,
        draft_shown: &mut dyn FnMut(&str) -> bool,
    ) -> FollowupAction {
        let FollowupFrame {
            seen,
            policy,
            selection_generation,
            blocked,
            idle_non_modal,
            screen_settled,
            screen_epoch,
        } = frame;

        if !self.enabled {
            return FollowupAction::Nothing;
        }

        // Observe person-only input changes (terminal focus reports do not bump this).
        let person_intervened = match self.last_selection_generation {
            None => {
                self.last_selection_generation = Some(selection_generation);
                false
            }
            Some(prev) if prev != selection_generation => {
                self.last_selection_generation = Some(selection_generation);
                if idle_non_modal && !seen.working {
                    self.human_typed_idle = true;
                }
                true
            }
            Some(_) => false,
        };

        if person_intervened {
            if let Some(pending) = self.pending_judge.take() {
                self.remember_evaluated(pending.turn_id);
            }
            if self.pending_paste.is_some() {
                self.withheld();
            }
            self.idle_since = None;
            self.next_check = None;
        }

        // Track working transitions and confirm submitted follow-ups.
        if seen.working {
            self.turn_seen = true;
            self.idle_since = None;
            self.next_check = None;
            self.pending_judge = None;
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

        if !policy.enabled {
            self.policy_changed();
            return FollowupAction::Nothing;
        }

        // Phase 2: Complete a pasted follow-up draft with verified Enter (+ bounded retries).
        if let Some(paste) = &mut self.pending_paste {
            let person_typed_since = seen
                .last_typed_ms
                .is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= paste.typed_ms);
            let still_valid = !blocked
                && seen.clear_to_submit
                && policy == paste.policy
                && selection_generation == paste.selection_generation
                && !person_typed_since;

            match paste.step {
                PasteStep::Enter => {
                    if !still_valid || seen.now >= paste.enter_by {
                        self.withheld();
                        return FollowupAction::Nothing;
                    }
                    if seen.now < paste.enter_due
                        || screen_epoch == paste.paste_epoch
                        || !screen_settled
                        || !draft_shown(&paste.line)
                    {
                        return FollowupAction::Nothing;
                    }
                    paste.enters = 1;
                    paste.step = PasteStep::Started {
                        until: seen.now + self.pace.answer_grace,
                    };
                    return FollowupAction::Enter;
                }
                PasteStep::Started { until } => {
                    if !still_valid {
                        self.withheld();
                        return FollowupAction::Nothing;
                    }
                    if seen.now < until {
                        return FollowupAction::Nothing;
                    }
                    if screen_settled
                        && draft_shown(&paste.line)
                        && paste.enters < FOLLOWUP_ENTER_ATTEMPTS
                    {
                        paste.enters += 1;
                        paste.step = PasteStep::Started {
                            until: seen.now + self.pace.answer_grace,
                        };
                        return FollowupAction::Enter;
                    }
                    // Either the composer emptied cleanly or we exhausted Enter retries.
                    self.pending_paste = None;
                    self.idle_since = None;
                    self.next_check = None;
                    return FollowupAction::Nothing;
                }
            }
        }

        // Phase 1b: Poll an in-flight background judge verdict.
        if let Some(pending) = &mut self.pending_judge {
            if blocked
                || !seen.at_empty_prompt
                || !seen.clear_to_submit
                || policy != pending.policy
                || selection_generation != pending.selection_generation
            {
                self.pending_judge = None;
                self.idle_since = None;
                return FollowupAction::Nothing;
            }
            let reply = match pending.rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return FollowupAction::Nothing,
                Err(mpsc::TryRecvError::Disconnected) => None,
                Ok(result) => Some(result),
            };
            let pending = self.pending_judge.take().expect("pending judge present");
            self.remember_evaluated(pending.turn_id.clone());
            self.idle_since = None;
            self.next_check = Some(seen.now + self.pace.idle_recheck);

            let Some(Ok((FollowupVerdict::Followup { prompt, .. }, _judge))) = reply else {
                return FollowupAction::Nothing;
            };
            if !screen_settled || !seen.at_empty_prompt || !seen.clear_to_submit || blocked {
                return FollowupAction::Nothing;
            }
            // Re-read the conversation right before pasting to verify nothing moved on.
            let Some(latest) = read_turn() else {
                return FollowupAction::Nothing;
            };
            if latest.id != pending.turn_id || latest.has_active_background {
                return FollowupAction::Nothing;
            }
            if followup_floor(&prompt, facts).is_some() {
                return FollowupAction::Nothing;
            }
            let Ok(line) = format_followup_line(&prompt) else {
                return FollowupAction::Nothing;
            };
            let Ok(bytes) = modes.typed_text(&line) else {
                return FollowupAction::Nothing;
            };
            self.consecutive = self.consecutive.saturating_add(1);
            self.last_followup_ms = Some(seen.now_ms);
            self.human_typed_idle = false;
            self.pending_paste = Some(PendingPaste {
                line: line.clone(),
                selection_generation,
                policy,
                paste_epoch: screen_epoch,
                typed_ms: seen.now_ms,
                enter_due: seen.now + self.pace.enter_delay,
                enter_by: seen.now + self.pace.enter_delay + self.pace.answer_grace * 2,
                enters: 0,
                step: PasteStep::Enter,
            });
            return FollowupAction::Paste { bytes, line };
        }

        // Phase 1a: Idle empty prompt check before dispatching the judge.
        let recently_typed = seen
            .last_typed_ms
            .is_some_and(|at| seen.now_ms.saturating_sub(at) <= self.person_quiet_ms);
        if !self.turn_seen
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
        if self.next_check.is_some_and(|at| seen.now < at) {
            return FollowupAction::Nothing;
        }
        self.next_check = Some(seen.now + self.pace.idle_recheck);

        let Some(turn) = read_turn() else {
            return FollowupAction::Nothing;
        };
        if turn.has_active_background {
            // Do not permanently mark evaluated; background agents may still be running.
            return FollowupAction::Nothing;
        }
        if self.is_evaluated(&turn.id) {
            return FollowupAction::Nothing;
        }
        // Ignore historical turns from before the current client launched (compare whole
        // seconds so Antigravity's whole-second timestamps in the launch second still qualify).
        if turn.at_ms > 0 && turn.at_ms / 1_000 < self.client_started_ms / 1_000 {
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
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }
        if self
            .last_followup_ms
            .is_some_and(|at| seen.now_ms.saturating_sub(at) < self.min_gap_ms)
        {
            return FollowupAction::Nothing;
        }
        if turn.assistant_response.trim().is_empty() {
            self.remember_evaluated(turn.id);
            return FollowupAction::Nothing;
        }

        let recent: Vec<FollowupTurn<'_>> = turn
            .recent_turns
            .iter()
            .map(|t| FollowupTurn {
                role: t.role.as_str(),
                text: t.text.as_str(),
            })
            .collect();
        let prompt = followup_prompt(&FollowupContext {
            client: provider.as_str(),
            cwd,
            task,
            recent_turns: &recent,
            user_prompt: turn.user_prompt.as_deref(),
            assistant_response: &turn.assistant_response,
            from_screen_tail: turn.from_screen_tail,
            auto_followups_so_far: self.consecutive,
            max_auto_followups: self.max_consecutive,
        });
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
    use super::*;
    use std::time::Duration;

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
        }
    }

    fn base_frame(now: Instant, now_ms: u64) -> FollowupFrame {
        FollowupFrame {
            seen: Observed {
                now,
                now_ms,
                at_empty_prompt: true,
                working: false,
                last_typed_ms: None,
                clear_to_submit: true,
            },
            policy: Policy {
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
            recent_turns: Vec::new(),
            from_screen_tail: false,
            has_active_background: false,
        }
    }

    #[test]
    fn happy_path_judges_pastes_verifies_echo_and_sends_enter_once() {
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
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |_| false,
            ),
            FollowupAction::Nothing
        );

        // Idle settles after 20ms -> starts judge.
        f.seen.working = false;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |_| false,
            ),
            FollowupAction::Nothing
        );
        f.seen.now = t0 + Duration::from_millis(25);
        f.seen.now_ms = 12_025;
        let action = af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(turn.clone()),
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
                prompt: "Write the remaining tests and run cargo test.".into(),
                rationale: "Tests were requested and listed as remaining.".into(),
            },
            sample_judge(),
        )))
        .unwrap();

        let paste = af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(turn.clone()),
            &mut |_| false,
        );
        let FollowupAction::Paste { line, .. } = paste else {
            panic!("expected Paste, got {paste:?}");
        };
        assert_eq!(
            line,
            "Vapor follow-up: Write the remaining tests and run cargo test."
        );
        assert!(af.typing());

        // Same screen epoch cannot send Enter even after enter_delay.
        f.seen.now = t0 + Duration::from_millis(40);
        f.seen.now_ms = 12_040;
        f.seen.at_empty_prompt = false;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |text| text == line,
            ),
            FollowupAction::Nothing
        );

        // Later screen epoch with exact draft shown -> sends Enter.
        f.screen_epoch = 2;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |text| text == line,
            ),
            FollowupAction::Enter
        );

        // Client starts working -> clears typing state and keeps streak = 1.
        f.seen.working = true;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |_| false,
            ),
            FollowupAction::Nothing
        );
        assert!(!af.typing());
        assert_eq!(af.consecutive_sent(), 1);

        // Returning to idle on the same turn-1 NEVER evaluates or pastes it again.
        f.seen.working = false;
        f.seen.at_empty_prompt = true;
        f.seen.now = t0 + Duration::from_millis(200);
        f.seen.now_ms = 12_200;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |_| false,
            ),
            FollowupAction::Nothing
        );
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
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(turn.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(turn.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(turn.clone()),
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
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |_| false,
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
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t1.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t1.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        let FollowupAction::StartJudge {
            turn_id,
            selection_generation,
            policy,
            ..
        } = af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t1.clone()),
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
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(t1.clone()),
                &mut |_| false
            ),
            FollowupAction::Paste { .. }
        ));
        f.seen.working = true;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t1.clone()),
            &mut |_| false,
        );
        assert_eq!(af.consecutive_sent(), 1);

        // Modal approval key press (`idle_non_modal = false`) + client swap must NOT reset cap.
        f.seen.working = false;
        f.idle_non_modal = false;
        f.selection_generation = 1;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || None,
            &mut |_| false,
        );
        af.client_replaced(13_000);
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
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t2.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t2.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(530);
        f.seen.now_ms = 14_030;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(t2.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );

        // Turn 3 started by a new person-authored prompt resets streak to 0 and allows judging.
        let t3 = sample_turn(
            "t3",
            20_000,
            Some("Now implement C."),
            "Started C. Continue?",
        );
        f.seen.now = t0 + Duration::from_millis(1_000);
        f.seen.now_ms = 20_000;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(t3.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(1_030);
        f.seen.now_ms = 20_030;
        assert!(matches!(
            af.tick(f, ProviderKind::Claude, facts.cwd, None, &facts, &modes, &mut || Some(t3.clone()), &mut |_| false),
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
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(bg.clone()),
            &mut |_| false,
        );
        f.seen.working = false;
        af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(bg.clone()),
            &mut |_| false,
        );
        f.seen.now = t0 + Duration::from_millis(30);
        f.seen.now_ms = 12_030;
        assert_eq!(
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(bg.clone()),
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
        } = af.tick(
            f,
            ProviderKind::Claude,
            facts.cwd,
            None,
            &facts,
            &modes,
            &mut || Some(turn.clone()),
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
            af.tick(
                f,
                ProviderKind::Claude,
                facts.cwd,
                None,
                &facts,
                &modes,
                &mut || Some(turn.clone()),
                &mut |_| false
            ),
            FollowupAction::Nothing
        );
        assert!(!af.typing());
    }
}
