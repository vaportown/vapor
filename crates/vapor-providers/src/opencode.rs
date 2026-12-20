// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! OpenCode 2.6.4 permission observations and per-request routing.
//! A permission lists resources, but the explanation lives on the assistant tool.
//! Neither snapshot authorizes a response or proves which model served the call.

pub mod allowance;
pub mod benchmarks;
pub mod local;
pub mod request;
pub mod routing;
pub mod usage;

use serde::Deserialize;

#[derive(Debug, PartialEq, Eq)]
pub struct PendingShell {
    pub request_id: String,
    pub message_id: String,
    pub tool_id: String,
    pub command: String,
    pub description: String,
}

#[derive(Deserialize)]
struct Page<T> {
    data: [T; 1],
}

#[derive(Deserialize)]
struct Permission {
    id: String,
    #[serde(rename = "sessionID")]
    session: String,
    action: String,
    resources: Vec<String>,
    source: Source,
}

#[derive(Deserialize)]
struct Source {
    r#type: String,
    #[serde(rename = "messageID")]
    message: String,
    id: String,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    #[serde(rename = "providerID")]
    provider: String,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    r#type: String,
    model: Model,
    content: Vec<Part>,
    finish: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Part {
    Tool {
        id: String,
        name: String,
        executed: bool,
        state: State,
    },
    Text,
    Reasoning,
}

#[derive(Deserialize)]
struct State {
    status: String,
    input: Input,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    command: String,
    description: String,
}

/// Read the sole pending shell tool from two pages fetched for the same session.
/// Fetch messages with `order=desc&limit=1`. Unsupported or ambiguous shapes need manual review.
/// The caller must treat all returned strings as untrusted data.
// spec[impl approval-request.detected]
pub fn pending_shell(
    session: &str,
    provider: &str,
    model: &str,
    permissions: &[u8],
    messages: &[u8],
) -> Option<PendingShell> {
    if permissions.len() > 65536
        || messages.len() > 1024 * 1024
        || provider.trim().is_empty()
        || model.trim().is_empty()
        || !valid_id(session, "ses_")
    {
        return None;
    }
    let page: Page<Permission> = serde_json::from_slice(permissions).ok()?;
    let [request] = page.data;
    if request.session != session
        || request.action != "shell"
        || request.source.r#type != "tool"
        || !valid_id(&request.id, "per_")
        || !valid_id(&request.source.message, "msg_")
        || request.source.id.trim().is_empty()
    {
        return None;
    }
    let page: Page<Message> = serde_json::from_slice(messages).ok()?;
    let [latest] = page.data;
    if latest.id != request.source.message
        || latest.r#type != "assistant"
        || latest.finish.is_some()
        || latest.model.provider != provider
        || latest.model.id != model
    {
        return None;
    }
    let mut tools = latest
        .content
        .into_iter()
        .filter(|part| matches!(part, Part::Tool { .. }));
    let Part::Tool {
        id,
        name,
        executed: false,
        state,
    } = tools.next()?
    else {
        return None;
    };
    let Input {
        command,
        description,
    } = state.input;
    if tools.next().is_some()
        || name != "shell"
        || id != request.source.id
        || state.status != "running"
        || request.resources.as_slice() != [command.as_str()]
        || command.trim().is_empty()
        || description.trim().is_empty()
    {
        return None;
    }
    Some(PendingShell {
        request_id: request.id,
        message_id: latest.id,
        tool_id: id,
        command,
        description,
    })
}

fn valid_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}
