// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor keeps of a Claude conversation.
//!
//! One turn can write hundreds of megabytes after its request, so no window at the end of
//! the file is sure to hold that request. [`Fold`] takes in each row once and keeps the few
//! that a reader asks about. It gives them back as rows in Claude's own form, so that one set
//! of parsers reads a short conversation, a long one, and a single row.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;

use serde_json::{Value, json};
use vapor_proto::PublicTurn;

use super::follow::KeptRows;
use super::{CompletedTurn, MAX_PRIOR_TURNS, leaves_open, turn_id};
use crate::claude::{
    AssistantMessage, BackgroundTracker, HELD_ROW, Inbox, arrived, extract_text_content,
    final_message, main_record, parse_claude_turn, request_text, same_answer,
    strip_media_from_jsonl_line,
};
use crate::interrupted::{
    CONTINUE_PROMPT, WINDOW_MS, claude_failed, claude_refused, claude_transient,
    claude_turn_failure, record_ms,
};
use crate::stage::STOPPED;

/// A kept row, and its number in the file.
type Kept = (u64, Arc<str>);

type Turn = Option<(Option<bool>, u64)>;

/// More failures than any policy retries.
const MAX_FAILURES: usize = 64;

/// The state of a conversation after the rows read so far.
#[derive(Default)]
pub(super) struct Fold {
    rows: u64,
    /// The requests of earlier exchanges, each with the last message that answered them.
    prior: VecDeque<Vec<Kept>>,
    /// The current request, and what the person added while the agent worked on it. When Vapor
    /// told the agent to go on, also what was said until then.
    requests: Vec<Kept>,
    /// The last message with text since then.
    said: Vec<Kept>,
    /// The parts of the newest message.
    newest: Vec<Kept>,
    newest_id: Option<String>,
    /// The calls in it, and their results. A tool can end before the message does.
    calls: Vec<Kept>,
    /// The next row can still belong to the newest message.
    open: bool,
    speaks: bool,
    /// The newest row that shows progress: a part of an answer, or a tool's result.
    work: Option<Kept>,
    /// The newest row after the newest message, if the conversation went on.
    last: Option<Kept>,
    /// What came in since the newest message, and that no answer has followed.
    waiting: Vec<(Kept, String)>,
    /// Failures that asking again can get past, with their times.
    failures: VecDeque<(u64, Kept)>,
    /// Questions to the person and their results, whole.
    forms: Vec<Kept>,
    asked: HashSet<String>,
    /// What the client holds beside the rows: work that runs, and messages that wait.
    jobs: BackgroundTracker,
    /// Shells and monitors that an earlier request left running. One can be a server that
    /// never ends, so no answer waits for them.
    left: HashSet<String>,
    inbox: Inbox,
    /// Whether a turn runs, if the newest row about that can tell, and the time of that row.
    turn: Turn,
}

/// The rows of `text` that a reader needs, in order. Nothing while the last row is unfinished.
pub(crate) fn compact(text: &str) -> Option<String> {
    let mut fold = Fold::default();
    for line in text.strip_suffix('\n')?.split('\n') {
        fold.push(line);
    }
    Some(fold.text())
}

/// Whether `rows` hold a request, an answer, or something that can't be read. The client also
/// writes rows of its own between turns: a title, a mode, or the result of background work
/// that it holds for the next request. It draws a refusal before it saves it, so that row can
/// come late too.
pub(crate) fn has_turn(rows: &str) -> bool {
    let Some(rows) = rows.strip_suffix('\n') else {
        return true;
    };
    let refused = |line: &&str| {
        !is_bookkeeping(line) && serde_json::from_str(line).is_ok_and(|row| claude_refused(&row))
    };
    let mut fold = Fold::default();
    let rows = rows.split('\n').filter(|line| !refused(line));
    rows.for_each(|line| fold.push(line));
    fold.last.is_some() || !fold.newest.is_empty()
}

impl KeptRows for Fold {
    /// Takes in the next whole row.
    fn push(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || is_bookkeeping(line) {
            return;
        }
        self.rows += 1;
        match serde_json::from_str::<Value>(line) {
            Ok(row) if row.is_object() => self.observe(&row, line),
            Ok(_) => {}
            // Whatever a damaged row said, it came after the rows before it.
            Err(_) => {
                self.went_on(&json!({"type": "user"}));
                self.turn = None;
            }
        }
    }

    /// The kept rows in the file's order.
    fn text(&self) -> String {
        let jobs: Vec<_> = (self.jobs.running().iter())
            .filter(|job| !self.left.contains(&job.id))
            .collect();
        let waiting = self.inbox.waiting();
        let held = (self.rows > 0).then(|| -> Kept {
            let row = json!({"type": HELD_ROW, "jobs": jobs, "waiting": waiting,
                "turn": self.turn});
            (u64::MAX, row.to_string().into())
        });
        // Where one row is kept twice, the later copy is the fuller one.
        let rows: BTreeMap<u64, &str> = (held.iter().chain(&self.last).chain(&self.work))
            .chain(&self.calls)
            .chain(self.waiting.iter().map(|(row, _)| row))
            .chain(self.prior.iter().flatten())
            .chain(&self.requests)
            .chain(&self.newest)
            .chain(self.failures.iter().map(|(_, row)| row))
            .chain(&self.forms)
            .map(|(at, row)| (*at, &**row))
            .collect();
        let mut text = String::with_capacity(rows.values().map(|row| row.len() + 1).sum());
        for row in rows.values() {
            text.push_str(row);
            text.push('\n');
        }
        text
    }
}

impl Fold {
    fn observe(&mut self, row: &Value, line: &str) {
        self.jobs.observe(row);
        // A helper agent's rows say nothing about the conversation itself.
        if row["isSidechain"] == true || !row["agentId"].is_null() {
            return;
        }
        self.inbox.observe(row);
        match row["type"].as_str() {
            Some("assistant") if main_record(row) => self.message(row, line),
            Some("user" | "system") if is_note(row) => {
                if row["subtype"] == "turn_duration" {
                    self.turn = tells(row, Some(false));
                }
            }
            // While a limit stands, the client adds the result of a job without a request to
            // the model. It waits for the next one, like a message in the queue.
            Some("user") if arrived(row).is_some() => {
                self.open = false;
                self.turn = tells(row, None);
                self.wait(row, "");
            }
            Some("user") => self.user(row, line),
            Some("attachment") if row["attachment"]["type"] == "prompt_snapshot" => {}
            Some("attachment") if request_text(row).is_some() => {
                self.went_on(row);
                self.requests.push(self.keep(row, true));
            }
            Some("attachment" | "system") => self.went_on(row),
            Some("queue-operation") => self.queue(row),
            Some(HELD_ROW) => self.turn = held_turn(row),
            _ => {}
        }
    }

