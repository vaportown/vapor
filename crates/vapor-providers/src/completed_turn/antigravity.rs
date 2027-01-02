// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A finished step prevents replay. Reviewing it also requires complete text.

use crate::stage::{HandoffHistory, TranscriptRevision};
use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_core::followup::is_vapor_automated_prompt;
use vapor_proto::{ProviderKind, PublicTurn};

use super::{
    CompletedTurn, DEFAULT_TAIL_BYTES, EXPANDED_TAIL_BYTES, MAX_PRIOR_TURNS, follow, leaves_open,
    turn_id,
};
use crate::interrupted::{
    agy_asked, agy_checkpoint, agy_refusal, antigravity_turn_failure, read_tail_window,
    record_latest_ms, record_ms,
};

pub(crate) fn agy_has_tool_calls(step: &Value) -> bool {
    for key in ["tool_calls", "function_calls"] {
        if !step[key].is_null() && step[key].as_array().is_none_or(|arr| !arr.is_empty()) {
            return true;
        }
    }
    false
}

pub(crate) fn agy_content_truncated(step: &Value) -> bool {
    let fields = &step["truncated_fields"];
    !fields.is_null()
        && fields.as_array().is_none_or(|arr| {
            arr.iter()
                .any(|v| matches!(v.as_str(), None | Some("content" | "text")))
        })
}

/// What a step says. The client puts a frame around a request, and writes the time and changed
/// settings behind it. Only the words inside are somebody's.
pub(crate) fn agy_step_text(step: &Value) -> Option<&str> {
    let mut text = agy_written(step)?.trim();
    if step["type"] == "USER_INPUT"
        && let Some(framed) = text.strip_prefix("<USER_REQUEST>")
    {
        text = (framed.rsplit_once("</USER_REQUEST>")).map_or(framed, |(words, _)| words);
    }
    Some(text.trim()).filter(|s| !s.is_empty())
}

pub(crate) fn agy_written(step: &Value) -> Option<&str> {
    step["content"].as_str().or_else(|| step["text"].as_str())
}

/// Whether the client shortened `whole` to `short`. It takes out the middle of a long text and
/// says in a line of its own how much that was.
pub(crate) fn agy_shortened(short: &str, whole: &str) -> bool {
    short.match_indices("\n<truncated ").any(|(at, mark)| {
        let (before, rest) = (&short[..at], &short[at + mark.len()..]);
        rest.split_once(" bytes>\n").is_some_and(|(bytes, after)| {
            let left = whole.len().checked_sub(before.len() + after.len());
            bytes.parse().is_ok_and(|bytes| left == Some(bytes))
                && whole.starts_with(before)
                && whole.ends_with(after)
        })
    })
}

/// Work that goes on beside the agent: a task in the background, or another agent. When it
/// ends, the client wakes the agent up with news of it.
pub(super) struct Beside<'a> {
    /// The step starts it. If not, the step has the news.
    pub(super) starts: bool,
    pub(super) id: &'a str,
    /// The step's text as far as the id.
    pub(super) head: &'a str,
}

impl<'a> Beside<'a> {
    pub(super) fn of(step: &'a Value) -> Option<Self> {
        let text = agy_step_text(step)?;
        // Further down, the same words are something that a tool has read.
        let new_agent = || {
            (text.lines().take(5)).any(|line| line.starts_with("Created the following subagent"))
        };
        let (starts, before) = match (step["type"].as_str()?, step["status"].as_str()?) {
            ("GENERIC", "RUNNING") => (true, "running as a background task with task id:"),
            ("GENERIC", "DONE") if new_agent() => (true, "\"conversationId\":"),
            // The first one is the client's own. The message behind it can say anything.
            ("SYSTEM_MESSAGE", _) => (false, " sender="),
            _ => return None,
        };
        let around = |c: char| c.is_whitespace() || c == '"';
        let rest = text[text.find(before)? + before.len()..].trim_start_matches(around);
        let id = rest.split(around).next().filter(|id| !id.is_empty())?;
        let head = &text[..text.len() - rest.len() + id.len()];
        Some(Self { starts, id, head })
    }
}

