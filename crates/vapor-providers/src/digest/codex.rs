// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A single subscription turn. Only the host-selected low Terra release is
//! eligible. There is no fallback to Codex's default model or an API key.
use super::{
    AccountReadiness, AccountRecord, Attempt, Input, ModelFamily, ProviderKind, Skip, Usage,
    parse_answer, prompt,
};
use crate::{
    adapter_for,
    codex_rpc::{PAID_CREDITS, isolated::Session},
    mission_routing::ModelRoute,
};
use serde_json::Value;
use std::path::Path;

#[cfg(test)]
mod tests;

const INVALID: &str = "Invalid Codex digest receipt";
const SCHEMA: &str = r#"{
  "type":"object","additionalProperties":false,
  "required":["turn_summary","chapter_title","chapter_summary","finalized_chapter","starts_chapter","outcome","asks"],
  "properties":{
    "turn_summary":{"type":"string","maxLength":512},
    "chapter_title":{"type":"string","maxLength":128},
    "chapter_summary":{"type":"string","maxLength":2048},
    "finalized_chapter":{"anyOf":[
      {"type":"null"},
      {"type":"object","additionalProperties":false,"required":["title","summary"],
       "properties":{"title":{"type":"string","maxLength":128},"summary":{"type":"string","maxLength":2048}}}
    ]},
    "starts_chapter":{"type":"boolean"},
    "outcome":{"type":"string","enum":["done","partial","asked","stuck","failed","answered"]},
    "asks":{"type":"array","maxItems":4,"items":{"type":"string","maxLength":512}}
  }
}"#;

fn session(account: &AccountRecord, route: &ModelRoute, reserved: u64) -> Option<Session> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    (route.provider == ProviderKind::Codex
        && route.family == ModelFamily::Terra
        && matches!(
            ModelFamily::release(&route.model),
            Some((ModelFamily::Terra, _))
        )
        && route.effort == "low"
        && route.summary_efforts().any(|e| e == "low")
        && route.matches_account(account)
        && account.readiness == AccountReadiness::Ready
        && !vapor_core::ranking::account_limit(account, now)
        && account
            .config_dir
            .as_deref()
            .is_some_and(|s| Path::new(s).is_absolute())
        && account.active_sessions == 0
        && reserved > 0)
        .then_some(())?;
    let mut spec = adapter_for(ProviderKind::Codex)
        .build_spawn_spec(account, ".", None, &[])
        .ok()?;
    route.bind_spawn(&mut spec).ok()?;
    Session::begin(
        &spec.program,
        Path::new(account.config_dir.as_deref()?),
        &route.model,
    )
    .ok()
}

pub(super) fn eligible(
    account: &AccountRecord,
    route: &ModelRoute,
    reserved: u64,
) -> Result<(), Skip> {
    let mut worker = session(account, route, reserved).ok_or(Skip::Other)?;
    worker.verify(account, None).map_err(|why| {
        if why == PAID_CREDITS {
            Skip::Credits
        } else {
            Skip::Other
        }
    })
}

// Codex counts cache reads and writes in input, and reasoning in output.
// Trail needs disjoint buckets. Do not estimate a missing token count.
fn usage(frame: &Value) -> Option<Usage> {
    let count = |key: &str| frame[key].as_u64().filter(|&n| n <= 100_000_000);
    let input = count("inputTokens")?;
    let output = count("outputTokens")?;
    let read = count("cachedInputTokens")?;
    let writes = count("cacheWriteInputTokens")?;
    if input == 0
        || output == 0
        || count("reasoningOutputTokens")? > output
        || count("totalTokens")? != input + output
    {
        return None;
    }
    Some(Usage {
        input_tokens: input.checked_sub(read)?.checked_sub(writes)?,
        output_tokens: output,
        cache_read_input_tokens: read,
        cache_creation_input_tokens: writes,
        cache_creation: None,
    })
}

pub(super) fn run(
    account: &AccountRecord,
    route: &ModelRoute,
    reserved: u64,
    payer: &str,
    input: &Input<'_>,
    authorize: impl crate::digest::Authorization,
) -> Result<Attempt, &'static str> {
    let payload = prompt(input)?;
    let worker = session(account, route, reserved).ok_or("No qualified digest harness")?;
    let schema = serde_json::from_str(SCHEMA).map_err(|_| INVALID)?;
    let (answer, counts) = worker
        .turn(account, payer, &payload, schema, authorize)
        .map_err(|_| INVALID)?;
    let (digest, turn_only) = parse_answer(&answer, input);
    Ok(Attempt {
        usage: Some(usage(&counts).ok_or(INVALID)?),
        digest,
        turn_only,
    })
}