    /// One part of an answer, or the client's own record of a failed request.
    fn message(&mut self, row: &Value, line: &str) {
        let kept = if by_client(row) {
            self.keep_whole(line)
        } else {
            self.keep(row, true)
        };
        let same = same_answer(self.newest_id.as_deref(), row);
        if !same {
            self.calls.clear();
        }
        if !(self.open && same) {
            self.newest.clear();
            self.newest_id = row["message"]["id"].as_str().map(str::to_owned);
            self.speaks = false;
        }
        self.open = true;
        // A hook can send the model back to work after its last answer.
        let goes_on = (!final_message(row)).then_some(true);
        self.turn = tells(row, if by_client(row) { Some(false) } else { goes_on });
        self.last = None;
        self.waiting.clear();
        self.newest.push(kept.clone());
        if calls(row).next().is_some() {
            self.calls.push(kept.clone());
        }

        if let Some(ids) = question_ids(row) {
            self.asked.extend(ids);
            let whole = self.keep_whole(line);
            self.forms.push(whole);
        }
        let at_ms = record_ms(&row["timestamp"]);
        if at_ms.is_some() && !claude_refused(row) {
            self.work = Some(kept.clone());
        }
        if let Some(at_ms) = at_ms.filter(|_| claude_transient(row)) {
            self.failures.push_back((at_ms, kept));
            while self.failures.len() > MAX_FAILURES
                || (self.failures.front())
                    .is_some_and(|(first, _)| at_ms.saturating_sub(*first) >= WINDOW_MS)
            {
                self.failures.pop_front();
            }
        }
        self.speaks |= parse_claude_turn(row).is_some();
        if self.speaks {
            self.said.clone_from(&self.newest);
        }
    }

    fn user(&mut self, row: &Value, line: &str) {
        let results: Vec<_> = (row["message"]["content"].as_array().into_iter().flatten())
            .filter(|block| block["type"] == "tool_result")
            .filter_map(|block| block["tool_use_id"].as_str())
            .collect();
        if results.iter().any(|id| self.asked.contains(*id)) {
            let whole = self.keep_whole(line);
            self.forms.push(whole);
        }
        // A result says something only beside its call.
        if !results.is_empty() && !self.calls.is_empty() {
            self.calls.push(self.keep(row, false));
        }
        if !main_record(row) {
            // The client's note to the agent, or its summary of the conversation so far.
            // It ends a failure's turn, and leaves a finished answer finished.
            if self.last.is_none() {
                self.last = Some(self.keep(row, false));
            }
            return;
        }
        let request = request_text(row);
        self.went_on(row);
        // Until its first answer, a message can be taken back, and nothing says so.
        let runs = match &request {
            _ if !results.is_empty() => Some(true),
            Some(text) if text.starts_with(STOPPED) => Some(false),
            _ => None,
        };
        self.turn = tells(row, runs);
        if request.is_none() {
            if !results.is_empty() && record_ms(&row["timestamp"]).is_some() {
                self.work.clone_from(&self.last);
            }
            return;
        }
        self.requests.append(&mut self.said);
        // Words to go on are about the request before them. However often a server fails, they
        // never push that request out.
        let goes_on = (request.as_deref()).is_some_and(|text| text.starts_with(CONTINUE_PROMPT));
        if !goes_on && !self.requests.is_empty() {
            self.prior.push_back(std::mem::take(&mut self.requests));
        }
        if self.prior.len() > MAX_PRIOR_TURNS {
            self.prior.pop_front();
        }
        let kept = self.keep(row, true);
        self.last = Some(kept.clone());
        self.requests.push(kept);
        // The person's next request takes back every question before it, and leaves the servers
        // of the last one alone.
        if request.is_some_and(|text| !vapor_core::followup::is_vapor_automated_prompt(&text)) {
            self.forms.clear();
            self.asked.clear();
            let left = self.jobs.running().iter().filter(|job| !job.is_agent());
            self.left.extend(left.map(|job| job.id.clone()));
        }
    }

    /// A message can wait in the client until the turn ends, and it can be taken back.
    fn queue(&mut self, row: &Value) {
        let text = row["content"].as_str().unwrap_or_default().trim();
        match row["operation"].as_str() {
            // What leaves the queue for the agent follows in a row of its own.
            Some("enqueue" | "dequeue") => self.wait(row, text),
            Some("remove") => self.waiting.retain(|(_, waiting)| waiting != text),
            Some("popAll") => self.waiting.clear(),
            _ => self.went_on(row),
        }
    }

    fn wait(&mut self, row: &Value, text: &str) {
        let row = json!({"type": "queue-operation", "operation": "enqueue",
            "timestamp": row["timestamp"]});
        self.waiting.push((self.keep(&row, false), text.to_owned()));
    }

    fn went_on(&mut self, row: &Value) {
        self.open = false;
        self.last = Some(self.keep(row, false));
    }

    fn keep(&self, row: &Value, words: bool) -> Kept {
        (self.rows, slim(row, words).to_string().into())
    }

    fn keep_whole(&self, line: &str) -> Kept {
        (self.rows, strip_media_from_jsonl_line(line).into())
    }
}

