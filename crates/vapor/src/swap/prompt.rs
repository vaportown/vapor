// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Deliver a single handoff while the replacement redraws its editor.

use super::{
    Allowed, AntigravityState, CodexState, LivePty, POLL_INTERVAL, PROMPT_DRAWN_STEPS, Pace,
    ProgramStatus, PromptDelivery, ProviderKind, PtyEvent, ScreenClassification, SessionActivity,
    at_work, classify, is_admitted_state, osc_status_for_screen, shows_draft, to_vt_provider,
    typed_input,
};
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Wait this many quiet steps before typing the handoff.
const PROMPT_SETTLE_STEPS: u32 = 3;
/// Wait this many steps for a client that does not echo the paste.
const PROMPT_NO_ECHO_STEPS: u32 = 7;
/// Wait this many steps for the editor to clear after Enter.
const PROMPT_SENT_STEPS: u32 = 14;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptWait {
    Ready,
    Incomplete,
    Changed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Active,
    PrivateDraft,
}

/// Native resumes already have the conversation. A new conversation
/// needs the file we saved before launching the replacement, even when
/// its terminal can't accept a private paste.
pub(super) enum HandoffCheck {
    Unneeded,
    Resume(Option<String>),
    Saved(vapor_providers::stage::TranscriptRevision),
    Failed,
}

impl HandoffCheck {
    pub(super) fn new(
        dir: &std::path::Path,
        bundle: &super::HandoffBundle,
        resume: Option<vapor_providers::stage::HandoffAction>,
    ) -> Self {
        use vapor_providers::stage::{TranscriptRevision, handoff_json_path};
        if let Some(action) = resume {
            return Self::Resume(super::recap::go_on(bundle, action));
        }
        if bundle.continuation_prompt.is_empty() {
            return Self::Unneeded;
        }
        TranscriptRevision::read(&handoff_json_path(dir, &bundle.handoff_id))
            .map(Self::Saved)
            .unwrap_or(Self::Failed)
    }

    pub(super) fn draft<'a>(
        &'a self,
        bundle: &'a super::HandoffBundle,
    ) -> Option<(&'a str, Option<&'a str>)> {
        if bundle.continuation_prompt.is_empty() {
            return None;
        }
        match self {
            Self::Saved(_) => Some((&bundle.continuation_prompt, Some(&bundle.handoff_id))),
            Self::Resume(text) => text.as_deref().map(|line| (line, None)),
            Self::Unneeded | Self::Failed => None,
        }
    }

    pub(super) fn recheck(&mut self) -> bool {
        if let Self::Saved(file) = self
            && !file.unchanged()
        {
            *self = Self::Failed;
        }
        !matches!(self, Self::Failed)
    }
}

impl LivePty {
    /// The original client still owns input. Only a bracketed, single-line
    /// draft can go into a private editor. No Enter goes there.
    pub(super) fn prepare_handoff(
        &mut self,
        line: &str,
        pace: &Pace,
        person_typed: impl Fn() -> bool,
    ) -> Result<bool, String> {
        let step = pace.enter_delay.max(Duration::from_millis(1));
        let draft = self.write_prompt(
            line,
            &mut std::io::sink(),
            (step, step * PROMPT_DRAWN_STEPS),
            true,
            person_typed,
            Destination::PrivateDraft,
        )?;
        Ok(draft == PromptDelivery::Drafted)
    }

    /// Types `line` into the client and sends it.
    ///
    /// The text goes in first, as the client expects typed-in text (one bracketed paste when
    /// it asked for those), and Enter only once the client has drawn it. Text and Enter in
    /// one burst read as a paste to Claude Code, which keeps the Enter as part of the text:
    /// the prompt then sits in the editor, unsent. The keeper handles late echoes after this first Enter.
    ///
    /// Everything the client draws meanwhile goes to `host_out`.
    ///
    /// The typing rules are applied before anything else happens: a prompt they refuse is
    /// answered [`PromptDelivery::Refused`] with nothing written to the client.
    pub(super) fn deliver_prompt<W: Write>(
        &mut self,
        line: &str,
        host_out: &mut W,
        pace: &Pace,
        answer_query: bool,
        person_typed: impl Fn() -> bool,
    ) -> Result<PromptDelivery, String> {
        let step = pace.enter_delay.max(Duration::from_millis(1));
        let delivery = self.deliver_prompt_with_timing(
            line,
            host_out,
            step,
            step * PROMPT_DRAWN_STEPS,
            answer_query,
            person_typed,
        )?;
        if matches!(delivery, PromptDelivery::Paused { .. }) {
            self.blocked_handoff = delivery.blocked(&self.account.label, false);
        }
        Ok(delivery)
    }

