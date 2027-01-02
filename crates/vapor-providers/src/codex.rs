// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! OpenAI Codex CLI provider adapter (`codex` CLI + `CODEX_HOME` isolation).

mod rollout;
mod turn_status;
pub use rollout::{
    conversation_of, folder_of, last_written, named_conversation, on_the_screen, only_opens,
    place_conversation, saved_rollout, takes_value, without_folder,
};
pub(crate) use rollout::{newest_rollout, same_history};
pub(crate) use turn_status::turn_context;
pub use turn_status::{TurnStatus, turn_status};

use crate::stage::{
    HandoffAction, HandoffHistory, HandoffSource, TranscriptRevision as Revision,
    capture_watermark, generate_handoff_id, handoff_json_path, stage_file_atomic,
};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::SystemTime;
use vapor_core::contracts::{ProviderAdapter, SpawnSpec};
use vapor_proto::{AccountRecord, HandoffBundle, ProviderKind, PublicTurn, SessionId};

const MAX_RECENT_TURNS: usize = 20;

/// Without a prompt, Codex asks about a newer release before it opens. A move would never get
/// past that, so Vapor turns the question off and keeps Codex up to date itself. Of two values
/// Codex takes the later one, so these words go first, and the person's own win.
pub const NO_UPDATE_QUESTION: [&str; 2] = ["-c", "check_for_update_on_startup=false"];

/// Codex asks in which folder a conversation goes on when it was last in another one than this
/// client. Vapor opens it for the person, so it goes on in its own.
pub const STAYS_IN_ITS_FOLDER: [&str; 2] = ["-c", "tui.resume_cwd=\"session\""];

/// The setting in which Codex keeps the newer models that the person declined.
pub(crate) const DECLINED_MODELS: &str = "notice.model_migrations=";

/// Codex asks at its start whether to leave a model that has a newer one, in each login anew.
/// A client that starts out of sight can't ask, and the session keeps its model. The login's
/// own list names the newer ones.
#[must_use]
pub fn declines_newer_models(profile: &Path) -> Option<[String; 2]> {
    let list = fs::read(profile.join("models_cache.json")).ok()?;
    let list: serde_json::Value = serde_json::from_slice(&list).ok()?;
    let newer = list["models"].as_array()?.iter().filter_map(|model| {
        // TOML quotes a name as JSON does.
        let (old, new) = (&model["slug"], &model["upgrade"]["model"]);
        (old.is_string() && new.is_string()).then(|| format!("{old}={new}"))
    });
    let newer = newer.collect::<Vec<_>>().join(",");
    (!newer.is_empty()).then(|| ["-c".into(), format!("{DECLINED_MODELS}{{{newer}}}")])
}

/// Keep the current model when Codex approaches its usage limit.
pub const NO_MODEL_NUDGE: [&str; 2] = ["-c", "notice.hide_rate_limit_model_nudge=true"];

/// Provider adapter for OpenAI's Codex CLI.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexAdapter;

impl CodexAdapter {
    pub fn new() -> Self {
        Self
    }
}

/// Extracts public user/assistant conversation turns from a Codex rollout JSONL transcript.
///
/// Omits developer/system instructions, reasoning traces, and tool calls.
#[cfg(test)]
pub(crate) fn extract_public_turns(jsonl: &str, max_turns: usize) -> Vec<PublicTurn> {
    if max_turns == 0 {
        return Vec::new();
    }

    let mut turns = CodexHistory::new(max_turns);
    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        turns.record(&val);
    }
    turns.flush_replies();
    turns.public.finish().0
}

/// A short, complete log can contain the same disputed end as a clipped
/// one. Use the identical filter before walking backwards for its request.
pub(crate) fn decision_records(records: &str, replayed: bool) -> Option<std::borrow::Cow<'_, str>> {
    if !replayed {
        return Some(std::borrow::Cow::Borrowed(records));
    }
    let mut turns = CodexHistory::new(0);
    turns.review = Some(ReviewWindow::default());
    read_records(&mut turns, records.as_bytes()).ok()?;
    let window = turns.review?;
    (!turns.completions.disputed && !window.incomplete)
        .then_some(std::borrow::Cow::Owned(window.records))
}

/// Read one record at a time. A long session can occupy hundreds of MiB,
/// including single tool outputs larger than the public handoff.
fn read_public_turns(path: &Path) -> std::io::Result<CodexHistory> {
    let mut turns = CodexHistory::new(MAX_RECENT_TURNS);
    read_records(&mut turns, fs::File::open(path)?)?;
    turns.flush_replies();
    Ok(turns)
}

pub(crate) fn interrupted_history(path: &Path) -> Option<HandoffHistory> {
    if !crate::conversation::is_primary_codex_rollout(path) {
        return None;
    }
    let history = read_public_turns(path).ok()?;
    if history.completions.disputed || history.forms.pending() || history.active_prompt().is_none()
    {
        return None;
    }
    Some(history.public)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewRowKind {
    Keep,
    OrdinaryWork,
    Metadata,
}

// Keep a bounded sequence of whole records for decision readers. It
// may start only at the beginning of the file or at a real, independent
// exchange identified by the streaming reader. A replayed start or a
// carried form cannot move this boundary.
#[derive(Default)]
struct ReviewWindow {
    records: String,
    boundary: usize,
    // A start carrying an async form becomes independent only when a
    // new request arrives. Keep activity between the two records.
    carried_start: Option<usize>,
    first_answer: Option<usize>,
    last_work_start: Option<usize>,
    incomplete: bool,
}

impl ReviewWindow {
    fn invalidate(&mut self) {
        self.records.clear();
        self.boundary = 0;
        self.carried_start = None;
        self.first_answer = None;
        self.last_work_start = None;
        self.incomplete = true;
    }

    /// A replay can arrive without a start. Its end invalidates
    /// preceding fallback answers, including the other representation
    /// of the same message. Keep intervening activity and questions.
    fn reject_answer(&mut self) {
        if let Some(offset) = self.first_answer.take() {
            self.last_work_start = None;
            let suffix = self.records.split_off(offset);
            for line in suffix.split_inclusive('\n') {
                if serde_json::from_str(line).is_ok_and(|row| final_message(&row).is_none()) {
                    self.records.push_str(line);
                }
            }
        }
    }

    fn append(&mut self, line: &str, independent: bool, kind: ReviewRowKind) {
        if independent {
            if self.incomplete {
                self.invalidate();
            }
            self.carried_start = None;
            self.boundary = self.records.len();
            self.incomplete = false;
            self.last_work_start = None;
        }
        if self.incomplete && self.carried_start.is_none() {
            return;
        }
        if kind == ReviewRowKind::Metadata && self.last_work_start.is_some() {
            return;
        }
        if kind == ReviewRowKind::OrdinaryWork {
            if let Some(offset) = self.last_work_start.take() {
                self.records.truncate(offset);
            }
        } else {
            self.last_work_start = None;
        }
        if self.records.len() + line.len() > RECORD_LIMIT && self.boundary > 0 {
            self.records.drain(..self.boundary);
            self.carried_start = self
                .carried_start
                .and_then(|offset| offset.checked_sub(self.boundary));
            self.first_answer = self
                .first_answer
                .and_then(|offset| offset.checked_sub(self.boundary));
            self.boundary = 0;
        }
        if self.records.len() + line.len() > RECORD_LIMIT {
            self.thin();
            // Without room to spare, every row that follows would do this again.
            if self.records.len() + line.len() > RECORD_LIMIT / 4 * 3 {
                self.invalidate();
                return;
            }
        }
        if kind == ReviewRowKind::OrdinaryWork {
            self.last_work_start = Some(self.records.len());
        }
        self.records.push_str(line);
    }

    /// A turn of several days outgrows the window. Its requests, questions, and
    /// subagents stay, and so does everything new. What was said on the way goes.
    fn thin(&mut self) {
        let records = std::mem::take(&mut self.records);
        let recent = records.len().saturating_sub(RECORD_LIMIT / 4);
        let (carried, answer) = (self.carried_start, self.first_answer);
        let mut at = 0;
        // Either offset can also name the row that comes next, after the last one.
        for line in records.split_inclusive('\n').chain([""]) {
            if carried == Some(at) {
                self.carried_start = Some(self.records.len());
            }
            if answer == Some(at) {
                self.first_answer = Some(self.records.len());
            }
            let old = at < recent;
            at += line.len();
            if !old || !serde_json::from_str(line).is_ok_and(is_progress) {
                self.records.push_str(line);
            }
        }
    }
}

const RECORD_LIMIT: usize = 2 * 1024 * 1024;

/// Cut a picture or a sound that stands in a record. It says nothing about what
/// was asked or done, and a few of them outweigh the rest of a long turn.
fn drop_media(value: &mut Value) -> bool {
    match value {
        Value::String(text) => {
            const MARK: &str = ";base64,";
            let Some(at) = text.find(MARK).filter(|at| {
                text.starts_with("data:") && !text[..*at].contains(char::is_whitespace)
            }) else {
                return false;
            };
            let cut = text.len() > at + MARK.len();
            text.truncate(at + MARK.len());
            cut
        }
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |cut, item| drop_media(item) | cut),
        Value::Object(fields) => fields
            .values_mut()
            .fold(false, |cut, field| drop_media(field) | cut),
        _ => false,
    }
}

/// Keep the activity marker for ordinary work. Messages, questions and
/// subagent state need their own records, as do all exits after a refusal.
fn compact_review_row(row: &mut Value, ordinary_output: bool) -> ReviewRowKind {
    use ReviewRowKind::{Keep, Metadata, OrdinaryWork};
    fn retain_fields(value: &mut Value, keys: &[&str]) {
        if let Some(fields) = value.as_object_mut() {
            fields.retain(|key, _| keys.contains(&key.as_str()));
        }
    }

    let item = &row["payload"];
    match (row["type"].as_str(), item["type"].as_str()) {
        (Some("response_item"), Some("function_call_output")) if ordinary_output => {
            row["payload"]["output"] = Value::Null;
        }
        (Some("response_item"), Some("function_call")) => {
            if matches!(
                item["name"].as_str(),
                Some(
                    "request_user_input"
                        | "request_user_input_async"
                        | "followup_task"
                        | "spawn_agent"
                )
            ) {
                return Keep;
            }
            row["payload"]["arguments"] = Value::Null;
        }
        (
            Some("response_item"),
            Some("custom_tool_call" | "custom_tool_call_output" | "reasoning" | "web_search_call"),
        )
        | (Some("event_msg"), Some("exec_command_begin" | "exec_command_end")) => {
            retain_fields(
                &mut row["payload"],
                &["type", "turn_id", "call_id", "status"],
            );
        }
        (Some("event_msg"), Some("item_started" | "item_completed"))
            if matches!(
                item["item"]["type"].as_str(),
                Some(
                    "CommandExecution"
                        | "McpToolCall"
                        | "FileChange"
                        | "Reasoning"
                        | "DynamicToolCall"
                        | "WebSearch"
                        | "ImageView"
                        | "ImageGeneration"
                        | "Plan"
                        | "ContextCompaction"
                        | "Extension"
                )
            ) =>
        {
            // The refusal reader also needs both event times and the
            // command identity to verify a late background exit.
            retain_fields(
                &mut row["payload"]["item"],
                &["type", "id", "process_id", "status", "source"],
            );
        }
        (Some("response_item"), Some("message"))
            if matches!(item["role"].as_str(), Some("developer" | "system")) =>
        {
            row["payload"]["content"] = Value::Null;
            return Metadata;
        }
        (
            Some("event_msg"),
            Some("token_count" | "raw_response_completed" | "thread_settings_applied"),
        ) => {
            retain_fields(&mut row["payload"], &["type"]);
            return Metadata;
        }
        (
            Some(
                "compacted"
                | "world_state"
                | "token_usage_record"
                | "inter_agent_communication_metadata",
            ),
            _,
        ) => {
            row["payload"] = Value::Null;
            return Metadata;
        }
        _ => return Keep,
    }
    OrdinaryWork
}

