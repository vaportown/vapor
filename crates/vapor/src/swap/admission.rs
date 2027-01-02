// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only an empty, ready client can take over. A failed launch can be
//! retried once before the original session falls back to its reset timer.

use super::*;
use crate::autopilot::{LaunchAnswerer, LaunchQuestion};

/// Escapes sent to close a recap card before admission waits it out.
pub(super) const MAX_RECAP_ESCAPES: u8 = 3;
/// Time for the client to redraw after an Escape before sending another.
pub(super) const RECAP_ESCAPE_GAP: Duration = Duration::from_secs(1);
/// How long a new client may draw nothing. A computer that is busy with other sessions and
/// their builds needs that long to start one.
const SLOWEST_START: Duration = Duration::from_secs(45);
/// How long after its end the last words of a client can come.
const LAST_WORDS: Duration = Duration::from_millis(250);
/// Codex 0.180 finishes the animation at the usual 15-second timeout.
/// Allow the last repaint and the stable editor check once per launch.
const WELCOME_GRACE: Duration = Duration::from_secs(1);

pub(super) enum AdmissionResult {
    Admitted,
    /// The person typed in the old client, or switched off moving to another login.
    Unwanted,
    /// Nobody sees this terminal, and the answer is the person's.
    Asks(StartQuestion),
    Limited(String),
    TimedOut,
    Exited,
}

/// What a client asks before its first prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartQuestion {
    /// Codex asks it again for every folder with a new or changed hook.
    Hooks,
    Folder,
    /// Claude Code asks it once for each project on each login.
    Imports,
    Model,
    Other,
}

impl StartQuestion {
    /// Follows the name of the login that asks.
    pub(super) fn words(self) -> &'static str {
        match self {
            Self::Hooks => "asks whether to trust its hooks",
            Self::Folder => "asks whether to trust this folder",
            Self::Imports => "asks whether this project may import files from outside",
            Self::Model => "asks to change its model",
            Self::Other => "asks a question at its start",
        }
    }

    fn read(rep: &LivePty, view: &ScreenView) -> Option<Self> {
        if rep
            .reported
            .as_ref()
            .is_some_and(|r| r.asks("startup/hooks"))
        {
            Some(Self::Hooks)
        } else if view.model_change || is_codex_warning(view.classification) {
            Some(Self::Model)
        } else if vapor_vt::read_imports_question(&rep.screen).is_some() {
            Some(Self::Imports)
        } else {
            view.person_question().then_some(Self::Other)
        }
    }
}

impl LivePty {
    // TermModes has consumed the entire chunk by the time a frame is
    // observed. Remember the two facts independently so disabling paste
    // for a repaint cannot erase a welcome seen earlier in the same read.
    pub(super) fn admission_welcome(&self, seen: bool) -> bool {
        seen && (self.modes.bracketed_paste || self.modes.enabled_paste)
    }

    /// Inspect frames overwritten within one read as well as the last one.
    /// A busy grid breaks the hold even when the client emits no status
    /// report. The longer welcome interval applies to all later frames.
    pub(super) fn admission_output(
        &mut self,
        chunk: &[u8],
        empty_since: &mut Option<(Instant, u64)>,
        welcome: &mut bool,
    ) -> ScreenView {
        let mut notice_welcome = |pty: &Self| {
            if !*welcome && pty.provider == ProviderKind::Codex {
                *welcome = vapor_vt::classify::codex_welcome(&pty.screen);
            }
        };
        self.absorb_observing(chunk, true, &mut |frame| {
            notice_welcome(frame);
            if empty_since.is_some() && !frame.ready_for_swap_editor() {
                *empty_since = None;
            }
        });
        notice_welcome(self);
        ScreenView::read(self)
    }

    /// Answers a question on a terminal that nobody sees. Whether the answer is on its way.
    fn answer_unseen<Q: LaunchQuestion>(
        &mut self,
        now: Instant,
        answerer: &mut LaunchAnswerer<Q>,
        question: Option<&Q>,
    ) -> bool {
        let quiet = now.duration_since(self.last_output);
        if let Some(key) = answerer.observe(now, question, quiet, false, &self.modes) {
            let mut unread = false;
            match self.send_keys_or_defer(key, || true, || unread = true) {
                Ok(true) if key == b"\r" => self.pressed_enter(),
                Ok(true) => {}
                _ if unread => answerer.key_deferred_for_output(),
                _ => answerer.key_withheld(),
            }
        }
        question.is_some() && answerer.answering(now)
    }