    pub(super) fn deliver_prompt_with_timing<W: Write>(
        &mut self,
        line: &str,
        host_out: &mut W,
        step: Duration,
        echo_wait: Duration,
        answer_query: bool,
        person_typed: impl Fn() -> bool,
    ) -> Result<PromptDelivery, String> {
        self.write_prompt(
            line,
            host_out,
            (step, echo_wait),
            answer_query,
            person_typed,
            Destination::Active,
        )
    }

    fn write_prompt<W: Write>(
        &mut self,
        line: &str,
        host_out: &mut W,
        (step, echo_wait): (Duration, Duration),
        answer_query: bool,
        person_typed: impl Fn() -> bool,
        destination: Destination,
    ) -> Result<PromptDelivery, String> {
        let collapsed = match typed_input::typed_line(line, self.modes.bracketed_paste) {
            Ok(checked) => checked,
            Err(refused) => return Ok(PromptDelivery::Refused(refused)),
        };
        let provider = to_vt_provider(self.provider);
        // A client can open a dialog just after its first empty prompt. Let it settle, so
        // the text goes to the editor and not to a menu drawn a moment later. Codex can
        // draw the welcome screen in between two complete editor frames. Wait through
        // an unknown frame within the same deadline, without typing into it.
        let settle_from = Instant::now();
        // Only a handoff into Codex can discount the welcome animation.
        // Observe intermediate frames in a single read too. All other edits
        // retain the normal quiet period, including a change of input mode.
        let previous = RefCell::new(None);
        let last_edit = |pty: &Self| {
            if pty.provider != ProviderKind::Codex || !pty.screen.frame_complete() {
                return pty.last_change;
            }
            let mut seen = previous.borrow_mut();
            let frame = pty.handoff_frame();
            if let Some((old, since)) = &*seen
                && *old == frame
            {
                return pty.last_change.min(*since);
            }
            *seen = Some((frame, Instant::now()));
            pty.last_change
        };
        // Codex can draw its yearly recap after admission. Accept only the
        // full card over the expected editor. Escape waits for the reader
        // to catch up and never substitutes for the next editor check.
        let progress = self.turn_progress();
        let recap = |pty: &Self, draft| {
            destination == Destination::PrivateDraft
                && pty.turn_progress() == progress
                && pty.handoff_recap(draft)
        };
        let attempted = Cell::new(false);
        let dismiss = |pty: &Self, draft| {
            if !recap(pty, draft) {
                return false;
            }
            if pty.output_current() && !attempted.replace(true) {
                // Retry only a key deferred for unread output. Even a
                // failed write might have reached the client.
                let _ =
                    pty.send_keys_or_defer(b"\x1b", || !person_typed(), || attempted.set(false));
            }
            true
        };
        let ready = |pty: &LivePty| {
            if pty.delivery_refusal(false, false).is_some() {
                return person_typed() || !dismiss(pty, None);
            }
            if !pty.screen.frame_complete()
                || !pty.screen.drawn_since_resize()
                || !pty.output_current()
            {
                return false;
            }
            let state = pty.editor_state();
            let edit = last_edit(pty);
            let now = Instant::now();
            now.duration_since(settle_from) >= step * PROMPT_SETTLE_STEPS
                && now.duration_since(edit) >= step * PROMPT_SETTLE_STEPS
                && (is_admitted_state(state) || person_typed())
        };
        let draw_window = step * PROMPT_DRAWN_STEPS;
        let before_key = |pty: &Self, typed| {
            last_edit(pty);
            pty.turn_progress() == progress && pty.delivery_refusal(typed, false).is_none()
        };
        let before_paste = |pty: &Self| before_key(pty, false) || recap(pty, None);
        let mut settled =
            self.pump_while(host_out, answer_query, draw_window, ready, before_paste)?;
        if settled == PromptWait::Incomplete && !self.eof_seen && !person_typed() {
            // The first welcome redraw can outlast the ordinary draw window.
            // No bytes have been written. Allow one longer wait, yielding
            // immediately to input. There is never a second paste.
            settled = self.pump_while(
                host_out,
                answer_query,
                draw_window * 2,
                |pty| person_typed() || ready(pty),
                before_paste,
            )?;
        }
        if person_typed() {
            return Ok(PromptDelivery::PersonTook { typed: false });
        }
        let caught_up = self.drain_while(host_out, answer_query, before_paste)?;
        if let Some(refusal) = self.delivery_refusal(false, false) {
            return Ok(refusal);
        }
        if settled != PromptWait::Ready || !caught_up {
            return Ok(PromptDelivery::Withheld { typed: false });
        }
        let typed_at = Instant::now();
        // Title and focus traffic can continue indefinitely on a settled
        // editor. A redraw, changed status or different input mode invalidates
        // the no-echo exception even if the editor appears empty again.
        let status_before = self.report_epoch;
        let paste_before = self.modes.bracketed_paste;
        if !is_admitted_state(self.editor_state()) {
            return Ok(PromptDelivery::EditorChanged { typed: false });
        }
        // A welcome redraw can change bracketed paste after admission.
        if destination == Destination::PrivateDraft && !self.modes.bracketed_paste {
            return Ok(PromptDelivery::Withheld { typed: false });
        }
        let typed = match self.modes.typed_text(&collapsed) {
            Ok(bytes) => bytes,
            Err(refused) => return Ok(PromptDelivery::Refused(refused)),
        };
        let empty_epoch = self.screen.screen_epoch();
        let unchanged = |pty: &LivePty| {
            pty.screen.screen_epoch() == empty_epoch
                && pty.report_epoch == status_before
                && pty.modes.bracketed_paste == paste_before
        };
        match self.handoff_allowed(host_out, answer_query)? {
            Allowed::Yes => {}
            Allowed::No => return Ok(PromptDelivery::Paused { typed: false }),
            Allowed::Unknown => return Ok(PromptDelivery::Withheld { typed: false }),
        }
        if !self.write_handoff_part(&typed, host_out, answer_query, step * 3, |_| {
            !person_typed()
        })? {
            if person_typed() {
                return Ok(PromptDelivery::PersonTook { typed: false });
            }
            return Ok(PromptDelivery::Withheld { typed: false });
        }

        // Retain the longest matching prefix across reads, including complete
        // redraws inside a single read. A partial match permits waiting only.
        let matched = Cell::new(0);
        let saw_our_draft = Cell::new(false);
        let echo_current = |pty: &Self, require_echo: bool| {
            let Some(draft) =
                vapor_vt::classify::prompt_progress(provider, &pty.screen, &collapsed)
            else {
                if require_echo || matched.get() != 0 || saw_our_draft.get() {
                    return false;
                }
                // The welcome screen can split a placeholder or footer across
                // reads. In a private editor that only permits waiting. A later
                // matching draft is still required to hand over the session.
                return !shows_draft(provider, &pty.screen)
                    || (destination == Destination::PrivateDraft
                        && pty.provider == ProviderKind::Codex
                        && vapor_vt::codex_editor_at_width(
                            &pty.screen.visible_lines(),
                            Some(pty.screen.cols()),
                        ) == Some(vapor_vt::CodexEditor::Drawing));
            };
            if draft.visible < matched.get() {
                return false;
            }
            matched.set(draft.visible);
            // Once even a plain editor starts echoing, a clipped first
            // line cannot stand in for the part it hasn't drawn yet.
            let confirmed = draft.echo == Some(vapor_vt::PromptEcho::Complete);
            if confirmed {
                saw_our_draft.set(true);
            }
            confirmed || (!require_echo && !saw_our_draft.get())
        };
        let drawing = |pty: &Self| {
            if !before_key(pty, true) {
                if !recap(pty, Some(&collapsed)) {
                    return false;
                }
                saw_our_draft.set(true);
                return true;
            }
            !pty.screen.frame_complete()
                || echo_current(pty, false)
                // A partial echo can repaint through a bare prompt mark
                // without the footer. A recognized empty editor, changed
                // draft or loss of a confirmed echo ends the wait.
                || (!saw_our_draft.get()
                    && !shows_draft(provider, &pty.screen)
                    && matches!(
                        classify(provider, &pty.screen),
                        ScreenClassification::Codex(CodexState::Unknown)
                            | ScreenClassification::Antigravity(AntigravityState::Unknown)
                    ))
        };
        // Wait for the text to be drawn: some output since typing, then a quiet moment.
        let ready_to_enter = |pty: &Self| {
            if person_typed() || !drawing(pty) {
                return true;
            }
            if saw_our_draft.get() && dismiss(pty, Some(&collapsed)) {
                return false;
            }
            let edit = last_edit(pty);
            let now = Instant::now();
            let quiet = now.duration_since(edit) >= step;
            if !quiet
                || !pty.output_current()
                || !pty.screen.frame_complete()
                || !pty.screen.drawn_since_resize()
                || now.duration_since(typed_at) < step
            {
                return false;
            }
            if unchanged(pty) {
                return destination == Destination::Active
                    && now.duration_since(typed_at) >= step * PROMPT_NO_ECHO_STEPS;
            }
            // Clients can redraw their welcome banner after taking
            // the paste. Wait for the draft within the same deadline,
            // without pasting twice or submitting a blank editor.
            echo_current(pty, true)
        };
        let mut drawn =
            self.pump_while(host_out, answer_query, echo_wait, ready_to_enter, drawing)?;
        // The reader may have queued the echo while this thread was paused.
        // Only a recognized echo gets time to settle. A conflicting frame
        // still vetoes Enter even if a later frame restores the draft.
        if drawn == PromptWait::Incomplete
            && !person_typed()
            && self.drain_while(host_out, answer_query, drawing)?
            && self.output_current()
            && echo_current(self, true)
        {
            drawn = self.pump_while(host_out, answer_query, step, ready_to_enter, drawing)?;
        }

        if person_typed() {
            return Ok(PromptDelivery::PersonTook { typed: true });
        }
        let caught_up = self.drain_while(host_out, answer_query, drawing)?;
        if let Some(refusal) = self.delivery_refusal(true, false) {
            return Ok(refusal);
        }
        let status_at_enter = self.report_epoch;
        if drawn != PromptWait::Ready
            || !caught_up
            || !self.screen.frame_complete()
            || !self.screen.drawn_since_resize()
        {
            return Ok(PromptDelivery::Withheld { typed: true });
        }
        if destination == Destination::PrivateDraft {
            return Ok(if self.shows_complete_prompt(&collapsed) {
                PromptDelivery::Drafted
            } else {
                PromptDelivery::Withheld { typed: true }
            });
        }
        // A client can defer echoing until its first read. Only its original,
        // unchanged empty editor can take that first Enter without showing the draft.
        let unchanged_editor = unchanged(self) && is_admitted_state(self.editor_state());
        if !unchanged_editor && !self.shows_complete_prompt(&collapsed) {
            return Ok(PromptDelivery::EditorChanged { typed: true });
        }
        match self.handoff_allowed(host_out, answer_query)? {
            Allowed::Yes => {}
            Allowed::No => return Ok(PromptDelivery::Paused { typed: true }),
            Allowed::Unknown => return Ok(PromptDelivery::Withheld { typed: true }),
        }
        if !self.write_handoff_part(b"\r", host_out, answer_query, step * 3, |pty| {
            (!unchanged_editor || unchanged(pty)) && !person_typed()
        })? {
            return Ok(if person_typed() {
                PromptDelivery::PersonTook { typed: true }
            } else {
                PromptDelivery::Withheld { typed: true }
            });
        }
        let before_enter = self.screen.screen_epoch();
        saw_our_draft.set(self.shows_complete_prompt(&collapsed));
        let working = |pty: &Self, state| {
            pty.turn_activity() == SessionActivity::Working
                || osc_status_for_screen(state) == Some(ProgramStatus::Working)
        };
        let mut accepted = false;
        let response = self.pump_while(
            host_out,
            answer_query,
            step * PROMPT_SENT_STEPS,
            |pty| {
                if (pty.screen.screen_epoch() == before_enter
                    && pty.report_epoch == status_at_enter)
                    || !pty.screen.frame_complete()
                    || !pty.screen.drawn_since_resize()
                {
                    return false;
                }
                if pty.delivery_refusal(true, true).is_some() {
                    return true;
                }
                let state = classify(provider, &pty.screen);
                // The native reporter can acknowledge a submission while the
                // old editor is visible. It had to be idle before that Enter.
                accepted = working(pty, state) || (saw_our_draft.get() && is_admitted_state(state));
                accepted || !echo_current(pty, false)
            },
            |pty| {
                // A delayed draft cannot authorize another Enter if an earlier
                // frame in this read already showed work or a question.
                pty.delivery_refusal(true, true).is_none()
                    && !at_work(classify(provider, &pty.screen))
                    && echo_current(pty, false)
            },
        )?;
        if let Some(refusal) = self.delivery_refusal(true, true) {
            return Ok(refusal);
        }
        // A single read can replace the draft with a working screen. The
        // intervening clear rules out a retry, but the final frame can
        // still acknowledge the Enter already sent.
        if accepted
            || (response == PromptWait::Changed
                && self.screen.frame_complete()
                && self.screen.drawn_since_resize()
                && (self.screen.screen_epoch() != before_enter
                    || self.report_epoch != status_at_enter)
                && working(self, classify(provider, &self.screen)))
        {
            return Ok(PromptDelivery::Sent { enters: 1 });
        }
        Ok(if person_typed() {
            PromptDelivery::PersonTook { typed: true }
        } else {
            PromptDelivery::Unconfirmed
        })
    }