/// The client writes a conversation's rows with their parent first and its own notes with
/// their type first. Knowing them by that spares a parse of rows that can be very long.
fn is_bookkeeping(line: &str) -> bool {
    line.strip_prefix(r#"{"type":""#)
        .and_then(|rest| rest.split_once('"'))
        .is_some_and(|(kind, _)| {
            !matches!(
                kind,
                "user" | "assistant" | "attachment" | "system" | "queue-operation" | HELD_ROW
            )
        })
}

/// The client's own words on the turn that ended, or a command that the client ran without
/// the agent, such as the menu that it opens at a limit. They answer nothing.
fn is_note(row: &Value) -> bool {
    let command = |text: String| {
        // Signing in again can end the failure that the turn ended on.
        text.starts_with("<local-command-")
            || text.starts_with("<command-name>") && !text.contains("<command-name>/login<")
    };
    match row["subtype"].as_str() {
        None if row["type"] == "user" => {
            extract_text_content(&row["message"]["content"]).is_some_and(command)
        }
        Some("local_command") => extract_text_content(&row["content"]).is_some_and(command),
        Some("turn_duration" | "stop_hook_summary" | "away_summary") => true,
        // One of these says that the limit is over and the client goes on by itself.
        Some("informational") => !row["content"]
            .as_str()
            .is_some_and(|text| text.starts_with("Usage limit reset")),
        _ => false,
    }
}

fn calls(row: &Value) -> impl Iterator<Item = &Value> {
    (row["message"]["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_use")
}

/// When the newest answer began, by the client's own clock, and the model that gives it.
/// Nothing while a tool works for it. A helper agent isn't one: it costs what answers cost.
pub(crate) fn answer_without_tool(rows: &str) -> Option<(u64, String)> {
    let (mut newest, mut began, mut open) = (None, None, HashSet::new());
    for row in (rows.lines()).filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
        let message = &row["message"];
        if row["type"] == "assistant" && main_record(&row) && !claude_failed(&row) {
            let id = message["id"].as_str().map(str::to_owned);
            if id.is_none() || id != newest {
                open.clear();
                let model = message["model"].as_str().unwrap_or_default().to_owned();
                began = record_ms(&row["timestamp"]).map(|at| (at, model));
                newest = id;
            }
            for call in calls(&row) {
                if !matches!(call["name"].as_str(), Some("Agent" | "Task")) {
                    open.insert(call["id"].as_str().unwrap_or_default().to_owned());
                }
            }
        } else if row["type"] == "user" {
            for block in message["content"].as_array().into_iter().flatten() {
                open.remove(block["tool_use_id"].as_str().unwrap_or_default());
            }
        }
    }
    began.filter(|_| open.is_empty())
}

/// Whether the last turn broke off, at a failure or because somebody stopped it, and nothing has
/// followed. `rows` are kept ones, where the client's notes on a turn that ended are gone.
pub(super) fn broke_off(rows: &str) -> bool {
    (rows.lines().rev())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|row| row["type"] != HELD_ROW)
        .is_some_and(|row| {
            by_client(&row) || request_text(&row).is_some_and(|text| text.starts_with(STOPPED))
        })
}

/// What the kept `rows` say about whether a turn runs.
pub(super) fn turn_runs(rows: &str) -> Turn {
    held_turn(&serde_json::from_str(rows.lines().last()?).ok()?)
}

fn held_turn(held: &Value) -> Turn {
    Some((held["turn"][0].as_bool(), held["turn"][1].as_u64()?))
}

/// What `row` tells of its turn. Without a time, it can be from any turn.
fn tells(row: &Value, runs: Option<bool>) -> Turn {
    Some((runs, record_ms(&row["timestamp"])?))
}

/// Whether the client wrote this message itself, such as a refusal, and no model did.
fn by_client(row: &Value) -> bool {
    claude_failed(row) || row["message"]["model"] == "<synthetic>"
}

/// The calls in this row that ask the person something, if there are any.
fn question_ids(row: &Value) -> Option<Vec<String>> {
    let calls: Vec<_> = calls(row)
        .filter(|call| {
            matches!(
                call["name"].as_str(),
                Some("AskUserQuestion" | "ExitPlanMode")
            )
        })
        .collect();
    (!calls.is_empty()).then(|| {
        (calls.iter().filter_map(|call| call["id"].as_str()))
            .map(str::to_owned)
            .collect()
    })
}

/// A row without what no reader asks for: thinking, pictures, and what tools were given and
/// returned. The `words` of a message stay only where they are part of the conversation.
fn slim(row: &Value, words: bool) -> Value {
    fn pick(value: &Value, keys: &[&str]) -> Value {
        (keys.iter())
            .filter_map(|key| Some((*key, value.get(key)?.clone())))
            .collect()
    }
    let mut kept = pick(
        row,
        &[
            "type",
            "subtype",
            "operation",
            "timestamp",
            "uuid",
            "sessionId",
            "isMeta",
            "isCompactSummary",
        ],
    );
    if matches!(
        row["subtype"].as_str(),
        Some("informational" | "local_command")
    ) {
        kept["content"] = row["content"].clone();
    }
    if row["type"] == "attachment" {
        kept["attachment"] = if words {
            json!({"type": "queued_command", "commandMode": "prompt", "prompt": request_text(row)})
        } else {
            pick(&row["attachment"], &["type"])
        };
    }
    let message = &row["message"];
    if message.is_object() {
        kept["message"] = pick(message, &["id", "role", "model", "stop_reason"]);
        kept["message"]["content"] = match &message["content"] {
            Value::String(text) if words => json!(text),
            Value::Array(blocks) => (blocks.iter())
                .filter_map(|block| match block["type"].as_str()? {
                    "text" | "input_text" | "output_text" if words => {
                        Some(pick(block, &["type", "text"]))
                    }
                    "tool_use" => Some(pick(block, &["type", "id", "name"])),
                    "tool_result" => Some(pick(block, &["type", "tool_use_id"])),
                    _ => None,
                })
                .collect(),
            _ => Value::Null,
        };
    }
    kept
}

