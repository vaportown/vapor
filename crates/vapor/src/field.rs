// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Send Field commands as the current Vapor session or local terminal.

use crate::{VaporClient, shared};
use std::time::Duration;
use vapor_field::{HELP, parse, render};
use vapor_proto::field::{Action, Board, ROUTE, Request};

pub async fn run(args: &[String]) -> Result<i32, String> {
    if args == ["--help"] || args == ["-h"] {
        println!("{HELP}");
        return Ok(0);
    }
    let (action, json) = parse(args)?;
    let (page, suggest) = match &action {
        Action::Read(q) => (q.page, q.suggest),
        _ => (0, false),
    };
    let folder = std::env::current_dir()
        .ok()
        .and_then(|dir| dir.into_os_string().into_string().ok())
        .ok_or("Vapor could not read the current folder.")?;
    let client = VaporClient::from_env()?;
    let body = serde_json::to_vec(&Request { folder, action }).map_err(|e| e.to_string())?;
    let (status, bytes) =
        shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20)).await?;
    if status == 404 {
        return Err("The running daemon does not support Vapor Field.".into());
    }
    let text = shared::answer(status, &bytes)?;
    let board: Board =
        serde_json::from_str(&text).map_err(|_| "Vapor could not read the Field reply.")?;
    if json {
        println!("{}", shared::terminal_safe(&text));
    } else {
        println!(
            "{}",
            shared::terminal_safe(&render(&board, page, suggest, "vapor field"))
        );
    }
    Ok(0)
}
