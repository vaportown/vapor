// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Send Field commands as the current Vapor session or local terminal.

use crate::{VaporClient, shared};
use std::time::Duration;
use vapor_field::{HELP, board_project, parse, project, render, verification};
use vapor_proto::field::{Action, Board, ProjectSource, ROUTE, Request};
use vapor_proto::verification as checks;

pub async fn run(args: &[String]) -> Result<i32, String> {
    match run_command(args).await {
        Err(message)
            if args
                .iter()
                .take_while(|s| *s != "--")
                .any(|s| s == "--json") =>
        {
            eprintln!(
                "{}",
                serde_json::json!({"error":shared::terminal_safe(&message)})
            );
            Ok(1)
        }
        result => result,
    }
}

async fn run_command(args: &[String]) -> Result<i32, String> {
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
    let body = serde_json::to_vec(&Request {
        folder: folder.clone(),
        skip_stats: !vapor_field::stats_enabled(),
        action,
    })
    .map_err(|e| e.to_string())?;
    let (status, bytes) =
        shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20)).await?;
    if status == 404 {
        return Err("The running daemon does not support Vapor Field.".into());
    }
    if status == 422 {
        return Err("The daemon could not read this Field request. Check that the Vapor CLI and daemon are the same version.".into());
    }
    if json
        && status == 409
        && let Ok(error) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && error["error"].is_string()
    {
        eprintln!("{}", shared::terminal_safe(&error.to_string()));
        return Ok(1);
    }
    let text = shared::answer(status, &bytes)?;
    let mut board: Board = serde_json::from_slice(text.as_bytes())
        .map_err(|_| "Vapor could not read the Field reply.")?;
    if let Some(id) = other_project(&board, &folder) {
        eprintln!(
            "Field used the session's starting project. This folder belongs to project {id}."
        );
    }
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

// The daemon chooses the board. Compare the local folder only for the notice.
fn other_project(board: &Board, folder: &str) -> Option<String> {
    let selected = board.project.as_ref()?;
    if selected.source != ProjectSource::SessionStart {
        return None;
    }
    let local = board_project(&project(folder)?, ProjectSource::CurrentFolder);
    (selected.id != local.id).then_some(local.id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    proptest::proptest! {
        // [field.project] One token per revision. A malformed or repeated
        // target must never silently shorten a batch or drop its revision.
        #[test]
        fn renew_keeps_exactly_the_requested_targets(
            targets in proptest::collection::vec((0u8..50, 0u8..5), 0..36),
            extra in proptest::option::of(".{0,32}")
        ) {
            let mut args = vec!["renew".into(), "--json".into()];
            args.extend(targets.iter().map(|(id, revision)| format!("{id}:{revision}")));
            args.extend(extra.iter().cloned());
            let parsed = parse(&args);
            if extra.is_none() {
                let mut ids = std::collections::BTreeSet::new();
                let valid = (1..=32).contains(&targets.len()) &&
                    targets.iter().all(|&(id, rev)| id > 0 && rev > 0 && ids.insert(id));
                proptest::prop_assert_eq!(parsed.is_ok(), valid);
            }
            if let Ok((action, json)) = parsed {
                proptest::prop_assert!(json);
                let bytes = serde_json::to_vec(&Request {
                    folder: "/project".into(),
                    action,
                    skip_stats: true,
                }).unwrap();
                let wire: Request = serde_json::from_slice(&bytes).unwrap();
                proptest::prop_assert!(wire.skip_stats);
                let Action::Renew(batch) = wire.action else { panic!("lost renewal") };
                proptest::prop_assert_eq!(batch.targets.len(), args.len() - 2);
                for (r, &(id, rev)) in batch.targets.iter().zip(&targets) {
                    proptest::prop_assert_eq!((r.id, r.revision), (u64::from(id), u64::from(rev)));
                }
            }
        }
    }

    // [field.project]
    #[test]
    fn a_session_warns_for_another_clone_but_not_a_linked_worktree() {
        let root = tempfile::tempdir().unwrap();
        let start = root.path().join("app");
        let peer = root.path().join("peer");
        let clone = root.path().join("second/app");
        fs::create_dir_all(start.join(".git/worktrees/peer")).unwrap();
        fs::create_dir_all(peer.join("src")).unwrap();
        fs::create_dir_all(clone.join(".git")).unwrap();
        fs::write(peer.join(".git"), "gitdir: ../app/.git/worktrees/peer\n").unwrap();
        fs::write(start.join(".git/worktrees/peer/commondir"), "../..\n").unwrap();
        let key = project(start.to_str().unwrap()).unwrap();
        let other = clone.to_str().unwrap();
        let mut board = Board::default();
        assert_eq!(other_project(&board, other), None);
        board.project = Some(board_project(&key, ProjectSource::SessionStart));
        assert_eq!(
            other_project(&board, peer.join("src").to_str().unwrap()),
            None
        );
        assert_eq!(other_project(&board, "relative"), None);
        let id = board_project(&project(other).unwrap(), ProjectSource::CurrentFolder).id;
        assert_eq!(other_project(&board, other), Some(id));
        board.project = Some(board_project(&key, ProjectSource::CurrentFolder));
        assert_eq!(other_project(&board, other), None);
    }
}
