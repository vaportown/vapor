// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, encode_path_segment};
use std::io::Read;
use std::path::PathBuf;
use vapor_search::history;

fn input(cap: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read history request")?;
    if bytes.len() as u64 > cap {
        return Err("History request is too large".into());
    }
    Ok(bytes)
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let usage = "usage: vapor history (prompts|chapters) --query-stdin | (plan|apply) --batch-stdin | forget SESSION_ID";
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is not set")?;
    // The person's local token must never be sent to an endpoint chosen by input.
    if std::env::var("VAPOR_DAEMON_URL")
        .is_ok_and(|v| v.trim_end_matches('/') != DEFAULT_DAEMON_URL)
    {
        return Err("Prompt history runs on the default local Vapor host".into());
    }
    if ["VAPOR_SESSION_TOKEN", "VAPOR_SESSION_ID", "VAPOR_TASK_ID"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err("Prompt history requires the person's local client".into());
    }
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let person = || crate::trigger_cli::write_token(true, None, None, Some(&home));
    let answer = match args.as_slice() {
        [mode @ ("prompts" | "chapters"), "--query-stdin"] => {
            let request: serde_json::Value =
                serde_json::from_slice(&input(8192)?).map_err(|_| "Invalid history query")?;
            if *mode == "chapters" {
                let query: vapor_proto::chapters::ChapterQuery =
                    serde_json::from_value(request.clone()).map_err(|_| "Invalid chapter query")?;
                if !query.valid() {
                    return Err("Invalid chapter query".into());
                }
            } else {
                let parsed: history::Query =
                    serde_json::from_value(request.clone()).map_err(|_| "Invalid history query")?;
                parsed.validate().map_err(|_| "Invalid history query")?;
            }
            let mut pairs = Vec::new();
            for (k, v) in request.as_object().ok_or("Invalid history query")? {
                if v.is_null() {
                    continue;
                }
                let value = v
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
                    .ok_or("Invalid history query")?;
                pairs.push(format!("{k}={}", encode_path_segment(&value)));
            }
            client
                .actor_request(
                    "GET",
                    &format!("/v1/history/{mode}?{}", pairs.join("&")),
                    None,
                    None,
                    None,
                    person,
                )
                .await?
        }
        [mode @ ("apply" | "plan"), "--batch-stdin"] => {
            let body = input(5 * 1024 * 1024)?;
            client
                .actor_request(
                    "POST",
                    &format!("/v1/history/{mode}"),
                    Some(&body),
                    None,
                    None,
                    person,
                )
                .await?
        }
        ["forget", session] if history::valid_session(session) => {
            let body = serde_json::to_vec(&serde_json::json!({"session_id":session}))
                .map_err(|_| "Invalid history session")?;
            client
                .actor_request(
                    "POST",
                    "/v1/history/forget",
                    Some(&body),
                    None,
                    None,
                    person,
                )
                .await?
        }
        _ => return Err(usage.into()),
    };
    println!(
        "{}",
        serde_json::to_string(&answer).map_err(|_| "Cannot format history response")?
    );
    Ok(0)
}
