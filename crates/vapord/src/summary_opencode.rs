// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local model path from Vapor's OpenCode integration. Never start an
//! agent, inspect its project, send tools, or use OpenRouter for a summary.
use axum::body::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{net::Ipv4Addr, time::Duration};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use vapor_providers::{
    digest::{self, Attempt, Input, Usage},
    opencode::local::{Device, Installed},
};

const PORT: u16 = 11434;
const CHECK: Duration = Duration::from_secs(3);
const FAILED: &str = "The local summary did not return a verified result";
const UNAVAILABLE: &str = "No qualified local summary model";
pub(crate) const OUTPUT: u64 = 1536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalModel {
    pub id: String,
    device: Device,
}

// Keep connection and exchange in the same cancellation scope. There is
// no configurable URL, DNS, proxy, redirect, credential, or implicit retry.
async fn request(
    port: u16,
    path: &'static str,
    body: Option<Value>,
    limit: usize,
) -> Option<Value> {
    let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?;
    exchange(socket, port, path, body, limit).await
}

async fn exchange(
    socket: TcpStream,
    port: u16,
    path: &'static str,
    body: Option<Value>,
    limit: usize,
) -> Option<Value> {
    let method = if body.is_some() { "POST" } else { "GET" };
    let bytes = match body {
        Some(value) => Bytes::from(serde_json::to_vec(&value).ok()?),
        None => Bytes::new(),
    };
    let request = Request::builder()
        .uri(path)
        .method(method)
        .header(header::HOST, format!("127.0.0.1:{port}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONNECTION, "close")
        .body(Full::new(bytes))
        .ok()?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .ok()?;
    let exchange = async move {
        let response = sender.send_request(request).await.ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let raw = Limited::new(response.into_body(), limit)
            .collect()
            .await
            .ok()?
            .to_bytes();
        serde_json::from_slice(&raw).ok()
    };
    tokio::pin!(exchange);
    tokio::select! {
        value = &mut exchange => value,
        complete = connection => { complete.ok()?; exchange.await }
    }
}

// spec[impl helper.small-tier+2]
async fn check(port: u16, item: &Installed) -> Option<LocalModel> {
    // The settlement identity also contains the "ollama:" prefix.
    if item.id.len() > 128 {
        return None;
    }
    let show = request(
        port,
        "/api/show",
        Some(json!({"model":item.id})),
        8 * 1024 * 1024,
    )
    .await?;
    // Background work must not load a large or unknown model without a
    // separate foreground choice. Use the same device checks as the terminal.
    let count = show["model_info"]["general.parameter_count"].as_u64()?;
    if !(1..=8_000_000_000).contains(&count) {
        return None;
    }
    let device = item.checked(&show).ok()?;
    Some(LocalModel {
        id: item.id.clone(),
        device,
    })
}

async fn available(
    port: u16,
    expected: Option<&LocalModel>,
    prompt: &str,
    shorter: Option<&str>,
) -> Option<LocalModel> {
    let deadline = Instant::now() + CHECK;
    let tags = timeout_at(deadline, request(port, "/api/tags", None, 2 * 1024 * 1024))
        .await
        .ok()??;
    let entries = tags["models"].as_array()?;
    // Reject a second tag with the same name even if that entry is a
    // cloud alias that the installed-only parser would otherwise skip.
    let mut names = std::collections::BTreeSet::new();
    if entries
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .any(|name| !names.insert(name))
    {
        return None;
    }
    let mut candidates: Vec<_> = entries.iter().filter_map(Installed::parse).collect();
    candidates.sort_by(|a, b| a.id.cmp(&b.id));
    if let Some(selected) = expected {
        let weights = candidates
            .iter()
            .find(|item| **item == selected.device.weights)?;
        return timeout_at(deadline, check(port, weights))
            .await
            .ok()?
            .filter(|model| model == selected);
    }
    // Prefer the full excerpt anywhere in the bounded search. Remember
    // the first shorter fit without requesting another list or sending text.
    let mut backup = None;
    for weights in candidates.iter().take(4) {
        // A slow later model cannot invalidate an earlier verified fit.
        // No candidate gets a separate time budget.
        let Ok(checked) = timeout_at(deadline, check(port, weights)).await else {
            break;
        };
        let Some(model) = checked else {
            continue;
        };
        if model.context(prompt).is_some() {
            return Some(model);
        }
        if backup.is_none() && shorter.and_then(|part| model.context(part)).is_some() {
            backup = Some(model);
        }
    }
    backup
}

pub(crate) async fn probe<'i>(
    input: &'i Input<'i>,
    abbreviated: Option<&'i Input<'i>>,
) -> Option<(LocalModel, &'i Input<'i>)> {
    probe_at(PORT, input, abbreviated).await
}

async fn probe_at<'i>(
    port: u16,
    input: &'i Input<'i>,
    abbreviated: Option<&'i Input<'i>>,
) -> Option<(LocalModel, &'i Input<'i>)> {
    let prompt = digest::prompt(input).ok()?;
    let shorter = abbreviated.and_then(|part| digest::prompt(part).ok());
    let model = available(port, None, &prompt, shorter.as_deref()).await?;
    let chosen = if model.context(&prompt).is_some() {
        input
    } else {
        abbreviated?
    };
    Some((model, chosen))
}