/// What the agent did, said, or heard from another agent on the way to its answer.
fn is_progress(mut row: Value) -> bool {
    let item = &row["payload"];
    let answer = item["phase"] == "final_answer";
    match (row["type"].as_str(), item["type"].as_str()) {
        (Some("response_item"), Some("message")) if item["role"] == "assistant" => !answer,
        (Some("response_item" | "event_msg"), Some("agent_message")) => !answer,
        (Some("event_msg"), Some("item_started" | "item_completed"))
            if item["item"]["type"] == "AgentMessage" =>
        {
            true
        }
        _ => {
            let emptied = item["output"].is_null();
            compact_review_row(&mut row, emptied) != ReviewRowKind::Keep
        }
    }
}

fn read_records(turns: &mut CodexHistory, input: impl std::io::Read) -> std::io::Result<()> {
    use std::io::{BufRead, BufReader, Read};
    // An ordinary tool result can be much bigger than the decision
    // window, and so can the pictures of a request. Read one bounded row at a
    // time and keep the activity and timestamp, never its bulk output.
    // Question results stay intact.
    let limit = 32 * RECORD_LIMIT;
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(limit as u64 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() > limit {
            if !line.ends_with(b"\n") {
                reader.skip_until(b'\n')?;
            }
            if let Some(window) = &mut turns.review {
                window.invalidate();
            }
            continue;
        }
        let Ok(mut row) = serde_json::from_slice::<Value>(&line) else {
            if !line.iter().all(u8::is_ascii_whitespace)
                && let Some(window) = &mut turns.review
            {
                window.invalidate();
            }
            continue;
        };
        let cut = drop_media(&mut row);
        let mut kind = ReviewRowKind::Keep;
        if turns.review.is_some() {
            let ordinary_output = !turns.forms.expects_output(&row["payload"]);
            kind = compact_review_row(&mut row, ordinary_output);
        }
        if cut || kind != ReviewRowKind::Keep {
            line.clear();
            serde_json::to_writer(&mut line, &row)?;
            line.push(b'\n');
        }
        if turns.completed {
            // Never collapse rows across or after a completed turn.
            kind = ReviewRowKind::Keep;
        }
        if line.len() > RECORD_LIMIT {
            if let Some(window) = &mut turns.review {
                window.invalidate();
            }
            continue;
        }
        let text = std::str::from_utf8(&line)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        turns.record_line(&row, text, kind);
    }
    Ok(())
}

/// Session-local validation of a clipped Codex read. A repeated ID or a
/// pending form can precede the first visible record. Advance the same
/// reader used for the public handoff only over complete, appended rows.
/// No public transcript or side file is built for this check.
#[derive(Default)]
pub struct RolloutCheck {
    checked: Option<Box<CheckedRollout>>,
}

struct CheckedRollout {
    revision: Revision,
    history: CodexHistory,
    digest: [u8; 32],
}

impl RolloutCheck {
    /// A rejected error or cancellation can precede the bounded window.
    /// Keep that fact even when there is no complete turn to automate.
    pub(crate) fn rejects_refusal(&self, revision: &Revision) -> bool {
        self.checked.as_ref().is_some_and(|checked| {
            checked.revision == *revision && checked.history.completions.rejects_refusal()
        })
    }

    /// [`TurnStatus::waiting`](turn_status::TurnStatus::waiting) from the whole file, if this
    /// state of it was read.
    pub(crate) fn waiting(&self, revision: &Revision) -> Option<bool> {
        let checked = (self.checked.as_ref()).filter(|checked| checked.revision == *revision)?;
        Some(checked.history.forms.pending() || checked.history.completions.disputed)
    }

    pub(crate) fn current(&self, revision: &Revision) -> std::task::Poll<Option<&str>> {
        use std::task::Poll;
        let Some(checked) = self
            .checked
            .as_ref()
            .filter(|old| old.revision == *revision)
        else {
            return Poll::Pending;
        };
        let history = &checked.history;
        let Some(window) = &history.review else {
            return Poll::Ready(None);
        };
        if history.completions.disputed
            || window.incomplete
            || (history.forms.pending() && !turn_status(&window.records).has_pending_question)
        {
            return Poll::Ready(None);
        }
        Poll::Ready(Some(&window.records))
    }

    /// Reuse parsed history only if the entire previous prefix is
    /// unchanged. A log can be rewritten and regrow between polls.
    /// Check the bytes off the input loop, parse only the appended rows.
    pub fn refresh(&mut self, path: &Path) -> std::io::Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek};
        let previous = self.checked.take();
        let revision = Revision::read(path)?;
        let mark = &revision.watermark;
        let mut file = fs::File::open(path)?;
        let mut digest = Sha256::new();
        let (mut history, start) = match previous {
            Some(old)
                if old.revision.watermark.inode == mark.inode
                    && old.revision.path == revision.path
                    && old.revision.watermark.byte_len < mark.byte_len
                    && std::io::copy(
                        &mut (&mut file).take(old.revision.watermark.byte_len),
                        &mut digest,
                    )? == old.revision.watermark.byte_len
                    && digest.clone().finalize()[..] == old.digest =>
            {
                (old.history, old.revision.watermark.byte_len)
            }
            _ => {
                file.rewind()?;
                digest.reset();
                let mut history = CodexHistory::new(0);
                history.review = Some(ReviewWindow::default());
                (history, 0)
            }
        };
        let mut input = CheckedInput {
            bytes: file.take(mark.byte_len - start),
            digest,
            complete: mark.byte_len == 0,
        };
        read_records(&mut history, &mut input)?;
        if !input.complete || input.bytes.limit() != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "incomplete Codex record",
            ));
        }
        if Revision::read(path)? != revision {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "Codex is still writing",
            ));
        }
        self.checked = Some(Box::new(CheckedRollout {
            revision,
            history,
            digest: input.digest.finalize().into(),
        }));
        Ok(())
    }
}

// Include skipped records and raw line boundaries in the digest without
// allocating a second copy or reading the log twice on the first check.
struct CheckedInput {
    bytes: std::io::Take<fs::File>,
    digest: sha2::Sha256,
    complete: bool,
}

impl std::io::Read for CheckedInput {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        let count = self.bytes.read(buf)?;
        if count > 0 {
            self.digest.update(&buf[..count]);
            self.complete = buf[count - 1] == b'\n';
        }
        Ok(count)
    }
}

/// Keep the current request separate from earlier public history. A
/// status-only turn can have an answer without a corresponding request.
struct CodexHistory {
    public: HandoffHistory,
    /// The current turn has a request.
    asked: bool,
    /// An earlier request that the answer to its question took up again.
    resumed: Option<String>,
    completed: bool,
    /// The person stopped the newest request, and nothing was asked since.
    stopped: bool,
    last_user_was_item: Option<bool>,
    turn_id: Option<String>,
    interrupted: bool,
    unlabelled: Option<PublicTurn>,
    provisional: Option<PublicTurn>,
    review: Option<ReviewWindow>,
    forms: turn_status::Forms,
    completions: turn_status::Completions,
}

impl CodexHistory {
    fn new(limit: usize) -> Self {
        Self {
            public: HandoffHistory::new(limit),
            asked: false,
            resumed: None,
            completed: false,
            stopped: false,
            last_user_was_item: None,
            turn_id: None,
            interrupted: false,
            unlabelled: None,
            provisional: None,
            review: None,
            forms: turn_status::Forms::default(),
            completions: turn_status::Completions::default(),
        }
    }

    /// What the current turn works on, or what it answered.
    fn active_prompt(&self) -> Option<String> {
        let own = || self.public.last_request().filter(|_| self.asked);
        self.resumed.clone().or_else(own)
    }

    fn finish_message(&mut self) {
        if let Some(turn) = self.provisional.take() {
            self.public.push(turn, true);
        }
    }

    fn flush_replies(&mut self) {
        self.finish_message();
        self.public.add_replies(self.forms.take_replies());
    }

