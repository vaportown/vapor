// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One outstanding editor write per client. The PTY loop keeps servicing
//! output, permissions and human input between attempts.

use super::*;
use crate::autopilot::{TEXT_WAITS, enter_pause};
use vapor_providers::interrupted::{HandoffProgress, handoff_progress, handoff_queued};

const SECOND: Duration = Duration::from_secs(1);
pub(super) use crate::shared::HANDOFF_DEADLINE as DEADLINE;
const PERSON_QUIET: Duration = Duration::from_millis(crate::autopilot::INBOX_PERSON_QUIET_MS);
const TAKEN_OVER: &str = "You took over the editor. Check the draft before continuing.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Own,
    Handoff,
    Queued,
}

pub(super) struct Keeper {
    pub(super) kind: Kind,
    handoff_id: Option<String>,
    pub(super) rest: VecDeque<QueuedPrompt>,
    queued: Option<QueuedPrompt>,
    checked: Option<(stage::TranscriptRevision, bool)>,
    line: String,
    generation: u64,
    since_ms: u64,
    expires: Instant,
    next: Instant,
    retry: Instant,
    retries: usize,
    pasted_on: Option<Instant>,
    first_record: Option<vapor_proto::TranscriptWatermark>,
    pub(super) entered: bool,
    empty: Option<Instant>,
    /// Since when the text has stood in the editor.
    shown: Option<Instant>,
    /// We asked Codex to repaint a missing draft after the switch.
    redraw_requested: bool,
    repeated: bool,
    expired: bool,
    dismissed_offer: bool,
}

enum Receipt {
    Found,
    Missing(stage::TranscriptRevision),
    NoRecordYet,
    Unknown,
}

impl Receipt {
    fn allows_repeat(&self, reader: &FailureReader) -> bool {
        match self {
            Self::Missing(revision) => revision.unchanged(),
            // A first turn can create its own log. Check for a newly
            // published file again at the writer lock.
            Self::NoRecordYet => match reader.provider {
                ProviderKind::Grok => false, // A busy Grok writer can publish late.
                ProviderKind::Claude => reader.named_claude_path().is_none(),
                ProviderKind::Antigravity => {
                    reader
                        .named_antigravity_file("transcript_full.jsonl")
                        .is_none()
                        && reader.named_antigravity_file("transcript.jsonl").is_none()
                }
                ProviderKind::Codex => {
                    reader.probe.is_none() && reader.last_verified_codex.is_none()
                }
            },
            Self::Found | Self::Unknown => false,
        }
    }
}

impl Keeper {
    pub(super) fn new(kind: Kind, text: &str, generation: u64, now: Instant) -> Self {
        Self {
            kind,
            handoff_id: None,
            queued: None,
            checked: None,
            line: typed_input::join_lines(text),
            generation,
            since_ms: unix_ms(SystemTime::now()),
            expires: now + DEADLINE,
            next: now,
            retry: now,
            retries: 0,
            pasted_on: None,
            first_record: None,
            entered: false,
            empty: None,
            shown: None,
            redraw_requested: false,
            repeated: false,
            expired: false,
            dismissed_offer: false,
            rest: VecDeque::new(),
        }
    }

    /// A click can end automatic continuation while delivery still waits.
    /// Keep the file with the text it belongs to. A native resume has no file.
    pub(super) fn handoff(text: &str, id: Option<&str>, generation: u64, now: Instant) -> Self {
        let mut keep = Self::new(Kind::Handoff, text, generation, now);
        keep.handoff_id = id.map(str::to_owned);
        keep
    }

    /// For a message that a further switch has to hand on until it has been sent.
    pub(super) fn message(prompt: QueuedPrompt, generation: u64, now: Instant) -> Self {
        let mut keep = Self::new(Kind::Queued, &prompt.text, generation, now);
        keep.queued = Some(prompt);
        keep
    }

