// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One outstanding editor write per client. The PTY loop keeps servicing
//! output, permissions and human input between attempts.

use super::*;
use vapor_providers::interrupted::{HandoffProgress, handoff_progress};

const SECOND: Duration = Duration::from_secs(1);
pub(super) const DEADLINE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Own,
    Handoff,
    Queued,
}

pub(super) struct Keeper {
    pub(super) kind: Kind,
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
    repeated: bool,
    expired: bool,
    dismissed_offer: bool,
}

enum Receipt {
    Found,
    Missing(stage::TranscriptRevision),
    Unknown,
}

impl Keeper {
    pub(super) fn new(kind: Kind, text: &str, generation: u64, now: Instant) -> Self {
        Self {
            kind,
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
            repeated: false,
            expired: false,
            dismissed_offer: false,
            rest: VecDeque::new(),
        }
    }

    pub(super) fn settle(&mut self, delay: Duration) {
        self.next += delay;
    }

    pub(super) fn wrote(&mut self, pasted_on: Option<Instant>, entered: bool, now: Instant) {
        if let Some(screen) = pasted_on {
            self.repeated |= self.pasted_on.replace(screen).is_some();
        }
        self.entered |= entered;
        self.empty = None;
        if entered {
            // Delivery can pump several frames before it returns.
            let now = now.max(Instant::now());
            let delay = [1, 3, 10, 30].get(self.retries).copied().unwrap_or(60);
            self.retry = now + Duration::from_secs(delay);
            self.retries += 1;
        }
    }

    // Compare with the first complete record seen after this paste. A new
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
            return Receipt::Unknown;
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
        let Ok(records) = read_tail(path, DEFAULT_TAIL_BYTES) else {
            return Receipt::Unknown;
        };
        // A positive match in a bounded tail suffices. Only a complete,
        // well-formed, stable log can prove that the paste was lost.
        let mut complete =
            records.len() as u64 == revision.watermark.byte_len && !records.contains('\u{fffd}');
        for row in records.split_inclusive('\n') {
            if !row.ends_with('\n')
                || !serde_json::from_str::<serde_json::Value>(row)
                    .is_ok_and(|v| v["type"].is_string())
            {
                complete = false;
                continue;
            }
            if handoff_progress(provider, row, &self.line, self.since_ms)
                == HandoffProgress::PromptOnly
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

    pub(super) fn advance(mut self, client: &mut LivePty, now: Instant) {
        client.blocked_handoff = None;
        if let Some(next) = self.rest.pop_front() {
            let mut queued = Self::new(Kind::Queued, &next.text, self.generation, now);
            queued.queued = Some(next);
            queued.rest = self.rest;
            queued.next = now + SECOND;
            client.keeper = Some(Box::new(queued));
        }
    }

    fn notice(&mut self, client: &mut LivePty, message: &str) {
        let mut notice = BlockedHandoff {
            since: Instant::now(),
            kind: AttentionKind::Error,
            message: message.into(),
        };
        notice.note_skipped_prompts(self.rest.make_contiguous(), 2);
        client.blocked_handoff = Some(notice);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Update {
    Waiting,
    Enter(Kind),
    Accepted(Kind),
    Notice,
}

impl LivePty {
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
        let generation = pending.generation;
        let untouched = || input.generation == generation && input.current();
        if !untouched() {
            if pending.expired {
                return Ok(Update::Waiting);
            }
            pending.notice(
                self,
                "You took over the editor. Check the draft before continuing.",
            );
            return Ok(Update::Notice);
        }
        // Never miss a brief working frame between timed editor checks.
        let complete = self.screen.frame_complete() && self.screen.drawn_since_resize();
        let working = self.native_activity() == SessionActivity::Working
            || (complete && at_work(view.classification));
        let typed = pending.pasted_on.is_some();
        if (typed || kind == Kind::Own)
            && working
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
            pending.notice(self, "Vapor couldn't confirm delivery after ten minutes. Check the last turn and the draft before continuing.");
            self.keeper = Some(pending);
            return Ok(Update::Notice);
        }
        if pending.expired
            || working
            || !complete
            || !self.output_current()
            || self.reserved()
            || self.native_activity() != SessionActivity::Idle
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

        if self.codex_model_offer() {
            // Escape is the only safe key here. Wait for a new editor frame
            // even when the client takes a long time to remove the picker.
            pending.empty = None;
            if !pending.dismissed_offer && self.handoff_allowed(host, config.answer_status_query)? {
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

        self.blocked_handoff = None;
        let provider = to_vt_provider(self.provider);
        let echo = typed && self.shows_prompt(&pending.line);
        let clear = view.at_empty_prompt
            && !shows_draft(provider, &self.screen)
            && (kind != Kind::Own || self.can_continue(view));
        if clear || echo {
            pending.dismissed_offer = false;
        }
        if !clear {
            pending.empty = None;
        }
        let mut result = Update::Waiting;
        if echo && now >= pending.retry {
            if self.handoff_allowed(host, config.answer_status_query)?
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
                            && pty.shows_prompt(&pending.line)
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
            && !(self.provider == ProviderKind::Codex && self.screen.visible_lines().iter()
                .any(|row| row.trim_start().starts_with("› [Pasted Content ")))
            && (!typed
                || vapor_vt::classify::prompt_progress(provider, &self.screen, &pending.line)
                    .is_none())
        {
            pending.notice(
                self,
                "The editor changed. Review the draft before continuing.",
            );
            return Ok(Update::Notice);
        } else if clear {
            let empty = *pending.empty.get_or_insert(now);
            // An idle editor can still have the first paste waiting in its input queue.
            let repeat = pending
                .pasted_on
                .is_some_and(|screen| self.last_change != screen || grew)
                && !pending.repeated
                && now.duration_since(empty) >= SECOND * 20;
            if !typed || repeat && matches!(&receipt, Receipt::Missing(rev) if rev.unchanged()) {
                let enters = self.enters_written.get();
                let delivery = self.deliver_prompt(
                    &pending.line,
                    host,
                    &config.pace,
                    config.answer_status_query,
                    || {
                        !untouched()
                            || (repeat
                                && !matches!(&receipt, Receipt::Missing(rev) if rev.unchanged()))
                    },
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
                    self.blocked_handoff = delivery.blocked(&self.account.label, false);
                    return Ok(Update::Notice);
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
