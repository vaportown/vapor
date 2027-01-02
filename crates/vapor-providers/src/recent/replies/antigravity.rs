// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Taking a conversation back replaces its steps from
//! that point on. Compact and full transcripts can catch up separately.

use super::{EXCHANGE, History, Suffix, clean, copied, public_message, turns, window};
use crate::completed_turn::{
    agy_content_truncated, agy_finished, agy_has_tool_calls, agy_shortened, agy_step_text,
    agy_written,
};
use crate::interrupted::{record_latest_ms, record_ms};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use vapor_proto::ProviderKind;

struct Step<'a> {
    position: u64,
    index: Option<u64>,
    line: &'a [u8],
    request: bool,
    boundary_only: bool,
}

#[derive(PartialEq, Eq)]
enum Occurrence {
    First,
    Later,
    Ambiguous,
}

fn fingerprint(row: &Value) -> Option<[u8; 32]> {
    let visible = clean(agy_step_text(row)?, EXCHANGE);
    Some(Sha256::digest(visible.trim()).into())
}

/// Numbered files identify the same step even when its text changes.
/// Old logs have only the role and words to tie a privacy marker to.
#[derive(Default)]
struct Private {
    numbered: HashSet<u64>,
    legacy: HashSet<(bool, [u8; 32])>,
}

impl Private {
    fn includes(&self, step: &Step<'_>, row: &Value) -> bool {
        match step.index {
            Some(i) => self.numbered.contains(&i),
            None => {
                !self.legacy.is_empty()
                    && fingerprint(row)
                        .is_some_and(|words| self.legacy.contains(&(step.request, words)))
            }
        }
    }
}

type StepKey = (Option<u64>, bool, [u8; 32]);

/// A repeated step can be fresh work after a rewind. To distinguish it
/// from an older copy we need the end of every prior timestamp interval,
/// including any copy discarded before its request reached the window.
#[derive(Default)]
struct Copies {
    latest: HashMap<StepKey, Option<u64>>,
    legacy_request: Option<[u8; 32]>,
}

impl Copies {
    fn observe(
        &mut self,
        row: &Value,
        index: Option<u64>,
        question_end: Option<u64>,
    ) -> Occurrence {
        let request = row["type"] == "USER_INPUT";
        if !request && !agy_finished(row) {
            return Occurrence::First;
        }
        let open = self.legacy_request.take();
        let Some(words) = fingerprint(row) else {
            return Occurrence::First;
        };
        let key = (index, request, words);
        let timestamp = &row["created_at"];
        let end = record_latest_ms(timestamp);
        let occurrence = match self.latest.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(end);
                Occurrence::First
            }
            Entry::Occupied(mut entry) => {
                let prior = *entry.get();
                // One missing time prevents proving a later occurrence.
                entry.insert(prior.zip(end).map(|(a, b)| a.max(b)));
                match (prior, question_end, record_ms(timestamp)) {
                    (Some(old), Some(asked), Some(at)) if at > old && at > asked => {
                        Occurrence::Later
                    }
                    _ => Occurrence::Ambiguous,
                }
            }
        };
        // An untimed legacy header can continue across tool calls. Only
        // an accepted header can start one. A finished answer closes it.
        if request
            && index.is_none()
            && row.get("created_at").is_none()
            && (occurrence == Occurrence::First || open == Some(words))
        {
            self.legacy_request = Some(words);
            return Occurrence::First;
        }
        occurrence
    }
}

/// Retain slices of the bounded input. Do not keep an entire parsed
/// conversation, which can include large tool results.
fn retained<'a>(
    input: &'a Suffix,
    private: &mut Private,
    partial: &mut bool,
) -> Option<Vec<Step<'a>>> {
    let (mut offset, lines) = window(&input.data, input.start)?;
    *partial |= offset != 0;
    let mut steps = Vec::<Step>::new();
    let mut copies = Copies::default();
    let mut latest = None;
    let mut question_end = None;
    let mut asked_step = None;
    let mut numbered = None;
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
        // A malformed number cannot opt a record into legacy file order.
        let index = match row.get("step_index") {
            Some(value) => Some(value.as_u64()?),
            None => None,
        };
        let request = row["type"] == "USER_INPUT";
        let response = row["type"] == "PLANNER_RESPONSE";
        if request || response {
            // Switching formats would make a replay look like a fresh
            // step and strand a privacy marker in the other format.
            if *numbered.get_or_insert(index.is_some()) != index.is_some() {
                *partial = true;
                return Some(Vec::new());
            }
        } else if index.is_none() {
            continue;
        }
        let at = record_ms(&row["created_at"]);
        let mut boundary_only = false;
        if !public_message(&row) {
            if let Some(i) = index {
                private.numbered.insert(i);
            } else if let Some(words) = fingerprint(&row) {
                private.legacy.insert((request, words));
            }
        }
        let occurrence = copies.observe(&row, index, question_end);
        // A timestamp cannot assign an older step to a later request. Drop
        // it before rewinding so a valid answer already here survives.
        // Accept unnumbered exchanges only when both sides omit the index.
        if response
            && match (asked_step, index) {
                (Some(Some(start)), Some(end)) => end <= start,
                (Some(None), None) => false,
                _ => true,
            }
        {
            *partial = true;
            continue;
        }
        let late = at.zip(latest).is_some_and(|(time, prior)| time < prior);
        if late || occurrence == Occurrence::Ambiguous {
            *partial = true;
            if !request {
                continue;
            }
            // A stale request ends the preceding exchange but cannot
            // take back its answer or claim a response that follows.
            boundary_only = true;
        }
        latest = latest.max(at);
        if let Some(i) = index {
            boundary_only |=
                request && occurrence != Occurrence::First && private.numbered.contains(&i);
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
            question_end = record_latest_ms(&row["created_at"]);
            asked_step = Some(index);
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
    let mut private = Private::default();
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
        if boundary_only || private.includes(&step, &row) || !public_message(&row) {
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
