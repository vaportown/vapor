// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Accept the documented single-turn stream. Typed decoding rejects duplicate
//! fields, unknown steps, warnings, tool calls and ambiguous model overrides.
use super::{Attempt, Input};
use crate::digest::{Usage, parse_answer};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    Init {
        conversation_id: String,
        init: Settings,
    },
    StepUpdate {
        step_update: Step,
    },
    Result {
        result: ResultFrame,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    cwd: String,
    model: String,
    agent: String,
    permission_mode: String,
    tools: Vec<String>,
}

pub(super) fn initialize(bytes: &[u8], work: &Path, name: &str, model: &str) -> Option<String> {
    let Frame::Init {
        conversation_id,
        init,
    } = serde_json::from_slice(bytes).ok()?
    else {
        return None;
    };
    (!conversation_id.is_empty()
        && conversation_id.len() <= 128
        && conversation_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && init.model == model
        && init.agent == name
        && init.cwd == work.to_str()?
        && init.tools.is_empty()
        && matches!(init.permission_mode.as_str(), "strict" | "request-review"))
    .then_some(conversation_id)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    conversation_id: String,
    step_type: String,
    step_index: u32,
    state: String,
    text_delta: Option<String>,
    duration_seconds: Option<f64>,
    usage: Option<Tokens>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultFrame {
    conversation_id: String,
    status: String,
    num_turns: u32,
    response: String,
    duration_seconds: f64,
    usage: Tokens,
}

#[derive(Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Tokens {
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
    thinking_tokens: u64,
    cache_read_tokens: u64,
}

impl Tokens {
    fn checked(&self) -> bool {
        self.input_tokens.checked_add(self.output_tokens) == Some(self.total_tokens)
            && self.thinking_tokens <= self.output_tokens
            && self.cache_read_tokens <= self.input_tokens
    }
    fn add(&mut self, other: &Self) -> Option<()> {
        if !other.checked() {
            return None;
        }
        self.input_tokens = self.input_tokens.checked_add(other.input_tokens)?;
        self.output_tokens = self.output_tokens.checked_add(other.output_tokens)?;
        self.total_tokens = self.total_tokens.checked_add(other.total_tokens)?;
        self.thinking_tokens = self.thinking_tokens.checked_add(other.thinking_tokens)?;
        self.cache_read_tokens = self
            .cache_read_tokens
            .checked_add(other.cache_read_tokens)?;
        Some(())
    }
}

// spec[impl helper.metered] spec[impl helper.tiers]
pub(super) fn parse(bytes: &[u8], id: &str, input: &Input<'_>) -> Option<Attempt> {
    let mut lines = std::str::from_utf8(bytes).ok()?.lines();
    let final_line = lines.next_back()?;
    let Frame::Result { result } = serde_json::from_str(final_line).ok()? else {
        return None;
    };
    if result.conversation_id != id
        || result.status != "SUCCESS"
        || result.num_turns != 1
        || result.duration_seconds < 0.0
        || !result.usage.checked()
        || result.usage.input_tokens == 0
        || result.usage.output_tokens == 0
    {
        return None;
    }
    let mut sum = Tokens::default();
    let mut response = String::new();
    let mut previous = None;
    let mut open = None;
    let mut stage = 0;
    for line in lines {
        let Frame::StepUpdate { step_update: step } = serde_json::from_str(line).ok()? else {
            return None;
        };
        if step.conversation_id != id
            || step.duration_seconds.is_some_and(|n| n < 0.0)
            || previous.is_some_and(|n| step.step_index <= n)
            || open.is_some_and(|n| n != step.step_index)
        {
            return None;
        }
        match (stage, step.step_type.as_str()) {
            (0, "user_input") if step.usage.is_none() => (),
            (1, "agent_response") => response.push_str(step.text_delta.as_deref().unwrap_or("")),
            (2, "checkpoint") if step.text_delta.is_none() => (),
            _ => return None,
        }
        match step.state.as_str() {
            "ACTIVE" if step.usage.is_none() => open = Some(step.step_index),
            "DONE" => {
                if let Some(usage) = step.usage {
                    sum.add(&usage)?;
                }
                open = None;
                previous = Some(step.step_index);
                stage += 1;
            }
            _ => return None,
        }
    }
    if stage < 2 || open.is_some() || result.usage != sum || response != result.response {
        return None;
    }
    // The result includes cache reads in input and reasoning in output.
    // Preserve usage even if the single answer fails the digest schema.
    let (digest, turn_only) = parse_answer(&result.response, input);
    Some(Attempt {
        usage: Some(Usage {
            input_tokens: sum.input_tokens.checked_sub(sum.cache_read_tokens)?,
            output_tokens: sum.output_tokens,
            cache_read_input_tokens: sum.cache_read_tokens,
            cache_creation_input_tokens: 0,
            cache_creation: None,
        }),
        api_ms: None,
        digest,
        turn_only,
    })
}