/// The work that the step has news of. The client then wakes the agent up.
pub(crate) fn agy_news(step: &Value) -> Option<&str> {
    Beside::of(step)
        .filter(|beside| !beside.starts)
        .map(|beside| beside.id)
}

/// Only a finished creation step starts an agent. A running tool is a command.
pub(crate) fn agy_agent(step: &Value) -> Option<(&str, bool)> {
    let work = Beside::of(step)?;
    (!work.starts || step["status"] == "DONE").then_some((work.id, work.starts))
}

/// The step as the full file has it, if this one is a shortened copy.
fn agy_whole(step: &Value, full: &str) -> Option<Value> {
    let short = agy_written(step)?;
    (full.lines().rev())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|row| {
            (["type", "step_index", "created_at"].iter()).all(|key| row[*key] == step[*key])
                && agy_written(row).is_some_and(|whole| agy_shortened(short, whole))
        })
}

// When the full log exists, require its last substantive step to agree
// with the compact answer. A suffix arriving in just one file can contain
// a new request, a pending tool or a changed question. Replayed copies of
// the same step must agree, even if the compact text was never shortened.
// Only `news` that both files have can stand behind the answer.
fn agy_complete_text(step: &Value, full: Option<&str>, news: &HashSet<String>) -> Option<String> {
    let answer = step["type"] == "PLANNER_RESPONSE";
    let truncated = agy_content_truncated(step);
    let Some(full) = full else {
        return (!truncated)
            .then_some(agy_step_text(step)?)
            .map(str::to_owned);
    };
    let index = step["step_index"].as_u64()?;
    if truncated {
        step["created_at"].as_str().filter(|s| !s.is_empty())?;
    }
    let short = agy_written(step).unwrap_or_default();
    let time = |row: &Value| record_ms(&row["created_at"]);
    let mut found = None;
    for line in full.lines().rev().filter(|line| !line.trim().is_empty()) {
        let row = match serde_json::from_str::<Value>(line) {
            Ok(row) => row,
            // Before the step, a damaged row changes nothing. After it, it can be a question.
            Err(_) if found.is_some() => continue,
            Err(_) => return None,
        };
        if agy_checkpoint(&row) || agy_news(&row).is_some_and(|id| news.contains(id)) {
            continue;
        }
        // The person can take a conversation back to an earlier step. The numbers go on from
        // there, so an older row with the same or a higher number is one that was taken back.
        if found.is_some() && time(&row).is_some() && time(&row) < time(step) {
            continue;
        }
        if row["step_index"].as_u64() != Some(index) {
            // No intervening activity after a final answer. For a user
            // request, the tool and assistant rows are expected to follow.
            if (answer || row["type"] == "USER_INPUT")
                && (found.is_none() || row["step_index"].as_u64()? > index)
            {
                return None;
            }
            continue;
        }
        if row["type"] != step["type"]
            || row["source"] != step["source"]
            || row["created_at"] != step["created_at"]
            || row["status"] != step["status"]
            || !row["error"].is_null()
            || agy_has_tool_calls(&row)
            || agy_content_truncated(&row)
        {
            return None;
        }
        let whole = agy_written(&row)?;
        let text = agy_step_text(&row)?;
        let same = whole == short || truncated && agy_shortened(short, whole);
        if !same || found.as_deref().is_some_and(|prior| prior != text) {
            return None;
        }
        found = Some(text.to_owned());
    }
    // The full file can contain only the last answer. A complete compact
    // request is still usable when no full request was present.
    if !answer && !truncated && found.is_none() {
        return agy_step_text(step).map(str::to_owned);
    }
    found
}

fn latest_step<'a>(
    lines: impl Iterator<Item = &'a str>,
    at_limit: bool,
) -> serde_json::Result<Option<(&'a str, Value)>> {
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let step: Value = serde_json::from_str(line)?;
        // Only the replay check can look past the service's own refusal.
        if agy_checkpoint(&step) || (at_limit && agy_refusal(&step)) {
            continue;
        }
        return Ok(Some((line, step)));
    }
    Ok(None)
}