/// Extracts the latest completed assistant turn from a Claude JSONL transcript.
///
/// Fails closed if the last line is incomplete, a transient or quota failure is unresolved,
/// the conversation went on after the response, or the final assistant message contains a
/// pending `tool_use` block.
#[must_use]
pub fn claude_completed_turn(transcript: &str) -> Option<CompletedTurn> {
    let text = compact(transcript)?;
    if claude_turn_failure(&text).is_some() {
        return None;
    }
    let rows: Vec<(&str, Value)> = (text.lines().rev())
        .filter_map(|line| Some((line, serde_json::from_str::<Value>(line).ok()?)))
        .filter(|(_, row)| row["type"] != HELD_ROW && main_record(row))
        .collect();
    // `rows` is newest-first. Only a finished answer ends the text of a finished turn.
    let (final_line, final_row) = rows.first().filter(|(_, row)| row["type"] == "assistant")?;
    let final_msg_id = final_row["message"]["id"]
        .as_str()
        .filter(|s| !s.is_empty());
    let at_ms = record_ms(&final_row["timestamp"]).unwrap_or(0);
    let key = final_msg_id
        .or_else(|| final_row["uuid"].as_str())
        .or_else(|| final_row["timestamp"].as_str())
        .unwrap_or_default();
    let id = turn_id("claude", key, final_line);

    let parts = 1
        + (rows[1..].iter())
            .take_while(|(_, row)| same_answer(final_msg_id, row))
            .count();
    let mut message = AssistantMessage::default();
    for (_, row) in rows[..parts].iter().rev() {
        message.append(row);
    }
    let assistant_response = message.final_text()?;

    // Walk backward to this turn's request and the exchanges before it.
    let mut user_prompt: Option<String> = None;
    let mut earlier_requests = Vec::new();
    let mut joined = true;
    let mut prior_rev: Vec<PublicTurn> = Vec::new();
    for (line, row) in &rows[parts..] {
        if prior_rev.len() >= MAX_PRIOR_TURNS {
            break;
        }
        if let Some(request) = request_text(row) {
            // What the person added while the agent worked belongs to the request before it.
            let current = joined;
            joined = joined
                && (row["type"] == "attachment"
                    || leaves_open(claude_turn_failure, &text, line, &request));
            if user_prompt.is_none() {
                user_prompt = Some(request);
            } else if current {
                earlier_requests.push(request);
            } else {
                prior_rev.push(PublicTurn {
                    role: "user".into(),
                    text: request,
                });
            }
        } else if user_prompt.is_some()
            && let Some(turn) = parse_claude_turn(row)
        {
            match prior_rev.last_mut() {
                Some(last) if last.role == turn.role => {
                    last.text = format!("{}\n{}", turn.text, last.text);
                }
                _ => prior_rev.push(turn),
            }
        }
    }
    prior_rev.reverse();
    earlier_requests.reverse();
    let (has_pending_question, answers) = crate::claude::question_context(&text);
    prior_rev.extend(answers);

    Some(CompletedTurn {
        id,
        at_ms,
        earlier_requests,
        user_prompt,
        assistant_response,
        recent_turns: prior_rev,
        has_active_background: !crate::claude::interrupted_background(&text).is_empty(),
        has_pending_question,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::completed_turn::tests::read_when_ready;
    use crate::completed_turn::{poll_completed_turn, read_completed_turn, read_turn_tail};
    use crate::interrupted::FailureKind;
    use proptest::prelude::*;
    use proptest::sample::select;
    use vapor_proto::ProviderKind;

    fn at(second: usize) -> String {
        format!(
            "2026-12-13T01:{:02}:{:02}.000Z",
            second / 60 % 60,
            second % 60
        )
    }

    fn request(text: &str) -> Value {
        json!({"parentUuid": "p", "type": "user", "timestamp": at(0),
            "message": {"role": "user", "content": text}})
    }

    fn part(id: &str, stop: Value, block: Value) -> Value {
        json!({"parentUuid": "p", "type": "assistant", "timestamp": at(1),
            "message": {"id": id, "role": "assistant", "stop_reason": stop, "content": [block]}})
    }

    #[test]
    fn an_answer_counts_only_while_no_tool_works_for_it() {
        let says = |id: &str, second: usize, blocks: Value| {
            json!({"type": "assistant", "timestamp": at(second),
                "message": {"id": id, "role": "assistant", "model": "claude-opus-5-6", "content": blocks}})
        };
        let call = |id: &str, name: &str| json!([{"type": "tool_use", "id": id, "name": name}]);
        let ends = |id: &str| {
            json!({"type": "user", "timestamp": at(9),
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id}]}})
        };
        let steps = [
            (request("Ship it."), None),
            (says("m1", 2, call("a", "Bash")), None),
            (says("m1", 3, call("b", "Bash")), None),
            (ends("a"), None),
            // The message goes on while its first tools end.
            (says("m1", 4, call("c", "Edit")), None),
            (ends("c"), None),
            (ends("b"), Some(2)),
            // A helper costs what the answer costs.
            (says("m2", 12, call("d", "Agent")), Some(12)),
            (says("m2", 13, call("e", "Bash")), None),
            (ends("e"), Some(12)),
            // Its result never came. The next answer began without it.
            (says("m3", 20, call("f", "Bash")), None),
            (
                says("m4", 25, json!([{"type": "text", "text": "Done."}])),
                Some(25),
            ),
        ];
        let mut text = String::new();
        for (row, second) in steps {
            text.push_str(&format!("{row}\n"));
            let began = second.map(|second| {
                let at_ms = record_ms(&json!(at(second))).unwrap();
                (at_ms, "claude-opus-5-6".to_owned())
            });
            assert_eq!(answer_without_tool(&text), began, "after {row}");
            let kept = compact(&text).unwrap();
            assert_eq!(answer_without_tool(&kept), began, "kept after {row}");
        }
    }

    fn answer(text: &str) -> Value {
        part(
            text,
            json!("end_turn"),
            json!({"type": "text", "text": text}),
        )
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        let block = json!({"type": "tool_use", "id": id, "name": name, "input": input});
        part(id, json!("tool_use"), block)
    }

    fn result(id: &str, content: &str, outcome: Value) -> Value {
        json!({"parentUuid": "p", "type": "user", "timestamp": at(2), "toolUseResult": outcome,
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": content}
        ]}})
    }

    fn refusal() -> Value {
        json!({"parentUuid": "p", "type": "assistant", "timestamp": at(3),
        "isApiErrorMessage": true, "error": "rate_limit", "apiError": "usage_limit_reached",
        "message": {"id": "r", "model": "<synthetic>", "role": "assistant", "content": [
            {"type": "text", "text": "You've hit your limit \u{b7} resets 6pm"}
        ]}})
    }

    fn server_error() -> Value {
        json!({"parentUuid": "p", "type": "assistant", "timestamp": at(3),
        "isApiErrorMessage": true, "error": "overloaded", "apiErrorStatus": 529,
        "message": {"id": "e", "model": "<synthetic>", "role": "assistant", "content": [
            {"type": "text", "text": "API Error: 529"}
        ]}})
    }

    const NOTICE: &str = "<task-notification>\n<task-id>job1</task-id>\n<status>completed</status>\n</task-notification>";

    fn system(subtype: &str, content: &str) -> Value {
        json!({"parentUuid": "p", "type": "system", "subtype": subtype, "timestamp": at(4),
            "content": content})
    }

    fn queue(operation: &str, content: &str) -> Value {
        json!({"type": "queue-operation", "operation": operation, "content": content})
    }

    fn text(rows: &[Value]) -> String {
        rows.iter().map(|row| format!("{row}\n")).collect()
    }

    /// A request, and what an hour of work on it writes: 5 MB in many rows, then one row of 3 MB.
    fn long_turn(asked: &str) -> Vec<Value> {
        let mut rows = vec![
            request("Old question."),
            answer("Old answer."),
            request(asked),
        ];
        for step in 0..80 {
            let id = format!("step-{step}");
            rows.push(call(&id, "Bash", json!({"command": "make"})));
            rows.push(result(&id, &"x".repeat(64 * 1024), json!({"stdout": "x"})));
        }
        rows.push(call("last", "Read", json!({"file_path": "/log"})));
        rows.push(result("last", &"x".repeat(3 * 1024 * 1024), json!({})));
        rows
    }

    #[test]
    fn a_long_turn_still_belongs_to_its_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let end = |last: Value| {
            let mut rows = long_turn("Build the parser.");
            rows.push(last);
            std::fs::write(&path, text(&rows)).unwrap();
        };
        for (last, kind) in [
            (refusal(), FailureKind::UsageLimit),
            (server_error(), FailureKind::Transient),
        ] {
            end(last);
            assert!(read_completed_turn(ProviderKind::Claude, &path).is_none());
            let tail = read_when_ready(|| read_turn_tail(ProviderKind::Claude, &path));
            let failure = claude_turn_failure(tail.for_automation().unwrap()).unwrap();
            assert_eq!(failure.kind, kind);
        }
        end(answer("The parser is ready."));
        for turn in [
            read_completed_turn(ProviderKind::Claude, &path),
            read_when_ready(|| poll_completed_turn(ProviderKind::Claude, &path)),
        ] {
            let turn = turn.unwrap();
            assert_eq!(turn.user_prompt.as_deref(), Some("Build the parser."));
            assert_eq!(turn.assistant_response, "The parser is ready.");
            let prior: Vec<_> = turn.recent_turns.iter().map(|t| t.text.as_str()).collect();
            assert_eq!(prior, ["Old question.", "Old answer."]);
        }
        // None of the 8 MB stays in memory.
        let tail = read_when_ready(|| read_turn_tail(ProviderKind::Claude, &path));
        assert!(tail.records().len() < 4096, "{}", tail.records());
    }

    #[test]
    fn what_waits_in_the_client_is_known_after_a_long_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let mut rows = long_turn("Build the parser.");
        rows.insert(4, queue("enqueue", "Add a note."));
        rows.insert(9, queue("enqueue", NOTICE));
        let end = |last: &[Value]| {
            std::fs::write(&path, text(&[&rows[..], last].concat())).unwrap();
            // Start cold so a long file takes the background path even in isolation.
            let tail = read_when_ready(|| read_turn_tail(ProviderKind::Claude, &path));
            let waiting = tail.waiting().into_iter().map(|m| (m.text, m.typed));
            (tail.records().to_owned(), waiting.collect::<Vec<_>>())
        };
        let note = || ("Add a note.".to_owned(), true);
        let (records, waiting) = end(&[refusal(), queue("enqueue", NOTICE)]);
        assert_eq!(waiting, [note(), (NOTICE.to_owned(), false)]);
        let failure = claude_turn_failure(&records).unwrap();
        assert_eq!(failure.kind, FailureKind::UsageLimit);
        // It hides neither part of an answer that came in while it waited.
        let said =
            |stop: Value, text: &str| part("end", stop, json!({"type": "text", "text": text}));
        let (records, waiting) = end(&[
            said(Value::Null, "The parser"),
            queue("enqueue", "And a date."),
            said(json!("end_turn"), "is ready."),
        ]);
        assert_eq!(waiting, [note(), ("And a date.".to_owned(), true)]);
        let turn = claude_completed_turn(&records).unwrap();
        assert_eq!(turn.assistant_response, "The parser\nis ready.");
        // The client hands it over when the turn ends.
        let (_, waiting) = end(&[
            answer("Ready."),
            queue("dequeue", ""),
            request("Add a note."),
        ]);
        assert!(waiting.is_empty(), "{waiting:?}");
    }

    #[test]
    fn what_the_client_notes_after_a_refusal_does_not_answer_it() {
        let taken_back = [queue("enqueue", "Later."), queue("remove", "Later.")];
        let notes = [
            system("turn_duration", ""),
            system("informational", "Set to continue at 6pm."),
        ];
        // The menu that opens at a limit, and the same in the rows of an earlier version.
        let mut told = request("<local-command-caveat>The person ran this.</local-command-caveat>");
        told["isMeta"] = json!(true);
        let ran = "<command-name>/rate-limit-options</command-name>";
        let printed = "<local-command-stdout>Waiting.</local-command-stdout>";
        let menu = [
            system("local_command", ran),
            system("local_command", printed),
        ];
        let menu_before = [told, request(ran), request(printed)];
        // With the limit still there, a job's result comes in without a request to the model.
        let job = [
            queue("enqueue", NOTICE),
            queue("dequeue", ""),
            request(NOTICE),
        ];
        for after in [
            &taken_back[..],
            &taken_back[..1],
            &notes[..],
            &[notes[0].clone(), taken_back[0].clone()][..],
            &menu[..],
            &menu_before[..],
            &job[..],
            &job[..2],
            &[&job[..], &menu[..]].concat()[..],
        ] {
            let rows = [&[request("Build it."), refusal()], after].concat();
            let failure = claude_turn_failure(&text(&rows));
            assert_eq!(
                failure.map(|f| f.kind),
                Some(FailureKind::UsageLimit),
                "{rows:?}"
            );
        }
        for next in [
            request("Go on."),
            system("informational", "Usage limit reset. Continuing."),
            // With another login the limit is another one.
            system("local_command", "<command-name>/login</command-name>"),
            request("<command-name>/login</command-name>"),
        ] {
            let rows = [request("Build it."), refusal(), next];
            assert_eq!(claude_turn_failure(&text(&rows)), None, "{rows:?}");
        }
        // After a server error the client goes on with what waits, without a retry.
        for next in [&taken_back[0], &job[1], &job[2]] {
            let rows = [request("Build it."), server_error(), next.clone()];
            assert_eq!(claude_turn_failure(&text(&rows)), None, "{rows:?}");
        }
    }

    /// A notice on the screen can be older than the turn that runs. The rows tell.
    #[test]
    fn a_turn_that_broke_off_is_the_last_word_until_something_follows_it() {
        let notes = [
            system("informational", "Set to continue at 6pm."),
            system("turn_duration", ""),
        ];
        let news = [
            queue("enqueue", NOTICE),
            queue("dequeue", ""),
            request(NOTICE),
        ];
        let says = |stop: Value| part("m", stop, json!({"type": "text", "text": "I look."}));
        let step = [call("b", "Bash", json!({})), result("b", "ok", json!("ok"))];
        let stopped = |what: &str| {
            let text = format!("{STOPPED}{what}]");
            let mut row = request("");
            row["message"]["content"] = json!([{"type": "text", "text": text}]);
            row
        };
        let first = [refusal()];
        for (broke_off, after) in [
            (true, vec![]),
            (true, notes.to_vec()),
            // The client asks again with the news, and the limit still stands.
            (true, [&news[..], &[refusal()], &notes].concat()),
            (true, [&news[..], &[server_error()]].concat()),
            (
                true,
                [&news[..], &[says(Value::Null), stopped("")]].concat(),
            ),
            (
                true,
                [&news[..], &step, &[stopped(" for tool use")]].concat(),
            ),
            (false, [&notes[..], &news[..1]].concat()),
            (false, news[..2].to_vec()),
            (false, news.to_vec()),
            (false, [&news[..], &[says(Value::Null)]].concat()),
            (false, [&news[..], &step[..1]].concat()),
            (false, [&news[..], &step].concat()),
            (
                false,
                [&news[..], &[says(json!("end_turn"))], &notes[1..]].concat(),
            ),
            (false, [&[stopped("")], &news[..1]].concat()),
            (false, vec![request("Go on.")]),
        ] {
            for agent_runs in [false, true] {
                let started = json!({"agentId": "one", "status": "async_launched"});
                let agent = [
                    call("a", "Agent", json!({})),
                    result("a", "started", started),
                ];
                let before = &agent[..if agent_runs { 2 } else { 0 }];
                let rows = [&[request("Build it.")], before, &first, &after].concat();
                let kept = compact(&text(&rows)).unwrap();
                assert!(kept.contains(HELD_ROW) || !agent_runs, "{kept}");
                assert_eq!(super::broke_off(&kept), broke_off, "{kept}");
                let again = compact(&kept).unwrap();
                assert_eq!(super::broke_off(&again), broke_off, "{again}");
            }
        }
        for rows in [
            &[][..],
            &[request("Build it.")],
            &[request("Build it."), answer("Built.")],
        ] {
            assert!(!super::broke_off(&compact(&text(rows)).unwrap_or_default()));
        }
    }

    /// A turn can run while the screen hides it, and so can the agents that outlast it. Its rows
    /// tell, but not after a message, which the person can take back, and not between the last
    /// answer and the row that closes the turn. Claude Code writes no such row beside a teammate.
    #[test]
    fn a_turn_runs_until_the_client_says_that_it_ended() {
        const RUNS: Option<bool> = Some(true);
        const OVER: Option<bool> = Some(false);
        let marked = |mark: &str, text: &str| {
            let mut row = request(text);
            row[mark] = json!(true);
            row
        };
        let hook = |kind: &str| json!({"parentUuid": "p", "type": "attachment", "attachment": {"type": kind}});
        let says = |stop: Value| [part("m", stop, json!({"type": "text", "text": "I look."}))];
        let news = [
            queue("enqueue", NOTICE),
            queue("dequeue", ""),
            request(NOTICE),
        ];
        let sent = [request("Go on.")];
        let step = [call("b", "Bash", json!({})), result("b", "ok", json!("ok"))];
        let works = [&sent[..], &step].concat();
        let begins = says(Value::Null);
        let last = [&works[..], &says(json!("end_turn"))].concat();
        let ended = [system("turn_duration", "")];
        let stopped = [request(&format!("{STOPPED}]"))];
        let (limited, failed) = ([refusal()], [server_error()]);
        // The client writes a last answer of its own, or marks one of the model as failed.
        let (mut own, mut cut) = (says(json!("stop_sequence")), says(Value::Null));
        own[0]["message"]["model"] = json!("<synthetic>");
        cut[0]["isApiErrorMessage"] = json!(true);
        let hook_ran = [system("stop_hook_summary", "")];
        let feedback = [marked("isMeta", "Stop hook feedback:\n[check]: Not yet.")];
        let caveat = [marked("isMeta", "<local-command-caveat>The person ran it.")];
        let compacted = [
            system("compact_boundary", "Conversation compacted"),
            hook("date"),
            marked("isCompactSummary", "They want a parser."),
            hook("skill_listing"),
        ];
        // It comes by itself, in a row like that of a message from the person.
        let mate = [request(
            "Another Claude session sent a message:\n<teammate-message>Done.</teammate-message>",
        )];
        let mut after = vec![
            (OVER, vec![]),
            // The first answer comes in, or the person took the message back.
            (None, vec![&sent[..]]),
            (RUNS, vec![&sent, &begins]),
            (RUNS, vec![&sent, &step[..1]]),
            // The next answer comes in, or it waits for its agents.
            (RUNS, vec![&works]),
            (RUNS, vec![&works, &compacted]),
            // The client goes on by itself, unless the limit stands.
            (None, vec![&news]),
            (RUNS, vec![&news, &begins]),
            // A hook can send the model back to work after its last answer.
            (None, vec![&last]),
            (None, vec![&last, &feedback, &hook_ran]),
            (RUNS, vec![&last, &feedback, &hook_ran, &begins]),
            (OVER, vec![&last, &ended]),
            // A teammate goes on, so the client doesn't close the turn.
            (None, vec![&last, &mate]),
            (RUNS, vec![&last, &mate, &begins]),
            // Somebody stopped it, or it failed.
            (OVER, vec![&works, &stopped]),
            (None, vec![&works, &stopped, &last]),
            (OVER, vec![&sent, &begins, &stopped]),
            (OVER, vec![&works, &limited]),
            (OVER, vec![&works, &limited, &ended]),
            (OVER, vec![&works, &failed]),
            (OVER, vec![&works, &own]),
            (OVER, vec![&works, &cut]),
            // A message waits in the client.
            (RUNS, vec![&works, &news[..1]]),
            (OVER, vec![&last, &ended, &news[..1]]),
        ];
        let hooks = [
            "hook_success",
            "hook_non_blocking_error",
            "hook_blocking_error",
            "hook_stopped_continuation",
        ]
        .map(|kind| [hook(kind)]);
        for hook in &hooks {
            after.push((None, vec![&last, hook, &hook_ran]));
            after.push((OVER, vec![&last, hook, &hook_ran, &ended]));
            after.push((OVER, vec![&works, hook, &ended]));
        }
        // What the person runs in the client. Only an answer shows that the model was asked, too.
        let ran = |text: &str| [&caveat[..], &[request(text)]].concat();
        let shell = [
            ran("<bash-input>ls</bash-input>"),
            vec![request(
                "<bash-stdout>a</bash-stdout><bash-stderr></bash-stderr>",
            )],
        ]
        .concat();
        let login = ran("<command-name>/login</command-name>");
        let compact_now = ran("<command-name>/compact</command-name>");
        let refused = [system("informational", "Blocked by hook: No.")];
        after.extend([
            (None, vec![&shell[..]]),
            (None, vec![&login]),
            (OVER, vec![&compacted, &compact_now]),
            (OVER, vec![&refused]),
        ]);

        let started = json!({"agentId": "one", "status": "async_launched"});
        let agent = [
            call("a", "Agent", json!({})),
            result("a", "started", started),
        ];
        let mut cases = Vec::new();
        for agent in [&agent[..], &[]] {
            let built = [&[request("Build it.")], agent, &[answer("Built.")], &ended].concat();
            for (runs, then) in &after {
                cases.push((*runs, [&built[..], &then.concat()].concat()));
            }
        }
        // `/clear` begins a new file.
        let clear = ran("<command-name>/clear</command-name>");
        cases.extend([
            (None, vec![]),
            (None, clear.clone()),
            (None, [&hooks[0][..], &clear].concat()),
            (None, sent.to_vec()),
            (RUNS, works.clone()),
            (None, last.clone()),
            (None, [&last[..], &hooks[0]].concat()),
            (RUNS, [&last[..], &feedback, &begins].concat()),
            (OVER, [&last[..], &ended].concat()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        for (runs, rows) in cases {
            for (runs, torn) in [(runs, ""), (None, "{\"type\":\"user\n")] {
                let rows = text(&rows) + torn;
                std::fs::write(&path, &rows).unwrap();
                let tail = read_turn_tail(ProviderKind::Claude, &path).unwrap();
                let said = tail.turn_runs();
                assert_eq!(said.and_then(|(runs, _)| runs), runs, "{rows}");
                let kept = compact(tail.records()).unwrap_or_default();
                assert_eq!(super::turn_runs(&kept), said, "{rows}");
            }
        }
        // With the time of the newest row about it. A row without one can be from any time.
        let (mut timeless, mut later) = (ended[0].clone(), feedback[0].clone());
        timeless["timestamp"].take();
        later["timestamp"] = json!(at(5));
        for (said, rows) in [
            (Some((None, 0)), &sent.to_vec()),
            (Some((RUNS, 1)), &[&sent[..], &begins].concat()),
            (Some((RUNS, 2)), &works),
            (Some((RUNS, 2)), &[&works[..], &[later]].concat()),
            (Some((None, 1)), &last),
            (Some((None, 0)), &[&works[..], &news].concat()),
            (Some((OVER, 0)), &[&works[..], &stopped].concat()),
            (Some((OVER, 3)), &[&works[..], &limited].concat()),
            (Some((OVER, 4)), &[&last[..], &ended].concat()),
            (None, &[&last[..], &[timeless]].concat()),
        ] {
            let said = said.map(|(runs, second)| (runs, record_ms(&json!(at(second))).unwrap()));
            let kept = compact(&text(rows)).unwrap();
            assert_eq!(super::turn_runs(&kept), said, "{kept}");
        }
    }

    #[test]
    fn what_the_person_adds_while_the_agent_works_belongs_to_the_same_request() {
        let added = |kind: &str, text: &str| {
            json!({"parentUuid": "p", "type": "attachment", "attachment": {"type": "queued_command",
                "commandMode": "prompt", "origin": {"kind": kind}, "prompt": text}})
        };
        let step = || [call("c", "Bash", json!({})), result("c", "ok", json!("ok"))];
        let rows = [
            &[request("Build it."), added("human", "Then test it.")][..],
            &step(),
            &[answer("Built."), request("Now write the notes.")],
            &step(),
            &[
                added("human", "Keep them short."),
                added("peer", "I am done."),
            ],
            &step(),
            &[added("human", "And add a date."), answer("Written.")],
        ]
        .concat();
        let turn = claude_completed_turn(&text(&rows)).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("And add a date."));
        assert_eq!(
            turn.earlier_requests,
            ["Now write the notes.", "Keep them short."]
        );
        let prior: Vec<_> = turn.recent_turns.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(prior, ["Build it.", "Then test it.", "Built."]);
    }

    #[test]
    fn the_result_of_a_job_begins_a_turn_of_its_own() {
        let rows = [request("Build it."), answer("Built."), request(NOTICE)];
        assert!(claude_completed_turn(&text(&rows)).is_none());
        let rows = [&rows[..], &[answer("The tests passed too.")]].concat();
        let turn = claude_completed_turn(&text(&rows)).unwrap();
        assert_eq!(turn.user_prompt.as_deref(), Some("Build it."));
        assert_eq!(turn.assistant_response, "The tests passed too.");
        // A server error in that turn is tried again, and a limit moves it.
        for (last, kind) in [
            (server_error(), FailureKind::Transient),
            (refusal(), FailureKind::UsageLimit),
        ] {
            let failure = claude_turn_failure(&text(&[&rows[..3], &[last]].concat()));
            assert_eq!(failure.map(|f| f.kind), Some(kind));
        }
    }

    #[test]
    fn a_finished_answer_stays_finished_until_something_follows_it() {
        let finished = |after: &[Value]| {
            let rows = [&[request("Build it."), answer("Built.")], after].concat();
            claude_completed_turn(&text(&rows)).is_some()
        };
        assert!(finished(&[]));
        assert!(finished(&[
            system("turn_duration", ""),
            queue("enqueue", "Now test it."),
            queue("remove", "Now test it."),
            json!({"type": "attachment", "attachment": {"type": "prompt_snapshot"}}),
        ]));
        for next in [
            queue("enqueue", "Now test it."),
            queue("dequeue", ""),
            request("Now test it."),
            system("compact_boundary", "Conversation compacted"),
            json!({"type": "attachment", "attachment": {"type": "queued_command"}}),
        ] {
            assert!(!finished(std::slice::from_ref(&next)), "{next}");
        }
        assert!(claude_completed_turn("not json\n").is_none());
        let torn = format!(
            "{}{{\"type\":\"user\n",
            text(&[request("Build it."), answer("Built.")])
        );
        assert!(claude_completed_turn(&torn).is_none());
        let healed = format!("{torn}{}", text(&[answer("Built again.")]));
        assert!(claude_completed_turn(&healed).is_some());
    }

    #[test]
    fn work_that_ended_without_a_notice_of_its_own_is_not_running() {
        let started = [
            request("Build it."),
            call(
                "c",
                "Bash",
                json!({"command": "make", "run_in_background": true}),
            ),
            result("c", "started", json!({"backgroundTaskId": "job1"})),
        ];
        let running = |after: &[Value]| {
            let rows = [&started, after, &[answer("Built.")]].concat();
            claude_completed_turn(&text(&rows))
                .unwrap()
                .has_active_background
        };
        assert!(running(&[]));
        for end in [
            request(NOTICE),
            queue("enqueue", NOTICE),
            json!({"type": "attachment", "attachment": {"type": "queued_command",
                "commandMode": "task-notification", "prompt": NOTICE}}),
            json!({"type": "attachment", "attachment": {"type": "task_status",
                "taskId": "job1", "status": "completed"}}),
            result(
                "s",
                "stopped",
                json!({"task_id": "job1", "task_type": "local_bash"}),
            ),
            request(
                "<task-notification>\n<task-id>job0</task-id>\n<task-id>job1</task-id>\n<status>stopped</status>\n<summary>2 background shell commands didn't finish.</summary>\n</task-notification>",
            ),
        ] {
            assert!(!running(std::slice::from_ref(&end)), "{end}");
        }
        for other in [
            json!({"type": "attachment", "attachment": {"type": "task_status",
                "taskId": "job1", "status": "running"}}),
            result(
                "s",
                "stopped",
                json!({"task_id": "job2", "task_type": "local_bash"}),
            ),
        ] {
            assert!(running(std::slice::from_ref(&other)), "{other}");
        }
    }

    #[test]
    fn an_agent_that_a_message_woke_up_runs_until_its_next_notice() {
        let ended = NOTICE.replace("job1", "one");
        let rows = [
            request("Review it."),
            call("a", "Agent", json!({"prompt": "Read the change."})),
            result(
                "a",
                "started",
                json!({"agentId": "one", "status": "async_launched"}),
            ),
            request(&ended),
            call("m", "SendMessage", json!({"to": "one"})),
            result(
                "m",
                "Resuming the agent.",
                json!({"success": true, "resumedAgentId": "one"}),
            ),
            request(&ended),
        ];
        for (seen, runs) in [(3, true), (4, false), (6, true), (7, false)] {
            let rows = [&rows[..seen], &[answer("Two findings.")]].concat();
            let turn = claude_completed_turn(&text(&rows)).unwrap();
            assert_eq!(turn.has_active_background, runs, "after {seen} rows");
        }
    }

    #[test]
    fn an_answer_waits_for_an_earlier_requests_agent_but_not_for_its_server() {
        let running = |rows: &[Value]| {
            let turn = claude_completed_turn(&text(rows)).unwrap();
            turn.has_active_background
        };
        for (tool, outcome, waits) in [
            ("Bash", json!({"backgroundTaskId": "job1"}), false),
            ("Monitor", json!({"taskId": "job1"}), false),
            (
                "Agent",
                json!({"agentId": "job1", "status": "async_launched"}),
                true,
            ),
        ] {
            let rows = [
                request("Show me the page."),
                call("c", tool, json!({"run_in_background": true})),
                result("c", "started", outcome),
                answer("Here it is."),
                request("Now test it."),
                answer("All tests pass."),
            ];
            assert!(running(&rows[..4]), "{tool}");
            assert_eq!(running(&rows), waits, "{tool}");
            // Vapor's word to go on is no request of its own.
            let go_on = request(crate::interrupted::CONTINUE_PROMPT);
            let rows = [&rows[..3], &[go_on, answer("It still runs.")]].concat();
            assert!(running(&rows), "{tool}");
        }
    }

    /// Rows of every kind that the client writes, in no order that makes sense.
    pub(crate) fn any_row() -> impl Strategy<Value = String> {
        let words = || {
            select(vec![
                "Build it.",
                "Now test it.",
                "Vapor: The check failed. Fix it.",
                "Vapor follow-up: Finish the tests.",
                "<command-name>/clear</command-name>",
                "<command-name>/login</command-name>",
                "<local-command-stdout>Done.</local-command-stdout>",
                "<task-notification>\n<task-id>job</task-id>\n<status>completed</status>\n</task-notification>",
                "Usage limit reset. Continuing.",
                "/review 1",
                "<command-message>review</command-message>\n<command-name>/review</command-name>",
                "",
            ])
        };
        let id = || select(vec!["a", "b", "c", ""]);
        let stop = || {
            select(vec![
                Value::Null,
                json!("tool_use"),
                json!("end_turn"),
                json!("stop_sequence"),
            ])
        };
        let block = prop_oneof![
            words().prop_map(|text| json!({"type": "text", "text": text})),
            Just(json!({"type": "thinking", "thinking": "Hm."})),
            (
                id(),
                select(vec!["Bash", "AskUserQuestion", "ExitPlanMode"])
            )
                .prop_map(
                    |(id, name)| json!({"type": "tool_use", "id": id, "name": name, "input": {
                    "run_in_background": true, "questions": [{"question": "Which?"}]}})
                ),
        ];
        let outcome = select(vec![
            json!("ok"),
            json!({"backgroundTaskId": "job"}),
            json!({"answers": {"Which?": "Both"}}),
            json!({"task_id": "job", "task_type": "local_bash"}),
        ]);
        let plain = prop_oneof![
            4 => words().prop_map(request),
            6 => (id(), stop(), block).prop_map(|(id, stop, block)| part(id, stop, block)),
            4 => (id(), words(), outcome).prop_map(|(id, text, outcome)| result(id, text, outcome)),
            1 => Just(refusal()),
            1 => Just(server_error()),
            2 => (
                select(vec!["turn_duration", "informational", "compact_boundary", "local_command"]),
                words(),
            )
                .prop_map(|(kind, text)| system(kind, text)),
            3 => (select(vec!["enqueue", "dequeue", "remove", "popAll"]), words())
                .prop_map(|(operation, text)| queue(operation, text)),
            1 => (select(vec!["prompt_snapshot", "queued_command", "date"]), words()).prop_map(
                |(kind, text)| json!({"type": "attachment",
                    "attachment": {"type": kind, "commandMode": "prompt", "prompt": text}})
            ),
        ];
        let marked = (
            plain,
            select(vec![
                "",
                "",
                "",
                "isMeta",
                "isCompactSummary",
                "isSidechain",
            ]),
            select(vec![None, Some(0), Some(5), Some(9)]),
        )
            .prop_map(|(mut row, mark, second)| {
                if !mark.is_empty() {
                    row[mark] = json!(true);
                }
                match second {
                    Some(second) => row["timestamp"] = json!(at(second)),
                    None => row["timestamp"] = Value::Null,
                }
                row.to_string()
            });
        prop_oneof![
            12 => marked,
            1 => select(vec![
                r#"{"type":"file-history-snapshot","messageId":"m"}"#,
                r#"{"type":"user""#,
                r#"{"type":"last-prompt"}"#,
                "not json",
                "\u{fffd}",
                "[7]",
                "",
            ])
            .prop_map(str::to_owned),
        ]
    }

    proptest! {
        #[test]
        fn reading_the_kept_rows_again_changes_nothing(
            rows in prop::collection::vec(any_row(), 0..40)
        ) {
            let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
            let kept = compact(&text).unwrap_or_default();
            prop_assert_eq!(compact(&kept).unwrap_or_default(), kept);
        }
    }
}