    /// Passes the client's output to `host_out` until `done` holds or `limit` passes.
    pub(super) fn pump<W: Write>(
        &mut self,
        host_out: &mut W,
        answer_query: bool,
        limit: Duration,
        done: impl FnMut(&Self) -> bool,
    ) -> Result<(), String> {
        self.pump_while(host_out, answer_query, limit, done, |_| true)?;
        Ok(())
    }

    /// A veto inside a read is distinct from a timeout. Only a timeout
    /// may extend the settling window before the first paste.
    pub(super) fn pump_while<W: Write>(
        &mut self,
        host_out: &mut W,
        answer_query: bool,
        limit: Duration,
        mut done: impl FnMut(&Self) -> bool,
        accept: impl Fn(&Self) -> bool,
    ) -> Result<PromptWait, String> {
        let deadline = Instant::now() + limit;
        loop {
            if done(self) {
                return Ok(PromptWait::Ready);
            }
            if self.eof_seen {
                return Ok(PromptWait::Incomplete);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(PromptWait::Incomplete);
            }
            match self
                .rx
                .recv_timeout(deadline.saturating_duration_since(now).min(POLL_INTERVAL))
            {
                Ok(PtyEvent::Output(chunk)) => {
                    let mut valid = true;
                    self.absorb_and_show(host_out, &chunk, answer_query, &mut |pty| {
                        valid = valid && Instant::now() < deadline && accept(pty);
                    })?;
                    if !valid {
                        return Ok(PromptWait::Changed);
                    }
                }
                Ok(PtyEvent::Wake) => {}
                Ok(PtyEvent::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.eof_seen = true;
                    return Ok(if done(self) {
                        PromptWait::Ready
                    } else {
                        PromptWait::Incomplete
                    });
                }
                Err(mpsc::RecvTimeoutError::Timeout) => host_out
                    .flush()
                    .map_err(|e| format!("failed to write host output: {e}"))?,
            }
        }
    }
}