pub(crate) fn finished(step: &Value) -> bool {
    step["type"] == "PLANNER_RESPONSE"
        && step["source"] == "MODEL"
        && step["status"] == "DONE"
        && step["error"].is_null()
        && !agy_has_tool_calls(step)
}

fn answer_body(step: &Value) -> bool {
    agy_step_text(step).is_some() || agy_content_truncated(step)
}

/// Only the end of the file counts here, so this never waits for a long one.
fn last_step(path: &Path) -> Result<Option<Value>, ()> {
    for limit in [DEFAULT_TAIL_BYTES, EXPANDED_TAIL_BYTES] {
        let (records, from_start) = read_tail_window(path, limit).map_err(|_| ())?;
        let step = parse_last_step(&records, false)?;
        if step.is_some() || from_start {
            return Ok(step);
        }
    }
    Err(())
}

fn parse_last_step(records: &str, at_limit: bool) -> Result<Option<Value>, ()> {
    if !records.is_empty() && !records.ends_with('\n') {
        return Err(());
    }
    latest_step(records.lines().rev(), at_limit)
        .map(|step| step.map(|(_, value)| value))
        .map_err(|_| ())
}

/// A complete answer in either file can prevent a replay. Other activity
/// ahead of the preview may include instructions the handoff cannot see.
/// Wait for the preview in that case. Never put private text in a handoff.
fn reconcile_latest<'a>(
    preview: Option<&'a Value>,
    full: Option<&'a Value>,
) -> Result<Option<&'a Value>, ()> {
    let Some(full) = full else { return Ok(preview) };
    if let Some(preview) = preview {
        let index = |row: &Value| row["step_index"].as_u64();
        if index(preview) == index(full) {
            if ["type", "source", "status", "created_at", "error"]
                .iter()
                .any(|key| preview[*key] != full[*key])
                || agy_has_tool_calls(preview) != agy_has_tool_calls(full)
            {
                return Err(());
            }
            // Identical metadata can reach the preview before its text.
            // Preserve evidence from either file only for the replay veto.
            return Ok(Some(if answer_body(preview) { preview } else { full }));
        }
        let newer = index(preview).ok_or(())? > index(full).ok_or(())?;
        if let (Some(a), Some(b)) = (
            record_ms(&preview["created_at"]),
            record_ms(&full["created_at"]),
        ) && a != b
            && (a > b) != newer
        {
            return Err(());
        }
        if newer {
            return Ok(Some(preview));
        }
    }
    if finished(full) {
        return Ok(Some(full));
    }
    Err(())
}

/// A preview error can authorize recovery only while the full log has no newer step.
/// The caller has verified the preview error at this exact revision.
#[must_use]
pub fn antigravity_retry_current(primary: &TranscriptRevision) -> bool {
    let sibling = primary.path().with_file_name("transcript_full.jsonl");
    let Some(before) = sibling_revision(&sibling) else {
        return false;
    };
    if before.is_some() {
        let Ok(Some(preview)) = last_step(primary.path()) else {
            return false;
        };
        let Ok(other) = last_step(&sibling) else {
            return false;
        };
        if !matches!(
            reconcile_latest(Some(&preview), other.as_ref()),
            Ok(Some(step)) if step["type"] == "ERROR_MESSAGE"
        ) {
            return false;
        }
    }
    primary.unchanged() && sibling_revision(&sibling).is_some_and(|after| after == before)
}

// Two equal-length writes can share a filesystem timestamp. Seal the bytes
// used to choose the step, before lossy UTF-8 decoding, and retain no text.
struct ObservedTail {
    revision: TranscriptRevision,
    offset: u64,
    digest: [u8; 32],
}