    /// Whether nothing of one of the person's own messages is in the client yet. A key doesn't
    /// touch it. It waits for an empty editor.
    pub(super) fn unsent(&self) -> bool {
        self.kind == Kind::Queued && self.pasted_on.is_none()
    }

    fn handoff_timed_out(&self) -> bool {
        self.kind == Kind::Handoff && self.expired
    }

    pub(super) fn draft_is_current(&self, client: &LivePty) -> bool {
        self.kind == Kind::Handoff
            && !self.entered
            && client.screen.frame_complete()
            && client.screen.drawn_since_resize()
            && client.delivery_refusal(true, false).is_none()
            && client.shows_complete_prompt(&self.line)
    }

    fn awaiting_first_enter(&self, generation: u64) -> bool {
        self.kind == Kind::Handoff
            && self.pasted_on.is_some()
            && !self.entered
            && !self.expired
            && self.generation == generation
    }

    /// A replacement can redraw as it becomes visible. The reader may
    /// still be waiting to publish that frame. Start the quiet interval
    /// after the switch so the earlier private paste cannot consume it.
    pub(super) fn revealed(&mut self, generation: u64, now: Instant, pace: &Pace) {
        if self.awaiting_first_enter(generation) {
            self.next = self.next.max(now + pace.enter_delay.max(POLL_INTERVAL * 2));
        }
    }

    /// The startup card can arrive after the swap. Only the untouched
    /// handoff awaiting its first Enter can close it.
    pub(super) fn recap_over_draft(&self, client: &LivePty, generation: u64) -> bool {
        self.awaiting_first_enter(generation) && client.handoff_recap(Some(&self.line))
    }

    /// A lost resize can leave the terminal waiting for a frame. A torn
    /// status line can hide the editor or look like part of our draft.
    fn unreadable_editor(
        &self,
        client: &LivePty,
        input: MenuSelection<'_>,
        view: &ScreenView,
    ) -> bool {
        if client.provider != ProviderKind::Codex
            || !self.awaiting_first_enter(input.generation)
            || client.redraw_restore.is_some()
            || client.skip_handoff
            || client.looks.on()
            || input.router.has_draft()
            || view.dialog.is_some()
        {
            return false;
        }
        if !client.screen.drawn_since_resize() {
            return true;
        }
        matches!(
            view.classification,
            ScreenClassification::Codex(CodexState::Unknown)
        ) && (!shows_draft(vapor_vt::ProviderKind::Codex, &client.screen)
            || vapor_vt::classify::codex_draft_above_partial_status(&client.screen, &self.line))
    }

    fn matches_editor(&self, client: &LivePty) -> bool {
        if self.kind == Kind::Handoff {
            client.shows_complete_prompt(&self.line)
        } else {
            client.shows_prompt(&self.line)
        }
    }

    fn timeout_notice(&self, dir: &Path) -> String {
        if self.unsent() {
            return "A message waits here. Vapor types it once the editor is empty.".into();
        }
        if self.kind != Kind::Handoff {
            return vapor_proto::MESSAGE_TIMEOUT.into();
        }
        let action = if self.entered {
            "Vapor pressed Enter. Check the last turn and draft."
        } else if self.pasted_on.is_some() {
            "Vapor didn't press Enter. Check the draft."
        } else {
            "Vapor didn't paste the text."
        };
        let detail = format!("{} {action}", vapor_proto::HANDOFF_TIMEOUT);
        let Some(id) = &self.handoff_id else {
            return detail;
        };
        let path = stage::handoff_json_path(dir, id);
        let file = crate::shared::handoff_label(&path);
        if self.pasted_on.is_some() {
            format!("{detail} If missing, ask for a recap of {file}")
        } else {
            format!("{detail} Ask for a recap of {file}")
        }
    }

    pub(super) fn settle(&mut self, delay: Duration) {
        self.next += delay;
    }

