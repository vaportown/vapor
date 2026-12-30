// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Send Field commands as the current Vapor session or local terminal.

use crate::{VaporClient, shared};
use std::time::Duration;
use vapor_field::{HELP, parse, render, verification};
use vapor_proto::field::{Action, Board, ROUTE, Request};
use vapor_proto::verification as checks;

pub async fn run(args: &[String]) -> Result<i32, String> {
    if args == ["--help"] || args == ["-h"] {
        println!("{HELP}");
        return Ok(0);
    }
    let folder = std::env::current_dir()
        .ok()
        .and_then(|dir| dir.into_os_string().into_string().ok())
        .ok_or("Vapor could not read the current folder.")?;
    let client = VaporClient::from_env()?;
    if let Some(opts) = verification::options(args)? {
        let preview = send_checks(&client, &folder, opts.inspect()).await?;
        let (text, ok) = match opts.plan(&folder, &preview, "vapor field")? {
            verification::Plan::Show(text, ok) => (text, ok),
            verification::Plan::Record(begin) => {
                let started = send_checks(&client, &folder, begin.clone()).await?;
                let finish = verification::replay(&folder, &begin, &started)?;
                let report = send_checks(&client, &folder, finish).await?;
                (
                    verification::display(&report, &opts, "vapor field")?,
                    verification::exit_ok(&begin, &report),
                )
            }
        };
        println!("{}", shared::terminal_safe(&text));
        return Ok(i32::from(!ok));
    }
    let (action, json) = parse(args)?;
    let (page, suggest) = match &action {
        Action::Read(q) => (q.page, q.suggest),
        _ => (0, false),
    };
    let body = serde_json::to_vec(&Request { folder, action }).map_err(|e| e.to_string())?;
    let (status, bytes) =
        shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20)).await?;
    if status == 404 {
        return Err("The running daemon does not support Vapor Field.".into());
    }
    let text = shared::answer(status, &bytes)?;
    let mut board: Board = serde_json::from_slice(text.as_bytes())
        .map_err(|_| "Vapor could not read the Field reply.")?;
    if json {
        println!("{}", shared::terminal_safe(&text));
    } else {
        for citation in &mut board.chapters {
            citation.chapter.summary = vapor_home::markdown::plain(&citation.chapter.summary);
        }
        println!(
            "{}",
            shared::terminal_safe(&render(&board, page, suggest, "vapor field"))
        );
    }
    Ok(0)
}

async fn send_checks(
    client: &VaporClient,
    folder: &str,
    action: checks::Action,
) -> Result<checks::Report, String> {
    let body = serde_json::to_vec(&checks::Request {
        folder: folder.into(),
        action,
    })
    .map_err(|e| e.to_string())?;
    let (status, bytes) = shared::send(
        client,
        "POST",
        checks::ROUTE,
        Some(&body),
        Duration::from_secs(40),
    )
    .await?;
    if status == 404 {
        return Err("The running daemon does not support Field checks.".into());
    }
    serde_json::from_slice(shared::answer(status, &bytes)?.as_bytes())
        .map_err(|_| "Vapor could not read the Field checks.".into())
}
