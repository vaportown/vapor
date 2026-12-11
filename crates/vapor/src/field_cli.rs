// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use std::io::Read;

mod selection;

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    if args.first().is_some_and(|kind| kind == "fuel-marks") {
        return crate::field_fuel_cli::run(&args[1..]).await;
    }
    let usage = "usage: vapor field {quotes (prepare|save|search|forget) | fuel-marks (prepare|save|status|search|forget) | selection (prepare|confirm|status|cancel)} --stdin";
    let [kind, op, input] = args else {
        return Err(usage.into());
    };
    if input != "--stdin" {
        return Err(usage.into());
    }
    if kind == "selection" {
        return selection::run(op).await;
    }
    let path = match (kind.as_str(), op.as_str()) {
        ("quotes", "prepare") => "/v1/field/forum-quotes/prepare",
        ("quotes", "save") => "/v1/field/forum-quotes/save",
        ("quotes", "search") => "/v1/field/forum-quotes/search",
        ("quotes", "forget") => "/v1/field/forum-quotes/forget",
        _ => return Err(usage.into()),
    };
    let home = crate::client::local_person_home("Forum quotes")?;
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(32 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read the quote request")?;
    if body.len() > 32 * 1024 || serde_json::from_slice::<serde_json::Value>(&body).is_err() {
        return Err("Invalid quote request".into());
    }
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let answer = client
        .actor_request("POST", path, Some(&body), None, None, || {
            crate::trigger_cli::write_token(true, None, None, Some(&home))
        })
        .await?;
    println!("{answer}");
    Ok(0)
}
