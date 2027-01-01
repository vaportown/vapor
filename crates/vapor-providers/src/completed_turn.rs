// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Reading the latest completed assistant turn from a wrapped client's transcript.
//!
//! Claude Code, Codex, and Antigravity write JSONL. Grok stores each branch
//! in SQLite and reports the outcome separately. Each reader returns None if the conversation
//! ended on an error, a usage limit, an aborted turn, an unfinished JSON line, a pending
//! tool call, or a user message with no assistant reply yet.

use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_proto::{ProviderKind, PublicTurn};

use crate::interrupted::{
    CONTINUE_PROMPT, DEFAULT_TAIL_BYTES, TurnFailure, codex_turn_failure, record_ms,
};

/// Read more only when a large tool result can have pushed a request or
/// turn boundary past [`DEFAULT_TAIL_BYTES`].
const EXPANDED_TAIL_BYTES: usize = 2 * 1024 * 1024;

/// Maximum prior public turns returned for conversation-arc context.
const MAX_PRIOR_TURNS: usize = 4;

/// The latest completed assistant turn at the end of a conversation transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedTurn {
    /// Stable identity of this completed response across re-reads.
    pub id: String,
    /// When the response was recorded, in Unix milliseconds (`0` when absent).
    pub at_ms: u64,
    /// Earlier requests and corrections within this same turn, oldest first. The request of a
    /// failed turn is one of them while only Vapor has typed since.
    /// They are required review input, even if prior history must be clipped.
    pub earlier_requests: Vec<String>,
    /// The latest request in this turn, kept separate to match the handoff.
    pub user_prompt: Option<String>,
    /// The assistant's final text response.
    pub assistant_response: String,
    /// Prior turns, followed by matched answers from this exchange in receipt order.
    pub recent_turns: Vec<PublicTurn>,
    /// Whether the transcript records active background subagents or shells still running.
    pub has_active_background: bool,
    /// At least one explicit question in this turn still needs a reply.
    pub has_pending_question: bool,
}

/// Whether an answer from `at_ms` can have come after a line that Vapor typed at `since_ms`.
/// Antigravity writes whole seconds, and most of its answers have the second of their request.
/// Ask this only about an answer to that very line. What came before it can have its second, too.
#[must_use]
pub fn can_follow(at_ms: u64, since_ms: u64) -> bool {
    let rest_of_its_second = if at_ms.is_multiple_of(1000) { 999 } else { 0 };
    at_ms + rest_of_its_second >= since_ms
}

pub(crate) fn turn_id(provider: &str, key: &str, fallback_text: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(provider.as_bytes());
    digest.update(b"\0completed\0");
    if !key.is_empty() {
        digest.update(key.as_bytes());
    } else {
        digest.update(fallback_text.as_bytes());
    }
    let mut out = String::with_capacity(64);
    for byte in digest.finalize() {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Whether the request before the one at `line` of `text` still waits for an answer. Vapor
/// `typed` a word to go on with it, or something else after its turn had failed.
fn leaves_open(
    failure: fn(&str) -> Option<TurnFailure>,
    text: &str,
    line: &str,
    typed: &str,
) -> bool {
    vapor_core::followup::is_vapor_automated_prompt(typed)
        && !crate::stage::is_recap_prompt(typed)
        && (typed.starts_with(CONTINUE_PROMPT)
            || (text.rfind(line)).is_some_and(|at| failure(&text[..at]).is_some()))
}

pub(crate) fn is_claude_synthetic_user_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("<local-command-stdout>")
        || trimmed.starts_with("<local-command-caveat>")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<task-notification>")
}

/// Extracts the latest completed assistant turn from the tail of a Codex rollout JSONL.
///
/// Fails closed if the last line is incomplete, a failure is unresolved, a new turn or
/// abort follows the completion, or the completion carries an error or no assistant reply.
#[must_use]
pub fn codex_completed_turn(rollout_tail: &str) -> Option<CompletedTurn> {
    if codex_turn_failure(rollout_tail).is_some() {
        return None;
    }
    if !rollout_tail.ends_with('\n')
        || !(rollout_tail.contains("task_complete") || rollout_tail.contains("turn_complete"))
    {
        return None;
    }
    let (status, answers, mut resumed_inputs, replayed) = crate::codex::turn_context(rollout_tail);
    if status.disputed_completion {
        return None;
    }
    // A later genuine end can resolve a dispute. Earlier rejected
    // markers and fallback answers must no longer split this exchange.
    let records = crate::codex::decision_records(rollout_tail, replayed)?;
    let body = records.strip_suffix('\n')?;
    let mut events: Vec<(&str, Value)> = Vec::new();
    let mut found_end = false;
    for line in body.rsplit('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            break;
        };
        // A request, reply, pending question or tool can arrive without a new
        // turn-start event. Use the same activity fence as the failure reader.
        if !found_end {
            if crate::interrupted::codex_turn_activity(&row) {
                return None;
            }
            found_end = row["type"] == "event_msg"
                && matches!(
                    row["payload"]["type"].as_str(),
                    Some("task_complete" | "turn_complete")
                );
        }
        if crate::codex::withheld_input(&row) {
            continue;
        }
        if row["type"] == "event_msg" {
            events.push((line, row));
        } else if let Some(request) = crate::codex::response_request(&row) {
            events.push((
                line,
                serde_json::json!({"payload":{"type":"user_message","message":request}}),
            ));
        } else if let Some(answer) = crate::codex::response_answer(&row) {
            events.push((
                line,
                serde_json::json!({"payload":{"type":"agent_message","message":answer,"phase":"final_answer"}}),
            ));
        }
    }
    let mut idx = 0;
    let (complete_line, complete_row) = loop {
        let (line, row) = events.get(idx)?;
        let kind = row["payload"]["type"].as_str();
        match kind {
            Some("task_complete" | "turn_complete") => break (*line, row),
            Some(
                "task_started" | "turn_started" | "turn_aborted" | "task_aborted" | "user_message"
                | "error",
            ) => return None,
            _ => idx += 1,
        }
    };
    let payload = &complete_row["payload"];
    if !payload["error"].is_null() {
        return None;
    }
    let mut completed_at = &complete_row["timestamp"];
    let mut assistant_response = payload["last_agent_message"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Walk earlier `event_msg` rows to recover `assistant_response` if omitted from
    // `task_complete`, then find `user_prompt` and prior turns.
    let mut user_prompt: Option<String> = None;
    let mut prior_rev: Vec<PublicTurn> = Vec::new();
    let mut earlier_requests: Vec<String> = Vec::new();
    let mut in_current_turn = true;
    let mut still_open = false;
    let prior = &events[idx + 1..];
    for (i, (line, row)) in prior.iter().enumerate() {
        let ev = &row["payload"];
        match ev["type"].as_str() {
            Some("agent_message") => {
                let Some(text) = ev["message"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if assistant_response.is_none()
                    && (ev["phase"].is_null() || ev["phase"] == "final_answer")
                {
                    assistant_response = Some(text.to_owned());
                } else if user_prompt.is_some()
                    && prior_rev.len() < MAX_PRIOR_TURNS
                    && prior_rev.last().is_none_or(|t| t.text != text)
                {
                    prior_rev.push(PublicTurn {
                        role: "assistant".into(),
                        text: text.to_owned(),
                    });
                }
            }
            Some("user_message") => {
                assistant_response.as_ref()?;
                let Some(text) = crate::codex::event_request(ev) else {
                    continue;
                };
                // Add only matched form answers below, in delivery order.
                if vapor_core::followup::is_question_reply(text) {
                    continue;
                }
                // An answer submitted on a later turn resumes the entire
                // request behind that form. Count physical input records
                // before coalescing duplicates. A later correction still
                // belongs after the instructions that opened the form.
                if in_current_turn || still_open || resumed_inputs > 0 {
                    resumed_inputs = resumed_inputs.saturating_sub(1);
                    // Steering a running turn does not supersede every earlier
                    // condition. Only fold adjacent copies of the same input
                    // (response_item and event_msg), never an A, B, A sequence.
                    if user_prompt.is_none() {
                        user_prompt = Some(text.to_owned());
                    } else if earlier_requests
                        .last()
                        .or(user_prompt.as_ref())
                        .is_some_and(|last| last != text)
                    {
                        earlier_requests.push(text.to_owned());
                    }
                } else if user_prompt.as_deref() != Some(text)
                    && prior_rev.len() < MAX_PRIOR_TURNS
                    && prior_rev
                        .last()
                        .is_none_or(|t| t.role != "user" || t.text != text)
                {
                    prior_rev.push(PublicTurn {
                        role: "user".into(),
                        text: text.to_owned(),
                    });
                }
            }
            Some("task_started" | "turn_started" | "task_complete" | "turn_complete") => {
                if in_current_turn
                    && matches!(ev["type"].as_str(), Some("task_complete" | "turn_complete"))
                    && crate::codex::same_turn(payload["turn_id"].as_str(), ev)
                {
                    // A replay must not refresh the review identity or
                    // make an old completion look newer than this client.
                    if !ev["error"].is_null() {
                        return None;
                    }
                    completed_at = &row["timestamp"];
                    if let Some(earlier) = ev["last_agent_message"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if assistant_response
                            .as_deref()
                            .is_some_and(|answer| answer != earlier)
                        {
                            return None;
                        }
                        assistant_response.get_or_insert_with(|| earlier.to_owned());
                    }
                    continue;
                }
                if in_current_turn
                    && matches!(ev["type"].as_str(), Some("task_started" | "turn_started"))
                    && let Some(start) = ev["turn_id"].as_str()
                {
                    if payload["turn_id"].as_str().is_some_and(|end| start != end) {
                        return None;
                    }
                    // Replayed markers, including a completion followed by
                    // another start for the same ID, do not start a new task.
                    if prior[i + 1..]
                        .iter()
                        .map(|(_, r)| &r["payload"])
                        .find(|p| {
                            matches!(
                                p["type"].as_str(),
                                Some(
                                    "task_started"
                                        | "turn_started"
                                        | "task_complete"
                                        | "turn_complete"
                                )
                            )
                        })
                        .is_some_and(|previous| crate::codex::same_turn(Some(start), previous))
                    {
                        continue;
                    }
                }
                assistant_response.as_ref()?;
                in_current_turn = false;
                if matches!(ev["type"].as_str(), Some("task_started" | "turn_started")) {
                    still_open =
                        (earlier_requests.last().or(user_prompt.as_ref())).is_some_and(|typed| {
                            leaves_open(codex_turn_failure, &records, line, typed)
                        });
                }
            }
            Some("error" | "turn_aborted" | "task_aborted") if in_current_turn => {
                return None;
            }
            _ => {}
        }
        if !in_current_turn
            && !still_open
            && resumed_inputs == 0
            && user_prompt.is_some()
            && prior_rev.len() >= MAX_PRIOR_TURNS
        {
            break;
        }
    }
    let assistant_response = assistant_response?;
    prior_rev.reverse();

    let at_ms = record_ms(completed_at).unwrap_or(0);
    let key = match (
        payload["turn_id"].as_str().filter(|s| !s.is_empty()),
        completed_at.as_str().filter(|s| !s.is_empty()),
    ) {
        (Some(tid), Some(ts)) => format!("{tid}:{ts}"),
        (Some(tid), None) => tid.to_owned(),
        (None, Some(ts)) => ts.to_owned(),
        (None, None) => String::new(),
    };
    let id = turn_id("codex", &key, complete_line);
    // The forward reader saw more of this exchange than the reverse
    // scan could prove. Never review a suffix as a complete request.
    if resumed_inputs != 0 {
        return None;
    }
    earlier_requests.reverse();
    prior_rev.extend(answers);

    Some(CompletedTurn {
        id,
        at_ms,
        earlier_requests,
        user_prompt,
        assistant_response,
        recent_turns: prior_rev,
        has_active_background: status.has_active_background,
        has_pending_question: status.has_pending_question,
    })
}

mod antigravity;
mod claude;
mod follow;
mod steps;
#[cfg(test)]
pub(crate) use antigravity::written as antigravity_rows;
pub use antigravity::{
    AntigravityLimitSnapshot, antigravity_completed_turn, antigravity_retry_current,
};
pub(crate) use antigravity::{
    agy_agent, agy_has_tool_calls, agy_news, agy_step_text, agy_written,
    asked as antigravity_asked, finished as agy_finished,
};
pub use claude::claude_completed_turn;
pub(crate) use claude::{compact as compact_claude, has_turn as claude_has_turn};

/// The end of a conversation. Claude's and Antigravity's hold the whole exchange, however long
/// it is. A long result in Codex's file can push the request, open questions, and earlier work
/// out of both windows. The refusal at the end still counts then. The handoff reads the whole
/// file and names the request.
pub struct TurnTail {
    provider: ProviderKind,
    revision: crate::stage::TranscriptRevision,
    records: String,
    start_known: bool,
    clipped_codex: Option<crate::stage::TranscriptRevision>,
    local: std::sync::OnceLock<crate::codex::RolloutCheck>,
}

impl TurnTail {
    /// The state of the file that all of this was read from. Whoever counts on from here has
    /// to begin at its end.
    pub fn revision(&self) -> &crate::stage::TranscriptRevision {
        &self.revision
    }

    /// Inspect the latest records for a refusal or progress after it.
    pub fn records(&self) -> &str {
        &self.records
    }

    /// A complete turn start is necessary for a retry or follow-up. Readers
    /// still check the last line and the client's completion marker.
    pub fn for_automation(&self) -> Option<&str> {
        match self.checked(self.local_check()) {
            std::task::Poll::Ready(result) => result,
            std::task::Poll::Pending => None,
        }
    }

    /// An incomplete window can still establish a limit. A cancellation
    /// or an error for a different turn in the checked file rules it out.
    pub fn rejects_refusal(&self) -> bool {
        self.clipped_codex
            .as_ref()
            .is_some_and(|revision| self.local_check().rejects_refusal(revision))
    }

    /// A clipped tail can contain a user record replayed by a different
    /// turn. Prefer the checked exchange, which still knows its owner.
    /// Only open the full log for a possible failure.
    pub fn for_failure(&self) -> Option<&str> {
        if self.clipped_codex.is_none() {
            return Some(self.records());
        }
        if !crate::interrupted::codex_failure_candidate(self.records()) {
            return None;
        }
        if self.rejects_refusal() {
            return None;
        }
        Some(self.for_automation().unwrap_or_else(|| self.records()))
    }

    /// Whether the agent can go on only after the person has said something: a question is open,
    /// or Codex's file disputes its own last answer.
    pub fn asks_person(&self) -> bool {
        match self.provider {
            ProviderKind::Claude => crate::claude::question_pending(&self.records),
            // The question can lie far before these records.
            ProviderKind::Codex => (self.clipped_codex.as_ref())
                .and_then(|revision| self.local_check().waiting(revision))
                .unwrap_or_else(|| crate::codex::turn_status(&self.records).waiting()),
            ProviderKind::Antigravity | ProviderKind::Grok => false,
        }
    }

    /// Whether the last answer waits for other agents. They end with their client, and what they
    /// were doing is then cut off.
    pub fn waits_for_agents(&self) -> bool {
        self.provider == ProviderKind::Claude
            && (crate::claude::interrupted_background(&self.records).iter())
                .any(crate::claude::BackgroundWork::is_agent)
    }

    /// Whether Claude's last turn broke off, at a refusal or another failure or because somebody
    /// stopped it, and nothing has followed.
    pub fn broke_off(&self) -> bool {
        self.provider == ProviderKind::Claude && claude::broke_off(&self.records)
    }

    /// Whether Claude's turn runs, by the client's own record, where the screen doesn't show it.
    /// The record can't always tell, such as after a request without an answer, or after a last
    /// answer in a turn that the client hasn't closed. With it comes the time of the row that this
    /// goes by. Until a newer one, nothing has begun or ended.
    pub fn turn_runs(&self) -> Option<(Option<bool>, u64)> {
        let claude = self.provider == ProviderKind::Claude;
        claude.then(|| claude::turn_runs(&self.records)).flatten()
    }

    /// When Claude's newest answer began, by its own clock, and the model that gives it.
    /// Nothing while a tool works for it.
    pub fn answer_without_tool(&self) -> Option<(u64, String)> {
        claude::answer_without_tool(&self.records).filter(|_| self.provider == ProviderKind::Claude)
    }

    /// The messages that the client still holds back from the agent, oldest first. Only Claude
    /// Code writes them down.
    pub fn waiting(&self) -> Vec<crate::claude::Waiting> {
        crate::claude::Inbox::held(&self.records)
    }

    fn local_check(&self) -> &crate::codex::RolloutCheck {
        self.local.get_or_init(|| {
            let mut check = crate::codex::RolloutCheck::default();
            if let Some(revision) = &self.clipped_codex {
                // A failed read leaves an empty check. This snapshot
                // cannot authorize work. The next read gets a new one.
                let _ = check.refresh(&revision.path);
            }
            check
        })
    }

    /// The terminal reader can perform the first scan off its input loop.
    /// Pending evidence can never authorize a review, retry or receipt.
    pub fn checked<'a>(
        &'a self,
        check: &'a crate::codex::RolloutCheck,
    ) -> std::task::Poll<Option<&'a str>> {
        if let Some(revision) = &self.clipped_codex {
            return check.current(revision);
        }
        std::task::Poll::Ready(self.start_known.then_some(&self.records))
    }
}