    pub(super) fn wrote(&mut self, pasted_on: Option<Instant>, entered: bool, now: Instant) {
        if let Some(screen) = pasted_on {
            if self.unsent() {
                // From here on the client has ten minutes to take it.
                self.expires = now + DEADLINE;
                self.expired = false;
            }
            self.repeated |= self.pasted_on.replace(screen).is_some();
        }
        self.entered |= entered;
        self.empty = None;
        if entered {
            // Delivery can pump several frames before it returns.
            let now = now.max(Instant::now());
            let mut pause = enter_pause(self.retries);
            if self.redraw_requested {
                // Codex can wait two seconds for a cursor position report
                // after the resize. Let it read the first Enter before retrying.
                pause = pause.max(SECOND * 3);
            }
            self.retry = now + pause;
            self.retries += 1;
        }
    }

    // Compare with the first stable tail seen after this paste. A new
    // writer or a timestamp change alone tells us nothing about the editor.
    fn record_grew(&mut self, receipt: &Receipt) -> bool {
        let Receipt::Missing(revision) = receipt else {
            return false;
        };
        let current = &revision.watermark;
        let first = self.first_record.get_or_insert_with(|| current.clone());
        current.path == first.path
            && current.inode == first.inode
            && current.byte_len > first.byte_len
    }

    /// Whether [`Self::waiting`] would hand out a prompt.
    pub(super) fn waits(&self) -> bool {
        !self.rest.is_empty() || (!self.entered && self.queued.is_some())
    }

    pub(super) fn waiting(mut self) -> VecDeque<QueuedPrompt> {
        if !self.entered
            && let Some(current) = self.queued
        {
            self.rest.push_front(current);
        }
        self.rest
    }

    fn receipt(&mut self, reader: &mut FailureReader, output: Instant) -> Receipt {
        let Some(path) = reader.conversation_for_completed_turn(output) else {
            // A pending scan or a vanished writer is not a new conversation.
            return if self.checked.is_none()
                && reader.probe.is_none()
                && reader.last_verified_codex.is_none()
                && !reader.agy_scan_blocked
                && reader.agy_pending_full.borrow().is_none()
            {
                Receipt::NoRecordYet
            } else {
                Receipt::Unknown
            };
        };
        if reader.provider == ProviderKind::Antigravity {
            let full = path.with_file_name("transcript_full.jsonl");
            // The preview can shorten or omit user messages. Only the full
            // record can justify sending text again.
            let receipt = self.inspect(reader.provider, &full);
            if matches!(receipt, Receipt::Found) {
                return receipt;
            }
            return match self.inspect(reader.provider, &path) {
                Receipt::Found => Receipt::Found,
                _ => receipt,
            };
        }
        let receipt = self.inspect(reader.provider, &path);
        if matches!(receipt, Receipt::Missing(_))
            && reader.provider == ProviderKind::Codex
            && reader.tree_path.as_ref() != Some(&path)
        {
            // A closed writer can confirm a request but cannot prove absence.
            return Receipt::Unknown;
        }
        receipt
    }