fn answer_format() -> Value {
    json!({
        "type":"object","additionalProperties":false,
        "required":["turn_summary","chapter_title","chapter_summary","finalized_chapter","starts_chapter","outcome","asks"],
        "properties":{
            "turn_summary":{"type":"string"},"chapter_title":{"type":"string"},"chapter_summary":{"type":"string"},
            "finalized_chapter":{"anyOf":[{"type":"null"},{"type":"object","required":["title","summary"],
                "additionalProperties":false,"properties":{"title":{"type":"string"},"summary":{"type":"string"}}}]},
            "starts_chapter":{"type":"boolean"},
            "outcome":{"type":"string","enum":["asked","answered","failed","stuck","done","partial"]},
            "asks":{"type":"array","items":{"type":"string"},"maxItems":4}
        }
    })
}

fn completion(
    value: &Value,
    model: &LocalModel,
    context: u64,
    input: &Input<'_>,
) -> Result<Attempt, &'static str> {
    let data = &value["message"];
    let prompt = value["prompt_eval_count"]
        .as_u64()
        .filter(|v| *v > 0 && *v < context)
        .ok_or(FAILED)?;
    let tokens = value["eval_count"]
        .as_u64()
        .filter(|v| (1..=OUTPUT).contains(v))
        .ok_or(FAILED)?;
    if value["model"] != model.id
        || value["done"] != true
        || prompt + tokens > context
        || !value["error"].is_null()
        || !value["remote_host"].is_null()
        || !value["remote_model"].is_null()
    {
        return Err(FAILED);
    }
    let complete = value["done_reason"] == "stop"
        && data["role"] == "assistant"
        && (data["tool_calls"].is_null()
            || data["tool_calls"].as_array().is_some_and(Vec::is_empty));
    let (digest, turn_only) = data["content"]
        .as_str()
        .filter(|_| complete)
        .map(|answer| digest::parse_answer(answer, input))
        .unwrap_or_default();
    Ok(Attempt {
        usage: Some(Usage {
            input_tokens: prompt,
            output_tokens: tokens,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_creation: None,
        }),
        api_ms: None,
        digest,
        turn_only,
    })
}

impl LocalModel {
    fn context(&self, prompt: &str) -> Option<u64> {
        // Leave room for template and output even with byte-level tokens.
        let required = prompt.len() as u64 + 1024 + OUTPUT;
        let context = required.next_power_of_two().max(4096);
        (context <= self.device.context).then_some(context)
    }
}

/// Final model checks and opening a socket may both block. Finish them
/// before the store checks the current grant and reserves this exact turn.
/// A refusal drops an idle connection without writing any HTTP bytes.
pub(crate) struct Prepared<'a> {
    socket: TcpStream,
    port: u16,
    model: &'a LocalModel,
    input: &'a Input<'a>,
    context: u64,
    payload: Value,
}

pub(crate) async fn prepare<'a>(
    model: &'a LocalModel,
    max_microfuel: u64,
    input: &'a Input<'a>,
) -> Result<Prepared<'a>, &'static str> {
    prepare_at(PORT, model, max_microfuel, input).await
}

// spec[impl helper.no-tools+3] spec[impl summary.final.harness-model+2]
async fn prepare_at<'a>(
    port: u16,
    model: &'a LocalModel,
    max_microfuel: u64,
    input: &'a Input<'a>,
) -> Result<Prepared<'a>, &'static str> {
    if max_microfuel == 0 {
        return Err(UNAVAILABLE);
    }
    let prompt = digest::prompt(input)?;
    let context = model.context(&prompt).ok_or(UNAVAILABLE)?;
    let deadline = Instant::now() + CHECK;
    available(port, Some(model), &prompt, None)
        .await
        .ok_or(UNAVAILABLE)?;
    let socket = timeout_at(deadline, TcpStream::connect((Ipv4Addr::LOCALHOST, port)))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(UNAVAILABLE)?;
    let payload = json!({"model":model.id,"stream":false,"think":false,"format":answer_format(),
        "options":{"num_ctx": context, "num_predict":OUTPUT,"temperature":0},
        "messages":[{"role":"user","content":prompt}]});
    Ok(Prepared {
        socket,
        port,
        model,
        input,
        context,
        payload,
    })
}

impl Prepared<'_> {
    pub(crate) async fn run(self) -> Result<Attempt, &'static str> {
        let response = timeout(
            Duration::from_secs(55),
            exchange(
                self.socket,
                self.port,
                "/api/chat",
                Some(self.payload),
                128 * 1024,
            ),
        )
        .await
        .ok()
        .flatten()
        .ok_or(FAILED)?;
        completion(&response, self.model, self.context, self.input)
    }
}

#[cfg(test)]
#[path = "summary_opencode_tests.rs"]
mod tests;