/// Widen only when a turn boundary is missing. Never splice two reads
/// of a changing conversation.
pub fn read_turn_tail(provider: ProviderKind, path: &Path) -> std::io::Result<TurnTail> {
    read_window(provider, path, false)
}

/// A visible refusal needs the last activity timestamp even if a single
/// tool result fills the entire tail. Only this path may read beyond
/// the bounded windows synchronously. Routine terminal polls stay bounded.
pub fn read_limit_tail(provider: ProviderKind, path: &Path) -> std::io::Result<TurnTail> {
    read_window(provider, path, true)
}

fn read_window(provider: ProviderKind, path: &Path, at_limit: bool) -> std::io::Result<TurnTail> {
    use crate::interrupted::read_tail_window;
    if provider != ProviderKind::Codex {
        let (records, revision) = if provider == ProviderKind::Grok {
            crate::grok::read_at(path, at_limit)?
        } else {
            follow::read_at(provider, path, false)?
        };
        return Ok(TurnTail {
            provider,
            revision,
            records,
            start_known: true,
            clipped_codex: None,
            local: std::sync::OnceLock::new(),
        });
    }
    let read = |size| -> std::io::Result<TurnTail> {
        let original = crate::stage::TranscriptRevision::read(path)?;
        let (records, from_start) = read_tail_window(path, size)?;
        let start_known = from_start || tail_has_boundary(&records);
        if crate::stage::TranscriptRevision::read(path)? != original {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "Codex is still writing",
            ));
        }
        Ok(TurnTail {
            provider,
            revision: original.clone(),
            records,
            start_known,
            // Keep the same validation when the second read happened
            // to reach the start. A delayed end can still be replayed.
            clipped_codex: (!from_start || size == EXPANDED_TAIL_BYTES).then_some(original),
            local: std::sync::OnceLock::new(),
        })
    };
    let tail = read(DEFAULT_TAIL_BYTES)?;
    if tail.start_known {
        return Ok(tail);
    }
    let mut wider = read(EXPANDED_TAIL_BYTES)?;
    if !wider.start_known && wider.records.is_empty() {
        // A complete, very large tool result and a partial row both
        // leave the raw tail empty. Only the checked reader can tell
        // them apart and preserve the activity timestamp for a limit.
        if at_limit && let Some(checked) = wider.for_automation().filter(|s| !s.is_empty()) {
            wider.records = checked.to_owned();
            return Ok(wider);
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "waiting for a complete conversation record",
        ));
    }
    Ok(wider)
}