impl ObservedTail {
    fn read(revision: TranscriptRevision) -> Option<(Self, Option<Value>)> {
        let mut file = vapor_os::private_file::open_regular(revision.path()).ok()?;
        let len = revision.watermark.byte_len;
        // As in last_step, but with the byte before a clipped tail, which
        // determines whether its first line is whole.
        for limit in [DEFAULT_TAIL_BYTES, EXPANDED_TAIL_BYTES] {
            let offset = len.saturating_sub(limit as u64 + 1);
            file.seek(SeekFrom::Start(offset)).ok()?;
            let mut bytes = vec![0; (len - offset) as usize];
            file.read_exact(&mut bytes).ok()?;
            let clipped = bytes.len() > limit;
            let whole = if clipped {
                bytes.splitn(2, |b| *b == b'\n').nth(1).unwrap_or_default()
            } else {
                &bytes
            };
            let records = String::from_utf8_lossy(whole);
            let step = parse_last_step(&records, true).ok()?;
            if clipped && limit == DEFAULT_TAIL_BYTES && step.is_none() {
                continue;
            }
            if clipped && records.is_empty() {
                return None;
            }
            let digest = Sha256::digest(&bytes).into();
            return Some((
                Self {
                    revision,
                    offset,
                    digest,
                },
                step,
            ));
        }
        None
    }

    fn matches_bytes(&self) -> bool {
        // Reject a replacement before reading it. Check both revisions again
        // after the reads so a change during verification also invalidates it.
        if !self.revision.unchanged() {
            return false;
        }
        let Ok(mut file) = vapor_os::private_file::open_regular(self.revision.path()) else {
            return false;
        };
        let len = self.revision.watermark.byte_len - self.offset;
        let mut digest = Sha256::new();
        file.seek(SeekFrom::Start(self.offset)).is_ok()
            && std::io::copy(&mut file.take(len), &mut digest).ok() == Some(len)
            && digest.finalize()[..] == self.digest
    }
}

/// Evidence tied to both files, including the absence of a sibling.
/// A whole-second answer may belong to a client launched that second.
/// Its latest possible timestamp may prevent replay but never start work.
pub struct AntigravityLimitSnapshot {
    primary: ObservedTail,
    full: Option<ObservedTail>,
    pub answer_ms: Option<u64>,
}

impl AntigravityLimitSnapshot {
    #[must_use]
    pub fn read(primary: &TranscriptRevision) -> Option<Self> {
        let path = primary.path();
        let sibling = path.with_file_name("transcript_full.jsonl");
        let full = sibling_revision(&sibling)?;
        let (primary, preview) = ObservedTail::read(primary.clone())?;
        let (full, other) = match full {
            Some(revision) => {
                let (tail, step) = ObservedTail::read(revision)?;
                (Some(tail), step)
            }
            None => (None, None),
        };
        let last = reconcile_latest(preview.as_ref(), other.as_ref()).ok()?;
        let answer_ms = match last.filter(|step| finished(step)) {
            Some(step) if answer_body(step) => Some(record_latest_ms(&step["created_at"])?),
            _ => None,
        };
        let observed = Self {
            primary,
            full,
            answer_ms,
        };
        observed.unchanged().then_some(observed)
    }

    #[must_use]
    pub fn unchanged(&self) -> bool {
        let primary = &self.primary.revision;
        self.primary.matches_bytes()
            && self.full.as_ref().is_none_or(ObservedTail::matches_bytes)
            && primary.unchanged()
            && sibling_revision(&primary.path().with_file_name("transcript_full.jsonl"))
                .is_some_and(|current| {
                    current.as_ref() == self.full.as_ref().map(|tail| &tail.revision)
                })
    }
}

