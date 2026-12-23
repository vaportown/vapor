// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep one refusal tied to the original conversation across polling,
//! redraws, failed launches and subsequent walks of the harness pool.

use super::*;

/// Remember when the refusal or picker first appeared across writer
/// retries and redraws. Later input and work belong to the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CodexLimit {
    pub(super) generation: u64,
    pub(super) seen_ms: u64,
    pub(super) writer_seen: bool,
}

/// What a session remembers about the limit on its screen until a new turn begins. A
/// redraw of the same limit (the client's own repaint, a resize) is not a new limit, and a
/// redraw can pass through screens that read as no state or even as a prompt.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct LimitLatch {
    /// Only the next walk for this refusal and this input may use the reserve.
    pub(super) reserve_at: Option<(u64, ScreenClassification)>,
    pub(super) checkpoint: Option<stage::SwitchCheckpoint>,
    pub(super) startup_retry: StartupRetry,
    /// The line about the wait that Vapor wrote last into the pane.
    pub(super) said: String,
    /// A person who takes over a limit screen keeps the original editor.
    pub(super) codex_limit: Option<CodexLimit>,
    /// Staging again for the same refusal must not report or claim twice.
    pub(super) reported: bool,
    /// A walk of the pool found no harness to take over. Another walk would retry every
    /// harness and hold the terminal again.
    pub(super) walked: bool,
    /// An advisory can be dismissed without starting another turn.
    pub(super) warning_only: bool,
    /// An earned reset was redeemed for this limit. Another claim could spend another.
    pub(super) redeemed: bool,
    /// The Enters sent to the client when the latch was set.
    pub(super) enters_at: u64,
    /// Why the session did not move, as reported so far.
    pub(super) missed: Vec<SwitchMissedWhy>,
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// Reports that the session stays at a limit it has reported. It tries again until it
    /// has moved, so each reason counts once per limit.
    pub(super) fn switch_missed(
        &self,
        active: &LivePty,
        limit: &mut LimitLatch,
        why: SwitchMissedWhy,
    ) {
        if !limit.reported || limit.missed.contains(&why) {
            return;
        }
        limit.missed.push(why);
        self.emit_event(PoolEvent::SwitchMissed(SwitchMissed {
            session_id: self.config.session_id.clone(),
            account_id: active.account.id.clone(),
            provider: active.provider,
            to_account: self.tried.borrow().clone(),
            why,
            at_secs: now_secs(),
        }));
    }
}

/// Whether the person left nothing in the editor, and no draft beside it. Claude's menu hides
/// the editor and takes every key, so only what was typed before the menu came can stand there.
pub(super) fn nothing_typed(
    active: &LivePty,
    view: &ScreenView,
    router: &InputRouter,
    first: Option<LimitInput>,
) -> bool {
    !active.draft_aside
        && match view.classification {
            ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog) => {
                !router.has_draft() || first.is_some_and(|first| !first.drafted)
            }
            _ => active.editor_is_free(view),
        }
}

/// The keys up to `generation` don't leave the limit to the person any more.
pub(super) fn set_aside_keys(
    generation: u64,
    provider: ProviderKind,
    first: &mut Option<LimitInput>,
    limit: &mut LimitLatch,
    agy: &mut AntigravityLimit,
) {
    if let Some(first) = first {
        first.selection = generation;
    }
    if let Some(first) = &mut limit.codex_limit {
        first.generation = generation;
    }
    if provider == ProviderKind::Antigravity {
        agy.generation = Some(generation);
    }
}

impl Park {
    // Enter on a picker, including Claude's offer of paid usage, belongs to the client.
    fn can_offer(view: &ScreenView, active: &LivePty) -> bool {
        (matches!(
            view.classification,
            ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait)
                | ScreenClassification::Codex(CodexState::UsageLimitRefusal)
                | ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal)
        ) || view.at_empty_prompt)
            && !active.codex_model_offer()
            && view.dialog.is_none()
            && view.approval.is_none()
            && view.account_copy.is_none()
            && view.folder_question.is_none()
            && !view.model_change
            && active.output_current()
            && !offers_paid_usage(&active.screen)
            && !shows_draft(to_vt_provider(active.provider), &active.screen)
    }

    pub(super) fn offer_reserve(
        &mut self,
        view: &ScreenView,
        active: &LivePty,
        input: MenuSelection<'_>,
    ) -> bool {
        if !self.watch.reserve {
            self.offered = None;
            return false;
        }
        if let Some(offered) = self.offered {
            return view.classification == offered;
        }
        if self.generation != input.generation
            || !input.current()
            || input.router.has_draft()
            || !Self::can_offer(view, active)
        {
            return false;
        }
        self.offered = Some(view.classification);
        true
    }

    pub(super) fn reserve_enter(
        &self,
        view: &ScreenView,
        active: &LivePty,
        input: MenuSelection<'_>,
    ) -> bool {
        self.watch.reserve
            && input.generation == self.generation.wrapping_add(1)
            && self.offered == Some(view.classification)
            && input.router.keys.lock().is_ok_and(|keys| keys.lone_enter)
            && input.current()
            && Self::can_offer(view, active)
    }
}

