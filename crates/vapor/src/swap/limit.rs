// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep one refusal tied to the original conversation across polling,
//! redraws, failed launches and subsequent walks of the harness pool.

use std::hash::{DefaultHasher, Hasher};

use super::*;

type NoticeId = (usize, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
struct NoticeStart {
    row_id: u64,
    column: usize,
}

struct Repaint {
    start: NoticeStart,
    alternate: bool,
    remaining: usize,
    hash: DefaultHasher,
}

/// Remember only the notices above the two editors at Enter. A scroll can
/// move the same notice to another row without Codex writing a new one.
#[derive(Default)]
pub(super) struct CodexNotices {
    previous: Cell<[Option<NoticeId>; 2]>,
    repaint: Option<Repaint>,
    // Each screen and pane can have multiple copies above its editor.
    written: [[Vec<NoticeStart>; 2]; 2],
}

impl CodexNotices {
    fn fingerprint(notice: &vapor_vt::CodexLimitNotice) -> NoticeId {
        let mut length = 0;
        let mut hash = DefaultHasher::new();
        for ch in notice.text.chars().filter(|c| !c.is_whitespace()) {
            length += 1;
            hash.write_u32(ch as u32);
        }
        (length, hash.finish())
    }

    pub(super) fn remember(&self, screen: &VtScreen) {
        let notices =
            vapor_vt::codex_limit_notices_at_width(&screen.visible_lines(), screen.cols());
        self.previous
            .set(notices.map(|n| n.as_ref().map(Self::fingerprint)));
    }

    pub(super) fn pending(&self) -> bool {
        self.previous.get() != [None; 2]
    }

    pub(super) fn historical(&self, screen: &VtScreen, opened: bool) -> bool {
        let lines = screen.visible_lines();
        if !vapor_vt::codex_limit_in_history_at_width(&lines, Some(screen.cols())) {
            return false;
        }
        if opened {
            return true;
        }
        let previous = self.previous.get();
        let notices = vapor_vt::codex_limit_notices_at_width(&lines, screen.cols());
        for (pane, notice) in notices.into_iter().enumerate() {
            let Some(notice) = notice else { continue };
            let rewritten = self.written[usize::from(screen.alternate())][pane]
                .iter()
                .any(|start| {
                    start.column == notice.column && screen.row_id(notice.row) == Some(start.row_id)
                });
            if rewritten || previous[pane] != Some(Self::fingerprint(&notice)) {
                return false;
            }
        }
        true
    }

    /// A full rewrite can leave every cell unchanged. Follow the characters
    /// printed by each VT step, starting at a notice mark in a pane margin.
    /// Never attribute a cursor move, erase or scroll to the text it exposes.
    pub(super) fn observe(
        &mut self,
        screen: &mut VtScreen,
        (row, start): (usize, usize),
        first: u8,
        consumed: usize,
    ) {
        let (next, end) = screen.cursor();
        self.repaint
            .take_if(|paint| paint.alternate != screen.alternate());
        let printed = if first.is_ascii() {
            let cells = &screen.grid()[next];
            // Writing the last column leaves the cursor there. The following
            // character can wrap onto the next row, scrolling at the bottom.
            let col = if start + 1 == cells.len() && end == 1 {
                0
            } else if row == next && (start < end || start + 1 == cells.len() && start == end) {
                start
            } else {
                return;
            };
            if !first.is_ascii_graphic() && first != b' ' || cells[col] != char::from(first) {
                return;
            }
            &cells[col..(col + consumed).min(cells.len())]
        } else if end > 0 && (row, start) != (next, end) {
            let col = end - 1;
            let cells = &screen.grid()[next];
            if matches!(cells[col], '■' | '•') && (col == 0 || cells[col - 1] == '│') {
                self.repaint =
                    self.previous.get()[usize::from(col != 0)].and_then(|(remaining, _)| {
                        Some(Repaint {
                            start: NoticeStart {
                                row_id: screen.track_row(next)?,
                                column: col,
                            },
                            alternate: screen.alternate(),
                            remaining,
                            hash: DefaultHasher::new(),
                        })
                    });
            }
            &screen.grid()[next][col..end]
        } else {
            return;
        };
        let Some(paint) = &mut self.repaint else {
            return;
        };
        for &ch in printed.iter().filter(|ch| !ch.is_whitespace()) {
            paint.hash.write_u32(ch as u32);
            paint.remaining = paint.remaining.saturating_sub(1);
            if paint.remaining == 0 {
                let pane = usize::from(paint.start.column != 0);
                if self.previous.get()[pane].is_some_and(|(_, id)| id == paint.hash.finish()) {
                    let written = &mut self.written[usize::from(paint.alternate)][pane];
                    // Keep one start per row. Discard recycled rows in batches
                    // so only a completed rewrite can require a screen scan.
                    if written.len() >= screen.rows().saturating_mul(2) {
                        let live: HashSet<_> = (0..screen.rows())
                            .filter_map(|row| screen.row_id(row))
                            .collect();
                        written.retain(|start| live.contains(&start.row_id));
                    }
                    written.retain(|start| start.row_id != paint.start.row_id);
                    written.push(paint.start);
                }
                self.repaint = None;
                break;
            }
        }
    }
}

/// Remember when the refusal or picker first appeared across writer
/// retries and redraws. Later input and work belong to the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScreenRefusal {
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
    pub(super) startup_retry: StartupRetry,
    /// The line about the wait that Vapor wrote last into the pane.
    pub(super) said: String,
    /// A person who takes over a limit screen keeps the original editor.
    pub(super) screen_refusal: Option<ScreenRefusal>,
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

    /// Emits a per-attempt rejection telemetry event for one replacement candidate.
    pub(super) fn emit_switch_attempt_rejected(&self, attempt: vapor_proto::SwitchAttemptRejected) {
        self.emit_event(PoolEvent::SwitchAttemptRejected(attempt));
    }
}

