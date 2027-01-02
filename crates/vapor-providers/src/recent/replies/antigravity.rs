// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Taking a conversation back replaces its steps from
//! that point on. Compact and full transcripts can catch up separately.

use super::{History, Suffix, copied, public_message, turns, window};
use crate::completed_turn::{
    agy_content_truncated, agy_finished, agy_has_tool_calls, agy_shortened, agy_written,
};
use crate::interrupted::record_ms;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use vapor_proto::ProviderKind;

struct Step<'a> {
    position: u64,
    index: Option<u64>,
    line: &'a [u8],
    request: bool,
    boundary_only: bool,
}

/// Retain slices of the bounded input. Do not keep an entire parsed
/// conversation, which can include large tool results.
fn retained<'a>(
    input: &'a Suffix,
    private: &mut HashSet<u64>,
    partial: &mut bool,
) -> Option<Vec<Step<'a>>> {
    let (mut offset, lines) = window(&input.data, input.start)?;
    *partial |= offset != 0;
    let mut steps = Vec::<Step>::new();
    let mut seen = HashSet::new();
    let mut latest = None;
    let mut asked_at = None;
    let mut asked_step = None;
    for line in lines {
        let position = offset;
        offset += line.len() as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if !line.ends_with(b"\n") {
            *partial = true;
            break;
        }
        let row: Value = serde_json::from_slice(line).ok()?;
        if copied(&row) {
            return None;
        }
        let index = row["step_index"].as_u64();
        let request = row["type"] == "USER_INPUT";
        let response = row["type"] == "PLANNER_RESPONSE";
        let at = record_ms(&row["created_at"]);
        let mut boundary_only = false;
        let replay = if let Some(i) = index {
            if !public_message(&row) {
                private.insert(i);
            }
            // Fingerprint even a discarded answer. It can return without
            // its original clock after a rewind.
            (request || response && agy_finished(&row))
                && agy_written(&row).is_some_and(|s| !seen.insert((i, request, Sha256::digest(s))))
        } else {
            false
        };
        // A timestamp cannot assign an older step to a later request. Drop
        // it before rewinding so a valid answer already here survives.
        // Accept unnumbered exchanges only when both sides omit the index.
        if response
            && match (asked_step, index) {
                (Some(start), Some(end)) => end <= start,
                (None, None) => false,
                _ => true,
            }
        {
            *partial = true;
            continue;
        }
        if let Some(i) = index {
            let late = at.zip(latest).is_some_and(|(time, prior)| time < prior);
            let newer = at.zip(asked_at).is_some_and(|(time, start)| time > start);
            if late || replay && !newer {
                *partial = true;
                if !request {
                    continue;
                }
                // A stale request ends the preceding exchange but cannot
                // take back its answer or claim a response that follows.
                boundary_only = true;
            }
            latest = latest.max(at);
            boundary_only |= request && replay && private.contains(&i);
            if !boundary_only && (request || at.is_some()) {
                while let Some(last) = steps.last_mut().filter(|s| s.index >= Some(i)) {
                    // Only another request can replace a request. Letting a
                    // response remove it can attach private text to the
                    // earlier conversation, even across a known boundary.
                    if !request && last.request {
                        last.boundary_only = true;
                        *partial = true;
                        break;
                    }
                    steps.pop();
                }
            }
        }
        if request {
            asked_at = at;
            asked_step = index;
        }
        if request || response {
            steps.push(Step {
                position,
                index,
                line,
                request,
                boundary_only,
            });
        }
    }
    Some(steps)
}

fn matches(short: &Value, full: &Value) -> bool {
    ["type", "source", "status", "created_at"]
        .iter()
        .all(|&key| short[key] == full[key])
        && agy_has_tool_calls(short) == agy_has_tool_calls(full)
        && (agy_written(short) == agy_written(full)
            || agy_content_truncated(short)
                && agy_written(short)
                    .zip(agy_written(full))
                    .is_some_and(|(s, f)| agy_shortened(s, f)))
}

pub(super) fn read(mut history: History, compact: &Suffix, full: &Suffix) -> Option<History> {
    let mut private = HashSet::new();
    let summary = retained(compact, &mut private, &mut history.partial)?;
    let mut detailed = if full.start == compact.start && full.data == compact.data {
        None
    } else {
        Some(
            retained(full, &mut private, &mut history.partial)?
                .into_iter()
                .peekable(),
        )
    };
    let mut turn = turns::Turn::default();
    let mut log = turns::Log::new(&mut history);
    for step in summary {
        let short: Value = serde_json::from_slice(step.line).ok()?;
        let mut boundary_only = step.boundary_only;
        let (row, position) = if let Some(rows) = detailed.as_mut() {
            // An unmatched input in either file breaks the association. Never
            // attach its response to a neighbouring request.
            while rows.next_if(|s| s.index < step.index).is_some() {
                turn = turns::Turn::default();
                log.history.partial = true;
            }
            let Some(other) = rows.next_if(|s| s.index == step.index) else {
                turn = turns::Turn::default();
                log.history.partial = true;
                continue;
            };
            let row = serde_json::from_slice(other.line).ok()?;
            if step.index.is_none() || !matches(&short, &row) {
                turn = turns::Turn::default();
                log.history.partial = true;
                continue;
            }
            boundary_only |= other.boundary_only;
            (row, other.position)
        } else {
            (short, step.position)
        };
        if boundary_only
            || step.index.is_some_and(|i| private.contains(&i))
            || !public_message(&row)
        {
            // A private request starts a new turn. Its predecessor may
            // have a complete public answer waiting for this boundary.
            if row["type"] == "USER_INPUT" {
                turn.end(&mut log);
            }
            turn = turns::Turn::default();
            continue;
        }
        turn.record(&mut log, ProviderKind::Antigravity, &row, position);
    }
    if detailed.is_some_and(|mut rest| rest.peek().is_some()) {
        log.history.partial = true;
    } else {
        turn.end(&mut log);
    }
    Some(history)
}