    fn inspect(&mut self, provider: ProviderKind, path: &Path) -> Receipt {
        let Ok(revision) = stage::TranscriptRevision::read(path) else {
            return Receipt::Unknown;
        };
        // A quiet terminal can wait ten minutes. Parse an unchanged log once.
        if let Some((last, complete)) = &self.checked
            && last == &revision
        {
            return if *complete {
                Receipt::Missing(revision)
            } else {
                Receipt::Unknown
            };
        }
        // A burst of tool output can push the receipt beyond the usual
        // tail between polls. Cover new bytes without rereading old turns.
        let current = &revision.watermark;
        let appended = self
            .first_record
            .as_ref()
            .filter(|first| first.path == current.path && first.inode == current.inode)
            .map_or(0, |first| current.byte_len.saturating_sub(first.byte_len));
        const MAX_WINDOW: usize = 4 * 1024 * 1024;
        let window = appended.clamp(DEFAULT_TAIL_BYTES as u64, MAX_WINDOW as u64) as usize;
        let Ok(mut records) = read_tail(path, window) else {
            return Receipt::Unknown;
        };
        // read_tail drops a leading fragment. One tool result can fill
        // the entire window, leaving no complete rows at all.
        if records.is_empty() && current.byte_len > window as u64 && window < MAX_WINDOW {
            let Ok(wider) = read_tail(path, MAX_WINDOW) else {
                return Receipt::Unknown;
            };
            records = wider;
        }
        // Even an incomplete tail can confirm a request. It cannot
        // authorize another paste if we missed part of a new write.
        let mut complete = (current.byte_len == 0 || !records.is_empty())
            && records.len() as u64 >= appended
            && !records.contains('\u{fffd}');
        for row in records.split_inclusive('\n').rev() {
            let value = serde_json::from_str::<serde_json::Value>(row).unwrap_or_default();
            if !row.ends_with('\n') || !value["type"].is_string() {
                complete = false;
                continue;
            }
            if handoff_progress(provider, row, &self.line, self.since_ms)
                == HandoffProgress::PromptOnly
                || handoff_queued(&value, &self.line, self.since_ms)
            {
                return Receipt::Found;
            }
        }
        if !revision.unchanged() {
            return Receipt::Unknown;
        }
        self.checked = Some((revision.clone(), complete));
        if complete {
            Receipt::Missing(revision)
        } else {
            Receipt::Unknown
        }
    }

    pub(super) fn advance(self, client: &mut LivePty, now: Instant) {
        client.blocked_handoff = None;
        client.keeper = self.behind(now);
    }

    /// The messages behind this one. They wait for their turn, whatever became of it.
    fn behind(mut self, now: Instant) -> Option<Box<Self>> {
        let next = self.rest.pop_front()?;
        let mut queued = Self::message(next, self.generation, now);
        queued.rest = self.rest;
        queued.next = now + SECOND;
        Some(Box::new(queued))
    }

    fn give_up(self, client: &mut LivePty, message: &str, now: Instant) -> Update {
        client.blocked_handoff = Some(BlockedHandoff {
            since: Instant::now(),
            kind: AttentionKind::Error,
            message: message.into(),
        });
        client.keeper = self.behind(now);
        Update::Notice
    }