/// Exhaustive mapper from `ScreenClassification` to the wire `SwitchScreenState`.
pub(super) fn switch_screen_state(class: ScreenClassification) -> vapor_proto::SwitchScreenState {
    use vapor_proto::SwitchScreenState as Wire;
    match class {
        ScreenClassification::ClaudeCode(state) => match state {
            ClaudeCodeState::EmptyInputBox => Wire::EmptyInputBox,
            ClaudeCodeState::LimitDialog => Wire::LimitDialog,
            ClaudeCodeState::Unknown => Wire::Unknown,
            ClaudeCodeState::FolderTrustDialog => Wire::FolderTrustDialog,
            ClaudeCodeState::Working => Wire::Working,
            ClaudeCodeState::ClientResetWait => Wire::ClientResetWait,
        },
        ScreenClassification::Codex(state) => match state {
            CodexState::Unknown => Wire::Unknown,
            CodexState::Working => Wire::Working,
            CodexState::UsageLimitRefusal => Wire::UsageLimitRefusal,
            CodexState::RateLimitWarning => Wire::RateLimitWarning,
            CodexState::EmptyInputBox => Wire::EmptyInputBox,
        },
        ScreenClassification::Grok(state) => match state {
            GrokState::Unknown => Wire::Unknown,
            GrokState::Working => Wire::Working,
            GrokState::EmptyInputBox => Wire::EmptyInputBox,
            GrokState::UsageLimitRefusal => Wire::UsageLimitRefusal,
            GrokState::CommandApprovalPrompt => Wire::CommandApprovalPrompt,
        },
        ScreenClassification::Antigravity(state) => match state {
            AntigravityState::Unknown => Wire::Unknown,
            AntigravityState::Working => Wire::Working,
            AntigravityState::EmptyInputBox => Wire::EmptyInputBox,
            AntigravityState::UsageLimitRefusal => Wire::UsageLimitRefusal,
            AntigravityState::CommandApprovalPrompt => Wire::CommandApprovalPrompt,
            AntigravityState::WorkspaceTrustDialog => Wire::WorkspaceTrustDialog,
        },
    }
}