/// What a read of the screen does to the hold that tells the person a walk found no
/// harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LimitHold {
    /// No walk is remembered: a Limit hold ends.
    Release,
    /// The limit a walk was made for is on screen: the hold stands, or is set again.
    Keep(&'static str),
    /// Nothing to change.
    Leave,
}

impl LimitLatch {
    // A redraw, failed start or parked pool can all cause another walk
    // for this same refusal. Keep its original evidence until new work.
    pub(super) fn check_request(&mut self, revision: Option<&stage::TranscriptRevision>) -> bool {
        if let Some(before) = &self.checkpoint {
            let Some(current) = revision else {
                return false;
            };
            match before.compare(current) {
                stage::TranscriptChange::Unchanged => return true,
                stage::TranscriptChange::Appended => {}
                stage::TranscriptChange::Rewritten => return false,
            }
        }
        self.checkpoint = revision.map(stage::TranscriptRevision::for_switch);
        true
    }

    pub(super) fn stop_switch(
        &mut self,
        notice: &str,
        enters: u64,
        warning: bool,
        tracker: &mut StatusTracker,
        out: &mut impl Write,
    ) -> Result<(), String> {
        self.set_walked(enters, warning);
        // Room on a login doesn't end this wait, so it isn't one for usage.
        tracker.set_hold(Some(Status::needs_you(AttentionKind::Error, notice)));
        write!(out, "\r\n[vapor] {notice}\r\n")
            .and_then(|()| out.flush())
            .map_err(|e| format!("failed to write wait notice: {e}"))
    }

    pub(super) fn set_walked(&mut self, enters: u64, warning_only: bool) {
        self.walked = true;
        self.warning_only = warning_only;
        self.enters_at = enters;
    }

    pub(super) fn set_redeemed(&mut self, enters: u64) {
        self.redeemed = true;
        self.enters_at = enters;
    }

    /// Takes in one read of the screen and the count of Enters sent to the client so far.
    /// A refusal lasts until a new turn. An advisory also ends at an empty
    /// composer or a hard refusal. A partial redraw ends neither.
    pub(super) fn read(&mut self, cls: ScreenClassification, enters: u64) -> LimitHold {
        if self.warning_only
            && matches!(
                cls,
                ScreenClassification::Codex(
                    CodexState::EmptyInputBox | CodexState::UsageLimitRefusal
                )
            )
        {
            *self = Self::default();
            return LimitHold::Release;
        }
        if at_work(cls) || enters != self.enters_at {
            *self = Self::default();
        }
        match is_limit_state(cls) {
            Some(reason) if self.walked => LimitHold::Keep(reason),
            _ if self.walked => LimitHold::Leave,
            Some(_) => LimitHold::Leave,
            None => LimitHold::Release,
        }
    }
}

impl FailureReader {
    pub(super) fn read_with_len(&mut self, last_output: Instant) -> Option<(TurnFailure, u64)> {
        self.reading = false;
        let path = self.resolve_path(last_output)?;
        let revision = stage::TranscriptRevision::read(&path).ok()?;
        let len = revision.watermark.byte_len;
        if let Some((cached, failure)) = &self.last
            && *cached == revision
        {
            return failure.clone().map(|f| (f, len));
        }
        let tail = read_turn_tail(self.provider, &path);
        self.reading = tail.as_ref().is_err_and(needs_another_look);
        let tail = tail.ok()?;
        let failure = tail
            .for_failure()
            .and_then(|records| self.parse_session_failure(records))
            .filter(|failure| {
                failure.kind != FailureKind::Transient || tail.for_automation().is_some()
            });
        // A writer can replace or truncate and regrow the file while
        // preserving both length and mtime. Do not cache a moving read.
        if !revision.unchanged() {
            return None;
        }
        self.last = Some((revision, failure.clone()));
        failure.map(|f| (f, len))
    }

    pub(super) fn parse_failure(&self, tail: &str) -> Option<TurnFailure> {
        self.parse_session_failure(tail)
            .filter(|f| f.kind != FailureKind::Unrecognized)
    }

    fn parse_session_failure(&self, tail: &str) -> Option<TurnFailure> {
        let session = match self.provider {
            ProviderKind::Claude => Some(self.claude_session()?.id),
            _ => None,
        };
        let failure = session_failure(self.provider, tail, session.as_deref())?;
        if self.provider == ProviderKind::Antigravity
            && failure.kind.login_blocked()
            && !tail.ends_with('\n')
        {
            return None;
        }
        if self.provider == ProviderKind::Codex
            && !failure.kind.can_move()
            && vapor_providers::codex::turn_status(tail).waiting()
        {
            return None;
        }
        Some(failure)
    }
}