/// Extracts an Antigravity turn for automatic review. A shortened
/// request or answer needs its matching full text before it can authorize
/// a decision. A missing or disputed row can conceal a question.
#[must_use]
pub fn antigravity_completed_turn(
    steps_text: &str,
    full_steps_text: Option<&str>,
) -> Option<CompletedTurn> {
    let mut lines = steps_text
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty());
    let mut heard_from = HashSet::new();
    let (final_line, final_step) = loop {
        let (line, step) = latest_step(&mut lines, false).ok()??;
        let Some(id) = agy_news(&step) else {
            break (line, step);
        };
        heard_from.insert(id.to_owned());
    };
    if !finished(&final_step) {
        return None;
    }
    // The news behind an answer makes it a stop on the way: the client wakes the agent up.
    let mut goes_on = !heard_from.is_empty();
    let step_index = final_step["step_index"].as_u64();
    let assistant_response = agy_complete_text(&final_step, full_steps_text, &heard_from)?;

    let at_ms = record_ms(&final_step["created_at"]).unwrap_or(0);
    let key = match (
        final_step["created_at"].as_str().filter(|s| !s.is_empty()),
        step_index,
    ) {
        (Some(ts), Some(idx)) => format!("{ts}:{idx}"),
        (Some(ts), None) => ts.to_owned(),
        (None, Some(idx)) => format!("step:{idx}"),
        (None, None) => String::new(),
    };
    let id = turn_id("antigravity", &key, final_line);

    let mut user_prompt: Option<String> = None;
    let mut earlier_requests = Vec::new();
    let mut still_open = false;
    let mut prior_rev: Vec<PublicTurn> = Vec::new();
    // More than half of the answers only say what the agent waits for. The work of the
    // person's earlier requests doesn't count: it can be a server that never ends.
    let mut asked = false;
    for line in lines {
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            user_prompt.as_ref()?;
            break;
        };
        if !asked && let Some(beside) = Beside::of(&step) {
            if !beside.starts {
                heard_from.insert(beside.id.to_owned());
            } else if !heard_from.contains(beside.id) {
                goes_on = true;
            }
        }
        if step["type"] == "USER_INPUT" {
            if !matches!(step["source"].as_str(), Some("USER_EXPLICIT" | "USER"))
                || step["status"].as_str().is_some_and(|s| s != "DONE")
                || !step["error"].is_null()
            {
                user_prompt.as_ref()?;
                break;
            }
            asked |= !agy_step_text(&step).is_some_and(is_vapor_automated_prompt);
            if user_prompt.is_none() {
                let text = agy_complete_text(&step, full_steps_text, &heard_from)?;
                still_open = leaves_open(antigravity_turn_failure, steps_text, line, &text);
                user_prompt = Some(text);
            } else if still_open {
                let step = if agy_content_truncated(&step) {
                    agy_whole(&step, full_steps_text?)?
                } else {
                    step
                };
                let text = agy_step_text(&step).unwrap_or_default();
                still_open = leaves_open(antigravity_turn_failure, steps_text, line, text);
                earlier_requests.extend((!text.is_empty()).then(|| text.to_owned()));
            } else if prior_rev.len() < MAX_PRIOR_TURNS
                && !agy_content_truncated(&step)
                && let Some(text) = agy_step_text(&step)
            {
                prior_rev.push(PublicTurn {
                    role: "user".into(),
                    text: text.to_owned(),
                });
            }
        } else if user_prompt.is_some()
            && step["type"] == "PLANNER_RESPONSE"
            && step["source"] == "MODEL"
            && step["status"] == "DONE"
            && !agy_has_tool_calls(&step)
            && !agy_content_truncated(&step)
            && prior_rev.len() < MAX_PRIOR_TURNS
            && let Some(text) = agy_step_text(&step)
        {
            prior_rev.push(PublicTurn {
                role: "assistant".into(),
                text: text.to_owned(),
            });
        }
        if asked && !still_open && prior_rev.len() >= MAX_PRIOR_TURNS {
            break;
        }
    }
    if user_prompt.is_none()
        && let Some(full) = full_steps_text
    {
        // Do not fall back to a session title when only the sibling
        // contains the user's instructions.
        for line in full.lines().filter(|line| !line.trim().is_empty()) {
            let row: Value = serde_json::from_str(line).ok()?;
            if row["type"] == "USER_INPUT" {
                return None;
            }
        }
    }
    prior_rev.reverse();
    earlier_requests.reverse();

    Some(CompletedTurn {
        id,
        at_ms,
        user_prompt,
        assistant_response,
        earlier_requests,
        recent_turns: prior_rev,
        has_active_background: goes_on,
        has_pending_question: false,
    })
}

/// Rows as the client writes them.
#[cfg(test)]
pub(crate) mod written {
    use super::agy_written;
    use serde_json::{Value, json};

    /// The step with the client's frame around a request.
    pub(crate) fn framed(step: &Value) -> Value {
        let mut step = step.clone();
        if step["type"] == "USER_INPUT"
            && let Some(words) = agy_written(&step)
        {
            let about = "The current local time is: 2026-12-13T01:00:01-05:00.";
            let text = format!(
                "<USER_REQUEST>\n{words}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n{about}\n</ADDITIONAL_METADATA>"
            );
            step["content"] = text.into();
        }
        step
    }