/// Exhaustive mapper from `StartQuestion` to the wire `SwitchStartQuestion`.
pub(super) fn switch_start_question(q: super::StartQuestion) -> vapor_proto::SwitchStartQuestion {
    use vapor_proto::SwitchStartQuestion as Wire;
    match q {
        super::StartQuestion::Hooks => Wire::Hooks,
        super::StartQuestion::Folder => Wire::Folder,
        super::StartQuestion::Imports => Wire::Imports,
        super::StartQuestion::Model => Wire::Model,
        super::StartQuestion::Other => Wire::Other,
    }
}

/// Safe, non-text PTY diagnostics captured when a replacement candidate is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AttemptDiagnostics {
    pub(super) opening_history: bool,
    pub(super) screen: vapor_proto::SwitchScreenState,
    pub(super) blocker: Option<vapor_proto::SwitchAttemptBlocker>,
    pub(super) has_text: bool,
    pub(super) frame_complete: bool,
    pub(super) drawn_since_resize: bool,
    pub(super) exit_code: Option<i32>,
}

impl AttemptDiagnostics {
    /// Applies captured PTY diagnostics onto a `SwitchAttemptRejected` event payload.
    pub(super) fn apply(
        self,
        mut attempt: vapor_proto::SwitchAttemptRejected,
    ) -> vapor_proto::SwitchAttemptRejected {
        attempt.opening_history = Some(self.opening_history);
        attempt.screen = Some(self.screen);
        attempt.blocker = self.blocker;
        attempt.has_text = Some(self.has_text);
        attempt.frame_complete = Some(self.frame_complete);
        attempt.drawn_since_resize = Some(self.drawn_since_resize);
        attempt.exit_code = self.exit_code;
        attempt
    }
}

/// Reads safe VT and process diagnostics for a rejected replacement PTY.
pub(super) fn diagnose_rejected_pty(
    rep: &mut LivePty,
    stage: vapor_proto::SwitchAttemptStage,
    replacement_ready: Option<bool>,
    replacement_current: Option<bool>,
) -> AttemptDiagnostics {
    use vapor_proto::{SwitchAttemptBlocker as Blocker, SwitchAttemptStage};

    let opening_history = rep.opening_history.is_some();
    let has_text = rep.has_text();
    let frame_complete = rep.screen.frame_complete();
    let drawn_since_resize = rep.screen.drawn_since_resize();
    let exit_status = rep.child.try_wait().ok().flatten();
    let exit_code = exit_status
        .as_ref()
        .map(|status| i32::try_from(status.exit_code()).unwrap_or(1));
    let exited = rep.eof_seen || exit_status.is_some();
    let view = ScreenView::read(rep);
    let screen = switch_screen_state(view.classification);
    let native = rep.native_activity();

    let blocker = if exited {
        Some(Blocker::Exited)
    } else if !has_text {
        Some(Blocker::NoOutput)
    } else if !frame_complete || !drawn_since_resize {
        Some(Blocker::IncompleteFrame)
    } else if view.account_copy.is_some() {
        Some(Blocker::AccountCopy)
    } else if view.folder_question.is_some() {
        Some(Blocker::FolderQuestion)
    } else if view.approval.is_some() || view.command_prompt() {
        Some(Blocker::ApprovalPrompt)
    } else if view.recap_card {
        Some(Blocker::RecapCard)
    } else if view.dialog.is_some() {
        Some(Blocker::Dialog)
    } else if view.menu {
        Some(Blocker::Menu)
    } else if offers_paid_usage(&rep.screen) {
        Some(Blocker::PaidUsageOffer)
    } else if shows_draft(to_vt_provider(rep.provider), &rep.screen) {
        Some(Blocker::DraftVisible)
    } else if native == SessionActivity::NeedsYou {
        Some(Blocker::NeedsYou)
    } else if at_work(view.classification) || native == SessionActivity::Working {
        Some(Blocker::Working)
    } else if stage == SwitchAttemptStage::PreCommit && replacement_current == Some(false) {
        Some(Blocker::OutputBehind)
    } else if stage == SwitchAttemptStage::PreCommit && replacement_ready == Some(false) {
        Some(Blocker::NotReady)
    } else {
        None
    };

    AttemptDiagnostics {
        opening_history,
        screen,
        blocker,
        has_text,
        frame_complete,
        drawn_since_resize,
        exit_code,
    }
}