fn tail_has_boundary(tail: &str) -> bool {
    // A client may replay the same start (or end) after the original
    // request and form have scrolled out of this read. A clipped window
    // needs a start for the current turn and evidence of a previous
    // one. Two ends alone can be a delayed replay from an unseen turn.
    let mut latest = None;
    let mut started = false;
    for line in tail.lines().rev() {
        if ![
            "task_started",
            "task_complete",
            "turn_started",
            "turn_complete",
        ]
        .iter()
        .any(|s| line.contains(s))
        {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row["type"] != "event_msg" {
            continue;
        }
        let item = &row["payload"];
        if !matches!(
            item["type"].as_str(),
            Some("task_started" | "turn_started" | "task_complete" | "turn_complete")
        ) {
            continue;
        }
        if let Some(id) = item["turn_id"].as_str().filter(|v| !v.trim().is_empty()) {
            if latest.as_deref().is_some_and(|newer| newer != id) {
                return started;
            }
            latest.get_or_insert_with(|| id.to_owned());
            started |= matches!(item["type"].as_str(), Some("task_started" | "turn_started"));
        }
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) id: Option<(u64, u64)>,
    pub(crate) len: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileStamp {
    pub(crate) fn read(path: &Path) -> std::io::Result<Self> {
        let meta = path.symlink_metadata()?;
        Ok(Self {
            id: vapor_os::private_file::file_identity(&meta),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    pub(crate) fn companion(provider: ProviderKind, path: &Path) -> Option<Self> {
        let other = match provider {
            ProviderKind::Claude | ProviderKind::Codex => return None,
            ProviderKind::Antigravity => path.with_file_name("transcript_full.jsonl"),
            ProviderKind::Grok => crate::grok::usage_path(path),
        };
        Self::read(&other).ok()
    }
}

/// Files whose changes can complete or retract a worker's answer. Compare
/// them independently since either writer can replace a file at the same size.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TurnStamp(FileStamp, Option<FileStamp>);

impl TurnStamp {
    pub fn read(provider: ProviderKind, path: &Path) -> Option<Self> {
        Some(Self(
            FileStamp::read(path).ok()?,
            FileStamp::companion(provider, path),
        ))
    }
}

/// Reads the latest completed turn from a verified conversation file `path` on disk. The first
/// read of a long conversation takes a moment. A caller who can't wait uses
/// [`poll_completed_turn`].
#[must_use]
pub fn read_completed_turn(provider: ProviderKind, path: &Path) -> Option<CompletedTurn> {
    match provider {
        ProviderKind::Claude => claude_completed_turn(&follow::read(provider, path, true).ok()?),
        ProviderKind::Codex => poll_completed_turn(provider, path).ok()?,
        ProviderKind::Antigravity => antigravity::read(path, true).ok()?,
        ProviderKind::Grok => crate::grok::completed(path).ok()?,
    }
}

/// As [`read_completed_turn`], without waiting for a long read or for a client that is
/// writing. `WouldBlock` asks for a later look.
pub fn poll_completed_turn(
    provider: ProviderKind,
    path: &Path,
) -> std::io::Result<Option<CompletedTurn>> {
    let parse = match provider {
        ProviderKind::Claude => claude_completed_turn,
        ProviderKind::Codex => codex_completed_turn,
        ProviderKind::Antigravity => return antigravity::read(path, false),
        ProviderKind::Grok => return crate::grok::completed(path),
    };
    let window = read_turn_tail(provider, path)?;
    Ok(window.for_automation().and_then(parse))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::fs;

    /// Poll an immutable test file until its background read completes.
    /// A concurrent test can evict the cached conversation between two looks.
    pub(super) fn read_when_ready<T>(look: impl Fn() -> std::io::Result<T>) -> T {
        loop {
            match look() {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::yield_now();
                }
                seen => return seen.unwrap(),
            }
        }
    }

    fn lines(rows: &[Value]) -> String {
        let mut out = String::new();
        for row in rows {
            out.push_str(&antigravity_rows::framed(row).to_string());
            out.push('\n');
        }
        out
    }

    /// Claude Code can write between two looks at its file. The next client gets each message
    /// once, so the seal has to be of the state that the window has read.
    #[test]
    fn a_message_that_came_between_two_looks_waits_once() {
        use crate::stage::TranscriptRevision;
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let queued = |text: &str| {
            let row = json!({"type": "queue-operation", "operation": "enqueue", "content": text});
            format!("{row}\n")
        };
        let add = |rows: &str| {
            let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(rows.as_bytes()).unwrap();
        };
        let asked = json!({"type": "user", "message": {"role": "user", "content": "Build it."}});
        fs::write(&path, format!("{asked}\n{}", queued("One"))).unwrap();
        let earlier = TranscriptRevision::read(&path).unwrap();
        add(&queued("Two"));
        let window = read_limit_tail(ProviderKind::Claude, &path).unwrap();
        add(&queued("Three"));
        let left = |look: &TranscriptRevision| -> Vec<String> {
            (look
                .for_switch()
                .waiting(&window.waiting(), None)
                .into_iter())
            .map(|message| message.text)
            .collect()
        };
        assert_eq!(left(&earlier), ["One", "Two", "Two", "Three"]);
        assert_eq!(left(window.revision()), ["One", "Two", "Three"]);
    }

    fn assert_form_context(turns: &[PublicTurn]) {
        let texts = turns
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for text in ["Which target?", "Desktop", "Which tests?", "Smoke"] {
            assert_eq!(
                texts.matches(text).count(),
                1,
                "missing or repeated {text}: {texts}"
            );
        }
        assert!(!texts.contains("not public"), "{texts}");
    }

    #[test]
    fn native_form_context_binds_visible_answers_only_once() {
        let q = json!([{"id":"first","question":"Which target?"},{"id":"second","question":"Which tests?"}]);
        let prompt = json!({"type":"event_msg","payload":{"type":"user_message","message":"Check both builds."}});
        let ask = json!({"type":"event_msg","payload":{"type":"request_user_input","call_id":"c","questions":q}});
        let call = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"c","arguments":json!({"questions":q}).to_string()}});
        let answers = json!({"first":{"answers":["Desktop"]},"second":{"answers":["Smoke"]},"unknown":{"answers":["not public"]}});
        let reply = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":json!({"answers":answers,"debug":"not public"}).to_string()}});
        let item = |kind: &str| json!({"type":"event_msg","payload":{"type":kind,"item":{"type":"RequestUserInput","id":"c","questions":q,"answers":answers}}});
        let finish = json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Ready."}});
        for exchange in [
            vec![call.clone(), reply.clone()],
            vec![item("item_started"), item("item_completed")],
            vec![ask, call, item("item_completed"), reply],
        ] {
            let mut events = vec![prompt.clone()];
            events.extend(exchange);
            for n in 0..30 {
                events.push(json!({"type":"event_msg","payload":{"type":"agent_message","phase":"commentary","message":format!("Progress {n}")}}));
            }
            events.push(finish.clone());
            let log = lines(&events);
            let turn = codex_completed_turn(&log).unwrap();
            assert!(!turn.has_pending_question);
            assert_eq!(turn.user_prompt.as_deref(), Some("Check both builds."));
            assert_form_context(&turn.recent_turns);
            let history = crate::codex::extract_public_turns(&log, 20);
            assert_eq!(history.len(), 20);
            assert_eq!(history.first().unwrap().text, "Check both builds.");
            assert_eq!(history.last().unwrap().text, "Ready.");
            assert_form_context(&history);
        }
    }

    #[test]
    fn native_form_context_never_accepts_a_failed_or_ambiguous_result() {
        let ask = |q: Value| json!({"type":"event_msg","payload":{"type":"request_user_input","call_id":"c","questions":q}});
        let first = json!({"id":"first","question":"Which target?"});
        let other = json!({"id":"first","question":"Which tests?"});
        let answers = json!({"first":{"answers":["Desktop"]}});
        let ok = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":{"answers":answers}}});
        let finish = json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Ready."}});
        for (q, field, value) in [
            (json!([first.clone()]), "error", json!("interrupted")),
            (json!([first.clone()]), "is_error", json!("true")),
            (json!([first.clone()]), "status", json!("failed")),
            (json!([first.clone(), other]), "is_error", json!(false)),
        ] {
            let mut reply = ok.clone();
            reply["payload"][field] = value;
            let log = lines(&[ask(q), reply, finish.clone()]);
            let turn = codex_completed_turn(&log).unwrap();
            assert!(turn.has_pending_question, "{log}");
            assert!(!turn.recent_turns.iter().any(|t| t.text.contains("Desktop")));
        }
    }

    #[test]
    fn claude_form_context_requires_answers_to_all_declared_questions() {
        let start =
            json!({"type":"user","sessionId":"a","message":{"content":"Check both builds."}});
        let ask = json!({"type":"assistant","sessionId":"a","message":{"id":"tool","stop_reason":"tool_use","content":[{
            "type":"tool_use","name":"AskUserQuestion","id":"ask","input":{"questions":[{"question":"Which target?"},{"question":"Which tests?"}]}
        }]}});
        let result = |id: &str, answers: Value| {
            json!({"type":"user","sessionId":"a","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"not public"}]},
            "toolUseResult":{"answers":answers,"debug":"not public"}})
        };
        let answers =
            json!({"Which target?":"Desktop","Which tests?":"Smoke","Unrelated":"not public"});
        let finish = json!({"type":"assistant","sessionId":"a","message":{"id":"done","stop_reason":"end_turn","content":"Ready."}});
        for (reply, waiting) in [
            (result("ask", json!({"Which target?":"Desktop"})), true),
            (
                result("ask", json!({"Which target?":"Desktop","Which tests?":" "})),
                true,
            ),
            (result("wrong", answers.clone()), true),
            (result("ask", answers.clone()), false),
        ] {
            let log = lines(&[start.clone(), ask.clone(), reply, finish.clone()]);
            let turn = claude_completed_turn(&log).unwrap();
            assert_eq!(turn.has_pending_question, waiting, "{log}");
            assert_eq!(turn.user_prompt.as_deref(), Some("Check both builds."));
            let history = crate::claude::extract_public_turns(&log, 20);
            assert!(history.iter().all(|t| !t.text.contains("not public")));
            if !waiting {
                assert_form_context(&turn.recent_turns);
                assert_form_context(&history);
            }
        }
        let reply = result("ask", answers);
        let replay = lines(&[
            start.clone(),
            ask.clone(),
            reply.clone(),
            ask.clone(),
            finish.clone(),
        ]);
        assert!(!claude_completed_turn(&replay).unwrap().has_pending_question);
        let mut hidden = ask.clone();
        hidden["message"]["content"][0]["input"]["isSecret"] = json!(true);
        let mut hidden_option = ask.clone();
        hidden_option["message"]["content"][0]["input"]["questions"][1]["options"] =
            json!([{"label":"Smoke","hidden":true}]);
        let mut cancelled = reply.clone();
        cancelled["canceled"] = json!(true);
        for (a, b) in [
            (&cancelled, &reply),
            (&reply, &cancelled),
            (&ask, &hidden),
            (&hidden, &ask),
            (&ask, &hidden_option),
            (&hidden_option, &ask),
        ] {
            let log = lines(&[
                start.clone(),
                ask.clone(),
                a.clone(),
                b.clone(),
                reply.clone(),
                finish.clone(),
            ]);
            let turn = claude_completed_turn(&log).unwrap();
            assert!(turn.has_pending_question);
            for turns in [
                turn.recent_turns,
                crate::claude::extract_public_turns(&log, 20),
            ] {
                assert!(!turns.iter().any(|t| t.text.contains("Desktop")));
            }
        }
        for (request, response) in [(hidden, reply), (ask, cancelled)] {
            let log = lines(&[start.clone(), request, response, finish.clone()]);
            let turn = claude_completed_turn(&log).unwrap();
            assert!(turn.has_pending_question);
            for turns in [
                turn.recent_turns,
                crate::claude::extract_public_turns(&log, 20),
            ] {
                assert!(!turns.iter().any(|t| t.text.contains("Desktop")));
            }
        }
    }

    #[test]
    fn native_questions_need_answers_for_the_same_call_and_every_item() {
        let args = json!({"questions":[{"id":"first"},{"id":"second"}]});
        let ask = json!({"type":"event_msg","payload":{"type":"request_user_input","call_id":"c","questions":args["questions"]}});
        let call = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"c","arguments":args.to_string()}});
        let panel = |kind: &str| json!({"type":"event_msg","payload":{"type":kind,"item":{"type":"RequestUserInput","id":"c","questions":args["questions"]}}});
        let answer = |id: &str, second: &str| {
            let data =
                json!({"answers":{"first":{"answers":["one"]},"second":{"answers":[second]}}});
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":id,"output":data.to_string()}})
        };
        let done = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","last_agent_message":"Here is the status."}});
        for form in [ask, call, panel("item_started")] {
            let waiting = |response: Value| {
                codex_completed_turn(&lines(&[form.clone(), response, done.clone()]))
                    .unwrap()
                    .has_pending_question
            };
            assert!(waiting(panel("item_completed")));
            assert!(waiting(answer("other", "two")));
            assert!(waiting(answer("c", " ")));
            assert!(!waiting(answer("c", "two")));
            // [queue.unsure] An ID can match an answer but cannot tell
            // the next client which question the person answered.
            let log = lines(&[form, answer("c", "unlabeled answer"), done.clone()]);
            let turn = codex_completed_turn(&log).unwrap();
            assert!(!turn.has_pending_question);
            for turns in [
                turn.recent_turns,
                crate::codex::extract_public_turns(&log, 20),
            ] {
                assert!(!turns.iter().any(|t| t.text.contains("unlabeled answer")));
            }
        }
    }

    #[test]
    fn marked_or_unbound_answers_stay_out_of_both_readers() {
        let done = json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Ready."}});
        let check = |mut events: Vec<Value>| {
            events.push(done.clone());
            let log = lines(&events);
            let turn = codex_completed_turn(&log).unwrap();
            assert!(turn.has_pending_question);
            for turns in [
                turn.recent_turns,
                crate::codex::extract_public_turns(&log, 20),
            ] {
                assert!(!turns.iter().any(|t| t.text.contains("private marker")));
            }
        };
        let title = "Which target?";
        for mark_form in [true, false] {
            let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":title,"isSecret":mark_form}]}}});
            let body = json!([{"question":title,"answer":"private marker","is_secret":!mark_form,"questionItemId":json!(["request_user_input_async","ask",0]).to_string()}]);
            let message = format!(
                "<send_user_message_question_reply>\n{body}\n</send_user_message_question_reply>"
            );
            check(vec![
                ask,
                json!({"type":"event_msg","payload":{"type":"user_message","message":message}}),
            ]);
        }
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":title}]}}});
        let item = json!({"question":title,"answer":"private marker","questionItemId":json!(["request_user_input_async","ask",0]).to_string()});
        let reply = |item: Value| json!({"type":"event_msg","payload":{"type":"user_message","message":format!("<send_user_message_question_reply>[{item}]</send_user_message_question_reply>")}});
        let mut hidden_option = ask.clone();
        hidden_option["payload"]["arguments"]["questions"][0]["options"] =
            json!([{"label":"private marker","sensitive":true}]);
        check(vec![hidden_option, reply(item.clone())]);
        for flag in [
            "is_secret",
            "isSecret",
            "secret",
            "hidden",
            "sensitive",
            "cancelled",
            "canceled",
            "isError",
        ] {
            let mut form = ask.clone();
            form["payload"]["arguments"][flag] = json!(true);
            check(vec![form, reply(item.clone())]);
            let mut message = reply(item.clone());
            message["payload"][flag] = json!(true);
            check(vec![ask.clone(), message]);
            let mut outer = reply(item.clone());
            outer[flag] = json!(true);
            check(vec![ask.clone(), outer]);
            let mut part =
                json!({"type":"input_text","text":reply(item.clone())["payload"]["message"]});
            part[flag] = json!(true);
            check(vec![
                ask.clone(),
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[part]}}),
            ]);
            let mut marked = item.clone();
            marked[flag] = json!(true);
            check(vec![ask.clone(), reply(marked)]);
        }
        let questions = json!([{"id":"target","question":title}]);
        let ask = json!({"type":"event_msg","payload":{"type":"request_user_input","call_id":"c","questions":questions}});
        for flag in ["is_secret", "isSecret", "cancelled", "is_error"] {
            let output = json!({"answers":{"target":{(flag):true,"answers":["private marker"]}}});
            check(vec![
                ask.clone(),
                json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":output}}),
            ]);
        }
        let mut flagged = ask.clone();
        flagged["isSecret"] = json!(true);
        check(vec![
            flagged,
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":{"answers":{"target":{"answers":["private marker"]}}}}}),
        ]);
        let mut hidden = ask.clone();
        hidden["payload"]["is_secret"] = json!(true);
        check(vec![
            hidden,
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":{"answers":{"target":{"answers":["private marker"]}}}}}),
        ]);
        let completion = json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"RequestUserInput","id":"c","questions":[{"id":"target","question":"A different question?"}],"answers":{"target":{"answers":["private marker"]}}}}});
        check(vec![completion.clone()]);
        check(vec![ask, completion]);
    }

    #[test]
    fn a_marked_copy_cannot_be_republished_by_a_second_record() {
        let user =
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Keep testing."}});
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","last_agent_message":"First test passed."}});
        let verify = |call: &Value, private: Value, public: Value| {
            for (a, b) in [(&private, &public), (&public, &private)] {
                let log = lines(&[
                    user.clone(),
                    call.clone(),
                    a.clone(),
                    b.clone(),
                    end.clone(),
                ]);
                let turn = codex_completed_turn(&log).unwrap();
                assert_eq!(turn.user_prompt.as_deref(), Some("Keep testing."));
                assert!(turn.has_pending_question);
                for turns in [
                    turn.recent_turns,
                    crate::codex::extract_public_turns(&log, 20),
                ] {
                    assert!(!turns.iter().any(|t| t.text.contains("private marker")));
                }
            }
        };
        let q = json!([{"id":"q","question":"Target?"}]);
        let native = json!({"type":"event_msg","payload":{"type":"request_user_input","call_id":"c","questions":q}});
        let panel = |secret: bool| json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"RequestUserInput","id":"c","questions":q,"answers":{"q":{"answers":["private marker"],"is_secret":secret}}}}});
        let answer = |secret: bool| json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":{"answers":{"q":{"isSecret":secret,"answers":["private marker"]}}}}});
        for flag in [true, false] {
            verify(&native, panel(flag), answer(!flag));
        }
    }

    #[test]
    fn codex_single_replies_and_ide_context_stay_with_the_original_call() {
        let user =
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Keep testing."}});
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Target?"}]}}});
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":"First test passed."}});
        for prefix in [
            "",
            "# Context from my IDE setup:\neditor marker\n## My request for Codex:\n",
        ] {
            for secret in [false, true] {
                let item = json!({"question":"Target?","answer":"Phone","questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"isSecret":secret});
                let message = format!(
                    "{prefix}<send_user_message_question_reply>{item}</send_user_message_question_reply>"
                );
                let reply =
                    json!({"type":"event_msg","payload":{"type":"user_message","message":message}});
                let turn =
                    codex_completed_turn(&lines(&[user.clone(), ask.clone(), reply, end.clone()]))
                        .unwrap();
                assert_eq!(turn.user_prompt.as_deref(), Some("Keep testing."));
                assert_eq!(turn.has_pending_question, secret);
                assert!(
                    !turn
                        .recent_turns
                        .iter()
                        .any(|t| t.text.contains("editor marker"))
                );
                assert_eq!(
                    turn.recent_turns.iter().any(|t| t.text.contains("Phone")),
                    !secret
                );
            }
        }
    }

    #[test]
    fn a_public_block_cannot_expose_a_marked_reply_or_its_echo() {
        let user =
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Keep testing."}});
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Target?"}]}}});
        let reply = |secret: bool| {
            let item = json!({"question":"Target?","answer":"private marker","questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"isSecret":secret});
            format!("<send_user_message_question_reply>[{item}]</send_user_message_question_reply>")
        };
        let public = json!({"type":"input_text","text":"Extra context"});
        let private = json!({"type":"input_text","text":reply(false),"is_secret":true});
        let event = |secret: bool| json!({"type":"event_msg","payload":{"type":"user_message","message":reply(secret)}});
        let message = |content: Value| json!({"type":"response_item","payload":{"type":"message","role":"user","content":content}});
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":"First test passed."}});
        for marked in [
            message(json!([public, private])),
            message(json!([private, public])),
            message(json!([private])),
            message(json!([public,{"type":"input_text","text":reply(true)}])),
            event(true),
        ] {
            for extra in [
                vec![marked.clone()],
                vec![event(false), marked.clone()],
                vec![marked, event(false)],
            ] {
                let mut rows = vec![user.clone(), ask.clone()];
                rows.extend(extra);
                rows.push(end.clone());
                let log = lines(&rows);
                let turn = codex_completed_turn(&log).unwrap();
                assert_eq!(turn.user_prompt.as_deref(), Some("Keep testing."));
                assert!(turn.has_pending_question);
                for turns in [
                    turn.recent_turns,
                    crate::codex::extract_public_turns(&log, 20),
                ] {
                    assert!(!turns.iter().any(|t| t.text.contains("private marker")));
                }
            }
        }
    }

    #[test]
    fn recovery_keeps_only_matched_choices_across_replayed_messages() {
        let mut rows = vec![
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Check the builds."}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{
                "questions":(0..24).map(|i|json!({"title":format!("Which target {i}?")})).collect::<Vec<_>>()
            }}}),
        ];
        let message = |index: usize, value: &str| {
            let answer = |call: &str, answer: &str| {
                json!({"question":format!("Which target {index}?"),"answer":answer,
                "questionItemId":json!(["request_user_input_async",call,index]).to_string(),"ignored":"not public"})
            };
            let text = format!(
                "<send_user_message_question_reply>\n{}\n</send_user_message_question_reply>",
                json!([answer("stale", "not public"), answer("ask", value)])
            );
            json!({"type":"event_msg","payload":{"type":"user_message","message":text}})
        };
        for i in (0..24).rev() {
            rows.push(message(i, &format!("Build {i}.")));
        }
        rows.push(message(6, "Build 6."));
        let finish = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":"Ready."}});
        rows.push(finish.clone());
        let log = lines(&rows);
        let turn = codex_completed_turn(&log).unwrap();
        assert!(!turn.has_pending_question);
        assert_eq!(turn.user_prompt.as_deref(), Some("Check the builds."));
        for context in [
            turn.recent_turns,
            crate::codex::extract_public_turns(&log, 20),
        ] {
            let text = context.iter().map(|t| t.text.as_str()).collect::<String>();
            assert!(!text.contains("not public"));
            for i in 0..24 {
                assert_eq!(text.matches(&format!("Build {i}.")).count(), 1);
            }
        }
        rows.pop();
        rows.push(message(6, "A different choice."));
        rows.push(finish);
        let log = lines(&rows);
        let turn = codex_completed_turn(&log).unwrap();
        assert!(turn.has_pending_question);
        for context in [
            turn.recent_turns,
            crate::codex::extract_public_turns(&log, 20),
        ] {
            let text = context.iter().map(|t| t.text.as_str()).collect::<String>();
            for i in 0..24 {
                assert_eq!(text.matches(&format!("Build {i}.")).count(), 1);
            }
        }
    }

    #[test]
    fn an_async_answer_preserves_the_instructions_that_opened_the_form() {
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}});
        let finish = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Ready."}});
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"choose","arguments":{"questions":[{"title":"Which target?"}]}}});
        let user =
            |msg: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":msg}});
        let input = |msg: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":msg}]}});
        let reply = format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"questionItemId":json!(["request_user_input_async","choose",0]).to_string(),"question":"Which target?","answer":"Desktop"}])
        );
        for starts in [true, false] {
            let mut records = vec![
                start("old"),
                user("Unrelated."),
                finish("old"),
                start("a"),
                user("Do not publish."),
                input("Do not publish."),
                input("Check 1."),
                user("Check 2."),
                user("Check 1."),
                user("Check both builds."),
                ask.clone(),
                finish("a"),
            ];
            if starts {
                records.push(start("b"));
            }
            let mut fresh = records.clone();
            fresh.extend([user("New task."), finish("b")]);
            let independent = codex_completed_turn(&lines(&fresh)).unwrap();
            assert_eq!(independent.user_prompt.as_deref(), Some("New task."));
            assert!(independent.earlier_requests.is_empty());

            records.extend([input(&reply), user(&reply)]);
            for steer in [false, true] {
                let mut exchange = records.clone();
                let mut expected = vec!["Do not publish.", "Check 1.", "Check 2.", "Check 1."];
                let latest = if steer {
                    expected.push("Check both builds.");
                    exchange.push(user("Report the results."));
                    "Report the results."
                } else {
                    "Check both builds."
                };
                exchange.push(finish("b"));
                let turn = codex_completed_turn(&lines(&exchange)).unwrap();
                assert!(!turn.has_pending_question);
                assert_eq!(turn.user_prompt.as_deref(), Some(latest));
                assert_eq!(turn.earlier_requests, expected);
                assert!(
                    !turn
                        .recent_turns
                        .iter()
                        .any(|t| expected.contains(&t.text.as_str()))
                );
                assert_eq!(
                    turn.recent_turns
                        .iter()
                        .filter(|t| t.text.contains("Desktop"))
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn an_async_reply_on_the_next_turn_must_retain_its_request_or_wait() {
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}});
        let finish = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Ready."}});
        let user =
            |msg: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":msg}});
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Which target?"}]}}});
        let reply = format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"question":"Which target?","answer":"Desktop"}])
        );
        let mut two = ask.clone();
        two["payload"]["arguments"]["questions"] =
            json!([{"title":"Which target?"},{"title":"Which tests?"}]);
        let second = user(&format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"questionItemId":json!(["request_user_input_async","ask",1]).to_string(),"question":"Which tests?","answer":"Smoke"}])
        ));
        for records in [[user(&reply), second.clone()], [second, user(&reply)]] {
            let mut log = lines(&[
                start("a"),
                user("Check both builds."),
                two.clone(),
                user(&reply),
                finish("a"),
                start("b"),
            ]);
            log.push_str(&lines(&records));
            log.push_str(&lines(&[finish("b")]));
            let turn = codex_completed_turn(&log).unwrap();
            assert!(!turn.has_pending_question);
            assert_eq!(turn.user_prompt.as_deref(), Some("Check both builds."));
            for turns in [
                turn.recent_turns,
                crate::codex::extract_public_turns(&log, 20),
            ] {
                let text = turns.into_iter().map(|t| t.text).collect::<String>();
                for choice in ["Desktop", "Smoke"] {
                    assert_eq!(text.matches(choice).count(), 1);
                }
            }
        }
        for msg in [
            user(&reply),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":reply}]}}),
        ] {
            let log = lines(&[
                start("a"),
                user("Check both builds."),
                ask.clone(),
                finish("a"),
                start("b"),
                msg.clone(),
                finish("b"),
            ]);
            let turn = codex_completed_turn(&log).unwrap();
            assert_eq!(turn.user_prompt.as_deref(), Some("Check both builds."));
            assert!(!turn.has_pending_question);
            for turns in [
                turn.recent_turns,
                crate::codex::extract_public_turns(&log, 20),
            ] {
                assert_eq!(
                    turns.iter().filter(|t| t.text.contains("Desktop")).count(),
                    1
                );
            }
            let same = codex_completed_turn(&(log.clone() + &lines(&[finish("b")]))).unwrap();
            assert_eq!(same.user_prompt.as_deref(), Some("Check both builds."));
            let another = codex_completed_turn(&(log.clone() + &lines(&[finish("c")]))).unwrap();
            assert!(another.user_prompt.is_none());
            assert!(
                another
                    .recent_turns
                    .iter()
                    .all(|turn| !turn.text.contains("Desktop"))
            );
            let standalone = lines(&[start("b"), msg, finish("b")]);
            let turn = codex_completed_turn(&standalone).unwrap();
            assert!(turn.has_pending_question);
            assert!(turn.user_prompt.is_none());
        }
    }

    #[test]
    fn accepting_a_question_is_not_a_persons_reply() {
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"choice","arguments":
            json!({"questions":[{"title":"Which build?"},{"title":"Which tests?"}]}).to_string()}});
        let accepted = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"choice","output":"{\"accepted\":true}"}});
        let finish = json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"The build is ready."}});
        let reply = |call: &str, index: usize, answer: &str| {
            let id = json!(["request_user_input_async", call, index]).to_string();
            let body = json!([{"questionItemId":id,"question":if index == 0 {"Which build?"} else {"Which tests?"},"answer":answer}]);
            format!(
                "<send_user_message_question_reply>\n{body}\n</send_user_message_question_reply>"
            )
        };
        let user = |text: String| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
        let first = user(reply("choice", 0, "Debug"));
        let second = user(reply("choice", 1, "Smoke"));
        let pending = |rows: &[Value]| {
            let mut events = vec![ask.clone(), accepted.clone()];
            events.extend_from_slice(rows);
            events.push(finish.clone());
            codex_completed_turn(&lines(&events))
                .unwrap()
                .has_pending_question
        };
        assert!(pending(&[]));
        for other in [
            first.clone(),
            user(reply("other", 1, "Smoke")),
            user(reply("choice", 2, "Smoke")),
            user(reply("choice", 1, " ")),
            user(format!("Quoted: {}", reply("choice", 1, "Smoke"))),
            json!({"type":"response_item","payload":{"type":"function_call_output","output":reply("choice",1,"Smoke")}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":reply("choice",1,"Smoke")}}),
        ] {
            assert!(pending(&[first.clone(), other]));
        }
        assert!(!pending(&[second.clone(), first.clone()]));
        // Reopening the same log can replay the identical tool call.
        assert!(!pending(&[second.clone(), ask.clone(), first.clone()]));
        let mut changed = ask.clone();
        changed["payload"]["arguments"] = json!({"questions":[{"title":"A new question?"}]});
        assert!(pending(&[first.clone(), changed, second.clone()]));
        assert!(pending(&[
            second,
            first,
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"another","arguments":"{}"}})
        ]));
        assert!(!pending(&[
            json!({"type":"event_msg","payload":{"type":"task_started"}})
        ]));
    }

    #[test]
    fn malformed_input_after_an_answer_blocks_fallback_to_that_answer() {
        for message in [Value::Null, json!(" "), json!({"unexpected":true})] {
            let rows = [
                json!({"type":"event_msg","payload":{"type":"user_message","message":"Check the build"}}),
                json!({"type":"event_msg","payload":{"type":"agent_message","message":"Done."}}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":message}}),
                json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":null}}),
            ];
            assert!(codex_completed_turn(&lines(&rows)).is_none());
        }
    }

    #[test]
    fn stale_completion_cannot_outrank_new_work_or_an_unanswered_question() {
        let completed = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","last_agent_message":"Should I run the tests?"}});
        for later in [
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output"}}),
            json!({"type":"event_msg","payload":{"type":"item_started","item":{"type":"CommandExecution"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"McpToolCall"}}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","phase":"commentary","message":"Building."}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":"A newer result."}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"<turn_aborted>stopped</turn_aborted>"}}),
        ] {
            assert_eq!(
                codex_completed_turn(&lines(&[completed.clone(), later.clone()])),
                None,
                "{later}"
            );
        }
        let usage = json!({"type":"event_msg","payload":{"type":"token_count"}});
        assert!(codex_completed_turn(&lines(&[completed, usage])).is_some());
    }

    #[test]
    fn claude_question_waits_for_a_matching_result_or_a_new_persons_turn() {
        for name in ["AskUserQuestion", "ExitPlanMode"] {
            let ask = json!({"type":"assistant","sessionId":"a","message":{"id":"form","content":[{"type":"tool_use","name":name,"id":"ask","input":{}}],"stop_reason":"tool_use"}});
            let end = json!({"type":"assistant","sessionId":"a","message":{"id":"end","content":[{"type":"text","text":"One step remains."}],"stop_reason":"end_turn"}});
            let result = |session: &str, id: &str, err: bool, body: &str| json!({"type":"user","sessionId":session,"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":body,"is_error":err}]}});
            let open = |rows: &[Value]| {
                let mut events = vec![ask.clone()];
                events.extend_from_slice(rows);
                events.push(end.clone());
                claude_completed_turn(&lines(&events))
                    .unwrap()
                    .has_pending_question
            };
            assert!(open(&[]));
            let mut side = result("a", "ask", false, "Yes");
            side["isSidechain"] = json!(true);
            assert!(open(&[
                side,
                result("a", "ask", true, "interrupted"),
                result("a", "other", false, "Yes"),
                result("b", "ask", false, "Yes"),
                result("a", "ask", false, " ")
            ]));
            assert!(!open(&[result("a", "ask", false, "Yes")]));
            assert!(!open(&[
                json!({"type":"user","sessionId":"a","message":{"content":"Instead check both."}})
            ]));
        }
    }

    #[test]
    fn stale_completion_excludes_claude_stops_that_are_not_final_answers() {
        for reason in [
            "pause_turn",
            "max_tokens",
            "refusal",
            "tool_use",
            "model_context_window_exceeded",
        ] {
            let part = json!({"type":"assistant","message":{"id":"m","role":"assistant","stop_reason":reason,"content":"The next step is to run the build"}});
            assert_eq!(claude_completed_turn(&lines(&[part])), None, "{reason}");
        }
    }

    #[test]
    fn claude_completed_turn_coalesces_message_and_skips_synthetic_user_rows() {
        let rows = [
            json!({"type":"user","timestamp":"2026-12-15T10:00:00.000Z","message":{"role":"user","content":"Implement parser and tests."}}),
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:05.000Z","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"Parser done."}]}}),
            json!({"type":"user","timestamp":"2026-12-15T10:00:10.000Z","message":{"role":"user","content":"Wire it into swap.rs and run clippy."}}),
            json!({"type":"user","timestamp":"2026-12-15T10:00:11.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            json!({"type":"user","timestamp":"2026-12-15T10:00:12.000Z","isMeta":true,"message":{"role":"user","content":"meta note"}}),
            json!({"type":"user","timestamp":"2026-12-15T10:00:13.000Z","message":{"role":"user","content":"<local-command-stdout>ok</local-command-stdout>"}}),
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:20.000Z","message":{"id":"msg_2","role":"assistant","content":[{"type":"thinking","thinking":"..."},{"type":"text","text":"Wired swap.rs."}]}}),
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:21.000Z","message":{"id":"msg_2","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Remaining: run clippy. Proceed?"}]}}),
            json!({"type":"system","subtype":"turn_duration","timestamp":"2026-12-15T10:00:22.000Z"}),
        ];
        let turn = claude_completed_turn(&lines(&rows)).unwrap();
        assert_eq!(
            turn.user_prompt.as_deref(),
            Some("Wire it into swap.rs and run clippy.")
        );
        assert_eq!(
            turn.assistant_response,
            "Wired swap.rs.\nRemaining: run clippy. Proceed?"
        );
        assert_eq!(turn.recent_turns.len(), 2);
        assert_eq!(turn.recent_turns[0].role, "user");
        assert_eq!(turn.recent_turns[1].role, "assistant");
        assert!(!turn.has_active_background);
    }

    #[test]
    fn claude_completed_turn_fails_closed_on_tool_use_errors_and_interrupted_turns() {
        // Pending tool_use inside coalesced assistant message -> None.
        let tool_pending = lines(&[
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:20.000Z","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"Running tests"},{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"cargo test"}}]}}),
        ]);
        assert_eq!(claude_completed_turn(&tool_pending), None);

        // User interruption trailing an assistant reply -> None.
        let interrupted = lines(&[
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:20.000Z","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"Working..."}]}}),
            json!({"type":"user","timestamp":"2026-12-15T10:00:21.000Z","message":{"role":"user","content":"[Request interrupted by user]"}}),
        ]);
        assert_eq!(claude_completed_turn(&interrupted), None);

        // Synthetic usage limit notice -> None.
        let synthetic = lines(&[
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:20.000Z","message":{"model":"<synthetic>","role":"assistant","content":"You've hit your limit · resets 5pm"}}),
        ]);
        assert_eq!(claude_completed_turn(&synthetic), None);

        // Active background agent -> flags has_active_background = true.
        let bg = lines(&[
            json!({"type":"user","timestamp":"2026-12-15T10:00:00.000Z","message":{"role":"user","content":"Run review and fix."}}),
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:01.000Z","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"Agent","input":{"prompt":"review"}}]}}),
            json!({"type":"user","timestamp":"2026-12-15T10:00:02.000Z","toolUseResult":{"status":"async_launched","agentId":"agent-42"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"launched"}]}}),
            json!({"type":"assistant","timestamp":"2026-12-15T10:00:03.000Z","message":{"id":"m2","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Launched reviewer in the background; I will apply fixes when it finishes."}]}}),
        ]);
        assert!(claude_completed_turn(&bg).unwrap().has_active_background);
    }

    #[test]
    fn a_replay_cannot_replace_a_final_stored_outside_the_completion() {
        let end = |answer: Option<&str>| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":answer}});
        for response in [
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Package verified."}]}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"Package verified."}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"Package verified."}}),
        ] {
            let mut log = lines(&[
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":"Check the package."}}),
                response,
                end(None),
            ]);
            let original = codex_completed_turn(&log).unwrap();
            assert_eq!(original.assistant_response, "Package verified.");
            let same = log.clone() + &lines(&[end(Some("Package verified."))]);
            assert_eq!(codex_completed_turn(&same), Some(original));
            log.push_str(&lines(&[end(Some("Package failed."))]));
            assert!(codex_completed_turn(&log).is_none());
            assert!(crate::codex::turn_status(&log).waiting());
            let turns = crate::codex::extract_public_turns(&log, 20);
            assert_eq!(turns.last().unwrap().text, "Package verified.");
        }
    }

    #[test]
    fn delayed_records_do_not_change_a_completed_request_or_its_recap() {
        let event = |payload: Value| json!({"type":"event_msg","payload":payload});
        let start = |id: &str| event(json!({"type":"task_started","turn_id":id}));
        let user = |id: &str, text: &str| {
            event(json!({"type":"user_message","turn_id":id,"message":text}))
        };
        let end = |id: &str, text: &str| {
            event(json!({"type":"task_complete","turn_id":id,"last_agent_message":text}))
        };
        let old = user("old", "Use the previous build.");
        let prior = [
            start("old"),
            old.clone(),
            end("old", "Done."),
            start("new"),
            user("new", "Only verify budgets."),
        ];
        let done = end("new", "First build passed. The second is pending.");
        let expected =
            codex_completed_turn(&(lines(&prior) + &lines(std::slice::from_ref(&done)))).unwrap();
        for echo in [
            old,
            event(json!({"type":"turn_aborted","turn_id":"old"})),
            json!({"type":"response_item","payload":{"type":"message","role":"user","turn_id":"old","content":"Use the previous build."}}),
        ] {
            for suffix in [[echo.clone(), done.clone()], [done.clone(), echo.clone()]] {
                let raw = lines(&prior) + &lines(&suffix);
                let turn = codex_completed_turn(&raw).unwrap();
                assert_eq!(turn.user_prompt.as_deref(), Some("Only verify budgets."));
                assert_eq!(turn, expected);
            }
            // A real tool result after completion still invalidates the
            // review. Filtering a delayed record cannot undo the work.
            let work = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"build","output":"A later result."}});
            let raw = lines(&prior) + &lines(&[done.clone(), work, echo]);
            assert!(codex_completed_turn(&raw).is_none());
        }
    }

    #[test]
    fn a_new_submission_after_abort_does_not_inherit_the_cancelled_question() {
        let event = |payload: Value| json!({"type":"event_msg","payload":payload});
        let raw = lines(&[
            event(json!({"type":"task_started","turn_id":"first"})),
            event(json!({"type":"user_message","message":"Run the tests."})),
            event(
                json!({"type":"request_user_input","call_id":"ask","questions":[{"id":"target","question":"Which platform?"}]}),
            ),
            event(json!({"type":"turn_aborted","turn_id":"first"})),
            event(json!({"type":"user_message","turn_id":"new","message":"Check the budget."})),
            event(
                json!({"type":"task_complete","turn_id":"new","last_agent_message":"Build passed."}),
            ),
        ]);
        let turn = codex_completed_turn(&raw).expect("the person started a different request");
        assert_eq!(turn.user_prompt.as_deref(), Some("Check the budget."));
        assert!(!turn.has_pending_question);
        assert!(!crate::codex::turn_status(&raw).waiting());
    }

    #[test]
    fn a_delayed_replay_cannot_replace_a_more_recent_turn_or_claim_new_input() {
        let end = |id: &str, text: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":text}});
        let user = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let prefix = lines(&[
            user("Test both."),
            end("a", "Passed."),
            user("Test once more."),
            end("b", "Failed."),
        ]);
        let start = json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"a"}});
        for assistant in [
            json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"Passed."}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":"Passed."}}),
        ] {
            // Some clients repeat the message without a start marker.
            for extra in [vec![], vec![user("Hold the release.")]] {
                let delayed = prefix.clone()
                    + &lines(&extra)
                    + &lines(&[assistant.clone(), end("a", "Passed.")]);
                let turns = crate::codex::extract_public_turns(&delayed, 20);
                assert_eq!(
                    turns.iter().rfind(|t| t.role == "assistant").unwrap().text,
                    "Failed."
                );
                assert!(codex_completed_turn(&delayed).is_none());
            }
            for (request, expected) in [
                ("Test both.", "Test once more."),
                ("Hold the release.", "Hold the release."),
            ] {
                let mut log =
                    prefix.clone() + &lines(&[start.clone(), user(request), assistant.clone()]);
                for end_rows in [vec![], vec![end("a", "Passed.")]] {
                    log.push_str(&lines(&end_rows));
                    assert!(codex_completed_turn(&log).is_none());
                    assert!(crate::codex::turn_status(&log).waiting());
                    let turns = crate::codex::extract_public_turns(&log, 20);
                    assert_eq!(
                        turns.iter().rfind(|t| t.role == "assistant").unwrap().text,
                        "Failed."
                    );
                    assert_eq!(
                        turns.iter().rfind(|t| t.role == "user").unwrap().text,
                        expected
                    );
                }
                log.push_str(&lines(&[user("Run again."), end("c", "Verified.")]));
                let fresh = codex_completed_turn(&log).unwrap();
                assert_eq!(fresh.user_prompt.as_deref(), Some("Run again."));
            }
        }
        for activity in [vec![], vec![user("Hold the release.")]] {
            let mut log = prefix.clone() + &lines(&activity);
            log.push_str(&lines(&[end("a", "Passed.")]));
            assert!(codex_completed_turn(&log).is_none());
            assert!(crate::codex::turn_status(&log).waiting());
            let turns = crate::codex::extract_public_turns(&log, 20);
            assert_eq!(
                turns.iter().rfind(|t| t.role == "assistant").unwrap().text,
                "Failed."
            );
            log.push_str(&lines(&[user("Run the tests."), end("c", "Done.")]));
            let turn = codex_completed_turn(&log).unwrap();
            assert_eq!(turn.user_prompt.as_deref(), Some("Run the tests."));
            assert_eq!(turn.assistant_response, "Done.");
        }
    }

    #[test]
    fn a_disputed_completion_holds_automatic_resume_and_keeps_the_proven_answer() {
        let end = |message: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"abc","last_agent_message":message}});
        let mut log = lines(&[end("First result."), end("Contradictory result.")]);
        let turns = crate::codex::extract_public_turns(&log, 20);
        assert_eq!(turns.last().unwrap().text, "First result.");
        assert!(crate::codex::turn_status(&log).waiting());
        log.push_str(&lines(&[
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"def"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"New request."}}),
        ]));
        assert!(!crate::codex::turn_status(&log).waiting());
    }

    #[test]
    fn a_completion_replay_does_not_refresh_the_turn_or_lose_its_answer() {
        let start = json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}});
        let request = json!({"type":"event_msg","payload":{"type":"user_message","message":"Check both builds."}});
        let finish = |id: &str, stamp: &str, answer: Option<&str>| json!({"timestamp":stamp,"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":answer}});
        let earlier = "2026-12-15T10:00:05.000Z";
        let later = "2026-12-15T10:01:05.000Z";
        let answer = Some("Build passed.");
        let rows = [start.clone(), request, finish("a", earlier, answer)];
        let original = codex_completed_turn(&lines(&rows)).unwrap();
        for activity in [
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Hold the release."}}),
            json!({"type":"event_msg","payload":{"type":"item_started","item":{"type":"CommandExecution"}}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Check the next build."}}),
        ] {
            let mut log = lines(&rows);
            log.push_str(&lines(&[activity.clone(), finish("a", later, answer)]));
            assert!(codex_completed_turn(&log).is_none(), "{activity}");
            assert!(crate::codex::turn_status(&log).waiting());
            let history = crate::codex::extract_public_turns(&log, 20);
            assert_eq!(
                history
                    .iter()
                    .filter(|turn| turn.text == "Build passed.")
                    .count(),
                1
            );
        }
        let tokens = json!({"type":"event_msg","payload":{"type":"token_count"}});
        for extra in [vec![], vec![start], vec![tokens]] {
            let mut log = lines(&rows);
            log.push_str(&lines(&extra));
            for text in [answer, None] {
                let echo = format!("{log}{}", lines(&[finish("a", later, text)]));
                assert_eq!(codex_completed_turn(&echo).as_ref(), Some(&original));
            }
            let conflict = format!(
                "{log}{}",
                lines(&[finish("a", later, Some("A different result."))])
            );
            assert!(codex_completed_turn(&conflict).is_none());
            assert!(crate::codex::turn_status(&conflict).waiting());
            let turns = crate::codex::extract_public_turns(&conflict, 20);
            assert_eq!(turns.last().unwrap().text, "Build passed.");
        }
        // Legacy logs may omit starts. An unrelated later completion
        // with its own ID still supplies the newest public answer.
        let mut log = lines(&rows);
        log.push_str(&lines(&[finish("b", later, Some("New result."))]));
        let turns = crate::codex::extract_public_turns(&log, 20);
        assert_eq!(turns.last().unwrap().text, "New result.");
    }

    #[test]
    fn a_replayed_answer_cannot_turn_an_unrelated_completion_into_a_persons_request() {
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}});
        let end = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Build passed."}});
        let user =
            |msg: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":msg}});
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Which target?"}]}}});
        let reply = user(&format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"question":"Which target?","answer":"Desktop"}])
        ));
        let rows = [
            start("a"),
            user("Check both builds."),
            ask,
            reply.clone(),
            end("a"),
            start("b"),
        ];
        let mut log = lines(&rows);
        log.push_str(&lines(&[reply.clone(), end("b")]));
        let turn = codex_completed_turn(&log).unwrap();
        assert!(turn.has_pending_question && turn.user_prompt.is_none());
        let mut later = rows[2].clone();
        later["payload"]["call_id"] = json!("new");
        let new_reply = user(
            &reply["payload"]["message"]
                .as_str()
                .unwrap()
                .replace("ask", "new"),
        );
        let mut log = lines(&rows);
        log.push_str(&lines(&[later, new_reply, end("b")]));
        let unrelated = codex_completed_turn(&log).unwrap();
        assert!(unrelated.has_pending_question && unrelated.user_prompt.is_none());
        let mut log = lines(&rows);
        log.push_str(&lines(&[user("Do something else."), end("b")]));
        let turn = codex_completed_turn(&log).unwrap();
        assert!(!turn.has_pending_question);
        assert_eq!(turn.user_prompt.as_deref(), Some("Do something else."));
        assert!(!turn.recent_turns.iter().any(|t| t.text.contains("Desktop")));
    }

    #[test]
    fn a_marked_restatement_of_the_question_blocks_the_native_result() {
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":"Build passed."}});
        let ask = json!({"type":"event_msg","payload":{"type":"request_user_input","call_id":"c","questions":[{"id":"q","question":"Target?"}]}});
        let output = json!({"answers":{"q":{"answers":["private marker"]}}});
        let result = |data: Value| json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":data}});
        let mut private = output.clone();
        private["questions"] = json!([{"id":"q","question":"Target?","is_secret":true}]);
        let log = lines(&[ask, result(output), result(private), end]);
        let turn = codex_completed_turn(&log).unwrap();
        assert!(turn.has_pending_question);
        assert!(
            !crate::codex::extract_public_turns(&log, 20)
                .iter()
                .any(|t| t.text.contains("private marker"))
        );
        let ask = json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","name":"AskUserQuestion","id":"c","input":{"questions":[{"question":"Target?"}]}}]}});
        let reply = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c"}]},"toolUseResult":{"questions":[{"question":"Target?","isSecret":true}],"answers":{"Target?":"private marker"}}});
        let end = json!({"type":"assistant","message":{"id":"n","stop_reason":"end_turn","content":"Build passed."}});
        let log = lines(&[ask, reply, end]);
        let turn = claude_completed_turn(&log).unwrap();
        assert!(turn.has_pending_question);
        assert!(
            !crate::claude::extract_public_turns(&log, 20)
                .iter()
                .any(|t| t.text.contains("private marker"))
        );
    }

    #[test]
    fn unrelated_completion_cannot_borrow_an_answer_or_request_from_a_different_turn() {
        let start = json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"one"}});
        let user = json!({"type":"event_msg","payload":{"type":"user_message","message":"Finish the edits"}});
        let answer = json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"Work remains."}});
        let end = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"two"}});
        assert!(codex_completed_turn(&lines(&[start, user, answer, end])).is_none());
    }

    #[test]
    fn a_replayed_marker_in_a_clipped_tail_does_not_prove_the_turn_start() {
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":id}});
        let end =
            |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id}});
        let known = |events: &[Value]| tail_has_boundary(&lines(events));
        // The unseen prefix can include another start with the same
        // ID, the original request and unanswered questions.
        assert!(!known(&[start("b"), end("b")]));
        assert!(!known(&[start("b"), start("b"), end("b")]));
        assert!(known(&[end("a"), start("b"), start("b"), end("b")]));
        assert!(known(&[start("a"), start("b"), end("b")]));
        assert!(!known(&[end("b"), end("b")]));
        assert!(!known(&[end("b"), start("b"), end("b")]));
        // Without a start, a delayed end from the unseen prefix could
        // take a newer request as its own.
        assert!(!known(&[end("a"), end("b")]));
        assert!(known(&[end("a"), start("b")]));
    }

    #[test]
    fn large_outputs_preserve_the_whole_exchange_for_review() {
        let path =
            std::env::temp_dir().join(format!("vapor-context-{}.jsonl", rand::random::<u64>()));
        fs::File::create_new(&path).unwrap();
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}});
        let finish = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Ready."}});
        let user = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"ask","arguments":{"questions":[{"title":"Which target?"}]}}});
        let reply = user(&format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"question":"Which target?","answer":"Desktop"}])
        ));
        let native = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"c","arguments":{"questions":[{"id":"ok","question":"Publish?"}]}}});
        let answer = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":{"answers":{"ok":{"answers":["Do not publish."]}}}}});
        let work = json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CollabAgentToolCall","agents_states":{"worker":{"status":"running"}}}}});
        let request = user("Check both builds.");
        for (size, count) in [
            (DEFAULT_TAIL_BYTES, 1),
            (EXPANDED_TAIL_BYTES, 1),
            (DEFAULT_TAIL_BYTES, 6),
        ] {
            let filler = lines(&[json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"build","output":"x".repeat(size)}})]).repeat(count);
            let read = |prefix: &[Value], suffix: &[Value]| {
                let log = lines(prefix) + &filler + &lines(suffix);
                fs::write(&path, &log).unwrap();
                read_completed_turn(ProviderKind::Codex, &path)
                    .unwrap_or_else(|| panic!("valid input lost after {count} × {size} bytes"))
            };
            let turn = read(
                &[start("a"), request.clone(), ask.clone()],
                &[finish("a"), start("b"), reply.clone(), finish("b")],
            );
            assert_eq!(turn.user_prompt.as_deref(), Some("Check both builds."));
            assert!(!turn.has_pending_question);
            assert_eq!(
                turn.recent_turns
                    .iter()
                    .filter(|t| t.text.contains("Desktop"))
                    .count(),
                1
            );

            let prefix = [
                finish("prev"),
                start("a"),
                request.clone(),
                native.clone(),
                answer.clone(),
            ];
            let suffix = [finish("prev"), start("a"), request.clone(), finish("a")];
            let turn = read(&prefix, &suffix);
            assert_eq!(turn.user_prompt.as_deref(), Some("Check both builds."));
            assert_eq!(
                turn.recent_turns
                    .iter()
                    .filter(|t| t.text.contains("Do not publish."))
                    .count(),
                1
            );
            let mut working = prefix.to_vec();
            working.push(work.clone());
            assert!(read(&working, &suffix).has_active_background);
            let open = read(&prefix[..4], &suffix);
            assert!(open.has_pending_question);

            let valid = read(&[start("a"), request.clone()], &[finish("a")]);
            assert_eq!(valid.user_prompt.as_deref(), Some("Check both builds."));
            assert!(!valid.has_pending_question && !valid.has_active_background);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_rejected_end_retracts_its_answer_from_the_review_too() {
        let path =
            std::env::temp_dir().join(format!("vapor-stale-{}.jsonl", rand::random::<u64>()));
        fs::File::create_new(&path).unwrap();
        let user = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let end = |id: &str, text: Option<&str>| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":text}});
        let answer = |text: &str| json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":text}});
        for size in [0, DEFAULT_TAIL_BYTES, EXPANDED_TAIL_BYTES] {
            let prefix = lines(&[
                user("Check."),
                end("a", Some("Passed.")),
                user("Again."),
                end("b", Some("Failed.")),
                json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"c"}}),
                user("Hold the release."),
                json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(size)}}),
            ]);
            let stale = prefix
                + &lines(&[
                    json!({"type":"event_msg","payload":{"type":"agent_message","message":"Passed."}}),
                    answer("Passed."),
                    json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":"Passed."}}),
                    end("a", Some("Passed.")),
                ]);
            for fresh in [
                vec![end("c", None)],
                vec![answer("On hold."), end("c", None)],
                vec![end("c", Some("On hold."))],
            ] {
                fs::write(&path, stale.clone() + &lines(&fresh)).unwrap();
                let turn = read_completed_turn(ProviderKind::Codex, &path);
                if fresh == [end("c", None)] {
                    assert!(turn.is_none(), "{turn:?}");
                } else {
                    let response = turn.unwrap();
                    assert_eq!(response.user_prompt.as_deref(), Some("Hold the release."));
                    assert_eq!(response.assistant_response, "On hold.");
                }
            }
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_large_last_tool_result_can_finish_writing_before_a_visible_limit() {
        let path =
            std::env::temp_dir().join(format!("vapor-long-last-{}.jsonl", rand::random::<u64>()));
        fs::File::create_new(&path).unwrap();
        let log = lines(&[
            json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"a"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Check both builds."}}),
            json!({"type":"response_item","timestamp":"2026-12-12T03:15:00Z","payload":{"type":"function_call_output","call_id":"build","output":"x".repeat(EXPANDED_TAIL_BYTES)}}),
        ]);
        fs::write(&path, log.trim_end()).unwrap();
        assert!(read_turn_tail(ProviderKind::Codex, &path).is_err());
        assert!(read_limit_tail(ProviderKind::Codex, &path).is_err());
        fs::write(&path, log).unwrap();
        // The terminal polls this reader on each check. Only an actual
        // refusal can justify a foreground scan of the complete history.
        assert!(read_turn_tail(ProviderKind::Codex, &path).is_err());
        let window = read_limit_tail(ProviderKind::Codex, &path).unwrap();
        let evidence = window.records();
        assert!(evidence.contains("function_call_output"));
        assert!(crate::interrupted::codex_limit_still_current(
            evidence,
            u64::MAX,
            None
        ));
        assert!(!crate::interrupted::codex_limit_still_current(
            evidence, 1, None
        ));
        assert!(
            window
                .for_automation()
                .unwrap()
                .contains("Check both builds.")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_long_rollout_cannot_make_an_evicted_completion_new_again() {
        use std::io::Write;
        let path =
            std::env::temp_dir().join(format!("vapor-old-id-{}.jsonl", rand::random::<u64>()));
        let mut file = std::io::BufWriter::new(fs::File::create_new(&path).unwrap());
        let finish = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Old."}});
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":id}});
        let user = json!({"type":"event_msg","payload":{"type":"user_message","message":"Check both builds."}});
        writeln!(file, "{user}\n{}", finish("old")).unwrap();
        for i in 0..32_768 {
            writeln!(file, "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"{i}\"}}}}").unwrap();
        }
        let hold = json!({"type":"event_msg","payload":{"type":"user_message","message":"Hold the release."}});
        writeln!(file, "{hold}\n{}", finish("latest")).unwrap();
        writeln!(file, "{}\n{user}\n{}", start("old"), finish("old")).unwrap();
        file.flush().unwrap();
        assert!(read_completed_turn(ProviderKind::Codex, &path).is_none());
        let public = || crate::codex::extract_public_turns(&fs::read_to_string(&path).unwrap(), 20);
        assert_eq!(
            public().iter().rfind(|t| t.role == "user").unwrap().text,
            "Hold the release."
        );
        let different = json!({"type":"event_msg","payload":{"type":"user_message","message":"Cancel the builds."}});
        writeln!(file, "{}\n{different}\n{}", start("old"), finish("old")).unwrap();
        file.flush().unwrap();
        assert_eq!(
            public().iter().rfind(|t| t.role == "user").unwrap().text,
            "Cancel the builds."
        );
        writeln!(file, "{}\n{user}\n{}", start("fresh"), finish("fresh")).unwrap();
        file.flush().unwrap();
        drop(file);
        assert_eq!(
            read_completed_turn(ProviderKind::Codex, &path)
                .unwrap()
                .user_prompt
                .as_deref(),
            Some("Check both builds.")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_clipped_replay_cannot_attach_to_a_newer_request() {
        let path =
            std::env::temp_dir().join(format!("vapor-replay-{}.jsonl", rand::random::<u64>()));
        fs::File::create_new(&path).unwrap();
        let finish = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Build passed."}});
        let user = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        for size in [DEFAULT_TAIL_BYTES, EXPANDED_TAIL_BYTES] {
            let older = lines(&[
                finish("old"),
                json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(size)}}),
                user("Test."),
                finish("latest"),
            ]);
            let stale = older.clone() + &lines(&[user("Hold the release."), finish("old")]);
            fs::write(&path, stale).unwrap();
            assert!(
                read_completed_turn(ProviderKind::Codex, &path).is_none(),
                "{size}"
            );
            // Older IDs can replay their start as well. The previous
            // completion and matching start are both in the short view.
            for msg in ["Hold the release.", "Test."] {
                let repeated = older.clone()
                    + &lines(&[
                        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}),
                        user(msg),
                        finish("old"),
                    ]);
                fs::write(&path, &repeated).unwrap();
                assert!(codex_completed_turn(&repeated).is_none());
                assert!(
                    read_completed_turn(ProviderKind::Codex, &path).is_none(),
                    "{size}"
                );
                assert!(
                    read_turn_tail(ProviderKind::Codex, &path)
                        .unwrap()
                        .for_automation()
                        .is_none()
                );
            }
            let fresh = older
                + &lines(&[
                    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"fresh"}}),
                    user("Check Linux."),
                    finish("fresh"),
                ]);
            fs::write(&path, fresh).unwrap();
            assert_eq!(
                read_completed_turn(ProviderKind::Codex, &path)
                    .unwrap()
                    .user_prompt
                    .as_deref(),
                Some("Check Linux.")
            );
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_wide_turn_still_pairs_the_question_and_the_request_with_its_answer() {
        let path = std::env::temp_dir().join(format!("vapor-wide-{}.jsonl", rand::random::<u64>()));
        fs::File::create_new(&path).unwrap();
        let mut log = lines(&[
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Check the build"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"c","arguments":{"questions":[{"title":"Which target?"}]}}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(DEFAULT_TAIL_BYTES)}}),
            json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"t"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","last_agent_message":"Please choose."}}),
        ]);
        fs::write(&path, &log).unwrap();
        let current = read_completed_turn(ProviderKind::Codex, &path).unwrap();
        assert!(current.has_pending_question);
        assert_eq!(current.user_prompt.as_deref(), Some("Check the build"));
        // Even a single larger result can move both the open form and the
        // turn start beyond the wider window. Never review the isolated end.
        let large = log.replace(
            &"x".repeat(DEFAULT_TAIL_BYTES),
            &"x".repeat(EXPANDED_TAIL_BYTES + 1),
        );
        fs::write(&path, &large).unwrap();
        assert!(
            read_completed_turn(ProviderKind::Codex, &path).is_none_or(|t| t.has_pending_question)
        );
        log.push_str(&"x".repeat(DEFAULT_TAIL_BYTES + 1));
        fs::write(&path, log).unwrap();
        assert!(read_completed_turn(ProviderKind::Codex, &path).is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn at_a_limit_an_open_question_waits_for_the_person_and_a_running_agent_does_not() {
        let path = std::env::temp_dir().join(format!("vapor-asks-{}.jsonl", rand::random::<u64>()));
        let ask = json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"c","arguments":{"questions":[{"title":"Which target?"}]}}});
        let agent = json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CollabAgentToolCall","agents_states":{"one":{"status":"running"}}}}});
        for (event, waits) in [(ask, true), (agent, false)] {
            // The second length puts the event before both windows.
            for length in [10, EXPANDED_TAIL_BYTES + 1] {
                let log = lines(&[
                    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}),
                    json!({"type":"event_msg","payload":{"type":"user_message","message":"Check the build"}}),
                    event.clone(),
                    json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"build","output":"x".repeat(length)}}),
                    json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}),
                ]);
                fs::write(&path, log).unwrap();
                let window = read_limit_tail(ProviderKind::Codex, &path).unwrap();
                assert_eq!(window.asks_person(), waits, "{length}");
            }
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unrelated_completion_cannot_review_an_answer_while_another_agent_is_still_active() {
        let agent = |id: &str, kind: &str| json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"SubAgentActivity","agent_thread_id":id,"kind":kind,"id":"call"}}});
        let finish = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","last_agent_message":"I am waiting on review."}});
        let call = |tool: &str| json!({"type":"response_item","payload":{"type":"function_call","name":tool,"call_id":"call"}});
        let has_work = |events: &[Value]| {
            let mut rows = vec![call("followup_task")];
            rows.extend_from_slice(events);
            rows.push(finish.clone());
            codex_completed_turn(&lines(&rows))
                .unwrap()
                .has_active_background
        };
        assert!(has_work(&[
            agent("one", "interacted"),
            agent("two", "completed")
        ]));
        assert!(!has_work(&[
            agent("one", "interacted"),
            agent("one", "completed")
        ]));
        assert!(has_work(&[
            agent("one", "completed"),
            agent("one", "interacted")
        ]));
        let sent = lines(&[
            call("send_message"),
            agent("one", "interacted"),
            finish.clone(),
        ]);
        assert!(!codex_completed_turn(&sent).unwrap().has_active_background);
    }

    #[test]
    fn codex_completion_binds_a_request_recorded_only_in_response_items() {
        let mut data = lines(&[
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Check the build."}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>internal</environment_context>"}]}}),
            json!({"timestamp":"2026-12-15T10:00:05.100Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":"Build passed."}}),
        ]);
        let turn = codex_completed_turn(&data).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Check the build."));
        data.push_str(&lines(&[
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Check the package."}]}})
        ]));
        assert!(codex_completed_turn(&data).is_none());
    }

    #[test]
    fn codex_completion_never_borrows_a_request_from_an_earlier_turn() {
        let rows = [
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Previous request."}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":"Previous result."}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"b"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"b","last_agent_message":"Current result."}}),
        ];
        let turn = codex_completed_turn(&lines(&rows)).unwrap();
        assert_eq!(turn.user_prompt, None);
        assert_eq!(turn.assistant_response, "Current result.");
    }

    #[test]
    fn codex_completion_accepts_a_final_response_item_without_an_agent_event() {
        let mut rows = [
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Check the package."}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Package verified."}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":null}}),
        ];
        let turn = codex_completed_turn(&lines(&rows)).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Check the package."));
        assert_eq!(turn.assistant_response, "Package verified.");
        rows[1]["payload"]["phase"] = json!("commentary");
        assert!(codex_completed_turn(&lines(&rows)).is_none());
    }

    #[test]
    fn codex_completed_turn_reads_event_msg_and_rejects_trailing_starts_or_errors() {
        let ok = lines(&[
            json!({"timestamp":"2026-12-15T10:00:00.000Z","type":"event_msg","payload":{"type":"user_message","message":"Fix the failing parser tests."}}),
            json!({"timestamp":"2026-12-15T10:00:05.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Fixed 2 of 3 tests. Want me to fix test_c next?"}}),
            json!({"timestamp":"2026-12-15T10:00:05.100Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-9","last_agent_message":"Fixed 2 of 3 tests. Want me to fix test_c next?","error":null}}),
        ]);
        let turn = codex_completed_turn(&ok).unwrap();
        assert_eq!(
            turn.user_prompt.as_deref(),
            Some("Fix the failing parser tests.")
        );
        assert_eq!(
            turn.assistant_response,
            "Fixed 2 of 3 tests. Want me to fix test_c next?"
        );

        let restarted = format!(
            "{ok}{}\n",
            json!({"timestamp":"2026-12-15T10:00:06.000Z","type":"event_msg","payload":{"type":"task_started"}})
        );
        assert_eq!(codex_completed_turn(&restarted), None);

        let errored = lines(&[
            json!({"timestamp":"2026-12-15T10:00:05.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-9","last_agent_message":null,"error":{"codex_error_info":"server_overloaded"}}}),
        ]);
        assert_eq!(codex_completed_turn(&errored), None);

        // User-aborted turn followed by empty task_complete must fail closed.
        let aborted_then_complete = lines(&[
            json!({"timestamp":"2026-12-15T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-12-15T10:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"Refactor auth"}}),
            json!({"timestamp":"2026-12-15T10:00:02.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Inspecting auth.rs..."}}),
            json!({"timestamp":"2026-12-15T10:00:03.000Z","type":"event_msg","payload":{"type":"turn_aborted","reason":"interrupted"}}),
            json!({"timestamp":"2026-12-15T10:00:03.100Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-10","last_agent_message":null,"error":null}}),
        ]);
        assert_eq!(codex_completed_turn(&aborted_then_complete), None);

        // Non-transient error followed by empty task_complete must fail closed.
        let error_then_complete = lines(&[
            json!({"timestamp":"2026-12-15T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-12-15T10:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"Refactor auth"}}),
            json!({"timestamp":"2026-12-15T10:00:02.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Inspecting auth.rs..."}}),
            json!({"timestamp":"2026-12-15T10:00:03.000Z","type":"event_msg","payload":{"type":"error","codex_error_info":"invalid_request_error","message":"context_length_exceeded"}}),
            json!({"timestamp":"2026-12-15T10:00:03.100Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-11","last_agent_message":null,"error":null}}),
        ]);
        assert_eq!(codex_completed_turn(&error_then_complete), None);

        // Empty task_complete without task_started must not steal an earlier turn's agent_message.
        let empty_after_prior = lines(&[
            json!({"timestamp":"2026-12-15T10:00:01.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Older turn reply."}}),
            json!({"timestamp":"2026-12-15T10:00:02.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":"Older turn reply.","error":null}}),
            json!({"timestamp":"2026-12-15T10:00:03.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-2","last_agent_message":null,"error":null}}),
        ]);
        assert_eq!(codex_completed_turn(&empty_after_prior), None);

        // An earlier errored turn does not poison a later clean completed turn.
        let prior_error_then_ok = lines(&[
            json!({"timestamp":"2026-12-15T10:00:00.000Z","type":"event_msg","payload":{"type":"error","codex_error_info":"invalid_request_error"}}),
            json!({"timestamp":"2026-12-15T10:00:01.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":null,"error":null}}),
            json!({"timestamp":"2026-12-15T10:00:02.000Z","type":"event_msg","payload":{"type":"task_started"}}),
            json!({"timestamp":"2026-12-15T10:00:03.000Z","type":"event_msg","payload":{"type":"user_message","message":"Run tests"}}),
            json!({"timestamp":"2026-12-15T10:00:04.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Part 1 done. Continue?"}}),
            json!({"timestamp":"2026-12-15T10:00:05.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-2","last_agent_message":null,"error":null}}),
        ]);
        let recovered = codex_completed_turn(&prior_error_then_ok).unwrap();
        assert_eq!(recovered.assistant_response, "Part 1 done. Continue?");
    }

    mod antigravity;

    #[test]
    fn corrections_retain_the_current_requests_in_order_outside_the_history_limit() {
        let start =
            |id: &str| json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}});
        let end = |id: &str| json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Build passed."}});
        let event = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let item = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
        let mut rows = vec![
            start("past"),
            event("Old request."),
            end("past"),
            start("live"),
        ];
        let mut expected = vec![
            "Build.".to_owned(),
            "Do not publish.".to_owned(),
            "Build.".to_owned(),
        ];
        expected.extend((0..8).map(|n| format!("Check {n}.")));
        for (i, input) in expected.iter().enumerate() {
            if i % 2 == 0 {
                rows.extend([event(input), item(input)]);
            } else {
                rows.extend([item(input), event(input)]);
            }
        }
        rows.extend([event("Also check the report."), end("live")]);
        let turn = codex_completed_turn(&lines(&rows)).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Also check the report."));
        assert_eq!(turn.earlier_requests, expected);
        assert!(turn.recent_turns.iter().any(|t| t.text == "Old request."));
        assert!(!turn.recent_turns.iter().any(|t| expected.contains(&t.text)));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn a_rejected_form_cannot_be_reopened_by_a_replayed_reply(
            cancelled in any::<bool>(), delayed in any::<bool>(),
            string_output in any::<bool>(), answer in "[A-Z]{5,12}",
            repeats in 1..5usize,
        ) {
            let call = |id: &str| json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":id,"arguments":{"questions":[{"title":"Target?"}]}}});
            let reply = |id: &str, choice: &str| {
                let data = json!([{"questionItemId":json!(["request_user_input_async",id,0]).to_string(),"question":"Target?","answer":choice}]);
                json!({"type":"event_msg","payload":{"type":"user_message","message":format!("<send_user_message_question_reply>{data}</send_user_message_question_reply>")}})
            };
            let accepted = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"a","output":{"accepted":true}}});
            let mut failed = accepted.clone();
            if cancelled {
                failed["payload"]["cancelled"] = json!(true);
            } else {
                failed["payload"]["output"] = json!({"accepted":false});
            }
            if string_output {
                failed["payload"]["output"] = json!(failed["payload"]["output"].to_string());
            }
            for failure in [
                failed,
                json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"a","output":"{\"accepted\":true,\"isSecret\":true}"}}),
            ] {
                let mut events = vec![call("a"), call("b"), reply("b", "Desktop")];
                if !delayed {
                    events.push(failure.clone());
                }
                for _ in 0..repeats {
                    events.push(accepted.clone());
                    events.push(reply("a", &format!("choice-{answer}")));
                }
                if delayed {
                    events.push(failure);
                }
                events.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","last_agent_message":"Ready."}}));
                let log = lines(&events);
                let turn = codex_completed_turn(&log).unwrap();
                prop_assert!(turn.has_pending_question);
                for turns in [
                    turn.recent_turns,
                    crate::codex::extract_public_turns(&log, 20),
                ] {
                    let text = turns.into_iter().map(|t| t.text).collect::<String>();
                    prop_assert!(!text.contains("choice-"));
                    prop_assert_eq!(text.matches("Desktop").count(), 1);
                }
            }
        }

        #[test]
        fn work_after_a_completion_takes_precedence_over_the_previous_answer(
            prompt in "[a-zA-Z0-9 ]{1,32}",
            tool in "[a-z_]{1,24}",
            tokens in 0..4usize,
        ) {
            let mut rows = vec![json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"A result."}})];
            rows.extend((0..tokens).map(|_| json!({"type":"event_msg","payload":{"type":"token_count"}})));
            prop_assert!(codex_completed_turn(&lines(&rows)).is_some());
            rows.push(json!({"type":"response_item","payload":{"type":"function_call","name":tool,"arguments":prompt}}));
            prop_assert!(codex_completed_turn(&lines(&rows)).is_none());
        }

        #[test]
        fn completed_turn_parsers_never_panic_on_arbitrary_tails(tail in ".*") {
            let _ = claude_completed_turn(&tail);
            let _ = codex_completed_turn(&tail);
            let _ = antigravity_completed_turn(&tail, None);
        }
    }
}