    /// The step as the short file has it, with `out` taken from its text.
    pub(crate) fn shortened(step: &Value, out: &str) -> Value {
        let mark = format!("\n<truncated {} bytes>\n", out.len());
        let text = agy_written(step).unwrap().replacen(out, &mark, 1);
        let mut step = step.clone();
        step["content"] = text.into();
        step["truncated_fields"] = json!(["content"]);
        step
    }
}

fn sibling_revision(path: &Path) -> Option<Option<TranscriptRevision>> {
    match TranscriptRevision::read(path) {
        Ok(revision) => Some(Some(revision)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// What the agent of the conversation at `path` was asked, as [`agy_asked`] tells it. Waits for
/// a long file.
pub(crate) fn asked(path: &Path, most: usize) -> io::Result<HandoffHistory> {
    let read = |path: &Path| follow::read_so_far(ProviderKind::Antigravity, path);
    let steps = read(path)?;
    let mut steps: Vec<Value> = (steps.lines())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let mut short = (steps.iter_mut())
        .filter(|step| step["type"] == "USER_INPUT" && agy_content_truncated(step))
        .peekable();
    // Without the other file, the shortened request still says most of it.
    if short.peek().is_some()
        && let Ok(full) = read(&path.with_file_name("transcript_full.jsonl"))
    {
        for step in short {
            if let Some(whole) = agy_whole(step, &full) {
                *step = whole;
            }
        }
    }
    Ok(agy_asked(&steps, most))
}

pub(super) fn read(path: &Path, wait: bool) -> io::Result<Option<CompletedTurn>> {
    // The two files can flush in either order. A partial record or
    // replacement of either snapshot must wait for a fresh read.
    let primary = TranscriptRevision::read(path)?;
    let sibling = path.with_file_name("transcript_full.jsonl");
    let Some(before) = sibling_revision(&sibling) else {
        return Ok(None);
    };
    let read = |path: &Path| follow::read(ProviderKind::Antigravity, path, wait);
    let steps = read(path)?;
    let full = before.as_ref().map(|_| read(&sibling)).transpose()?;
    let turn = antigravity_completed_turn(&steps, full.as_deref());
    let current = primary.unchanged() && sibling_revision(&sibling) == Some(before);
    Ok(turn.filter(|_| current))
}

#[test]
fn equal_metadata_does_not_hide_a_rewritten_antigravity_tail() {
    let dir = crate::claude_usage::test_dir();
    let path = dir.join("transcript.jsonl");
    let full = dir.join("transcript_full.jsonl");
    let answer = concat!(
        r#"{"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":1,"#,
        r#""created_at":"2026-12-13T01:00:02Z","content":"Done."}"#,
        "\n"
    );
    let rewrite = |edited: &Path, before: &[u8], after: &[u8]| {
        assert_eq!(before.len(), after.len());
        std::fs::write(&path, before).unwrap();
        std::fs::write(&full, before).unwrap();
        let revision = || TranscriptRevision::read(&path).unwrap();
        let mut snapshot = AntigravityLimitSnapshot::read(&revision()).unwrap();
        assert!(snapshot.answer_ms.is_some() && snapshot.unchanged());
        std::fs::write(edited, after).unwrap();
        // Simulate a filesystem clock tick shared by the two writes. Leave
        // all observed content intact and substitute only the stat results.
        snapshot.primary.revision = revision();
        snapshot.full.as_mut().unwrap().revision = TranscriptRevision::read(&full).unwrap();
        assert!(!snapshot.unchanged());
    };
    for edited in [&path, &full] {
        rewrite(
            edited,
            answer.as_bytes(),
            answer.replace("Done.", "Stop.").as_bytes(),
        );
        // The answer and even the decoded text can agree after a rewrite.
        let log = |byte| {
            [
                b"{\"note\":\"".as_slice(),
                &[byte],
                b"\"}\n",
                answer.as_bytes(),
            ]
            .concat()
        };
        rewrite(edited, &log(0xfe), &log(0xff));
    }
}
