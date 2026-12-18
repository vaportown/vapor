// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod pdf;

use crate::client::VaporClient;
use std::io::Read;

/// Only the live session can publish. A lost response never changes the actor
/// and is safe to retry with the same input and request ID.
pub(crate) async fn post_forum() -> Result<i32, String> {
    use vapor_proto::panel::Publication;

    let session = std::env::var(crate::swap::SESSION_ID_ENV)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or("Publish from an enrolled session on this host.")?;
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(Publication::MAX_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read Forum page")?;
    if body.len() > Publication::MAX_BYTES {
        return Err("Use at most 16 KiB of JSON for a Forum post.".into());
    }
    let input: Publication = serde_json::from_slice(&body).map_err(
        |_| "Expected subject, project, request_id, body_md and either title or thread_id.",
    )?;
    if !input.valid() {
        return Err("Check the session subject, project, title or thread, body and 32 lowercase hex request_id.".into());
    }
    let post = request("panel", "forum", body)
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .and_then(|receipt| vapor_store::confirmed_forum_post(&input, &session, receipt))
        .ok_or("Forum did not confirm this post. Check the session and retry unchanged with the same request_id.")?;
    println!(
        "{}",
        serde_json::to_string_pretty(&post).map_err(|_| "Invalid post")?
    );
    Ok(0)
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let in_session = std::env::var_os(crate::swap::SESSION_ID_ENV).is_some();
    let (action, body) = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [op @ ("read" | "context")] if in_session => (*op, b"{}".to_vec()),
        [op @ ("read" | "set"), "--json-stdin"] => {
            let mut input = vec![];
            std::io::stdin()
                .lock()
                .take(65537)
                .read_to_end(&mut input)
                .map_err(|_| "Cannot read panel request")?;
            if input.len() > 65536 {
                return Err("Panel request too large".into());
            }
            (*op, input)
        }
        _ => {
            return Err(
                "usage: vapor panel read [--json-stdin] | context | set --json-stdin".into(),
            );
        }
    };
    send("panel", action, body).await
}
pub(crate) async fn library(app: &str, args: &[String]) -> Result<i32, String> {
    let mut input = Vec::new();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let action = match (app, args.as_slice()) {
        ("links", ["import-pdf", "--json-stdin"]) => {
            std::io::stdin()
                .lock()
                .take(pdf::INPUT_LIMIT + 1)
                .read_to_end(&mut input)
                .map_err(|_| "Cannot read PDF request")?;
            if input.len() as u64 > pdf::INPUT_LIMIT {
                return Err("Choose a PDF up to 8 MiB.".into());
            }
            input = pdf::prepare(&input).await?;
            "save"
        }
        ("links", [op @ ("status" | "on" | "off")]) => {
            input.extend_from_slice(b"{}");
            *op
        }
        (
            "notes",
            [
                op @ ("save" | "list" | "library" | "read" | "forget"),
                "--json-stdin",
            ],
        )
        | (
            "links",
            [
                op @ ("save" | "list" | "search" | "choices" | "read" | "edit" | "keep" | "forget"
                | "status" | "on" | "off"),
                "--json-stdin",
            ],
        ) => {
            let meeting = app == "notes" && *op == "save";
            let limit = if meeting {
                vapor_proto::panel::NOTE_SAVE_BYTES
            } else {
                2 * 1024 * 1024
            };
            std::io::stdin()
                .lock()
                .take(limit as u64 + 1)
                .read_to_end(&mut input)
                .map_err(|_| "Cannot read request")?;
            if input.len() > limit {
                if meeting {
                    return Err("Notes request too large. Use UTF-8 JSON and up to 1 MiB of transcript text.".into());
                }
                return Err("Request exceeds 2 MiB".into());
            }
            *op
        }
        _ => return Err(format!("See vapor --help for {app} commands.")),
    };
    send(app, action, input).await
}
async fn send(app: &str, action: &str, body: Vec<u8>) -> Result<i32, String> {
    let answer = request(app, action, body).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&answer).map_err(|_| "Invalid response")?
    );
    Ok(0)
}

async fn request(app: &str, action: &str, body: Vec<u8>) -> Result<serde_json::Value, String> {
    let client = VaporClient::local_from_env()?;
    let endpoint = client
        .endpoint()
        .filter(|e| !e.is_tls())
        .ok_or("Use this command on the conversation's host.")?;
    let session = std::env::var_os(crate::swap::SESSION_ID_ENV)
        .map(|id| id.into_string().map_err(|_| "Invalid session ID"))
        .transpose()?;
    if (app, action) == ("panel", "forum") && session.as_deref().is_none_or(str::is_empty) {
        return Err("This session must publish its own post.".into());
    }
    if session.is_some()
        && (app == "notes"
            || (app == "links"
                && matches!(
                    action,
                    "choices" | "keep" | "forget" | "status" | "on" | "off"
                )))
    {
        return Err("Only the person can do this on the conversation's host.".into());
    }
    // The wrapper can renew the session's access after a daemon restart.
    // Resolve its current link just as Files does. Never retry as the person.
    let (token, home) = if session.is_some() {
        (
            Some(crate::client::session_access::for_delivery(endpoint).await?),
            None,
        )
    } else {
        (
            None,
            Some(crate::client::local_history_home("Conversation")?),
        )
    };
    client
        .actor_request(
            "POST",
            &format!("/v1/{app}/{action}"),
            Some(&body),
            token.as_ref().map(|value| value.as_str()),
            session.as_deref(),
            || {
                if session.is_some() {
                    return Err("Resume this session to refresh its access.".into());
                }
                crate::trigger_cli::write_token(true, None, None, home.as_deref())
            },
        )
        .await
}