    fn record_line(&mut self, record: &Value, line: &str, row_kind: ReviewRowKind) {
        let item = record.get("payload").unwrap_or(record);
        let kind = item["type"].as_str();
        let end = matches!(kind, Some("task_complete" | "turn_complete"));
        let disposition = self.completions.observe(record, self.turn_id.as_deref());
        if disposition == turn_status::Disposition::Ignore {
            // Disputed rows do not belong to the active turn. An
            // immediate repeated start still fences an idle receipt.
            if !self.completions.disputed
                && matches!(kind, Some("task_started" | "turn_started"))
                && let Some(window) = &mut self.review
            {
                window.append(line, false, ReviewRowKind::Keep);
            }
            if end {
                if let Some(window) = &mut self.review {
                    window.reject_answer();
                }
                self.provisional = None;
                self.unlabelled = None;
            }
            return;
        }
        self.stopped |= self.completions.aborted;
        if disposition == turn_status::Disposition::NewRequestAfterAbort {
            // An accepted new request after cancellation is a new exchange,
            // even on clients that skip the start marker. Keep public turns,
            // but never let an old form or fallback answer cross the boundary.
            self.forms = Default::default();
            self.turn_id = item["turn_id"].as_str().map(str::to_owned);
            self.completed = false;
            self.interrupted = false;
            self.unlabelled = None;
            self.provisional = None;
            self.last_user_was_item = None;
            if let Some(window) = &mut self.review {
                *window = ReviewWindow::default();
            }
        }
        // Some clients replay a final message without its start. Only
        // the end identifies which request it belonged to. A following
        // request or EOF can also close a message with no end marker.
        let request = turn_status::new_request(record);
        if end || matches!(kind, Some("task_started" | "turn_started")) || request {
            self.finish_message();
        }
        if self.completed && request {
            self.turn_id = None;
        }
        let carried = self.forms.carrying_question();
        self.public
            .add_replies(self.forms.observe(record, self.turn_id.as_deref()));
        if let Some(window) = &mut self.review {
            let start = record["type"] == "event_msg"
                && matches!(kind, Some("task_started" | "turn_started"));
            let independent =
                !self.forms.carrying_question() && (start || (self.completed && request));
            if start && !independent {
                window.carried_start = Some(window.records.len());
            } else if carried
                && request
                && let Some(offset) = window.carried_start.take()
            {
                window.boundary = offset;
                window.incomplete = false;
            }
            if start || request || end {
                window.first_answer = None;
            } else if !window.incomplete
                && window.first_answer.is_none()
                && final_message(record).is_some()
            {
                window.first_answer = Some(window.records.len());
            }
            window.append(line, independent, row_kind);
        }
        let repeated_end = end && same_turn(self.turn_id.as_deref(), item);
        if matches!(kind, Some("task_started" | "turn_started"))
            || (end && self.completed && !repeated_end)
        {
            self.asked = false;
            self.resumed = None;
            self.last_user_was_item = None;
            self.completed = false;
            self.turn_id = None;
        }
        if record["type"] == "response_item"
            && matches!(
                kind,
                Some("custom_tool_call" | "function_call" | "local_shell_call" | "web_search_call")
            )
            && self.public.ran_tool()
        {
            self.asked = true;
            self.resumed = None;
        }
        // Older logs put the final text on an unlabelled agent event.
        // Keep it as progress until this same turn has a clean completion.
        match kind {
            Some("task_started" | "turn_started") => {
                self.turn_id = item["turn_id"].as_str().map(str::to_owned);
                self.unlabelled = None;
                self.interrupted = false;
            }
            Some("error" | "turn_aborted" | "task_aborted") => {
                self.interrupted = true;
                self.unlabelled = None;
            }
            _ => {}
        }
        if end {
            self.completed = true;
            let mismatch = self
                .turn_id
                .as_deref()
                .zip(item["turn_id"].as_str())
                .is_some_and(|(start, end)| start != end);
            self.turn_id = item["turn_id"].as_str().map(str::to_owned);
            if std::mem::take(&mut self.interrupted) || mismatch || !item["error"].is_null() {
                self.unlabelled = None;
                return;
            }
        }
        let Some(turn) = parse_codex_turn(record) else {
            if end {
                match self.unlabelled.take() {
                    Some(answer) => self.public.mark_answer(answer),
                    None => self.public.close(),
                }
            }
            return;
        };
        let complete = item["phase"] == "final_answer" || end;
        if complete || turn.role == "user" {
            self.unlabelled = None;
        } else if kind == Some("agent_message")
            && record["type"] == "event_msg"
            && item["phase"].is_null()
            && !self.interrupted
        {
            self.unlabelled = Some(turn.clone());
        }
        if turn.role == "user" {
            if vapor_core::followup::is_question_reply(&turn.text) {
                // Forms already kept the matched items. A replayed envelope
                // must not duplicate them or become the new task.
                self.last_user_was_item = None;
                if self.completed || self.active_prompt().is_none() {
                    self.asked = false;
                    self.resumed.clone_from(&self.forms.resumed_request);
                }
                self.completed = false;
                return;
            }
            let response_item = record["type"] == "response_item";
            // Some clients record both representations of one request.
            if self.last_user_was_item == Some(!response_item) && self.public.last_is(&turn) {
                self.last_user_was_item = None;
                return;
            }
            self.last_user_was_item = Some(response_item);
            self.completed = false;
            if std::mem::take(&mut self.stopped) {
                let role = "user".to_owned();
                let text = format!("{}]", crate::stage::STOPPED);
                self.public.push(PublicTurn { role, text }, false);
            }
            self.public.push(turn, false);
            // News of a merge, or Vapor's word to go on, names an earlier one.
            self.asked = true;
            self.resumed = None;
            return;
        }
        self.last_user_was_item = None;
        if complete && !end {
            self.provisional = Some(turn);
        } else {
            self.public.push(turn, complete);
        }
    }
}

/// Some clients replay a task start as a turn start. A repeated marker
/// for the same open turn cannot discard its request or pending form.
pub(crate) fn repeated_start(open: Option<&str>, item: &Value) -> bool {
    matches!(item["type"].as_str(), Some("task_started" | "turn_started")) && same_turn(open, item)
}

pub(crate) fn same_turn(open: Option<&str>, item: &Value) -> bool {
    open.is_some_and(|id| !id.trim().is_empty() && item["turn_id"].as_str() == Some(id))
}

/// Check a user message before joining its text. A preceding public
/// block cannot turn a private or ambiguous reply into a new task.
pub(crate) fn withheld_input(row: &Value) -> bool {
    let item = row.get("payload").unwrap_or(row);
    let event = item["type"] == "user_message";
    if !event && item["role"] != "user" {
        return false;
    }
    if !crate::questions::available(row) || !crate::questions::available(item) {
        return true;
    }
    let content = if event {
        &item["message"]
    } else {
        &item["content"]
    };
    withheld_content(content)
}