/// Whether the person left nothing in the editor, and no draft beside it. Claude's menu hides
/// the editor and takes every key, so only what was typed before the menu came can stand there.
/// The empty editor of an open agent holds nothing either.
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
            _ => view.elsewhere || active.editor_is_free(view),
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
    if let Some(first) = &mut limit.screen_refusal {
        first.generation = generation;
    }
    if provider == ProviderKind::Antigravity {
        agy.generation = Some(generation);
    }
}

impl Park {
    // Enter on a picker, including Claude's offer of paid usage and its list of agents, belongs to
    // the client.
    fn can_offer(view: &ScreenView, active: &LivePty) -> bool {
        (matches!(
            view.classification,
            ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait)
                | ScreenClassification::Codex(CodexState::UsageLimitRefusal)
                | ScreenClassification::Grok(GrokState::UsageLimitRefusal)
                | ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal)
        ) || view.at_empty_prompt
            || view.elsewhere)
            && !(view.elsewhere && active.screen.claude_lists_agents())
            && !active.codex_model_offer()
            && view.dialog.is_none()
            && view.approval.is_none()
            && view.account_copy.is_none()
            && view.folder_question.is_none()
            && !view.model_change
            && active.output_current()
            && !offers_paid_usage(&active.screen)
            && !active.holds_draft(view)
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
    pub(super) fn read(&mut self, view: &ScreenView, enters: u64) -> LimitHold {
        let cls = view.classification;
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
        // [limit.switch] An agent shares the quota, but its work can't redeem this turn.
        if view.conversation_working() || enters != self.enters_at {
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
            .filter(|failure| !failure.kind.is_transient() || tail.for_automation().is_some());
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

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{
        SwitchAttemptBlocker, SwitchAttemptReason, SwitchAttemptRejected, SwitchAttemptStage,
        SwitchScreenState, SwitchStartQuestion,
    };
    use vapor_vt::samples;

    #[derive(Clone)]
    struct StubChild {
        exit_code: Option<u32>,
        fail_try_wait: bool,
    }

    impl std::fmt::Debug for StubChild {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("StubChild")
                .field("exit_code", &self.exit_code)
                .finish()
        }
    }

    impl portable_pty::ChildKiller for StubChild {
        fn kill(&mut self) -> io::Result<()> {
            self.exit_code = Some(137);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    impl Child for StubChild {
        fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
            if self.fail_try_wait {
                return Err(io::Error::other("simulated try_wait error"));
            }
            Ok(self.exit_code.map(portable_pty::ExitStatus::with_exit_code))
        }

        fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
            Ok(portable_pty::ExitStatus::with_exit_code(
                self.exit_code.unwrap_or(0),
            ))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    fn test_pty(provider: ProviderKind, child: StubChild) -> LivePty {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        drop(pair.slave);
        let (tx, rx) = mpsc::channel();
        let now = Instant::now();
        let account = AccountRecord {
            id: AccountId(format!("{}:candidate", provider.as_str())),
            provider,
            label: "Candidate".into(),
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            host_id: None,
            pinned_host: None,
            facets: BTreeMap::new(),
        };
        LivePty {
            cwd: "/tmp/example".into(),
            cwd_program: (provider.as_str().into(), None),
            launch: Launch {
                model: None,
                explicit_id: None,
                named: None,
                started_at: SystemTime::now(),
                collect: false,
                index_metadata: false,
            },
            agy: None,
            session_access: None,
            native_id: None,
            waiting_for_record: false,
            trail_source: None,
            conversation_source: None,
            master: pair.master,
            writer: Arc::new(Mutex::new(Box::new(io::sink()))),
            child: Box::new(child),
            rx,
            wake_tx: tx,
            reads: Arc::new(AtomicU64::new(0)),
            absorbed_reads: 0,
            codex_start: codex_start::Startup::default(),
            eof_seen: false,
            readings: readings::Readings::default(),
            screen: VtScreen::new(24, 100, SCREEN_SCROLLBACK),
            account,
            provider,
            modes: TermModes::default(),
            started: now,
            started_at: SystemTime::now(),
            last_output: now,
            last_change: now,
            approval_progress: None,
            screen_digest: 0,
            digest_epoch: 0,
            draft_aside: false,
            native_status: false,
            report_epoch: 0,
            progress_seq: 0,
            native_progress: None,
            native_dialog_progress: None,
            stop_screen: Cell::new(None),
            refused: Cell::new(false),
            declinable: Cell::new(None),
            limit_background_grace: Pace::default().limit_background_grace,
            reported: None,
            answered: Cell::new(None),
            screen_reset: false,
            opening_history: None,
            asked_on: Cell::new(None),
            blocked_handoff: None,
            keeper: None,
            paste_screen: None,
            skip_handoff: false,
            settings: None,
            heartbeat: None,
            enters_written: Cell::new(0),
            codex_notices: Default::default(),
            copier: AccountCopier::new(false, None, now, Pace::default()),
            copy_watch: None,
            known_conversations: None,
            login_lookup: None,
            leaves: None,
            placement: Vec::new(),
            redraw_restore: None,
            doubts: Default::default(),
            looks: Default::default(),
            paid: Default::default(),
            resumed: None,
            forks: false,
            copy_asked_at: None,
            choice_audit: Default::default(),
            review_route: ReviewRoute::Terminal,
            launch_notice: None,
            adds: Vec::new(),
            imports_lookup: None,
            imports_answer: None,
        }
    }

    #[test]
    fn switch_screen_state_maps_all_seventeen_classifications() {
        let cases = [
            (
                ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox),
                SwitchScreenState::EmptyInputBox,
            ),
            (
                ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog),
                SwitchScreenState::LimitDialog,
            ),
            (
                ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown),
                SwitchScreenState::Unknown,
            ),
            (
                ScreenClassification::ClaudeCode(ClaudeCodeState::FolderTrustDialog),
                SwitchScreenState::FolderTrustDialog,
            ),
            (
                ScreenClassification::ClaudeCode(ClaudeCodeState::Working),
                SwitchScreenState::Working,
            ),
            (
                ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait),
                SwitchScreenState::ClientResetWait,
            ),
            (
                ScreenClassification::Codex(CodexState::Unknown),
                SwitchScreenState::Unknown,
            ),
            (
                ScreenClassification::Codex(CodexState::Working),
                SwitchScreenState::Working,
            ),
            (
                ScreenClassification::Codex(CodexState::UsageLimitRefusal),
                SwitchScreenState::UsageLimitRefusal,
            ),
            (
                ScreenClassification::Codex(CodexState::RateLimitWarning),
                SwitchScreenState::RateLimitWarning,
            ),
            (
                ScreenClassification::Codex(CodexState::EmptyInputBox),
                SwitchScreenState::EmptyInputBox,
            ),
            (
                ScreenClassification::Antigravity(AntigravityState::Unknown),
                SwitchScreenState::Unknown,
            ),
            (
                ScreenClassification::Antigravity(AntigravityState::Working),
                SwitchScreenState::Working,
            ),
            (
                ScreenClassification::Antigravity(AntigravityState::EmptyInputBox),
                SwitchScreenState::EmptyInputBox,
            ),
            (
                ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal),
                SwitchScreenState::UsageLimitRefusal,
            ),
            (
                ScreenClassification::Antigravity(AntigravityState::CommandApprovalPrompt),
                SwitchScreenState::CommandApprovalPrompt,
            ),
            (
                ScreenClassification::Antigravity(AntigravityState::WorkspaceTrustDialog),
                SwitchScreenState::WorkspaceTrustDialog,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(switch_screen_state(input), expected, "{input:?}");
        }
    }

    #[test]
    fn switch_start_question_maps_all_variants() {
        let cases = [
            (super::StartQuestion::Hooks, SwitchStartQuestion::Hooks),
            (super::StartQuestion::Folder, SwitchStartQuestion::Folder),
            (super::StartQuestion::Imports, SwitchStartQuestion::Imports),
            (super::StartQuestion::Model, SwitchStartQuestion::Model),
            (super::StartQuestion::Other, SwitchStartQuestion::Other),
        ];
        for (input, expected) in cases {
            assert_eq!(switch_start_question(input), expected, "{input:?}");
        }
    }

    #[test]
    fn diagnose_rejected_pty_captures_flags_and_blocker_priority() {
        // 1. Exited takes highest priority (both exit_code and eof_seen without exit_code).
        let mut pty = test_pty(
            ProviderKind::Claude,
            StubChild {
                exit_code: Some(42),
                fail_try_wait: false,
            },
        );
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::Exited));
        assert_eq!(diag.exit_code, Some(42));
        assert!(!diag.has_text);

        let mut eof_pty = test_pty(
            ProviderKind::Claude,
            StubChild {
                exit_code: None,
                fail_try_wait: true,
            },
        );
        eof_pty.eof_seen = true;
        eof_pty.screen.feed(samples::CLAUDE_WORKING.as_bytes());
        let diag = diagnose_rejected_pty(&mut eof_pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::Exited));
        assert_eq!(diag.exit_code, None);
        assert!(diag.has_text);

        // 2. NoOutput when running with blank screen.
        let mut pty = test_pty(
            ProviderKind::Claude,
            StubChild {
                exit_code: None,
                fail_try_wait: false,
            },
        );
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::NoOutput));
        assert!(!diag.has_text);
        assert!(diag.frame_complete);
        assert!(diag.drawn_since_resize);

        // 3. IncompleteFrame beats screen readers when ?2026h is open or resize not redrawn.
        pty.screen.feed(samples::CLAUDE_FOLDER_QUESTION.as_bytes());
        pty.screen.feed(b"\x1b[?2026h");
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::IncompleteFrame));
        assert!(!diag.frame_complete);
        assert_eq!(diag.screen, SwitchScreenState::Unknown);

        pty.screen.feed(b"\x1b[?2026l");
        pty.screen.resize(24, 80);
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::IncompleteFrame));
        assert!(!diag.drawn_since_resize);
        pty.screen.resize(24, 100);

        // 4. AccountCopy, FolderQuestion, ApprovalPrompt, RecapCard, Dialog, Menu,
        // PaidUsageOffer, DraftVisible, NeedsYou, Working.
        let mut pty = test_pty(
            ProviderKind::Claude,
            StubChild {
                exit_code: None,
                fail_try_wait: false,
            },
        );
        pty.screen
            .feed(samples::CLAUDE_ACCOUNT_COPY_QUESTION.as_bytes());
        assert_eq!(
            diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None).blocker,
            Some(SwitchAttemptBlocker::AccountCopy)
        );

        pty.screen.feed(samples::CLAUDE_FOLDER_QUESTION.as_bytes());
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::FolderQuestion));
        assert_eq!(diag.screen, SwitchScreenState::FolderTrustDialog);

        pty.screen.feed(samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        assert_eq!(
            diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None).blocker,
            Some(SwitchAttemptBlocker::ApprovalPrompt)
        );

        let mut agy = test_pty(
            ProviderKind::Antigravity,
            StubChild {
                exit_code: None,
                fail_try_wait: false,
            },
        );
        agy.screen
            .feed(samples::ANTIGRAVITY_COMMAND_APPROVAL.as_bytes());
        let diag = diagnose_rejected_pty(&mut agy, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::ApprovalPrompt));
        assert_eq!(diag.screen, SwitchScreenState::CommandApprovalPrompt);

        let mut codex = test_pty(
            ProviderKind::Codex,
            StubChild {
                exit_code: None,
                fail_try_wait: false,
            },
        );
        codex.screen.feed(samples::CODEX_RECAP_CARD.as_bytes());
        assert_eq!(
            diagnose_rejected_pty(&mut codex, SwitchAttemptStage::Admission, None, None).blocker,
            Some(SwitchAttemptBlocker::RecapCard)
        );

        codex.screen.feed(samples::CODEX_RATE_WARNING.as_bytes());
        let diag = diagnose_rejected_pty(&mut codex, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::Dialog));
        assert_eq!(diag.screen, SwitchScreenState::RateLimitWarning);

        pty.screen.feed(
            b"\x1b[2J\x1b[H Choose theme\r\n\r\n \xe2\x9d\xaf 1. Dark\r\n   2. Light\r\n\r\n Enter to confirm \xc2\xb7 Esc to cancel",
        );
        assert_eq!(
            diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None).blocker,
            Some(SwitchAttemptBlocker::Menu)
        );

        pty.screen.feed(samples::CLAUDE_LIMIT_MENU.as_bytes());
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::PaidUsageOffer));
        assert_eq!(diag.screen, SwitchScreenState::LimitDialog);

        let draft_frame = samples::CLAUDE_IDLE.replace("❯ \r\n", "❯ keep this draft\r\n");
        pty.screen.feed(draft_frame.as_bytes());
        assert_eq!(
            diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None).blocker,
            Some(SwitchAttemptBlocker::DraftVisible)
        );

        pty.screen.feed(samples::CLAUDE_WORKING.as_bytes());
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::Working));
        assert_eq!(diag.screen, SwitchScreenState::Working);

        // Native NeedsYou takes priority over Working and PreCommit flags.
        let mut reported = ReportedStatuses::default();
        reported.update(vapor_vt::StatusReport::from_vapor(
            ProgramStatus::Blocked,
            "Waiting for confirmation",
        ));
        pty.reported = Some(reported);
        assert_eq!(
            diagnose_rejected_pty(
                &mut pty,
                SwitchAttemptStage::PreCommit,
                Some(false),
                Some(false),
            )
            .blocker,
            Some(SwitchAttemptBlocker::NeedsYou)
        );
        pty.reported = None;

        // 5. PreCommit OutputBehind beats NotReady.
        pty.screen.feed(samples::CLAUDE_IDLE.as_bytes());
        pty.opening_history = Some((0, 0));
        let diag = diagnose_rejected_pty(
            &mut pty,
            SwitchAttemptStage::PreCommit,
            Some(false),
            Some(false),
        );
        assert!(diag.opening_history);
        assert_eq!(diag.screen, SwitchScreenState::EmptyInputBox);
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::OutputBehind));

        let diag = diagnose_rejected_pty(
            &mut pty,
            SwitchAttemptStage::PreCommit,
            Some(false),
            Some(true),
        );
        assert_eq!(diag.blocker, Some(SwitchAttemptBlocker::NotReady));

        // Ready idle screen at Admission has no blocker.
        let diag = diagnose_rejected_pty(&mut pty, SwitchAttemptStage::Admission, None, None);
        assert_eq!(diag.blocker, None);
    }

    #[test]
    fn emit_switch_attempt_rejected_forwards_event_with_applied_diagnostics() {
        let config = RunnerConfig::new(ProviderKind::Claude, "/tmp/example");
        let (tx, rx) = mpsc::channel();
        let runner = PtySessionRunner::new(config, crate::client::LocalPoolStore::in_memory())
            .with_event_callback(move |event| {
                let _ = tx.send(event);
            });
        let diag = AttemptDiagnostics {
            opening_history: true,
            screen: SwitchScreenState::EmptyInputBox,
            blocker: Some(SwitchAttemptBlocker::OutputBehind),
            has_text: true,
            frame_complete: true,
            drawn_since_resize: true,
            exit_code: None,
        };
        let attempt = diag.apply(SwitchAttemptRejected {
            session_id: SessionId("s1".into()),
            swap_epoch: SwapEpoch(0),
            attempt: 1,
            from_account: AccountId("claude:a".into()),
            from_provider: ProviderKind::Claude,
            account_id: AccountId("claude:b".into()),
            provider: ProviderKind::Claude,
            stage: SwitchAttemptStage::PreCommit,
            reason: SwitchAttemptReason::DidNotStart,
            question: None,
            elapsed_ms: 150,
            at_secs: 1234,
            same_conversation: Some(true),
            opening_history: None,
            screen: None,
            blocker: None,
            has_text: None,
            frame_complete: None,
            drawn_since_resize: None,
            exit_code: None,
        });
        runner.emit_switch_attempt_rejected(attempt.clone());
        assert_eq!(
            rx.try_recv().unwrap(),
            PoolEvent::SwitchAttemptRejected(attempt)
        );
    }
}