    /// Whether a background lookup for recorded external-import answers is still running.
    pub(super) fn imports_pending(&self) -> bool {
        self.imports_lookup.is_some()
    }

    /// What the person said on the login that the session leaves, when Claude Code asked
    /// whether this project may import files from outside.
    fn said_about_imports_from_leaves(&self) -> Option<bool> {
        let login = provider_config_dir(self.leaves.as_ref()?, ProviderKind::Claude)?;
        vapor_providers::folder_trust::imports(&login, Path::new(&self.cwd))
    }

    /// What the person said on the login that the session leaves (or on another Claude login
    /// of this machine), when Claude Code asked whether this project may import files from
    /// outside.
    pub(super) fn said_about_imports(&mut self) -> Option<bool> {
        if let Some(cached) = self.imports_answer {
            return cached;
        }
        if let Some(rx) = self.imports_lookup.as_ref() {
            match rx.try_recv() {
                Ok(answer) => {
                    self.imports_lookup = None;
                    self.imports_answer = Some(answer);
                    return answer;
                }
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.imports_lookup = None;
                }
            }
        }
        let answer = self.said_about_imports_from_leaves();
        self.imports_answer = Some(answer);
        answer
    }
}

/// Waits for a replacement client to reach an empty prompt, for `timeout` from its first
/// words and as long as it is `wanted`, which sees the client at each turn. It is not attached
/// to the host terminal yet, so nothing but this loop can answer its capability query or the
/// folder question it asks at launch.
pub(super) fn wait_for_replacement_admission(
    rep: &mut LivePty,
    timeout: Duration,
    gate: &SessionApproval,
    mut answerer: FolderAnswerer,
    original: MenuSelection<'_>,
    mut wanted: impl FnMut(&mut LivePty, &ScreenView) -> bool,
) -> AdmissionResult {
    let begun = Instant::now();
    let mut looked_up = Duration::ZERO;
    let (mut drew, mut ended) = (None, None);
    let mut view = ScreenView::default();
    let mut last = Instant::now();
    let mut starting = true;
    let mut pending_output = None;
    let mut switching = settings::Watch::default();
    let mut setup = startup::Setup::new(&answerer);
    let mut resumes = answerer.beside::<vapor_vt::ResumeQuestion>();
    let mut imports = answerer.beside::<vapor_vt::ImportsQuestion>();
    let mut recap_escapes = 0u8;
    let mut last_recap_escape: Option<Instant> = None;
    let mut welcome = false;
    let mut empty_since: Option<(Instant, u64)> = None;

    loop {
        if !wanted(rep, &view) {
            return AdmissionResult::Unwanted;
        }
        let now = Instant::now();
        if let Some(reader) = &rep.settings
            && switching
                .poll(reader, now)
                .is_some_and(|s| !s.switch_logins)
        {
            return AdmissionResult::Unwanted;
        }
        // The time spent looking up the login the copy question may be answered for is
        // not the client's: the deadline moves by it. The lookup ends on its own timeout,
        // also while the service is away.
        rep.end_login_lookup(now);
        if rep.copier.awaits_login() {
            looked_up += now.saturating_duration_since(last);
        }
        last = now;
        if drew.is_none() && rep.has_text() {
            drew = Some(now);
        }
        if ended.is_none() && !matches!(rep.child.try_wait(), Ok(None)) {
            ended = Some(now);
        }
        let grace = if rep.admission_welcome(welcome) {
            WELCOME_GRACE
        } else {
            Duration::ZERO
        };
        let ready_by = drew.map_or(begun + SLOWEST_START, |at| at + timeout + grace) + looked_up;
        let deadline = ended.map_or(ready_by, |at| ready_by.min(at + LAST_WORDS));
        if now >= deadline {
            let recognized = view.folder_question.is_some() || view.account_copy.is_some();
            return if !recognized && rep.native_activity() == SessionActivity::NeedsYou {
                AdmissionResult::Asks(StartQuestion::Other)
            } else {
                AdmissionResult::TimedOut
            };
        }
        let remaining = deadline.saturating_duration_since(now).min(POLL_INTERVAL);

        match pending_output
            .take()
            .map_or_else(|| rep.rx.recv_timeout(remaining), Ok)
        {
            Ok(PtyEvent::Output(chunk)) => {
                view = rep.admission_output(&chunk, &mut empty_since, &mut welcome);
                // A later clear must not turn an earlier choice, draft or
                // working client into an interrupted startup.
                starting &= view.classification
                    == ScreenClassification::unknown(to_vt_provider(rep.provider))
                    && !view.model_change
                    && rep.native_activity() == SessionActivity::Idle
                    && rep.delivery_refusal(false, false).is_none();
            }
            Ok(PtyEvent::Wake) => {}
            Ok(PtyEvent::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                rep.eof_seen = true;
                // One read may include work or a question followed by a
                // clear. On a fresh VT, each non-space cell requires one
                // change. Overwrites, erases and scrolling cost extra.
                // Check once at EOF. Native progress also survives idle.
                let drawn = rep
                    .screen
                    .grid()
                    .iter()
                    .flatten()
                    .filter(|&&ch| ch != ' ')
                    .count();
                return if starting
                    && rep.native_progress.is_none()
                    && rep.native_dialog_progress.is_none()
                    && rep.screen.frame_complete()
                    && rep.screen.screen_epoch() == drawn as u64
                {
                    AdmissionResult::Exited
                } else {
                    AdmissionResult::TimedOut
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        // Any startup prompt or interrupted check below breaks the hold.
        let prior = empty_since.take();
        if rep.end_answered_question(now) {
            view = ScreenView::read(rep);
        }
        let policy = gate.current();
        if rep.fit_folder(now, &view, &answerer, policy.enabled, None) {
            view = ScreenView::read(rep);
            continue;
        }
        setup.observe(
            rep,
            now,
            &view,
            gate,
            startup::Input::Original(original),
            &mut pending_output,
        );
        if view.startup.is_some() {
            if !original.current() {
                return AdmissionResult::Unwanted;
            }
            if policy.known
                && !setup.handling_page(now)
                && !rep.looks.folder()
                && rep.output_current()
                && pending_output.is_none()
            {
                return AdmissionResult::Asks(
                    StartQuestion::read(rep, &view).unwrap_or(StartQuestion::Other),
                );
            }
            continue;
        }
        if rep.looks.folder() && (view.folder_question.is_none() || !rep.folder_stood(now)) {
            continue;
        }
        rep.observe_launch_choice(gate, &view, 0);
        if !rep.check_launch_settings(&view, &mut answerer, &mut pending_output) {
            continue;
        }
        let added = gate.if_current(policy, || {
            rep.answer_folder(now, &mut answerer, view.folder_question.as_ref(), None);
            rep.answer_copy(now, view.account_copy.as_ref(), None);
            rep.answer_added(now, None)
        });
        if added.is_none() {
            answerer.begin_again();
            rep.copier.begin_again();
            rep.adds.iter_mut().for_each(AddedAnswerer::begin_again);
        }
        // No person can answer on the hidden terminal. Wait for a redraw
        // after Enter and consume any newer output before giving up.
        let cannot_answer_folder = policy.known
            && view.folder_question.is_some()
            && !answerer.engaged()
            && !answerer.answered()
            && rep.output_current();
        // Only the person turns answers off. While the service is away, the question waits.
        let refused = policy.setting() == Some(false)
            && (view.folder_question.is_some() || view.account_copy.is_some());
        if refused
            || cannot_answer_folder
            || (view.account_copy.is_some() && rep.copier.left_to_person().is_some())
        {
            rep.choice_audit.waiting();
            return if view.folder_question.is_some() {
                AdmissionResult::Asks(StartQuestion::Folder)
            } else {
                AdmissionResult::TimedOut
            };
        }
        if rep.looks.folder() || added == Some(true) {
            continue;
        }
        // The conversation goes on, however long it is.
        let question = vapor_vt::read_resume_question(&rep.screen);
        if rep.answer_unseen(now, &mut resumes, question.as_ref()) {
            continue;
        }
        // A project that could import files on the last login (or another Claude login when
        // approvals are on) can do so here, too. Cross-login answers require both session
        // policy and live `approve_folder` settings; wait if the lookup has not finished yet.
        let imports_on_screen = vapor_vt::read_imports_question(&rep.screen);
        let mut cross_login_allowed = false;
        let question = if let Some(asked) = imports_on_screen {
            if let Some(allow) = rep.said_about_imports_from_leaves() {
                Some(asked.answered(allow))
            } else if policy.enabled
                && (rep.imports_lookup.is_some() || rep.imports_answer.is_some())
            {
                match rep.allows(&mut pending_output, |s| s.approve_folder) {
                    Allowed::Yes => {
                        cross_login_allowed = true;
                        rep.said_about_imports().map(|allow| asked.answered(allow))
                    }
                    Allowed::Unknown => continue,
                    Allowed::No => {
                        rep.imports_lookup = None;
                        rep.imports_answer = Some(None);
                        imports.key_withheld();
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let answering_imports = if cross_login_allowed {
            match gate.if_current(policy, || {
                rep.answer_unseen(now, &mut imports, question.as_ref())
            }) {
                Some(answering) => answering,
                None => {
                    imports.begin_again();
                    true
                }
            }
        } else {
            rep.answer_unseen(now, &mut imports, question.as_ref())
        };
        if answering_imports || (cross_login_allowed && rep.imports_pending()) {
            continue;
        }
        if let Some(question) = StartQuestion::read(rep, &view) {
            if rep.output_current() {
                return AdmissionResult::Asks(question);
            }
            continue;
        }
        if view.account_copy.is_some() {
            // Nobody else will answer it: a replacement left to wait cannot take over.
            if !rep.copier.enabled() {
                return AdmissionResult::TimedOut;
            }
            continue;
        }
        if view.folder_question.is_some() {
            continue;
        }
        if let Some(reason) = is_limit_state(view.classification) {
            return AdmissionResult::Limited(reason.to_string());
        }
        // A fresh login can open Codex's yearly recap over the editor. Enter
        // would pick one of its choices instead of sending the handoff, and no
        // person watches this hidden terminal. Escape only closes the card.
        if view.recap_card {
            if recap_escapes < MAX_RECAP_ESCAPES
                && last_recap_escape.is_none_or(|at| now.duration_since(at) >= RECAP_ESCAPE_GAP)
                && rep.output_current()
                && rep.handoff_recap(None)
            {
                match rep.send_keys_if(b"\x1b", || true) {
                    Ok(true) => {
                        recap_escapes += 1;
                        last_recap_escape = Some(now);
                    }
                    Ok(false) => {}
                    Err(_) => return AdmissionResult::TimedOut,
                }
            }
            continue;
        }
        use vapor_core::replacement::{Editor, Step};
        // A read can end between the empty prompt and its busy report.
        // Preserve the quiet period through decorations, but restart it
        // after activity, even if the same read ends in another idle frame.
        let since = prior
            .filter(|(_, seq)| *seq == rep.progress_seq)
            .map_or(now, |(at, _)| at);
        let editor = Editor {
            empty: view.at_empty_prompt,
            clear: view.at_empty_prompt && rep.delivery_refusal(false, false).is_none(),
            complete: rep.screen.frame_complete(),
            current: pending_output.is_none() && rep.output_current(),
            running: ended.is_none(),
            welcome: rep.admission_welcome(welcome),
        };
        let elapsed = now.duration_since(since).as_millis().min(u64::MAX as u128) as u64;
        match editor.after(elapsed) {
            Step::Restart => {}
            Step::Observe => empty_since = Some((since, rep.progress_seq)),
            Step::Admit => {
                // recv_timeout may have slept through the launcher's exit.
                // A descendant can hold its terminal open without an EOF.
                if !matches!(rep.child.try_wait(), Ok(None)) {
                    ended = Some(Instant::now());
                } else if rep.output_current() && Instant::now() < deadline {
                    return AdmissionResult::Admitted;
                }
            }
        }
    }
}

impl WalkEvidence<'_> {
    /// A tentative candidate may finish starting a private editor. Only
    /// failed_at_refusal can accept the exit at the final routing decision.
    pub(super) fn exit_candidate(
        &self,
        active: &LivePty,
        reads_at_refusal: u64,
        staged: Option<&HandoffBundle>,
    ) -> bool {
        active.eof_seen
            && active.absorbed_reads == reads_at_refusal
            && active.reads.load(Ordering::Acquire) == reads_at_refusal.wrapping_add(1)
            && !self.warning
            && self.failure_id.is_none()
            && self.checkpoint.is_some()
            && matches!(active.provider, ProviderKind::Codex | ProviderKind::Claude)
            && staged
                .and_then(|b| b.active_prompt.as_deref())
                .is_some_and(|p| !p.trim().is_empty())
    }

    /// EOF alone must withdraw a switch. A client can also fail after
    /// we have already staged its refused request. Finish that transfer
    /// only if EOF was the only new read, a normal error exit is confirmed
    /// and the same checked conversation ends in a fresh hard refusal.
    pub(super) fn failed_at_refusal(
        &self,
        active: &mut LivePty,
        reads_at_refusal: u64,
        staged: Option<&HandoffBundle>,
    ) -> bool {
        if !self.exit_candidate(active, reads_at_refusal, staged) {
            return false;
        }
        let Ok(Some(status)) = active.child.try_wait() else {
            return false;
        };
        if status.signal().is_some() || !(1..=125).contains(&status.exit_code()) {
            return false;
        }
        self.source
            .path
            .and_then(|path| read_limit_tail(active.provider, path).ok())
            .is_some_and(|tail| {
                let Some(records) = tail.for_automation() else {
                    return false;
                };
                let started = unix_ms(active.started_at);
                if active.provider == ProviderKind::Codex
                    && vapor_providers::interrupted::codex_exit_matches_notice(records, started)
                {
                    return true;
                }
                self.reader.parse_failure(records).is_some_and(|failure| {
                    failure.kind == FailureKind::UsageLimit && failure.at_ms > started
                })
            })
    }
}

/// How many walks at this limit missed a login that can have room. Lives on the original limit
/// latch, across redraws and pool changes. A retry always re-enters normal selection and
/// admission. It cannot send input to a previous replacement or claim a second reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StartupRetry(u32);

impl StartupRetry {
    #[cfg(test)]
    pub(super) const NONE: Self = Self(0);
    /// How soon the first retry follows a client that ended at its start, a pool that did not
    /// answer, or a conversation that changed.
    pub(super) const QUICK: Duration = Duration::from_secs(3);

    /// When to try again after a walk that missed a login for another reason than its limit.
    /// Such a login has its room still, so no change in the pool wakes the session for it. Each
    /// time it waits twice as long.
    pub(super) fn after(
        &mut self,
        misses: &[(String, SwitchMiss)],
        pace: Pace,
    ) -> Option<Duration> {
        let any = |is: fn(&SwitchMiss) -> bool| misses.iter().any(|(_, miss)| is(miss));
        if !any(|miss| *miss != SwitchMiss::Limited) {
            return None;
        }
        let before = self.0;
        self.0 = before.saturating_add(1);
        if before == 0
            && any(|miss| {
                matches!(
                    miss,
                    SwitchMiss::StartupFailed | SwitchMiss::NoAnswer | SwitchMiss::Changed
                )
            })
            && !any(|miss| {
                matches!(
                    miss,
                    SwitchMiss::DidNotStart | SwitchMiss::DraftNotShown | SwitchMiss::Asks(..)
                )
            })
        {
            return Some(Self::QUICK);
        }
        let longer = pace
            .rewalk_floor
            .saturating_mul(2u32.saturating_pow(before));
        Some(longer.min(pace.rewalk_unknown.max(pace.rewalk_floor)))
    }
}
