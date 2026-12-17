// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A finished step prevents replay. Reviewing it also requires complete text.

use std::path::Path;

use serde_json::Value;
use vapor_proto::{ProviderKind, PublicTurn};

use super::{CompletedTurn, EXPANDED_TAIL_BYTES, MAX_PRIOR_TURNS, read_turn_tail, turn_id};
use crate::interrupted::{antigravity_turn_failure, read_tail, record_latest_ms, record_ms};

fn agy_is_checkpoint(step: &Value) -> bool {
    step["type"] == "CHECKPOINT" && step["source"] == "SYSTEM" && step["status"] == "DONE"
}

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

// A full reply can be flushed after the visible transcript. Match
// both the step and its origin. Replayed rows must agree on the text.
fn agy_complete_text<'a>(step: &Value, full: impl FnOnce() -> Option<&'a str>) -> Option<String> {
    if !agy_content_truncated(step) {
        return agy_step_text(step).map(str::to_owned);
    }
    let index = step["step_index"].as_u64()?;
    let created = step["created_at"].as_str().filter(|s| !s.is_empty())?;
    let preview = agy_step_text(step).unwrap_or_default();
    let prefix = preview
        .strip_suffix("...[truncated]")
        .or_else(|| preview.strip_suffix('…'))
        .or_else(|| preview.strip_suffix("..."))
        .unwrap_or(preview);
    let mut found = None;
    for line in full()?.lines().rev().filter(|line| !line.trim().is_empty()) {
        let row: Value = serde_json::from_str(line).ok()?;
        if row["step_index"].as_u64() != Some(index) {
            continue;
        }
        if row["type"] != step["type"]
            || row["source"] != step["source"]
            || row["created_at"] != created
            || row["status"] != step["status"]
            || !row["error"].is_null()
            || agy_has_tool_calls(&row)
            || agy_content_truncated(&row)
        {
            return None;
        }
        let text = agy_step_text(&row)?;
        if !text.starts_with(prefix) || found.as_deref().is_some_and(|prior| prior != text) {
            return None;
        }
        found = Some(text.to_owned());
    }
    found
}

fn agy_final_step<'a>(lines: impl Iterator<Item = &'a str>) -> Option<(&'a str, Value)> {
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let step: Value = serde_json::from_str(line).ok()?;
        if agy_is_checkpoint(&step) {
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
    let (_, step) = agy_final_step(window.records().lines().rev())?;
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
    agy_turn(steps_text, || full_steps_text)
}

fn agy_turn<'a>(steps_text: &str, full: impl Fn() -> Option<&'a str>) -> Option<CompletedTurn> {
    if antigravity_turn_failure(steps_text).is_some() {
        return None;
    }
    let mut lines = steps_text
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty());
    let (final_line, final_step) = agy_final_step(&mut lines)?;
    let step_index = final_step["step_index"].as_u64();
    let assistant_response = agy_complete_text(&final_step, &full)?;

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
                user_prompt = Some(agy_complete_text(&step, &full)?);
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
    prior_rev.reverse();

    Some(CompletedTurn {
        id,
        at_ms,
        user_prompt,
        assistant_response,
        recent_turns: prior_rev,
        has_active_background: false,
        has_pending_question: false,
    })
}

pub(super) fn read(path: &Path, tail: &str) -> Option<CompletedTurn> {
    // A long tool result can push the full request beyond the
    // ordinary window even when the compact transcript fits.
    // Only open the sibling for a required field, once per read.
    let full = std::cell::OnceCell::new();
    agy_turn(tail, || {
        full.get_or_init(|| {
            let sibling = path.with_file_name("transcript_full.jsonl");
            read_tail(&sibling, EXPANDED_TAIL_BYTES)
                .ok()
                .filter(|text| text.ends_with('\n'))
        })
        .as_deref()
    })
}
