// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use std::{io::Read, path::PathBuf};

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    if !client.endpoint().is_some_and(|e| e.is_local()) {
        return Err("Manage tabs on the conversation's host.".into());
    }
    let session = std::env::var_os(crate::swap::SESSION_ID_ENV)
        .map(|id| id.into_string().map_err(|_| "Invalid session ID"))
        .transpose()?;
    let token = crate::client::session_token_from_env();
    let (action, body) = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["read"] if session.is_some() => ("read", b"{}".to_vec()),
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
        _ => return Err("usage: vapor panel read [--json-stdin] | set --json-stdin".into()),
    };
    let home = if session.is_some() {
        if token.is_none() {
            return Err("Resume this session to refresh its access.".into());
        }
        std::env::var_os("HOME").map(PathBuf::from)
    } else {
        Some(crate::client::local_person_home("Panel")?)
    };
    let answer = client
        .actor_request(
            "POST",
            &format!("/v1/panel/{action}"),
            Some(&body),
            token.as_deref(),
            session.as_deref(),
            || {
                if session.is_some() {
                    return Err("Resume this session to refresh its access.".into());
                }
                crate::trigger_cli::write_token(true, None, None, home.as_deref())
            },
        )
        .await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&answer).map_err(|_| "Invalid tab response")?
    );
    Ok(0)
}