    /// Ends a delivery that the person, a setting, or the rules for typed text stopped.
    pub(super) fn stopped(
        mut self,
        delivery: PromptDelivery,
        client: &mut LivePty,
        now: Instant,
    ) -> Update {
        if self.unsent() && matches!(delivery, PromptDelivery::PersonTook { typed: false }) {
            client.keeper = Some(Box::new(self));
            return Update::Waiting;
        }
        let paused = matches!(delivery, PromptDelivery::Paused { .. });
        client.blocked_handoff = delivery.blocked(&client.account.label, false);
        if !paused {
            client.keeper = self.behind(now);
        } else if let Some(notice) = &mut client.blocked_handoff {
            // Vapor types nothing here for as long as the setting is off.
            notice.note_skipped_prompts(self.rest.make_contiguous(), 2);
        }
        Update::Notice
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Update {
    Waiting,
    Redraw,
    Enter(Kind),
    Accepted(Kind),
    Notice,
}

impl LivePty {
    pub(super) fn show_saved_handoff(
        &self,
        host: &mut impl Write,
        dir: &Path,
        id: &str,
    ) -> Result<(), String> {
        // Timeouts already name the file in Needs you and on the idle screen.
        if self
            .keeper
            .as_deref()
            .is_some_and(Keeper::handoff_timed_out)
        {
            return Ok(());
        }
        let path = stage::handoff_json_path(dir, id);
        writeln!(
            host,
            "\r\n[vapor] Resume from the handoff file at {}\r",
            path.to_string_lossy().escape_debug()
        )
        .and_then(|()| self.paint_screen(host))
        .map_err(|e| format!("failed to show the saved handoff: {e}"))
    }

    /// On the alternate screen a line followed by paint_screen disappears. Use
    /// a blank row on the host, leaving the editor and the child's input alone.
    pub(super) fn show_handoff_notice(
        &self,
        view: &ScreenView,
        notice: &mut renewal::SwitchNotice,
        host: &mut impl Write,
    ) -> io::Result<()> {
        use vapor_home::view::CellWidth;
        if let Some(blocked) = &self.blocked_handoff
            && self
                .keeper
                .as_deref()
                .is_some_and(Keeper::handoff_timed_out)
            && view.at_empty_prompt
            && !view.asks()
            && !view.agent_focus
            && view.approval.is_none()
            && !view.recap_card
            && !self.reserved()
            && !self.looks.on()
            && self.screen.frame_complete()
            && self.screen.drawn_since_resize()
        {
            let text = if blocked.message.width() + 3 <= self.screen.cols() {
                &blocked.message
            } else {
                "Handoff timed out. Open Needs you."
            };
            notice.show(host, &self.screen, self.looks.on(), text)
        } else {
            notice.clear(host, &self.screen)
        }
    }

    pub(super) fn keep_prompt(
        &mut self,
        host: &mut impl Write,
        input: MenuSelection<'_>,
        config: &RunnerConfig,
        reader: &mut FailureReader,
        view: &ScreenView,
        now: Instant,
    ) -> Result<Update, String> {
        let Some(mut pending) = self.keeper.take() else {
            return Ok(Update::Waiting);
        };
        let kind = pending.kind;
        let unsent = pending.unsent();
        if unsent && pending.generation != input.generation {
            pending.generation = input.generation;
            pending.next = now + PERSON_QUIET;
        }
        let generation = pending.generation;
        let untouched = || input.generation == generation && input.current();
        let touched = !untouched();
        if touched && unsent {
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }
        if touched && pending.expired {
            self.keeper = pending.behind(now);
            return Ok(Update::Waiting);
        }
        if touched && !pending.entered {
            return Ok(pending.give_up(self, TAKEN_OVER, now));
        }
        // The open agent can be working or have the very same words in its editor.
        // Wait for a fresh look at the conversation before accepting a turn or retrying Enter.
        if view.agent_focus {
            pending.empty = None;
            pending.shown = None;
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }
        // Never miss a brief working frame between timed editor checks.
        let complete = self.screen.frame_complete() && self.screen.drawn_since_resize();
        let working = self.turn_activity() == SessionActivity::Working
            || (complete && at_work(view.classification));
        let typed = pending.pasted_on.is_some();
        // A resumed client also works for a moment without a turn. Work is a receipt only after
        // Enter or the notice below, and once the text has left the editor.
        let sent = kind == Kind::Own
            || (pending.entered || typed && pending.expired)
                && vapor_vt::prompt_echo_while_working(
                    to_vt_provider(self.provider),
                    &self.screen,
                    &pending.line,
                )
                .is_none();
        if sent
            && working
            // A named job can keep the client busy without accepting this prompt.
            && self.work_is_foreground(view)
            && complete
            && view.dialog.is_none()
            && is_limit_state(view.classification).is_none()
            && !offers_paid_usage(&self.screen)
        {
            pending.advance(self, now);
            return Ok(Update::Accepted(kind));
        }
        if now < pending.next {
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }
        pending.next = now + SECOND;
        if working && !(typed && sent) || !typed && input.router.has_draft() {
            // Text can wait for the end of a long turn, and a message for the person's own words.
            pending.expires = now + DEADLINE;
        }
        let receipt = if typed {
            pending.receipt(reader, self.last_change)
        } else {
            Receipt::Unknown
        };
        if matches!(receipt, Receipt::Found) {
            pending.advance(self, now);
            return Ok(Update::Accepted(kind));
        }
        let grew = pending.record_grew(&receipt);
        if now >= pending.expires && !pending.expired {
            pending.expired = true;
            self.blocked_handoff = Some(BlockedHandoff {
                since: Instant::now(),
                kind: AttentionKind::Error,
                message: pending.timeout_notice(&config.handoff_dir),
            });
            self.keeper = Some(pending);
            return Ok(Update::Notice);
        }
        if touched {
            // Vapor pressed Enter before this key. The client has the text, unless it stands in
            // the editor or doesn't come into the record.
            let left = now >= pending.retry && self.shows_prompt(&pending.line)
                || now >= pending.retry + SECOND * 20 && matches!(receipt, Receipt::Missing(_));
            if complete && left {
                return Ok(pending.give_up(self, TAKEN_OVER, now));
            }
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }
        // A question that covers the editor comes first. The look below says again that the text
        // waits there.
        self.blocked_handoff.take_if(|notice| {
            matches!(
                notice.message.as_str(),
                TEXT_WAITS | vapor_proto::HANDOFF_WAITING
            )
        });
        if (pending.expired && !unsent)
            || working
            || !self.screen.frame_complete()
            // A cursor query can update the digest while the grid holds
            // rows from the temporary size. Wait for Codex to repaint them.
            || (pending.redraw_requested && (self.redraw_restore.is_some() || !self.screen.redrawn()))
            || !self.output_current()
            || self.reserved()
            || self.turn_activity() != SessionActivity::Idle
            || view.person_question()
            || view.approval.is_some()
            || view.folder_question.is_some()
            || view.account_copy.is_some()
            || view.recap_card
            || view.model_change
            || offers_paid_usage(&self.screen)
        {
            pending.empty = None;
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }

        // [limit.safe] If we lose sight of the draft after the switch,
        // ask for a fresh frame once. Never type to provoke a repaint.
        let echo = typed && complete && pending.matches_editor(self);
        if !echo && pending.unreadable_editor(self, input, view) {
            if pending.redraw_requested
                || now.saturating_duration_since(self.last_change) < SECOND * 2
            {
                self.keeper = Some(pending);
                return Ok(Update::Waiting);
            }
            pending.redraw_requested = true;
            self.keeper = Some(pending);
            return Ok(Update::Redraw);
        }
        if !complete {
            pending.empty = None;
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }

        if self.codex_model_offer() {
            // Escape is the only safe key here. Wait for a new editor frame
            // even when the client takes a long time to remove the picker.
            pending.empty = None;
            if !pending.dismissed_offer
                && self.handoff_allowed(host, config.answer_status_query)? == Allowed::Yes
            {
                pending.dismissed_offer = self
                    .send_keys_if(b"\x1b", || {
                        untouched() && !input.router.has_draft() && self.codex_model_offer()
                    })
                    .map_err(|e| format!("failed to dismiss the Codex model offer: {e}"))?;
            }
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }

        // An earned reset can leave the old refusal above a real editor.
        // Only a continuation authorized by that reset may use it.
        if kind == Kind::Own && !typed && self.can_continue(view) {
            if now.saturating_duration_since(self.last_change) < config.pace.output_quiet {
                self.keeper = Some(pending);
                return Ok(Update::Waiting);
            }
            let entered = self.send_continuation(host, input, config)?;
            pending.wrote(self.paste_screen.take(), entered, now);
            if self.blocked_handoff.is_some() {
                return Ok(Update::Notice);
            }
            pending.dismissed_offer = false;
            self.keeper = Some(pending);
            return Ok(if entered {
                Update::Enter(kind)
            } else {
                Update::Waiting
            });
        }
        if view.dialog.is_some()
            || is_limit_state(self.editor_state()).is_some()
            || (self.provider == ProviderKind::Codex
                && vapor_vt::codex_editor(&self.screen.visible_lines())
                    == Some(vapor_vt::CodexEditor::Drawing))
        {
            pending.empty = None;
            self.keeper = Some(pending);
            return Ok(Update::Waiting);
        }

        let provider = to_vt_provider(self.provider);
        let clear = view.at_empty_prompt
            && !shows_draft(provider, &self.screen)
            && (kind != Kind::Own || self.can_continue(view));
        if clear || echo {
            self.blocked_handoff = None;
            pending.dismissed_offer = false;
        }
        if !clear {
            pending.empty = None;
        }
        pending.shown = echo.then(|| pending.shown.unwrap_or(now));
        if let Some(since) = pending.shown {
            // The ten minutes are for text that is gone without a trace.
            pending.expires = now + DEADLINE;
            if now - since >= config.pace.text_waits {
                self.blocked_handoff = Some(BlockedHandoff {
                    since: Instant::now(),
                    kind: AttentionKind::Error,
                    message: if kind == Kind::Handoff {
                        vapor_proto::HANDOFF_WAITING.into()
                    } else {
                        TEXT_WAITS.into()
                    },
                });
            }
        }
        let mut result = Update::Waiting;
        if echo && now >= pending.retry {
            if self.handoff_allowed(host, config.answer_status_query)? == Allowed::Yes
                && self.write_handoff_part(
                    b"\r",
                    host,
                    config.answer_status_query,
                    config.pace.enter_delay,
                    |pty| {
                        untouched()
                            && !pty.reserved()
                            && pty.screen.frame_complete()
                            && pty.screen.drawn_since_resize()
                            && !matches!(&receipt, Receipt::Missing(rev) if !rev.unchanged())
                            && pending.matches_editor(pty)
                            && pty.delivery_refusal(true, false).is_none()
                    },
                )?
            {
                pending.wrote(None, true, now);
                result = Update::Enter(kind);
            }
        } else if !echo
            && shows_draft(provider, &self.screen)
            // Codex can draw a paste size instead of the words. Neither
            // Enter nor a change of ownership follows from that label.
            && !(self.provider == ProviderKind::Codex
                && self.screen.visible_lines().iter().any(|row| {
                    let trimmed = row.trim_start();
                    trimmed.starts_with("› [Pasted Content ")
                        || trimmed.starts_with("» [Pasted Content ")
                }))
            && (!typed
                || vapor_vt::classify::prompt_progress(provider, &self.screen, &pending.line)
                    .is_none())
        {
            // The person's own words stand there. A message that isn't sent yet waits for them.
            if !unsent {
                let changed = "The editor changed. Review the draft before continuing.";
                return Ok(pending.give_up(self, changed, now));
            }
        } else if clear {
            let empty = *pending.empty.get_or_insert(now);
            // An idle editor can still have the first paste waiting in its input queue.
            let repeat = pending
                .pasted_on
                .is_some_and(|screen| self.last_change != screen || grew)
                && !pending.repeated
                && !pending.redraw_requested
                && now.duration_since(empty) >= SECOND * 20;
            if !typed || repeat && receipt.allows_repeat(reader) {
                let enters = self.enters_written.get();
                let delivery = self.deliver_prompt(
                    &pending.line,
                    host,
                    &config.pace,
                    config.answer_status_query,
                    || !untouched() || (repeat && !receipt.allows_repeat(reader)),
                )?;
                let entered = self.enters_written.get() != enters;
                pending.wrote(self.paste_screen.take(), entered, now);
                if repeat && matches!(delivery, PromptDelivery::PersonTook { .. }) && untouched() {
                    // A record changed between the check and the writer lock.
                    // Re-read it on the next tick before making another decision.
                    self.keeper = Some(pending);
                    return Ok(Update::Waiting);
                }
                if matches!(
                    delivery,
                    PromptDelivery::Paused { .. }
                        | PromptDelivery::Refused(_)
                        | PromptDelivery::PersonTook { .. }
                ) {
                    return Ok(pending.stopped(delivery, self, now));
                }
                if entered {
                    result = Update::Enter(kind);
                }
            }
        }
        self.keeper = Some(pending);
        Ok(result)
    }
}
