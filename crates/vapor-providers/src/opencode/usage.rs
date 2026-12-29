// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Public fields from the selected connection. Never persist the full reply,
//! which may contain identifiers, prompts, or provider-specific metadata.

use super::allowance::Usd;
use super::routing::Offer;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Balance {
    pub purchased: Usd,
    pub grants: Option<Usd>,
}

impl Balance {
    pub fn parse(response: &Value) -> Option<Self> {
        let data = &response["data"];
        let balance = |total: &str, used: &str| {
            Some(Usd::credit(&data[total])?.less(Usd::charge(&data[used])?))
        };
        Some(Self {
            purchased: balance("total_credits", "total_usage")?,
            // A grant can be restricted to certain models. Display it on its
            // own and do not add it to spendable cash.
            grants: balance("grant_credits", "grant_usage"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// OpenRouter credit spend plus charges on provider keys in this connection.
    pub weekly: Usd,
    pub external_weekly: Usd,
    pub remaining: Option<Usd>,
}

impl Usage {
    pub fn parse(response: &Value) -> Option<Self> {
        let data = &response["data"];
        if data["is_management_key"] != false
            || !matches!(
                data.get("is_provisioning_key"),
                None | Some(Value::Bool(false))
            )
        {
            return None;
        }
        let mut remaining = match data.get("limit_remaining")? {
            Value::Null if data["limit"].is_null() => None,
            other => Some(Usd::credit(other)?),
        };
        let mut constrain = |layer: &Value| -> Option<()> {
            let cap = Usd::credit(&layer["remaining_usd"])?;
            remaining = Some(remaining.unwrap_or(cap).min(cap));
            Some(())
        };
        if !data["effective_budget"].is_null() {
            constrain(&data["effective_budget"])?;
        }
        if let Some(budgets) = data.get("budgets") {
            for budget in budgets.as_array()? {
                constrain(budget)?;
            }
        }
        // OpenRouter can exclude external spend from its own cap. The
        // person's allowance in Vapor always includes both billing sources.
        let external_weekly = Usd::charge(&data["byok_usage_weekly"])?;
        Some(Self {
            weekly: Usd::charge(&data["usage_weekly"])?.plus(external_weekly)?,
            external_weekly,
            remaining,
        })
    }
}

pub fn valid_generation(id: &str) -> bool {
    id.starts_with("gen-")
        && (5..=256).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

// An initial zero on a generation that is still running is not a receipt.
fn finished(reason: &Value) -> bool {
    matches!(
        reason.as_str(),
        Some("stop" | "length" | "tool_calls" | "content_filter" | "error")
    )
}

// The prompt and completion detail lines are audit data, including on
// ordinary OpenRouter requests. Only BYOK adds a separate provider bill.
// An unknown billing source or missing BYOK total keeps the hold in place.
fn combined_charge(credits: &Value, byok: &Value, external: &Value) -> Option<Usd> {
    let credits = Usd::charge(credits)?;
    if byok.as_bool()? {
        credits.plus(Usd::charge(external)?)
    } else {
        Some(credits)
    }
}

fn terminal_reason(reason: &Value) -> bool {
    let Some(s) = reason.as_str().map(str::trim) else {
        return false;
    };
    !s.is_empty()
        && !matches!(
            s.to_ascii_lowercase().as_str(),
            "pending"
                | "running"
                | "in_progress"
                | "in-progress"
                | "queued"
                | "none"
                | "null"
                | "incomplete"
                | "streaming"
                | "processing"
                | "unknown"
        )
}

fn generation_ended(data: &Value, charge: Usd) -> bool {
    let reasons = [&data["finish_reason"], &data["native_finish_reason"]];
    if reasons
        .iter()
        .any(|reason| !reason.is_null() && !terminal_reason(reason))
    {
        return false;
    }
    if data["cancelled"] == true || reasons.iter().any(|reason| !reason.is_null()) {
        return true;
    }
    // If OpenRouter omitted both finish_reason fields on a dropped or failed
    // generation, require a finite positive generation_time together with a
    // non-zero settled charge so an initial $0 stub cannot clear the hold.
    charge > Usd::ZERO
        && data["generation_time"]
            .as_f64()
            .is_some_and(|t| t.is_finite() && t > 0.0)
}

pub fn recovery_charge(response: &Value, id: &str, model: &str, canonical: &str) -> Option<Usd> {
    Some(recovered(response, id, model, canonical)?.charge)
}

#[derive(Debug, Clone, Copy)]
pub struct Recovered {
    pub charge: Usd,
    end: End,
}

#[derive(Debug, Clone, Copy)]
enum End {
    Interrupted,
    Completed(&'static str),
    Unconfirmed,
}

impl Recovered {
    /// Only matching outcomes permit a retry or release a buffered tool.
    /// The ledger can count a receipt even when neither action is safe.
    pub fn confirms(self, stream: &Stream) -> bool {
        match self.end {
            End::Interrupted => stream.finish_reason.is_none(),
            End::Completed(reason) => {
                stream.has_finished() && stream.finish_reason.as_deref() == Some(reason)
            }
            End::Unconfirmed => false,
        }
    }
}

pub fn recovered(response: &Value, id: &str, model: &str, canonical: &str) -> Option<Recovered> {
    let data = &response["data"];
    if !valid_generation(id)
        || data["id"] != id
        || (data["model"] != model && data["model"] != canonical)
    {
        return None;
    }
    let charge = combined_charge(
        &data["total_cost"],
        &data["is_byok"],
        &data["upstream_inference_cost"],
    )?;
    if !generation_ended(data, charge) {
        return None;
    }
    // The cost alone does not authorize a second generation. A refusal,
    // successful completion, or unknown finish can settle without a retry.
    let mut interrupted = data["cancelled"] == true;
    for reason in [&data["finish_reason"], &data["native_finish_reason"]] {
        if reason.is_null() {
            continue;
        }
        match reason.as_str() {
            Some(
                "error" | "timeout" | "network_error" | "cancelled" | "canceled" | "server_error",
            ) => interrupted = true,
            _ => {
                interrupted = false;
                break;
            }
        }
    }
    let end = if interrupted {
        End::Interrupted
    } else if data["cancelled"] != true
        && let Some(reason) = ["stop", "length", "tool_calls"].into_iter().find(|reason| {
            data["finish_reason"] == *reason
                && (data["native_finish_reason"].is_null()
                    || data["native_finish_reason"] == *reason)
        })
    {
        End::Completed(reason)
    } else {
        End::Unconfirmed
    };
    Some(Recovered { charge, end })
}

pub const INVALID: &str =
    "OpenRouter returned an incomplete or unexpected stream. Check vapor opencode usage.";
pub const LOCAL: &str = "Ollama did not complete the local request. Check the installed model.";
const LINE_LIMIT: usize = 1024 * 1024;

fn empty_delta(delta: &Value) -> bool {
    match delta {
        Value::Null => true,
        Value::Object(map) => map.iter().all(|(key, value)| match key.as_str() {
            "role" => value.is_null() || matches!(value.as_str(), Some("" | "assistant")),
            "function_call" => value.is_null(),
            _ => {
                value.is_null()
                    || value.as_str() == Some("")
                    || value.as_array().is_some_and(Vec::is_empty)
            }
        }),
        _ => false,
    }
}

fn trailing_accounting_choice(choice: &Value, prior: &str) -> bool {
    let Some(map) = choice.as_object() else {
        return false;
    };
    map.iter().all(|(key, value)| match key.as_str() {
        "index" => value.is_null() || value.as_u64() == Some(0),
        "delta" => empty_delta(value),
        "finish_reason" => value.is_null() || value.as_str() == Some(prior),
        "native_finish_reason" => value.is_null() || value.is_string(),
        _ => value.is_null(),
    })
}

/// OpenRouter sends one JSON value per data line. No partial event reaches
/// the terminal. The broker records the generation before forwarding a delta
/// and waits for a final receipt before releasing its hold.
#[derive(Default)]
pub struct Stream {
    line: Vec<u8>,
    pub generation: Option<String>,
    cost: Option<Usd>,
    finish_reason: Option<String>,
    done: bool,
    temporary_error: bool,
}

impl Stream {
    /// The stream ended with a provider error on this generation.
    /// A paid retry also needs a separate receipt.
    pub fn temporary_error(&self) -> bool {
        self.temporary_error
    }

    pub fn push(&mut self, bytes: &[u8], offer: &Offer) -> Result<Vec<Value>, &'static str> {
        self.decode(bytes, Some(offer), &offer.id)
    }

    pub fn local(&mut self, bytes: &[u8], model: &str) -> Result<Vec<Value>, &'static str> {
        self.decode(bytes, None, model).map_err(|_| LOCAL)
    }

    fn decode(
        &mut self,
        bytes: &[u8],
        offer: Option<&Offer>,
        model: &str,
    ) -> Result<Vec<Value>, &'static str> {
        let mut events = Vec::new();
        if self.temporary_error {
            return Ok(events);
        }
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if self.line.len().saturating_add(part.len()) > LINE_LIMIT {
                return Err(INVALID);
            }
            self.line.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let line = self.line.strip_suffix(b"\n").ok_or(INVALID)?;
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if !line.is_empty()
                && !line.starts_with(b":")
                && !line.starts_with(b"event:")
                && !line.starts_with(b"id:")
                && !line.starts_with(b"retry:")
            {
                let body = line.strip_prefix(b"data:").ok_or(INVALID)?.trim_ascii();
                if self.done {
                    return Err(INVALID);
                }
                if body == b"[DONE]" {
                    // OpenRouter also needs a receipt. For Ollama, this is
                    // the last chance to reject a prematurely closed answer.
                    if offer.is_none() && self.finish_reason.is_none() {
                        return Err(LOCAL);
                    }
                    self.done = true;
                } else {
                    let event: Value = serde_json::from_slice(body).map_err(|_| INVALID)?;
                    // A conflicting body invalidates even an ID saved from the header.
                    if self
                        .generation
                        .as_deref()
                        .is_some_and(|previous| event["id"] != previous)
                        || !event["model"].as_str().is_some_and(|reported| {
                            offer.map_or(reported == model, |o| o.recognizes(reported))
                        })
                    {
                        self.generation = None;
                        return Err(INVALID);
                    }
                    let id = event["id"]
                        .as_str()
                        .filter(|id| {
                            if offer.is_some() {
                                valid_generation(id)
                            } else {
                                !id.is_empty()
                                    && id.len() <= 256
                                    && id.bytes().all(|b| b.is_ascii_graphic())
                            }
                        })
                        .ok_or(INVALID)?;
                    let choices = event["choices"].as_array().ok_or(INVALID)?;
                    self.generation.get_or_insert_with(|| id.to_owned());
                    if choices.len() > 1 {
                        return Err(INVALID);
                    }
                    if !event["error"].is_null() {
                        self.temporary_error = offer.is_some()
                            && self.finish_reason.is_none()
                            && choices
                                .first()
                                .is_some_and(|c| c["finish_reason"] == "error")
                            && matches!(
                                event["error"]["code"].as_u64(),
                                Some(408 | 429 | 500 | 502 | 503 | 504)
                            );
                        if self.temporary_error {
                            // Earlier deltas in the same read must pass tool review.
                            self.line.clear();
                            return Ok(events);
                        }
                        return Err(INVALID);
                    }
                    if let Some(choice) = choices.first() {
                        if let Some(prior) = self.finish_reason.as_deref() {
                            // OpenRouter's final usage chunk repeats a content-free choice
                            // instead of sending an empty choices array.
                            if offer.is_none()
                                || !event["usage"].is_object()
                                || !trailing_accounting_choice(choice, prior)
                            {
                                return Err(INVALID);
                            }
                        } else {
                            let reason = &choice["finish_reason"];
                            if offer.is_none()
                                && !reason.is_null()
                                && !matches!(
                                    reason.as_str(),
                                    Some("stop" | "tool_calls" | "length")
                                )
                            {
                                return Err(LOCAL);
                            }
                            if finished(reason) {
                                self.finish_reason = reason.as_str().map(str::to_owned);
                            }
                        }
                    }
                    if offer.is_some()
                        && self.finish_reason.is_some()
                        && let Some(value) = event["usage"].get("cost")
                    {
                        let usage = &event["usage"];
                        let cost = combined_charge(
                            value,
                            &usage["is_byok"],
                            &usage["cost_details"]["upstream_inference_cost"],
                        )
                        .ok_or(INVALID)?;
                        if self.cost.is_some_and(|previous| previous != cost) {
                            return Err(INVALID);
                        }
                        self.cost = Some(cost);
                    }
                    events.push(event);
                }
            }
            self.line.clear();
        }
        Ok(events)
    }

    pub fn receipt(&self) -> Option<Usd> {
        if self.done {
            self.finished_receipt()
        } else {
            None
        }
    }

    pub fn finished_receipt(&self) -> Option<Usd> {
        if self.has_finished() && self.generation.is_some() {
            self.cost
        } else {
            None
        }
    }

    pub fn has_finished(&self) -> bool {
        self.finish_reason.is_some() && self.line.is_empty()
    }

    pub fn ended(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::routing::{Catalog, fixture};
    use proptest::prelude::*;
    use serde_json::json;

    fn offer() -> Offer {
        let data = json!({"data":[fixture("a/model","0.0000001")]});
        Catalog::parse(&data)
            .unwrap()
            .get("a/model")
            .unwrap()
            .clone()
    }

    #[test]
    fn account_credit_is_separate_from_connection_limits() {
        let mut key = json!({"data":{"usage_weekly":0.125,"byok_usage_weekly":0,"limit_remaining":20,"is_management_key":false,
           "budgets":[{"remaining_usd":15}],"effective_budget":{"remaining_usd":12}}});
        let stats = Usage::parse(&key).unwrap();
        assert_eq!(stats.remaining, Usd::budget("12"));
        assert_eq!(stats.weekly.precise(), "$0.125000000");
        key["data"]["budgets"][0]["remaining_usd"] = json!(-0.2);
        assert_eq!(Usage::parse(&key).unwrap().remaining, Some(Usd::ZERO));
        key["data"]["is_management_key"] = json!(true);
        assert_eq!(Usage::parse(&key), None);
        assert_eq!(Balance::parse(&key), None);
        let money =
            json!({"data":{"total_credits":1,"total_usage":2,"grant_credits":5,"grant_usage":1}});
        assert_eq!(
            Balance::parse(&money),
            Some(Balance {
                purchased: Usd::ZERO,
                grants: Usd::budget("4")
            })
        );
    }

    const SSE:&[u8]=b": comment\r\n\r\ndata: {\"id\":\"gen-7\",\"model\":\"a/model\",\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata:{\"id\":\"gen-7\",\"model\":\"a/model-1\",\"choices\":[],\"usage\":{\"cost\":0.003,\"is_byok\":false}}\r\n\r\ndata: [DONE]\n\n";

    #[test]
    fn weekly_spend_includes_direct_provider_billing_even_when_the_key_limit_does_not() {
        let mut key = json!({"data":{"usage_weekly":0.125,"byok_usage_weekly":0.375,
            "include_byok_in_limit":false,"limit_remaining":1,"is_management_key":false}});
        let stats = Usage::parse(&key).unwrap();
        assert_eq!(stats.weekly, Usd::budget("0.50").unwrap());
        assert_eq!(stats.remaining, Usd::budget("1"));
        for invalid in [json!(-1), Value::Null, json!("9999999999999999")] {
            key["data"]["byok_usage_weekly"] = invalid;
            assert_eq!(Usage::parse(&key), None);
        }
    }

    #[test]
    fn stream_and_recovery_count_each_biller_once_and_require_both_totals() {
        let charge = Usd::budget("0.02").unwrap();
        for (byok, amount, expected) in [
            (json!(true), json!(0.017), Some(charge)),
            (json!(true), Value::Null, None),
            (json!(true), json!(-0.1), None),
            (Value::Null, Value::Null, None),
            (
                json!(false),
                json!(0.017),
                Some(Usd::charge(&json!(0.003)).unwrap()),
            ),
        ] {
            let usage = json!({"is_byok":byok,"cost":0.003,
                "cost_details":{"upstream_inference_cost":amount,
                    "upstream_inference_prompt_cost":1,"upstream_inference_completions_cost":1}});
            let data = json!({"id":"gen-7","model":"a/model","choices":[{"finish_reason":"stop"}],"usage":usage});
            let mut stream = Stream::default();
            let wire = format!("data: {data}\n\ndata: [DONE]\n\n");
            let receipt = stream
                .push(wire.as_bytes(), &offer())
                .ok()
                .and_then(|_| stream.receipt());
            assert_eq!(receipt, expected);
            let response = json!({"data":{"id":"gen-7","model":"a/model","finish_reason":"stop",
                "is_byok":byok,"total_cost":0.003,"upstream_inference_cost":amount}});
            assert_eq!(
                recovery_charge(&response, "gen-7", "a/model", "a/model-1"),
                expected
            );
        }
    }

    #[test]
    fn byte_boundaries_and_truncation() {
        let offer = offer();
        for start in 0..SSE.len() {
            let mut s = Stream::default();
            let mut events = s.push(&SSE[..start], &offer).unwrap();
            if start < SSE.len() - 1 {
                assert!(s.receipt().is_none());
            }
            events.extend(s.push(&SSE[start..], &offer).unwrap());
            assert_eq!(events.len(), 2);
            assert_eq!(s.generation.as_deref(), Some("gen-7"));
            assert_eq!(s.receipt().unwrap().precise(), "$0.003000000");
            assert!(s.push(SSE, &offer).is_err());
        }
    }

    #[test]
    fn local_stream_needs_a_single_finished_choice_and_never_a_charge() {
        let event = |choices: Value| {
            let data = json!({"id":"chat-1","model":"local","choices":choices,"usage":{"cost":1}});
            format!("data: {data}\n\n")
        };
        let partial = event(json!([{"delta":{"content":"partial"},"finish_reason":null}]));
        let stop = event(json!([{"finish_reason":"stop"}]));
        let done = "data: [DONE]\n\n";
        for prefix in [
            String::new(),
            partial.clone(),
            event(json!([{"finish_reason":"error"}])),
            event(json!([{"finish_reason":"stop"},{"finish_reason":"stop"}])),
            format!("{stop}{partial}"),
        ] {
            let mut stream = Stream::default();
            let wire = format!("{prefix}{done}");
            assert_eq!(stream.local(wire.as_bytes(), "local"), Err(LOCAL), "{wire}");
            assert!(!stream.ended());
        }

        for reason in ["stop", "tool_calls", "length"] {
            let finish = event(json!([{"finish_reason":reason}]));
            let usage = event(json!([]));
            let wire = format!("{partial}{finish}{usage}{done}");
            let mut stream = Stream::default();
            for byte in wire.as_bytes().chunks(1) {
                stream.local(byte, "local").unwrap();
            }
            assert!(stream.ended());
            assert_eq!(stream.receipt(), None);
        }
    }

    #[test]
    fn openrouter_trailing_usage_chunk_may_repeat_a_content_free_choice() {
        let offer = offer();
        let finish = json!({
            "id": "gen-7",
            "model": "a/model",
            "choices": [{
                "index": 0,
                "delta": {"content": "Hi!", "role": "assistant"},
                "finish_reason": "stop",
                "native_finish_reason": "stop"
            }]
        });
        for trailing_choice in [
            json!({
                "index": 0,
                "delta": {"content": "", "role": "assistant"},
                "finish_reason": "stop",
                "native_finish_reason": "stop"
            }),
            json!({
                "index": 0,
                "delta": {"content": null, "role": "assistant", "reasoning": null, "reasoning_details": []},
                "finish_reason": null,
                "native_finish_reason": null
            }),
        ] {
            let accounting = json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [trailing_choice],
                "usage": {
                    "prompt_tokens": 12,
                    "completion_tokens": 4,
                    "total_tokens": 16,
                    "cost": 0.003,
                    "is_byok": false,
                    "cost_details": {"upstream_inference_cost": null}
                }
            });
            let wire = format!(
                "event: message\nid: 1\nretry: 1000\ndata: {finish}\n\ndata: {accounting}\n\ndata: [DONE]\n\n"
            );
            let mut stream = Stream::default();
            let events = stream.push(wire.as_bytes(), &offer).unwrap();
            assert_eq!(events.len(), 2);
            assert!(stream.ended());
            assert_eq!(stream.receipt().unwrap().precise(), "$0.003000000");

            // Stream closing right after finish + usage (before [DONE]) still has a finished_receipt.
            let no_done = format!("data: {finish}\n\ndata: {accounting}\n\n");
            let mut eof_stream = Stream::default();
            eof_stream.push(no_done.as_bytes(), &offer).unwrap();
            assert!(!eof_stream.ended());
            assert!(eof_stream.receipt().is_none());
            assert!(eof_stream.has_finished());
            assert_eq!(
                eof_stream.finished_receipt().unwrap().precise(),
                "$0.003000000"
            );
        }

        for bad in [
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [null],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": ["extra"],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{
                    "index": 0,
                    "delta": {"content": "", "role": "assistant"},
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "smuggled"}
                }],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{
                    "index": 0,
                    "delta": {"content": "", "role": "assistant"},
                    "finish_reason": "stop",
                    "text": "smuggled"
                }],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{"index": 1, "delta": {"content": "", "role": "assistant"}, "finish_reason": "stop"}],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{"index": 0, "delta": {"function_call": ""}, "finish_reason": "stop"}],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{"index": 0, "delta": {"content": "extra"}, "finish_reason": "stop"}],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{"index": 0, "delta": {"tool_calls": [{"function": {"name": "read"}}]}, "finish_reason": "stop"}],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{"index": 0, "delta": {"content": "", "role": "assistant"}, "finish_reason": "tool_calls"}],
                "usage": {"cost": 0.003, "is_byok": false}
            }),
            json!({
                "id": "gen-7",
                "model": "a/model",
                "choices": [{"index": 0, "delta": {"content": "", "role": "assistant"}, "finish_reason": "stop"}]
            }),
        ] {
            let wire = format!("data: {finish}\n\ndata: {bad}\n\ndata: [DONE]\n\n");
            let mut stream = Stream::default();
            assert_eq!(stream.push(wire.as_bytes(), &offer), Err(INVALID), "{bad}");
            assert!(stream.receipt().is_none());
        }
    }

    #[test]
    fn a_conflicting_stream_cannot_supply_a_recovery_id() {
        let offer = offer();
        for (id, model) in [("gen-8", "a/model"), ("gen-7", "other/model")] {
            let mut stream = Stream {
                generation: Some("gen-7".into()),
                ..Stream::default()
            };
            let event = json!({"id":id,"model":model,"choices":[]});
            assert_eq!(
                stream.push(format!("data: {event}\n\n").as_bytes(), &offer),
                Err(INVALID)
            );
            assert!(stream.generation.is_none());
        }
    }

    #[test]
    fn a_temporary_error_belongs_to_the_selected_generation() {
        let offer = offer();
        for (code, model, retry) in [
            (502, "a/model", true),
            (401, "a/model", false),
            (503, "other/model", false),
        ] {
            let event = json!({"id":"gen-7","model":model,
                "error":{"code":code,"message":"untrusted"},
                "choices":[{"index":0,"delta":{},"finish_reason":"error"}]});
            let wire = format!("data: {event}\n\n");
            for split in 0..wire.len() {
                let mut stream = Stream::default();
                let bytes = wire.as_bytes();
                let result = stream
                    .push(&bytes[..split], &offer)
                    .and_then(|_| stream.push(&bytes[split..], &offer));
                assert_eq!(result.is_ok(), retry);
                assert_eq!(stream.temporary_error(), retry);
                assert!(stream.receipt().is_none());
            }
        }
    }

    #[test]
    fn initial_cost_without_a_finish_signal_does_not_settle_a_hold() {
        for running in [
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,
                "is_byok":false,"finish_reason":"running","native_finish_reason":"error"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,
                "is_byok":false,"generation_time":100,"finish_reason":"running"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,
                "is_byok":false,"generation_time":100,"native_finish_reason":"pending"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0,"is_byok":false,
                "cancelled":false,"finish_reason":null}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0,"is_byok":false,
                "cancelled":false,"finish_reason":null,"generation_time":124200.0}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":null,"generation_time":0.0}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":null,"generation_time":-5.0}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":" "}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":"pending"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":"in_progress"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":"running"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":"null"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"native_finish_reason":"incomplete"}}),
        ] {
            assert_eq!(
                recovery_charge(&running, "gen-7", "a/model", "a/model-1"),
                None,
                "{running}"
            );
        }
        assert_eq!(
            recovery_charge(
                &json!({"data":{"id":"gen-7","model":"a/model","total_cost":0,"is_byok":false,
                    "cancelled":true,"finish_reason":null}}),
                "gen-7",
                "a/model",
                "a/model-1"
            ),
            Some(Usd::ZERO)
        );
        for terminated in [
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":null,"generation_time":124200.0}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":null,"native_finish_reason":"timeout"}}),
            json!({"data":{"id":"gen-7","model":"a/model","total_cost":0.004,"is_byok":false,
                "cancelled":false,"finish_reason":"network_error"}}),
        ] {
            assert_eq!(
                recovery_charge(&terminated, "gen-7", "a/model", "a/model-1"),
                Usd::charge(&json!(0.004))
            );
        }
        let mut stream = Stream::default();
        let early=b"data: {\"id\":\"gen-7\",\"model\":\"a/model\",\"choices\":[],\"usage\":{\"cost\":0,\"is_byok\":false}}\n\ndata: [DONE]\n\n";
        stream.push(early, &offer()).unwrap();
        assert!(stream.receipt().is_none());
    }

    #[test]
    fn sse_control_lines_survive_arbitrary_byte_splits() {
        let offer = offer();
        let mut wire = Vec::new();
        wire.extend_from_slice(b": keep-alive\nevent: message\nid: evt-1\nretry: 3000\n");
        wire.extend_from_slice(SSE);
        let mut whole = Stream::default();
        let expected = whole.push(&wire, &offer).unwrap();
        let mut split = Stream::default();
        let mut actual = Vec::new();
        for chunk in wire.chunks(1) {
            actual.extend(split.push(chunk, &offer).unwrap());
        }
        assert_eq!(expected, actual);
        assert_eq!(whole.receipt(), split.receipt());
        assert_eq!(whole.finished_receipt(), split.finished_receipt());
        assert_eq!(whole.has_finished(), split.has_finished());
        assert_eq!(whole.receipt(), Usd::charge(&json!(0.003)));
    }

    #[test]
    fn malformed_and_crossed_receipts_cannot_unlock_spending() {
        let offer = offer();
        for (old, new) in [
            ("gen-7", "gen-8"),
            ("gen-7", "gen-7&other"),
            ("a/model", "a/different"),
            ("0.003", "-3"),
        ] {
            let input = String::from_utf8_lossy(SSE).replacen(old, new, 1);
            assert!(Stream::default().push(input.as_bytes(), &offer).is_err());
        }
        assert!(
            Stream::default()
                .push(&vec![0; LINE_LIMIT + 1], &offer)
                .is_err()
        );
        let response = json!({"data":{"id":"gen-7","model":"a/model","total_cost":1,"is_byok":false,"finish_reason":"stop"}});
        assert_eq!(
            recovery_charge(&response, "gen-7", "a/model", "a/model-1"),
            Usd::budget("1")
        );
        assert_eq!(
            recovery_charge(&response, "gen-8", "a/model", "a/model-1"),
            None
        );
        assert_eq!(
            recovery_charge(&response, "gen-7", "a/other", "a/other-1"),
            None
        );
    }

    proptest! {
        #[test]
        fn arbitrary_stream_chunking(bytes in prop::collection::vec(any::<u8>(),0..400),size in 1..32usize){
            let offer=offer();
            let mut whole=Stream::default();
            let expected=whole.push(&bytes,&offer);
            let mut split=Stream::default();
            let actual=bytes.chunks(size).try_fold(Vec::new(),|mut events,chunk|{
                events.extend(split.push(chunk,&offer)?);
                Ok::<_,&'static str>(events)
            });
            prop_assert_eq!(expected,actual);
            prop_assert_eq!(whole.receipt(),split.receipt());
            prop_assert_eq!(whole.finished_receipt(),split.finished_receipt());
            prop_assert_eq!(whole.has_finished(),split.has_finished());
            prop_assert_eq!(whole.temporary_error(),split.temporary_error());
        }
    }
}