/// The same form can also be echoed inside a UserMessage item.
pub(crate) fn withheld_content(content: &Value) -> bool {
    let mixed = |text: &str| {
        text.contains("<send_user_message_question_reply>")
            && !vapor_core::followup::is_question_reply(text)
    };
    if let Some(text) = content.as_str() {
        return mixed(text);
    }
    let Some(parts) = content.as_array() else {
        return false;
    };
    let mut reply = false;
    let mut other = false;
    for part in parts {
        if !crate::questions::available(part) {
            return true;
        }
        if let Some(text) = part["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| public_text(s, true))
        {
            if mixed(text) {
                return true;
            }
            if vapor_core::followup::is_question_reply(text) {
                if reply {
                    return true;
                }
                reply = true;
            } else {
                other = true;
            }
        }
    }
    reply && other
}

pub(crate) fn parse_codex_turn(val: &Value) -> Option<PublicTurn> {
    if withheld_input(val) {
        return None;
    }
    let target = val.get("payload").unwrap_or(val);
    let item_type = target.get("type").and_then(Value::as_str);

    // Some clients carry the final answer only on the completion event.
    if matches!(item_type, Some("task_complete" | "turn_complete"))
        && val["type"] == "event_msg"
        && target["error"].is_null()
    {
        let text = target["last_agent_message"].as_str()?.trim();
        return (!text.is_empty()).then(|| PublicTurn {
            role: "assistant".into(),
            text: text.to_owned(),
        });
    }

    // Handle Codex `event_msg` user/agent message records.
    if item_type == Some("user_message") {
        return Some(PublicTurn {
            role: "user".to_string(),
            text: event_request(target)?.to_owned(),
        });
    }
    if item_type == Some("agent_message") {
        let text = target.get("message").and_then(Value::as_str)?.trim();
        return (!text.is_empty()).then(|| PublicTurn {
            role: "assistant".to_string(),
            text: text.to_string(),
        });
    }

    // Handle Responses API `message` records (`response_item` or top-level).
    let role = target.get("role").and_then(Value::as_str)?;
    if role != "user" && role != "assistant" {
        return None;
    }

    let content = target.get("content")?;
    let text = extract_text_content(content, role == "user")?;
    Some(PublicTurn {
        role: role.to_string(),
        text,
    })
}

/// Recent Codex clients can record the request only as a response item.
/// Exclude the client's own context, which also uses the user role.
pub(crate) fn response_request(row: &Value) -> Option<String> {
    let item = &row["payload"];
    if row["type"] != "response_item"
        || item["type"] != "message"
        || item["role"] != "user"
        || withheld_input(row)
    {
        return None;
    }
    extract_text_content(&item["content"], true)
}

pub(crate) fn final_message(row: &Value) -> Option<String> {
    let item = &row["payload"];
    if row["type"] == "event_msg"
        && item["type"] == "agent_message"
        && (item["phase"].is_null() || item["phase"] == "final_answer")
    {
        return item["message"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    response_answer(row)
}

pub(crate) fn response_answer(row: &Value) -> Option<String> {
    let item = &row["payload"];
    if row["type"] != "response_item"
        || item["type"] != "message"
        || item["role"] != "assistant"
        || item["phase"] != "final_answer"
    {
        return None;
    }
    extract_text_content(&item["content"], false)
}

// A client context refresh can also be echoed as a user_message.
pub(crate) fn event_request(item: &Value) -> Option<&str> {
    let text = item["message"].as_str()?.trim();
    (!text.is_empty() && !is_agents_md_instructions(text)).then_some(text)
}

fn is_agents_md_instructions(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("# AGENTS.md instructions") else {
        return false;
    };
    rest.starts_with(" for ")
        || (rest.starts_with(['\n', '\r']) && rest.trim_start().starts_with("<INSTRUCTIONS>"))
}

fn public_text(s: &str, user: bool) -> bool {
    !s.is_empty()
        && !(user
            && (is_agents_md_instructions(s)
                || [
                    "<environment_context>",
                    "<permissions instructions>",
                    "<subagent_notification>",
                    "<turn_aborted>",
                    "<system-reminder>",
                ]
                .iter()
                .any(|prefix| s.starts_with(prefix))))
}

/// Only a recognized context refresh can leave the previous request
/// in place when a completed user message has no visible text.
pub(crate) fn context_only(content: &Value) -> bool {
    let context = |s: &str| {
        let s = s.trim();
        !s.is_empty() && !public_text(s, true)
    };
    content.as_str().is_some_and(context)
        || content.as_array().is_some_and(|parts| {
            !parts.is_empty()
                && parts
                    .iter()
                    .all(|part| part["text"].as_str().is_some_and(context))
        })
}

pub(crate) fn extract_text_content(content: &Value, user: bool) -> Option<String> {
    text_blocks(content, user, str::trim)
}

pub(crate) fn recent_answer(content: &Value) -> Option<String> {
    text_blocks(content, false, str::trim_end)
}

fn text_blocks(content: &Value, user: bool, trim: fn(&str) -> &str) -> Option<String> {
    crate::message_text(
        content,
        |kind| matches!(kind, "text" | "Text" | "input_text" | "output_text"),
        |text| {
            let text = trim(text);
            public_text(text, user).then_some(text)
        },
    )
}

/// Stages only the file the wrapper identified. Losing that file must not
/// substitute a different conversation from the same folder or profile.
pub fn build_handoff_with_rollout(
    session_id: &SessionId,
    cwd: &str,
    source_account: &AccountRecord,
    target_account: &AccountRecord,
    screen_tail: &str,
    handoff_dir: &Path,
    explicit_rollout: Option<&Path>,
) -> Result<HandoffBundle, String> {
    build_session_handoff(
        session_id,
        cwd,
        source_account,
        target_account,
        screen_tail,
        handoff_dir,
        HandoffSource {
            path: explicit_rollout,
            action: HandoffAction::Resume,
            previous: None,
        },
    )
}

pub fn build_session_handoff(
    session_id: &SessionId,
    cwd: &str,
    source_account: &AccountRecord,
    target_account: &AccountRecord,
    screen_tail: &str,
    handoff_dir: &Path,
    mut source: HandoffSource<'_>,
) -> Result<HandoffBundle, String> {
    let handoff_id = generate_handoff_id(session_id, &source_account.id, &target_account.id);
    let handoff_path = handoff_json_path(handoff_dir, &handoff_id);

    let mut watermark = None;
    let mut staged_transcript_path = None;
    let mut history = CodexHistory::new(MAX_RECENT_TURNS);
    let mut unread = None;

    if let Some(path) = source.path {
        // Another conversation never stands in for this one.
        let found = crate::conversation::is_primary_codex_rollout(path)
            .then(|| Some((capture_watermark(path).ok()?, read_public_turns(path).ok()?)))
            .flatten();
        if let Some((mark, turns)) = found {
            watermark = Some(mark);
            history = turns;

            // A clipped tail cannot overrule an unresolved form or a
            // replay recognized only while streaming the full history.
            if history.completions.disputed || history.forms.pending() {
                source.action = HandoffAction::Recap;
            }

            // claim[rotation.handoff]
            // Only Codex gets a staged copy. The watermark can retain the original path.
            // Without room for it, the turns still go along.
            if target_account.provider == ProviderKind::Codex
                && let Some(file_name) = path.file_name()
            {
                let copy = handoff_dir
                    .join("staged-transcripts")
                    .join(&handoff_id)
                    .join(file_name);
                staged_transcript_path = (stage_file_atomic(path, &copy).ok())
                    .map(|()| copy.to_string_lossy().into_owned());
            }
        } else {
            unread = Some(source.unread(&mut history.public));
            history.asked = true;
        }
    }

    let mut active_prompt = history.active_prompt();
    let inherited = history
        .public
        .inherit(&mut source, &mut active_prompt, handoff_dir);
    let background_note = unread.or(inherited);
    let (recent_turns, last_final_answer_index) = history.public.finish();

    // [limit.safe] A narrow Codex editor can scroll the beginning of the
    // draft out of sight. Name the file once. It holds both the project
    // and the staged transcript paths. Keep any warning in the prompt.
    let cross = target_account.provider != ProviderKind::Codex;
    let extra_note = (cross && watermark.is_some()).then_some(
        "Cross-provider handoff from Codex: public conversation turns are included in the handoff bundle.",
    );
    let continuation_prompt = source.action.prompt_at(
        cross.then_some(cwd),
        &handoff_path,
        &[extra_note, background_note.as_deref()],
    );

    let bundle = HandoffBundle {
        handoff_id,
        session_id: session_id.clone(),
        cwd: cwd.to_string(),
        source_provider: source_account.provider,
        source_account: source_account.id.clone(),
        target_provider: target_account.provider,
        target_account: target_account.id.clone(),
        active_prompt,
        recent_turns,
        last_final_answer_index,
        background_note,
        redacted_screen_tail: screen_tail.to_string(),
        staged_transcript_path,
        watermark,
        continuation_prompt,
    };

    source
        .action
        .save(handoff_dir, bundle)
        .map_err(|err| format!("failed to write Codex handoff JSON: {err}"))
}

// Accept dotted and quoted keys, [notice] and inline tables. A possible
// override always takes precedence over Vapor's default.
fn sets_model_nudge(line: &str) -> bool {
    let line = line.split('#').next().unwrap_or_default();
    let key = "hide_rate_limit_model_nudge";
    line.match_indices(key).any(|(at, _)| {
        let before = line[..at].trim_end_matches(['"', '\'']).trim_end();
        (before.is_empty() || before.ends_with(['.', '{', ',']))
            && line[at + key.len()..]
                .trim_start_matches(['"', '\''])
                .trim_start()
                .starts_with('=')
    })
}

fn chooses_model_nudge(login: Option<&str>, cwd: &str, options: &[String]) -> bool {
    if crate::primer::codex_override(options, |arg| sets_model_nudge(arg.trim_start_matches('='))) {
        return true;
    }
    let home = std::env::var_os("HOME");
    crate::primer::codex_config_folders(login, home.as_deref().map(Path::new), cwd)
        .into_iter()
        .any(
            |folder| match fs::read_to_string(folder.join("config.toml")) {
                Ok(text) => text.lines().any(sets_model_nudge),
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            },
        )
}

/// Whether the person's settings or launch options can give Codex's keys another meaning. What
/// can't be read could do so too.
pub fn may_change_keys(login: Option<&str>, cwd: &str, options: &[String]) -> bool {
    use std::io::{Error, ErrorKind};
    let in_folder = |folder: &Path| -> Result<bool, Error> {
        let files = match fs::read_dir(folder) {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Ok(false);
            }
            files => files?,
        };
        for file in files {
            let file = file?;
            // Codex also reads managed_config.toml, and a NAME.config.toml for each profile.
            let name = file.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with("config.toml") {
                let text = fs::read_to_string(file.path())?;
                let settings = toml_edit::Document::parse(text).map_err(Error::other)?;
                let tui = settings.get("tui");
                if tui.is_some_and(|tui| tui.get("keymap").is_some()) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };
    let home = std::env::var_os("HOME");
    let home = home.as_deref().map(Path::new);
    let mut folders = crate::primer::codex_config_folders(login, home, cwd);
    // Codex reads the project settings of the folder that `--cd` names. After a move `cwd` is
    // that folder, and the option is left over. With a link on the way Codex can go by the path
    // as typed, so look above both.
    let named = rollout::named_folder(options).map(|folder| Path::new(cwd).join(folder));
    let real = |folder: &Path| folder.canonicalize().ok();
    let others = [real(Path::new(cwd)), named.as_deref().and_then(real), named];
    for folder in others.iter().flatten() {
        folders.extend(crate::primer::project_codex_folders(folder));
    }
    crate::primer::codex_override(options, |arg| arg.contains("keymap"))
        || folders
            .iter()
            .any(|folder| in_folder(folder).unwrap_or(true))
}

/// Whether the person's own settings for this login say if Codex asks about updates.
fn chooses_update_question(login_folder: &str) -> bool {
    let settings = fs::read_to_string(Path::new(login_folder).join("config.toml"));
    settings.unwrap_or_default().lines().any(|line| {
        let line = line.trim_start();
        let value = line.strip_prefix("check_for_update_on_startup");
        value.is_some_and(|value| value.trim_start().starts_with('='))
    })
}

impl ProviderAdapter for CodexAdapter {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Codex
    }

    fn supports_images(&self) -> bool {
        true
    }

    fn build_spawn_spec(
        &self,
        account: &AccountRecord,
        cwd: &str,
        model: Option<&str>,
        extra_args: &[String],
    ) -> Result<SpawnSpec, String> {
        if account.provider != ProviderKind::Codex {
            return Err(format!(
                "CodexAdapter cannot spawn harness `{}` with provider `{}`",
                account.id.0,
                account.provider.as_str()
            ));
        }

        let own = account.config_dir.as_deref().filter(|dir| !dir.is_empty());
        let mut argv = Vec::new();
        if !own.is_some_and(chooses_update_question) {
            argv.extend(NO_UPDATE_QUESTION.map(String::from));
        }
        if !chooses_model_nudge(own, cwd, extra_args) {
            argv.extend(NO_MODEL_NUDGE.map(String::from));
        }
        if let Some(model_id) = model.map(str::trim).filter(|m| !m.is_empty()) {
            argv.push("--model".to_string());
            argv.push(model_id.to_string());
        }
        argv.extend(extra_args.iter().cloned());
        if crate::onboarding::is_retired_managed_codex(account) {
            return Err(crate::onboarding::RETIRED_CODEX_NOTICE.into());
        }
        let mut env = Vec::new();
        if let Some(config_dir) = own {
            env.push(("CODEX_HOME".to_string(), config_dir.to_string()));
        }

        Ok(SpawnSpec {
            program: crate::program(ProviderKind::Codex),
            argv,
            env,
            cwd: cwd.to_string(),
            initial_prompt_via_queue: true,
        })
    }

    fn build_handoff(
        &self,
        session_id: &SessionId,
        cwd: &str,
        source_account: &AccountRecord,
        target_account: &AccountRecord,
        screen_tail: &str,
        handoff_dir: &Path,
    ) -> Result<HandoffBundle, String> {
        // This adapter has no process handle. Without one, accept only an
        // unambiguous folder match. Live PTY callers supply the exact file.
        let candidate = source_account
            .config_dir
            .as_deref()
            .filter(|dir| !dir.is_empty())
            .and_then(|dir| {
                crate::conversation::session_conversation(
                    ProviderKind::Codex,
                    Path::new(dir),
                    cwd,
                    SystemTime::UNIX_EPOCH,
                )
            });
        build_handoff_with_rollout(
            session_id,
            cwd,
            source_account,
            target_account,
            screen_tail,
            handoff_dir,
            candidate.as_deref(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use vapor_proto::{AccountId, AccountReadiness};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    impl CodexHistory {
        pub(super) fn record(&mut self, record: &Value) {
            self.record_line(record, "", ReviewRowKind::Keep);
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-codex-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn account_for(provider: ProviderKind, id: &str, config_dir: Option<&Path>) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: id.to_string(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: config_dir.map(|p| p.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[test]
    fn build_spawn_spec_injects_codex_home_and_model() {
        let adapter = CodexAdapter::new();
        let home = PathBuf::from("/tmp/codex-home-1");
        let account = account_for(ProviderKind::Codex, "codex:one", Some(&home));

        let spec = adapter
            .build_spawn_spec(
                &account,
                "/Users/dev/src/vapor",
                Some("gpt-5.4"),
                &["--full-auto".to_string()],
            )
            .unwrap();

        assert_eq!(spec.program, "codex");
        assert_eq!(spec.argv[..2], NO_UPDATE_QUESTION);
        assert_eq!(spec.argv[2..4], NO_MODEL_NUDGE);
        assert_eq!(spec.argv[4..], ["--model", "gpt-5.4", "--full-auto"]);
        assert_eq!(
            spec.env,
            vec![("CODEX_HOME".to_string(), "/tmp/codex-home-1".to_string())]
        );
        assert_eq!(spec.cwd, "/Users/dev/src/vapor");
        assert!(spec.initial_prompt_via_queue);

        let retired = account_for(
            ProviderKind::Codex,
            &format!("codex:managed:{}", "a".repeat(64)),
            None,
        );
        let refusal = adapter
            .build_spawn_spec(&retired, "/work", None, &[])
            .unwrap_err();
        assert!(refusal.contains("after its sessions finish"));
    }

    /// The question would hold up a move, which waits for an empty prompt.
    #[test]
    fn codex_asks_about_updates_only_where_the_person_wants_it() {
        let home = tempfile::tempdir().unwrap();
        let login = account_for(ProviderKind::Codex, "codex:one", Some(home.path()));
        let options = |settings: &str| {
            fs::write(home.path().join("config.toml"), settings).unwrap();
            let spec = CodexAdapter::new().build_spawn_spec(&login, "/work", None, &[]);
            spec.unwrap().argv
        };
        for other in ["", "model = \"m\"\n# check_for_update_on_startup = true\n"] {
            assert_eq!(
                options(other),
                [NO_UPDATE_QUESTION, NO_MODEL_NUDGE].concat(),
                "{other}"
            );
        }
        for theirs in [
            "check_for_update_on_startup = true",
            "check_for_update_on_startup=false",
        ] {
            let settings = format!("model = \"m\"\n{theirs}\n");
            assert_eq!(options(&settings), NO_MODEL_NUDGE, "{theirs}");
        }
    }

    #[test]
    fn codex_keeps_the_model_unless_the_owner_configured_the_offer() {
        let home = tempfile::tempdir().unwrap();
        let login = account_for(ProviderKind::Codex, "codex:one", Some(home.path()));
        let cwd = home.path().to_str().unwrap();
        let launch = |args: &[&str]| {
            let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            let spec = CodexAdapter::new()
                .build_spawn_spec(&login, cwd, None, &args)
                .unwrap();
            spec.argv[2..].to_vec()
        };
        for options in [
            &["-c", "notice.hide_rate_limit_model_nudge=false"][..],
            &["--config", "notice.'hide_rate_limit_model_nudge' = true"],
            &["--config=notice.hide_rate_limit_model_nudge=false"],
            &["-cnotice.hide_rate_limit_model_nudge=true"],
            &["-c=notice.hide_rate_limit_model_nudge=false"],
        ] {
            assert_eq!(launch(options), options);
        }
        assert_eq!(
            launch(&["--", "-c", "notice.hide_rate_limit_model_nudge=false"])[..2],
            NO_MODEL_NUDGE
        );
        let config = home.path().join("config.toml");
        for settings in [
            "[notice]\nhide_rate_limit_model_nudge = false",
            "notice.hide_rate_limit_model_nudge = true",
            "notice = { hide_rate_limit_model_nudge = false }",
        ] {
            fs::write(&config, settings).unwrap();
            assert!(launch(&[]).is_empty(), "{settings}");
        }
        fs::write(&config, "# notice.hide_rate_limit_model_nudge = false").unwrap();
        assert_eq!(
            launch(&[]),
            ["-c", "notice.hide_rate_limit_model_nudge=true"]
        );
        let project = home.path().join(".codex");
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join("config.toml"),
            "[notice]\nhide_rate_limit_model_nudge = false",
        )
        .unwrap();
        assert!(launch(&[]).is_empty());
    }

    #[test]
    fn a_keymap_in_any_codex_setting_or_option_can_change_its_keys() {
        let root = tempfile::tempdir().unwrap();
        let [login, project] = ["login", "work"].map(|dir| {
            let dir = root.path().join(dir);
            fs::create_dir(&dir).unwrap();
            dir
        });
        fs::create_dir(project.join(".git")).unwrap();
        let cwd = project.join("app");
        fs::create_dir(&cwd).unwrap();
        let changes_in = |cwd: &Path, options: &[&str]| {
            let options: Vec<_> = options.iter().map(|s| s.to_string()).collect();
            may_change_keys(login.to_str(), cwd.to_str().unwrap(), &options)
        };
        let changes = |options: &[&str]| changes_in(&cwd, options);
        assert!(!changes(&[]));
        for (settings, changed) in [
            (
                "[tui]\ntheme = \"keymap\"\n[projects.\"/src/keymap\"]\ntrust_level = \"trusted\"",
                false,
            ),
            ("# [tui.keymap]\nmodel = \"m\"", false),
            (
                "[tui.keymap.global]\ntoggle_side_conversation = \"f2\"",
                true,
            ),
            ("tui = { \"key\\u006dap\" = { preset = \"vim\" } }", true),
            ("[tui", true),
        ] {
            fs::write(login.join("config.toml"), settings).unwrap();
            assert_eq!(changes(&[]), changed, "{settings}");
        }
        fs::write(login.join("AGENTS.md"), "[tui.keymap]").unwrap();
        for file in [
            login.join("config.toml"),
            login.join("managed_config.toml"),
            login.join("work.config.toml"),
            project.join(".codex/config.toml"),
            cwd.join(".codex/config.toml"),
        ] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "tui.keymap.approval.approve = \"ctrl-/\"").unwrap();
            assert!(changes(&[]), "{}", file.display());
            // A folder in the file's place can't be read.
            fs::remove_file(&file).unwrap();
            fs::create_dir(&file).unwrap();
            assert!(changes(&[]), "{}", file.display());
            fs::remove_dir(&file).unwrap();
            assert!(!changes(&[]), "{}", file.display());
        }
        for options in [
            &["-c", "tui.keymap.global.toggle_side_conversation=\"f2\""][..],
            &["--config", "tui = { keymap = { preset = \"vim\" } }"],
            &["--config=tui.\"keymap\".preset=\"vim\""],
            &["-ctui.keymap.preset=\"vim\""],
        ] {
            assert!(changes(options), "{options:?}");
        }
        // Codex reads the project settings of the folder that `--cd` names.
        let other = root.path().join("other");
        fs::create_dir_all(other.join(".codex")).unwrap();
        let settings = "tui.keymap.preset = \"vim\"";
        fs::write(other.join(".codex/config.toml"), settings).unwrap();
        for options in [
            &["-C", "../../other"][..],
            &["-C../../other", "resume", "--last"],
            &["-C=../../other"],
            &["--cd", other.to_str().unwrap()],
            &["--cd=../../other"],
            &["-C", "..", "resume", "-C", "../../other"],
        ] {
            assert!(changes(options), "{options:?}");
        }
        for options in [
            &["-c", "model=o3", "--full-auto"][..],
            &["--", "-c", "tui.keymap.preset=\"vim\""],
            &["--", "-C", "../../other"],
            &["-C", "../../other", "resume", "-C", ".."],
            &["--worktree"],
        ] {
            assert!(!changes(options), "{options:?}");
        }
        // A link belongs to the project that holds it and to the one where it leads.
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join(".git")).unwrap();
        fs::create_dir(elsewhere.join("app")).unwrap();
        let link = project.join("link");
        vapor_os::update::symlink(&elsewhere.join("app"), &link).unwrap();
        for (project, name) in [(&project, "work"), (&elsewhere, "elsewhere")] {
            assert!(!changes(&["-C", "../link"]) && !changes_in(&link, &[]));
            let file = project.join(".codex/config.toml");
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, settings).unwrap();
            assert!(changes(&["-C", "../link"]), "{name}");
            let from = other.join("none");
            assert!(
                changes_in(&from, &["--cd", link.to_str().unwrap()]),
                "{name}"
            );
            assert!(changes_in(&link, &[]), "after a move to the link, {name}");
            fs::remove_file(&file).unwrap();
        }
        fs::write(cwd.join(".codex/config.toml"), settings).unwrap();
        assert!(changes(&["--worktree"]));
        // After a move `cwd` is the folder that the option named from the first one.
        for named in ["..", "app", cwd.to_str().unwrap()] {
            assert!(changes(&["--cd", named]), "after a move to {named}");
        }
    }

    #[test]
    fn rollout_checks_follow_only_complete_appends_and_restart_on_a_rewrite() {
        use std::io::Write;
        let dir = unique_temp_dir("validate");
        let path = dir.join("history.jsonl");
        let append = |s: &str| {
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(s.as_bytes())
                .unwrap();
        };
        let mut check = RolloutCheck::default();
        let current = |state: &RolloutCheck| match state.current(&Revision::read(&path).unwrap()) {
            std::task::Poll::Ready(rows) => Some(rows.is_some()),
            std::task::Poll::Pending => None,
        };
        let start = |id: &str| {
            format!(
                "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"turn_started\",\"turn_id\":\"{id}\"}}}}\n"
            )
        };
        let end = |id: &str| {
            format!(
                "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"{id}\",\"last_agent_message\":\"Done.\"}}}}\n"
            )
        };
        let user = "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Test.\"}}\n";
        let again = |id: &str| start(id) + user + &end(id);
        let filler = format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"output\":\"{}\"}}}}\n",
            "x".repeat(8192)
        );
        let prefix = |id: &str| filler.clone() + &again(id) + &filler + &again("last");
        fs::write(&path, prefix("one")).unwrap();
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(true));
        let replay = again("one");
        append(&replay[..30]);
        assert_eq!(current(&check), None);
        assert!(check.refresh(&path).is_err());
        assert_eq!(current(&check), None);
        append(&replay[30..]);
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(false));
        append(&again("next"));
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(true));

        // Truncate and regrow the same inode between reads. Even both
        // ends of the previous prefix match. Only the middle changed.
        fs::write(
            &path,
            prefix("two") + &again("one") + &again("next") + &again("two"),
        )
        .unwrap();
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(false));
        fs::write(&path, again("one")).unwrap();
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(true));
        append(&again("one"));
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(false));

        let replacement = dir.join("replacement");
        fs::write(&replacement, again("one") + &again("two")).unwrap();
        fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_650_000_000))
            .unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_eq!(current(&check), None);
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(true));
        // A same-length in-place edit changes the verdict again.
        fs::write(&path, again("two") + &again("two")).unwrap();
        assert_eq!(current(&check), None);
        check.refresh(&path).unwrap();
        assert_eq!(current(&check), Some(false));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_oversized_rollout_record_cannot_supply_a_turn_or_hide_the_next_line() {
        use std::io::Write as _;
        let dir = unique_temp_dir("bounded-turns");
        let path = dir.join("history.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        for n in 0..MAX_RECENT_TURNS + 9 {
            writeln!(
                file,
                "{}",
                serde_json::json!({"type":"user_message","message":n.to_string()})
            )
            .unwrap();
        }
        // A suffix that looks like a complete record belongs to the oversized line.
        file.write_all(&vec![b' '; 2 * 1024 * 1024 + 1]).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({"type":"user_message","message":"wrong"})
        )
        .unwrap();
        write!(
            file,
            "{}",
            serde_json::json!({"type":"agent_message","message":"last"})
        )
        .unwrap();
        drop(file);
        let (turns, _) = read_public_turns(&path).unwrap().public.finish();
        assert_eq!(turns.len(), MAX_RECENT_TURNS);
        // Nobody answered any of them. The first one says what the work is about.
        assert_eq!([&*turns[0].text, &*turns[1].text], ["0", "11"]);
        assert!(turns.iter().all(|t| t.text != "wrong"));
        assert_eq!(turns.last().unwrap().text, "last");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_keeps_the_last_answer_and_request_through_many_progress_updates() {
        let mut rows = concat!(
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"First request"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"First answer"}}"#, "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Next request"}]}}"#, "\n",
        ).to_owned();
        for n in 0..50 {
            rows += &format!(
                r#"{{"type":"event_msg","payload":{{"type":"agent_message","message":"Progress {n}"}}}}"#
            );
            rows.push('\n');
        }
        let turns = extract_public_turns(&rows, 20);
        assert_eq!(turns.len(), 20);
        assert_eq!(turns[0].text, "First answer");
        assert_eq!(turns[1].text, "Next request");
        assert_eq!(turns.last().unwrap().text, "Progress 49");
        assert_eq!(
            extract_public_turns(&rows, 1).last().unwrap().text,
            "Progress 49"
        );
        assert!(extract_public_turns(&rows, 0).is_empty());
    }

    #[test]
    fn handoff_keeps_the_final_answer_even_when_only_the_completion_carries_it() {
        let dir = unique_temp_dir("final-answer");
        let path = dir.join("rollout.jsonl");
        let mut data = concat!(
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"Check the result"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"Checking"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"All tests passed.\nSee the report."}}"#, "\n"
        ).to_owned();
        fs::write(&path, &data).unwrap();
        let (turns, answer) = read_public_turns(&path).unwrap().public.finish();
        assert_eq!(answer, Some(2));
        assert_eq!(
            turns.last().unwrap().text,
            "All tests passed.\nSee the report."
        );
        data.push_str(concat!(
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"Done"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"turn_complete","last_agent_message":"Done"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","error":"limited","last_agent_message":"Error"}}"#, "\n"
        ));
        fs::write(&path, data).unwrap();
        let (turns, answer) = read_public_turns(&path).unwrap().public.finish();
        assert_eq!(answer, Some(3));
        assert_eq!(turns.iter().filter(|t| t.text == "Done").count(), 1);
        assert_eq!(turns.last().unwrap().text, "Done");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_keeps_old_requests_in_history_but_does_not_bind_them_to_a_new_answer() {
        let dir = unique_temp_dir("stale-request");
        let path = dir.join("rollout.jsonl");
        let mut data = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"Earlier request"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"Earlier request"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Earlier answer"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#, "\n",
        ).to_string();
        // A large tool output can hide the boundary from the completion reader.
        data.push_str(&serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(600_000)}}).to_string());
        data.push_str("\n{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":\"Latest answer\"}}\n");
        fs::write(&path, data).unwrap();
        let history = read_public_turns(&path).unwrap();
        assert!(history.active_prompt().is_none());
        let (turns, answer) = history.public.finish();
        assert_eq!(turns[answer.unwrap()].text, "Latest answer");
        assert_eq!(turns.iter().filter(|turn| turn.role == "user").count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_keeps_form_answers_as_context_for_the_original_request() {
        use serde_json::json;
        let question = "Which target?";
        let reply = |answer: &str| {
            format!(
                "<send_user_message_question_reply>\n{}\n</send_user_message_question_reply>",
                json!([{"question":question,"answer":answer,"questionItemId":json!(["request_user_input_async","ask",0]).to_string()}])
            )
        };
        let message = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
        let event = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        for answer in ["Mac", " "] {
            let answer_row = reply(answer);
            for mut answers in [
                vec![event(&answer_row)],
                vec![message(&answer_row)],
                vec![message(&answer_row), event(&answer_row)],
                vec![event(&answer_row), message(&answer_row)],
            ] {
                let mut rows = vec![
                    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}),
                    message("Check both builds."),
                    json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":question}]}}}),
                ];
                rows.append(&mut answers);
                rows.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"First build complete."}}));
                let mut log = String::new();
                let mut history = CodexHistory::new(20);
                for row in &rows {
                    log.push_str(&row.to_string());
                    log.push('\n');
                    history.record(row);
                }
                let completed = crate::completed_turn::codex_completed_turn(&log).unwrap();
                assert_eq!(completed.user_prompt.as_deref(), Some("Check both builds."));
                assert_eq!(completed.has_pending_question, answer.trim().is_empty());
                assert_eq!(
                    completed
                        .recent_turns
                        .iter()
                        .filter(|t| t.text == answer_row)
                        .count(),
                    1
                );
                assert_eq!(
                    history.active_prompt().as_deref(),
                    Some("Check both builds.")
                );
                assert_eq!(history.public.last_request(), history.active_prompt());
                for i in 0..23 {
                    history.record(&json!({"type":"event_msg","payload":{"type":"agent_message","message":format!("Progress {i}.")}}));
                }
                assert_eq!(history.public.last_request(), history.active_prompt());
                history.flush_replies();
                let (turns, index) = history.public.finish();
                assert_eq!(turns[index.unwrap()].text, "First build complete.");
                assert_eq!(turns.iter().filter(|t| t.text == answer_row).count(), 1);

                let mut history = CodexHistory::new(20);
                for row in &rows {
                    history.record(row);
                }
                history.record(&message("Hold the release."));
                assert_eq!(
                    history.active_prompt().as_deref(),
                    Some("Hold the release.")
                );
            }
        }
    }

    #[test]
    fn refreshed_agents_md_instructions_are_excluded_from_public_turns_and_active_prompt() {
        use serde_json::json;
        let dir = unique_temp_dir("agents-md-refresh");
        let path = dir.join("rollout.jsonl");
        let refreshed = "# AGENTS.md instructions\n\n<INSTRUCTIONS>\nThese AGENTS.md instructions replace all previously provided AGENTS.md instructions.\n\n## Rules\nKeep tests fast.\n</INSTRUCTIONS>";
        let real_prompt = "# AGENTS.md instructions\nPlease shorten the testing section.";
        let rows = [
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Audit the verification setup."}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":refreshed}]}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":refreshed}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"Working on the audit."}}),
        ];
        let mut data = String::new();
        for row in &rows {
            data.push_str(&row.to_string());
            data.push('\n');
        }
        fs::write(&path, &data).unwrap();
        let history = read_public_turns(&path).unwrap();
        assert_eq!(
            history.active_prompt().as_deref(),
            Some("Audit the verification setup.")
        );
        let (turns, _) = history.public.finish();
        assert!(turns.iter().all(|t| !t.text.contains("<INSTRUCTIONS>")));
        assert!(response_request(&rows[2]).is_none());
        assert!(!turn_status::new_request(&rows[3]));
        data.push_str(r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"Done."}}"#);
        data.push('\n');
        let completed = crate::completed_turn::codex_completed_turn(&data).unwrap();
        assert_eq!(
            completed.user_prompt.as_deref(),
            Some("Audit the verification setup.")
        );

        let user_row = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":real_prompt}]}});
        assert_eq!(response_request(&user_row).as_deref(), Some(real_prompt));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rollout_check_retains_long_turn_across_bulk_tool_and_reasoning_rows() {
        use serde_json::json;
        let dir = unique_temp_dir("long-turn-review");
        let path = dir.join("rollout.jsonl");
        let mut data = String::new();
        let mut push = |v: Value| {
            data.push_str(&v.to_string());
            data.push('\n');
        };
        push(
            json!({"timestamp":"2026-12-18T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"long-1"}}),
        );
        push(
            json!({"timestamp":"2026-12-18T10:00:00.100Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Finish the release audit."}]}}),
        );
        // Emit > 3 MiB of bulk reasoning, custom tool outputs, command summaries,
        // compaction snapshots, and token counts inside a single turn.
        let blob = "x".repeat(32_000);
        for i in 0..30u64 {
            let sec = format!("2026-12-18T10:01:{i:02}.000Z");
            push(
                json!({"timestamp":sec,"type":"event_msg","payload":{"type":"exec_command_end","aggregated_output":blob}}),
            );
            push(
                json!({"timestamp":sec,"type":"response_item","payload":{"type":"web_search_call","action":{"query":blob}}}),
            );
            push(
                json!({"timestamp":sec,"type":"response_item","payload":{"type":"reasoning","encrypted_content":blob,"summary":[{"type":"summary_text","text":"thinking"}]}}),
            );
            push(
                json!({"timestamp":sec,"type":"response_item","payload":{"type":"custom_tool_call","call_id":format!("c{i}"),"name":"exec","input":blob}}),
            );
            push(
                json!({"timestamp":sec,"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":format!("c{i}"),"output":blob}}),
            );
            push(
                json!({"timestamp":sec,"type":"event_msg","payload":{"type":"item_completed","turn_id":"long-1","started_at_ms":1797588000000u64,"completed_at_ms":1797588060000u64 + i * 1000,"item":{"type":"CommandExecution","id":format!("exec-{i}"),"process_id":format!("{i}"),"status":"completed","source":"unified_exec_startup","aggregated_output":blob}}}),
            );
            push(
                json!({"timestamp":sec,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":i}}}}),
            );
        }
        push(
            json!({"timestamp":"2026-12-18T10:02:00.000Z","type":"compacted","payload":{"message":"compacted","replacement_history":[blob, blob]}}),
        );
        push(
            json!({"timestamp":"2026-12-18T10:03:00.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"long-1","last_agent_message":null,"error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}),
        );
        // A late background command completes after the usage-limit refusal.
        push(
            json!({"timestamp":"2026-12-18T10:03:05.008Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"long-1","started_at_ms":1797588100000u64,"completed_at_ms":1797588185000u64,"item":{"type":"CommandExecution","id":"exec-late","process_id":"999","status":"completed","source":"unified_exec_startup","aggregated_output":blob}}}),
        );
        assert!(data.len() > 3 * 1024 * 1024);
        fs::write(&path, &data).unwrap();

        let mut check = RolloutCheck::default();
        check.refresh(&path).unwrap();
        let rev = Revision::read(&path).unwrap();
        let records = match check.current(&rev) {
            std::task::Poll::Ready(Some(records)) => records,
            other => panic!(
                "expected complete review window for long turn, got {:?}",
                other.map(|o| o.map(str::len))
            ),
        };
        assert!(!records.contains(&blob));
        assert!(records.contains("exec-late"));
        let failure = crate::interrupted::codex_turn_failure(records)
            .expect("usage limit refusal should survive compaction and late exit");
        assert_eq!(failure.kind, crate::interrupted::FailureKind::UsageLimit);
        assert!(crate::interrupted::codex_limit_still_current(
            records,
            failure.at_ms,
            None
        ));
        assert!(!turn_status(records).waiting());
        // Intervening work prevents a later exit from looking like an
        // uninterrupted suffix of background commands.
        let mut resumed = records.to_owned();
        resumed.push_str(concat!(
            r#"{"type":"event_msg","payload":{"type":"exec_command_begin"}}"#,
            "\n"
        ));
        resumed.push_str(records.lines().last().unwrap());
        resumed.push('\n');
        let reviewed = super::decision_records(&resumed, true).unwrap();
        assert!(reviewed.contains("exec_command_begin"));
        assert!(crate::interrupted::codex_turn_failure(&reviewed).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    /// What the readers of a decision and the next client are told of `rows`.
    fn read_back(label: &str, rows: &[Value]) -> (Option<String>, CodexHistory) {
        let dir = unique_temp_dir(label);
        let path = dir.join("rollout.jsonl");
        let data: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&path, data).unwrap();
        let mut check = RolloutCheck::default();
        check.refresh(&path).unwrap();
        let window = match check.current(&Revision::read(&path).unwrap()) {
            std::task::Poll::Ready(window) => window.map(str::to_owned),
            std::task::Poll::Pending => panic!("the whole file was read"),
        };
        let history = read_public_turns(&path).unwrap();
        fs::remove_dir_all(dir).unwrap();
        (window, history)
    }

    fn started() -> Value {
        serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}})
    }

    fn ended(answer: Option<&str>) -> Value {
        let limit = serde_json::json!({"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"});
        let error = answer.map_or(limit, |_| Value::Null);
        serde_json::json!({"timestamp":"2026-12-18T10:03:00.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":answer,"error":error}})
    }

    #[test]
    fn pictures_never_hide_what_was_asked_before_a_limit() {
        let asked = |text: &str, size: usize| {
            let picture = format!("data:image/png;base64,{}", "A".repeat(size));
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
                {"type":"input_text","text":text},{"type":"input_image","image_url":picture}]}})
        };
        let (window, history) = read_back(
            "three-pictures",
            &[
                started(),
                asked("Match the page to these pictures.", 900_000),
                asked("This is the second one.", 900_000),
                asked("And here is the third.", 900_000),
                ended(None),
            ],
        );
        let window = window.expect("the turn fits once its pictures are cut");
        assert!(window.contains("Match the page to these pictures.") && window.len() < 4096);
        let failure = crate::interrupted::codex_turn_failure(&window).unwrap();
        assert_eq!(failure.kind, crate::interrupted::FailureKind::UsageLimit);
        assert_eq!(
            history.active_prompt().as_deref(),
            Some(
                "Match the page to these pictures.\n\nThis is the second one.\n\nAnd here is the third."
            )
        );

        // One picture alone can be larger than the longest row that is kept.
        let request = asked("Copy this drawing.", 3 * 1024 * 1024);
        let (window, history) = read_back("large-picture", &[started(), request, ended(None)]);
        assert!(window.is_some_and(|rows| rows.contains("Copy this drawing.")));
        assert_eq!(
            history.active_prompt().as_deref(),
            Some("Copy this drawing.")
        );
    }

    #[test]
    fn a_turn_of_days_keeps_its_requests_and_subagents_when_its_progress_goes() {
        use serde_json::json;
        let asked = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let agent = |kind: &str| json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"SubAgentActivity","agent_thread_id":"a","kind":kind,"id":"call-a"}}});
        let mut rows = vec![
            started(),
            asked("Rebuild the index."),
            json!({"type":"response_item","payload":{"type":"function_call","name":"spawn_agent","call_id":"call-a","arguments":"{}"}}),
            agent("interacted"),
        ];
        for n in 0..90 {
            let words = format!("{n} {}", "x".repeat(8_000));
            rows.extend([
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":words}]}}),
                json!({"type":"event_msg","payload":{"type":"agent_message","phase":"commentary","message":words}}),
                json!({"type":"response_item","payload":{"type":"agent_message","author":"/root/a","content":[{"type":"input_text","text":words}]}}),
                json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"m","content":[{"type":"Text","text":words}]}}}),
            ]);
            if n == 10 {
                rows.push(asked("Keep the old names."));
            }
        }
        let mut limited = rows.clone();
        limited.push(ended(None));
        let (window, _) = read_back("days-to-a-limit", &limited);
        let window = window.expect("the turn is still known from its start");
        assert!(window.len() < RECORD_LIMIT);
        let failure = crate::interrupted::codex_turn_failure(&window).unwrap();
        assert_eq!(failure.kind, crate::interrupted::FailureKind::UsageLimit);
        for kept in ["Rebuild the index.", "Keep the old names.", "\"89 x"] {
            assert!(window.contains(kept), "{kept}");
        }
        assert!(!window.contains("\"0 x"), "the oldest progress goes first");
        assert!(turn_status(&window).has_active_background);

        rows.extend([agent("completed"), ended(Some("The index is new."))]);
        let (window, _) = read_back("days-to-an-answer", &rows);
        let turn = crate::completed_turn::codex_completed_turn(&window.unwrap()).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Keep the old names."));
        assert_eq!(turn.earlier_requests, ["Rebuild the index."]);
        assert_eq!(turn.assistant_response, "The index is new.");
        assert!(!turn.has_active_background);
    }

    #[test]
    fn an_ordinary_request_after_an_async_form_restores_review() {
        use serde_json::json;
        let dir = unique_temp_dir("answered-async-form");
        let path = dir.join("rollout.jsonl");
        let reply = format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"question":"Run offscreen?","answer":"Yes"}])
        );
        let mut data = String::new();
        let push = |out: &mut String, v: Value| {
            out.push_str(&v.to_string());
            out.push('\n');
        };
        // An unreadable record prevents review until an independent request.
        push(
            &mut data,
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}),
        );
        push(
            &mut data,
            json!({"type":"event_msg","payload":{"type":"user_message","message":"First task"}}),
        );
        push(
            &mut data,
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Run offscreen?"}]}}}),
        );
        push(
            &mut data,
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"{\"accepted\":true}"}}),
        );
        push(
            &mut data,
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":reply}]}}),
        );
        data.push_str("not valid json\n");
        push(
            &mut data,
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":null,"error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}),
        );
        push(
            &mut data,
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t2"}}),
        );
        // A duplicate reply or a late answer to an open question still
        // depends on the previous turn. Neither can repair a missing row.
        for mut prefix in [data.clone(), data.replace("Yes", " ")] {
            push(
                &mut prefix,
                json!({"type":"event_msg","payload":{"type":"user_message","message":reply}}),
            );
            fs::write(&path, prefix).unwrap();
            let mut check = RolloutCheck::default();
            check.refresh(&path).unwrap();
            assert_eq!(
                check.current(&Revision::read(&path).unwrap()),
                std::task::Poll::Ready(None)
            );
        }
        push(
            &mut data,
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Continue"}}),
        );
        push(
            &mut data,
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t2","last_agent_message":null,"error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}),
        );
        fs::write(&path, &data).unwrap();

        let mut check = RolloutCheck::default();
        check.refresh(&path).unwrap();
        let rev = Revision::read(&path).unwrap();
        let records = match check.current(&rev) {
            std::task::Poll::Ready(Some(records)) => records,
            other => panic!(
                "answered async form must not poison next turn window: {:?}",
                other.map(|o| o.map(str::len))
            ),
        };
        assert!(!turn_status(records).has_pending_question);
        assert!(records.contains("task_started"));

        // Recovery must keep a worker that started before the new request.
        let mut rows: Vec<_> = data.lines().collect();
        rows.insert(rows.len() - 2, r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CollabAgentToolCall","agents_states":{"child":{"status":"running"}}}}}"#);
        fs::write(&path, rows.join("\n") + "\n").unwrap();
        check.refresh(&path).unwrap();
        let std::task::Poll::Ready(Some(records)) = check.current(&Revision::read(&path).unwrap())
        else {
            panic!("the new exchange should be complete");
        };
        assert!(turn_status(records).has_active_background);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_keeps_a_form_across_repeated_starts_but_not_a_new_request() {
        use serde_json::json;
        let mut history = CodexHistory::new(20);
        let mut log = String::new();
        let append = |log: &mut String, history: &mut CodexHistory, rows: Vec<Value>| {
            for row in rows {
                history.record(&row);
                log.push_str(&row.to_string());
                log.push('\n');
            }
            crate::completed_turn::codex_completed_turn(log).unwrap()
        };
        let user = |request: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":request}});
        let complete = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Done."}});
        let first = append(
            &mut log,
            &mut history,
            vec![
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}}),
                user("Check the builds."),
                json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Which target?"}]}}}),
                json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"a"}}),
                complete("a"),
            ],
        );
        assert_eq!(first.user_prompt.as_deref(), Some("Check the builds."));
        assert_eq!(history.active_prompt(), first.user_prompt);
        assert!(first.has_pending_question);
        // Older completions lack an ID. Two open markers still carry
        // their own matching ID and refer to this same request.
        let without_id = log.replace(&complete("a").to_string(),&json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Done."}}).to_string());
        let legacy = crate::completed_turn::codex_completed_turn(&without_id).unwrap();
        assert_eq!(legacy.user_prompt, first.user_prompt);
        assert!(legacy.has_pending_question);
        let replay = append(
            &mut log,
            &mut history,
            vec![
                json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"a"}}),
                complete("a"),
            ],
        );
        assert_eq!(replay.user_prompt, first.user_prompt);
        assert_eq!(history.active_prompt(), first.user_prompt);
        assert!(replay.has_pending_question);
        let next = append(
            &mut log,
            &mut history,
            vec![user("Check the logs instead."), complete("b")],
        );
        assert_eq!(next.user_prompt.as_deref(), Some("Check the logs instead."));
        assert_eq!(history.active_prompt(), next.user_prompt);
        assert!(!next.has_pending_question);
    }

    #[test]
    fn recovery_marks_an_unlabelled_codex_answer_only_at_its_clean_completion() {
        use serde_json::json;
        let end =
            json!({"type":"task_complete","turn_id":"t2","last_agent_message":null,"error":null});
        for (label, middle, finish, expected) in [
            ("clean", None, Some(end.clone()), true),
            ("commentary", None, Some(end.clone()), false),
            ("no end", None, None, false),
            (
                "different turn",
                None,
                Some(json!({"type":"turn_complete","turn_id":"other"})),
                false,
            ),
            (
                "new turn",
                Some(json!({"type":"turn_started","turn_id":"other"})),
                Some(end.clone()),
                false,
            ),
            (
                "new request",
                Some(json!({"type":"user_message","message":"Check again."})),
                Some(end.clone()),
                false,
            ),
            (
                "error",
                Some(json!({"type":"error","message":"Failed."})),
                Some(end.clone()),
                false,
            ),
            (
                "failed",
                None,
                Some(json!({"type":"task_complete","turn_id":"t2","error":"Failed."})),
                false,
            ),
            (
                "aborted",
                Some(json!({"type":"turn_aborted"})),
                Some(end.clone()),
                false,
            ),
            (
                "progress",
                Some(json!({"type":"agent_message","phase":"commentary","message":"Progress."})),
                Some(end.clone()),
                true,
            ),
        ] {
            let mut response = json!({"type":"agent_message","message":"A new answer."});
            if label == "commentary" {
                response["phase"] = json!("commentary");
            }
            let mut history = CodexHistory::new(20);
            let mut log = String::new();
            for payload in [
                json!({"type":"task_complete","turn_id":"t1","last_agent_message":"Previous answer."}),
                json!({"type":"task_started","turn_id":"t2"}),
                json!({"type":"user_message","message":"Run tests."}),
                response,
            ].into_iter().chain(middle).chain(finish) {
                let row=json!({"type":"event_msg","payload":payload});
                history.record(&row);
                log.push_str(&row.to_string());
                log.push('\n');
            }
            let completed = crate::completed_turn::codex_completed_turn(&log);
            let (turns, index) = history.public.finish();
            assert_eq!(completed.is_some(), expected, "{label}");
            let target = completed
                .map(|c| c.assistant_response)
                .unwrap_or_else(|| "Previous answer.".into());
            assert_eq!(turns[index.unwrap()].text, target, "{label}");
            assert_eq!(
                turns.iter().filter(|t| t.text == "A new answer.").count(),
                1
            );
        }
    }

    #[test]
    fn build_handoff_skips_rollout_copy_for_non_codex_target() {
        let dir = unique_temp_dir("cross-provider");
        let codex_home = dir.join("codex-home");
        let handoff_dir = dir.join("handoffs");
        let rollout_dir = codex_home
            .join("sessions")
            .join("2026")
            .join("12")
            .join("04");
        fs::create_dir_all(&rollout_dir).unwrap();

        let rollout_path = rollout_dir.join("rollout-2026-12-04.jsonl");
        let rollout_body = concat!(
            r#"{"type":"session_meta","payload":{"cwd":"/Users/dev/src/vapor","source":"cli","thread_source":"user"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"internal system prompt"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Refactor the router"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Inspecting router.rs"}]}}"#,
            "\n"
        );
        fs::write(&rollout_path, rollout_body).unwrap();

        let src = account_for(ProviderKind::Codex, "codex:src", Some(&codex_home));
        let claude_dst = account_for(ProviderKind::Claude, "claude:dst", None);
        let codex_dst = account_for(ProviderKind::Codex, "codex:dst", None);
        let adapter = CodexAdapter::new();

        // A live session may only use its own file. Another conversation in the same
        // folder must never be staged when the active one disappears or is unknown.
        // No other client can know the work, so that waits for the person.
        let missing = rollout_dir.join("rollout-missing.jsonl");
        for target in [&codex_dst, &claude_dst] {
            let lost = build_handoff_with_rollout(
                &SessionId("closed".into()),
                "/Users/dev/src/vapor",
                &src,
                target,
                "limit",
                &handoff_dir,
                Some(&missing),
            )
            .unwrap();
            assert!(lost.staged_transcript_path.is_none() && lost.watermark.is_none());
            assert!(lost.recent_turns.is_empty() && lost.active_prompt.is_none());
            assert!(lost.continuation_prompt.contains(crate::stage::UNREAD));
            assert!(crate::stage::left_unread(&lost));
            // What an earlier handoff named is still known.
            let mut earlier = lost.clone();
            earlier.active_prompt = Some("Refactor the router".into());
            let source = HandoffSource {
                path: Some(&missing),
                action: HandoffAction::Resume,
                previous: Some(&earlier),
            };
            let id = SessionId("closed".into());
            let cwd = "/Users/dev/src/vapor";
            let again =
                build_session_handoff(&id, cwd, &src, target, "limit", &handoff_dir, source)
                    .unwrap();
            assert_eq!(again.active_prompt, earlier.active_prompt);
            assert!(crate::stage::left_unread(&again));
        }
        let unknown = build_handoff_with_rollout(
            &SessionId("unknown".into()),
            "/Users/dev/src/vapor",
            &src,
            &codex_dst,
            "limit",
            &handoff_dir,
            None,
        )
        .unwrap();
        assert!(unknown.staged_transcript_path.is_none());
        assert!(unknown.recent_turns.is_empty());
        assert!(unknown.watermark.is_none());

        // A different provider gets the public turns without a staged rollout.
        let cross = adapter
            .build_handoff(
                &SessionId("sess-1".to_string()),
                "/Users/dev/src/vapor",
                &src,
                &claude_dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        assert!(cross.staged_transcript_path.is_none());
        assert!(cross.watermark.is_some());
        assert_eq!(cross.recent_turns.len(), 2);
        assert_eq!(cross.recent_turns[0].role, "user");
        assert_eq!(cross.recent_turns[0].text, "Refactor the router");
        assert_eq!(cross.recent_turns[1].role, "assistant");
        assert_eq!(cross.active_prompt.as_deref(), Some("Refactor the router"));
        let saved: HandoffBundle = serde_json::from_slice(
            &fs::read(handoff_json_path(&handoff_dir, &cross.handoff_id)).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.recent_turns, cross.recent_turns);
        assert!(saved.staged_transcript_path.is_none());
        assert!(
            !handoff_dir
                .join("staged-transcripts")
                .join(&cross.handoff_id)
                .exists()
        );

        // Same-provider Codex target: native rollout transcript IS staged.
        let same = adapter
            .build_handoff(
                &SessionId("sess-1".to_string()),
                "/Users/dev/src/vapor",
                &src,
                &codex_dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        let staged = same
            .staged_transcript_path
            .as_deref()
            .expect("staged rollout path for Codex target");
        assert_eq!(fs::read_to_string(staged).unwrap(), rollout_body);
        assert!(!same.continuation_prompt.contains(staged));
        let path = handoff_json_path(&handoff_dir, &same.handoff_id);
        let saved: HandoffBundle = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved, same);

        let _ = fs::remove_dir_all(&dir);
    }

    // [limit.switch] [limit.safe] At 60 columns and 24 rows, repeating
    // a long project path can push the first line out of the editor.
    #[test]
    fn a_codex_handoff_keeps_the_project_path_in_the_file() {
        let dir = unique_temp_dir("editor");
        let source = account_for(ProviderKind::Codex, "codex:a", None);
        let target = account_for(ProviderKind::Codex, "codex:b", None);
        let cwd = format!("/work/{}", "long-path/".repeat(12));
        for action in [HandoffAction::Resume, HandoffAction::Recap] {
            let bundle = build_session_handoff(
                &SessionId("narrow".into()),
                &cwd,
                &source,
                &target,
                "",
                &dir,
                HandoffSource {
                    path: None,
                    action,
                    previous: None,
                },
            )
            .unwrap();
            let path = handoff_json_path(&dir, &bundle.handoff_id);
            let saved: HandoffBundle = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved, bundle);
            assert_eq!(saved.cwd, cwd);
            let line = vapor_core::typed_input::join_lines(&saved.continuation_prompt);
            assert!(line.contains(path.to_str().unwrap()));
            assert!(!line.contains(&cwd));
            assert!(vapor_core::followup::is_vapor_automated_prompt(&line));
            assert_eq!(
                crate::stage::is_recap_prompt(&line),
                action == HandoffAction::Recap
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn build_handoff_excludes_side_chat_subagent_and_other_cwd_rollouts() {
        let dir = unique_temp_dir("primary-handoff-filter");
        let codex_home = dir.join("codex-home");
        let handoff_dir = dir.join("handoffs");
        let rollout_dir = codex_home
            .join("sessions")
            .join("2026")
            .join("12")
            .join("12");
        fs::create_dir_all(&rollout_dir).unwrap();

        let now = SystemTime::now();
        let write_timed = |name: &str, body: &str, offset_secs: u64| {
            let path = rollout_dir.join(name);
            fs::write(&path, body).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(now + std::time::Duration::from_secs(offset_secs))
                .unwrap();
            path
        };

        let primary = write_timed(
            "rollout-2026-12-12T00-00-00-main.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"main","cwd":"/work/demo","source":"cli","thread_source":"user"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"primary release verification"}]}}"#,
                "\n"
            ),
            0,
        );
        let side_chat = write_timed(
            "rollout-2026-12-12T00-05-00-side.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"side","cwd":"/work/demo","source":"cli","thread_source":"tui_side_chat","forked_from_id":"main"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"side chat late completion"}]}}"#,
                "\n"
            ),
            30,
        );
        let subagent = write_timed(
            "rollout-2026-12-12T00-06-00-child.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"child","cwd":"/work/demo","source":{"subagent":{"thread_spawn":{"parent_thread_id":"main"}}},"thread_source":"subagent"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"spawned helper task"}]}}"#,
                "\n"
            ),
            45,
        );
        let other = write_timed(
            "rollout-2026-12-12T00-07-00-other.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"other","cwd":"/work/other","source":"cli","thread_source":"user"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"unrelated repo work"}]}}"#,
                "\n"
            ),
            60,
        );

        let src = account_for(ProviderKind::Codex, "codex:src", Some(&codex_home));
        let dst = account_for(ProviderKind::Codex, "codex:dst", None);
        let adapter = CodexAdapter::new();

        // Picks the primary rollout for `/work/demo`, ignoring newer side-chat,
        // subagent, and other-folder rollouts.
        let bundle = adapter
            .build_handoff(
                &SessionId("sess-primary".to_string()),
                "/work/demo",
                &src,
                &dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        assert_eq!(bundle.recent_turns.len(), 1);
        assert_eq!(bundle.recent_turns[0].text, "primary release verification");

        // Does not fall back to an arbitrary latest rollout when no primary rollout matches `cwd`.
        let missing = adapter
            .build_handoff(
                &SessionId("sess-missing".to_string()),
                "/work/missing",
                &src,
                &dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        assert!(missing.recent_turns.is_empty());
        assert!(missing.staged_transcript_path.is_none());

        let explicit = |file: &PathBuf| {
            build_handoff_with_rollout(
                &SessionId("explicit".into()),
                "/work/demo",
                &src,
                &dst,
                "limit",
                &handoff_dir,
                Some(file),
            )
            .unwrap()
        };
        for bad in [&side_chat, &subagent] {
            let bundle = explicit(bad);
            assert!(bundle.recent_turns.is_empty() && bundle.active_prompt.is_none());
            assert!(bundle.staged_transcript_path.is_none() && bundle.watermark.is_none());
        }
        // The client had this one open, and works in another folder than Vapor started it in.
        assert_eq!(explicit(&other).recent_turns[0].text, "unrelated repo work");
        let second = fs::read_to_string(&primary)
            .unwrap()
            .replace("primary release verification", "a second root");
        write_timed("rollout-peer.jsonl", &second, 90);
        let ambiguous = adapter
            .build_handoff(
                &SessionId("ambiguous".into()),
                "/work/demo",
                &src,
                &dst,
                "limit",
                &handoff_dir,
            )
            .unwrap();
        assert!(
            ambiguous.recent_turns.is_empty()
                && ambiguous.staged_transcript_path.is_none()
                && ambiguous.watermark.is_none()
        );
        let exact = build_handoff_with_rollout(
            &SessionId("exact".into()),
            "/work/demo",
            &src,
            &dst,
            "limit",
            &handoff_dir,
            Some(&primary),
        )
        .unwrap();
        assert!(exact.watermark.is_some());
        assert_eq!(exact.recent_turns.len(), 1);
        assert_eq!(exact.recent_turns[0].text, "primary release verification");
        assert!(exact.staged_transcript_path.is_some());
        let _ = fs::remove_dir_all(&dir);
    }
}
