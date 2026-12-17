// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A finished step prevents replay. Reviewing it also requires complete text.

use crate::stage::TranscriptRevision;
use std::path::Path;

use serde_json::Value;
use vapor_proto::{ProviderKind, PublicTurn};

use super::{CompletedTurn, EXPANDED_TAIL_BYTES, MAX_PRIOR_TURNS, read_turn_tail, turn_id};
use crate::interrupted::{agy_checkpoint, agy_quota, read_tail, record_latest_ms, record_ms};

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

pub(crate) fn agy_step_text(step: &Value) -> Option<&str> {
    step["content"]
        .as_str()
        .or_else(|| step["text"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

// When the full log exists, require its last substantive step to agree
// with the compact answer. A suffix arriving in just one file can contain
// a new request, a pending tool or a changed question. Replayed copies of
// the same step must agree, even if the compact text was never shortened.
fn agy_complete_text(step: &Value, full: Option<&str>) -> Option<String> {
    let answer = step["type"] == "PLANNER_RESPONSE";
    let truncated = agy_content_truncated(step);
    let preview = agy_step_text(step);
    let Some(full) = full else {
        return (!truncated).then_some(preview?).map(str::to_owned);
    };
    let index = step["step_index"].as_u64()?;
    if truncated {
        step["created_at"].as_str().filter(|s| !s.is_empty())?;
    }
    let text = preview.unwrap_or_default();
    let prefix = text
        .strip_suffix("...[truncated]")
        .or_else(|| text.strip_suffix('…'))
        .or_else(|| text.strip_suffix("..."))
        .unwrap_or(text);
    let mut found = None;
    for line in full.lines().rev().filter(|line| !line.trim().is_empty()) {
        let row: Value = serde_json::from_str(line).ok()?;
        if agy_checkpoint(&row) {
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
        let candidate = agy_step_text(&row)?;
        if (!truncated && candidate != text)
            || !candidate.starts_with(prefix)
            || found.as_deref().is_some_and(|prior| prior != candidate)
        {
            return None;
        }
        found = Some(candidate.to_owned());
    }
    // The full file can contain only the last answer. A complete compact
    // request is still usable when no full request was present.
    if !answer && !truncated && found.is_none() {
        return preview.map(str::to_owned);
    }
    found
}

fn agy_final_step<'a>(
    lines: impl Iterator<Item = &'a str>,
    at_limit: bool,
) -> Option<(&'a str, Value)> {
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let step: Value = serde_json::from_str(line).ok()?;
        // The service may append its own quota error to an already
        // finished answer. Only the local replay check can look past it.
        if agy_checkpoint(&step) || (at_limit && agy_quota(&step)) {
            continue;
        }
        return (step["type"] == "PLANNER_RESPONSE"
            && step["source"] == "MODEL"
            && step["status"] == "DONE"
            && step["error"].is_null()
            && !agy_has_tool_calls(&step))
        .then_some((line, step));
    }
    None
}

/// A whole-second answer in the launch second may belong to this client.
/// Return its latest possible time only to prevent replay at a limit.
/// Never forward private Antigravity log text to a handoff reviewer.
// spec[impl session.rotation.at-limit]
#[must_use]
pub fn antigravity_last_possible_answer_ms(path: &Path) -> Option<u64> {
    let window = read_turn_tail(ProviderKind::Antigravity, path).ok()?;
    // Missing context must veto a review, never cause a replay.
    let (_, step) = agy_final_step(window.records().lines().rev(), true)?;
    if agy_step_text(&step).is_none() && !agy_content_truncated(&step) {
        return None;
    }
    record_latest_ms(&step["created_at"])
}

/// Extracts an Antigravity turn for automatic review. A shortened
/// request or answer needs its matching full text before it can authorize
/// a decision. A missing or disputed row can conceal a question.
// spec[impl session.rotation.at-limit]
#[must_use]
pub fn antigravity_completed_turn(
    steps_text: &str,
    full_steps_text: Option<&str>,
) -> Option<CompletedTurn> {
    let mut lines = steps_text
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty());
    let (final_line, final_step) = agy_final_step(&mut lines, false)?;
    let step_index = final_step["step_index"].as_u64();
    let assistant_response = agy_complete_text(&final_step, full_steps_text)?;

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
    let mut prior_rev: Vec<PublicTurn> = Vec::new();
    for line in lines {
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            user_prompt.as_ref()?;
            break;
        };
        if step["type"] == "USER_INPUT" {
            if !matches!(step["source"].as_str(), Some("USER_EXPLICIT" | "USER"))
                || step["status"].as_str().is_some_and(|s| s != "DONE")
                || !step["error"].is_null()
            {
                user_prompt.as_ref()?;
                break;
            }
            if user_prompt.is_none() {
                user_prompt = Some(agy_complete_text(&step, full_steps_text)?);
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
        if user_prompt.is_some() && prior_rev.len() >= MAX_PRIOR_TURNS {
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

    Some(CompletedTurn {
        id,
        at_ms,
        user_prompt,
        assistant_response,
        earlier_requests: Vec::new(),
        recent_turns: prior_rev,
        has_active_background: false,
        has_pending_question: false,
    })
}

fn sibling_revision(path: &Path) -> Option<Option<TranscriptRevision>> {
    match TranscriptRevision::read(path) {
        Ok(revision) => Some(Some(revision)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

pub(super) fn read(path: &Path) -> Option<CompletedTurn> {
    // The two files can flush in either order. A partial record or
    // replacement of either snapshot must wait for a fresh read.
    let primary = TranscriptRevision::read(path).ok()?;
    let sibling = path.with_file_name("transcript_full.jsonl");
    let before = sibling_revision(&sibling)?;
    let window = read_turn_tail(ProviderKind::Antigravity, path).ok()?;
    let tail = window.for_automation()?.strip_suffix('\n')?;
    // A long tool result can push the full request past the usual
    // window even when the compact transcript fits.
    let bytes = if tail.contains("\"truncated_fields\"") {
        EXPANDED_TAIL_BYTES
    } else {
        super::DEFAULT_TAIL_BYTES
    };
    let full = before
        .as_ref()
        .map(|_| read_tail(&sibling, bytes))
        .transpose()
        .ok()?;
    if full.as_ref().is_some_and(|text| !text.ends_with('\n')) {
        return None;
    }
    let turn = antigravity_completed_turn(tail, full.as_deref())?;
    (primary.unchanged() && sibling_revision(&sibling)? == before).then_some(turn)
}
