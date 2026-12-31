// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Open the local board directly, without starting Vapor or reading client history.

#![forbid(unsafe_code)]

use std::{env, path::PathBuf, process::ExitCode};
use vapor_field::verification;
use vapor_field::{board_project, check_draft, parse, project, render};
use vapor_proto::field::{Action, ProjectSource};
use vapor_store::{VaporStore, default_vapor_db_path};

const HELP: &str = "\
Share decisions and reserve files with other agents on this computer.

  vapor-field --version
  vapor-field [--file PATH] [--topic TOPIC] [--history]
  vapor-field ask QUESTION [--file PATH]
  vapor-field find [TEXT] [--since DATE] [--until DATE]
  vapor-field --as NAME note TOPIC TEXT [--file PATH] [--source URL]
  vapor-field --as NAME decide TOPIC TEXT [--file PATH] [--source URL] [--replaces NUMBER]
  vapor-field --as NAME work TOPIC TEXT --file PATH
  vapor-field --as NAME done NUMBER
  vapor-field checks [ID] [--file PATH] [--history | --review]
  vapor-field --as NAME replay ID [--diagnostic] [--json] -- COMMAND

Review the tests before running the command. Standalone results are advisory.
Use --diagnostic to run the tests without replacing the shared result.

  vapor-field --as ada decide retries \"When should uploads retry? Wait for the lock.\"
  vapor-field ask \"When should uploads retry?\"
  vapor-field find --file src/upload.rs

Use a short lowercase name for each writer. Anyone can reuse a local name.
Use ask to suggest up to three current decisions by matching words.
With find or no subcommand, use --file, --topic, --source, --session local:NAME,
--kind decision|note|work, --since, --until, --history, and --page N.
Add --json to any command.
Use UTC dates or RFC 3339 times. --until shows the board before that time.
Use --history for replaced decisions and past reservations. Use an HTTPS source without a query.
A replacement needs the number of the current decision on its topic.

Worktrees share one board. Use paths from the project root. Each folder outside
Git has its own board. The work command reserves one file for an hour or until done.
Run vapor field in Vapor to search and cite chapters from sessions.";

fn run(args: &[String]) -> Result<(String, bool), String> {
    if args == ["--version"] {
        return Ok((
            concat!("vapor-field ", env!("CARGO_PKG_VERSION")).into(),
            true,
        ));
    }
    if args == ["--help"] || args == ["-h"] {
        return Ok((HELP.into(), true));
    }
    if env::var_os("VAPOR_SESSION_ID").is_some() {
        return Err("Use vapor field in a Vapor session to keep your session ID.".into());
    }
    let (name, args) = match args {
        [flag, name, rest @ ..] if flag == "--as" => (Some(name.as_str()), rest),
        _ => (None, args),
    };
    if name.is_some_and(|value| vapor_core::secrets::redact_secrets(value) != value) {
        return Err("Leave private values out of shared records.".into());
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("Set HOME to the full path of your home folder.")?;
    if let Some(opts) =
        verification::options(args).map_err(|e| e.replace("vapor field", "vapor-field"))?
    {
        let read = !opts.is_replay();
        let author = match (read, name) {
            (true, None) => None,
            (false, Some(n))
                if vapor_proto::field::valid_topic(n)
                    && vapor_store::scrub_text_secrets(n).1 == 0 =>
            {
                Some(format!("local:{n}"))
            }
            _ => return Err("Use --as NAME for a replay and omit it when reading checks.".into()),
        };
        let folder = env::current_dir()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .ok_or("Open the project folder.")?;
        let db = VaporStore::field_open(&default_vapor_db_path(&home))?;
        let send = |action| verification::answer(&db, &folder, author.as_deref(), action);
        let cli = format!("vapor-field --as {}", name.unwrap_or("NAME"));
        let preview = send(opts.inspect())?;
        return match opts.plan(&folder, &preview, &cli)? {
            verification::Plan::Show(text, ok) => Ok((text, ok)),
            verification::Plan::Record(begin) => {
                let started = send(begin.clone())?;
                let finish = verification::replay(&folder, &begin, &started)?;
                let report = send(finish)?;
                Ok((
                    verification::display(&report, &opts, &cli)?,
                    verification::exit_ok(&begin, &report),
                ))
            }
        };
    }
    let (action, json) = parse(args).map_err(|e| e.replace("vapor field", "vapor-field"))?;
    let (page, suggest) = match &action {
        Action::Read(q) => (q.page, q.suggest),
        Action::Write(draft) => {
            check_draft(draft)?;
            (0, false)
        }
        Action::Done(_) => (0, false),
    };
    let folder = env::current_dir()
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .and_then(|path| project(&path))
        .ok_or("Field could not find the project folder.")?;
    let mut board = VaporStore::field_local(
        &default_vapor_db_path(&home),
        &folder,
        name,
        action,
        vapor_os::time::now_secs,
    )?;
    board.project = Some(board_project(&folder, ProjectSource::CurrentFolder));
    if json {
        serde_json::to_string(&board)
            .map(|text| (text, true))
            .map_err(|e| e.to_string())
    } else {
        Ok((render(&board, page, suggest, "vapor-field"), true))
    }
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = env::args_os().skip(1).map(|s| s.into_string()).collect();
    let result = args
        .map_err(|_| "Use UTF-8 for Field arguments.".to_owned())
        .and_then(|args| run(&args));
    let safe = |s: String| -> String {
        s.chars()
            .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
            .collect()
    };
    match result {
        Ok((text, passed)) => {
            println!("{}", safe(text));
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(message) => {
            eprintln!("{}", safe(message));
            ExitCode::FAILURE
        }
    }
}
