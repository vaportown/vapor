// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{VaporClient, client, shared};
use std::time::Duration;
use vapor_proto::{
    ProviderKind,
    guidance::{Entry, Instruction, ROUTE, Request},
};

const HELP: &str = "\
Read instructions shared with Vapor sessions on this computer.

  vapor guidance [--json]
  vapor guidance set TOPIC REV CLIENTS TEXT [--global] [--json]
  vapor guidance revoke TOPIC REV [--global] [--json]

  vapor guidance set release.tests 0 claude,codex,agy \"Use disposable guests for upgrades.\"

Only you can edit guidance, from a terminal outside a session. Use 0 for a new
topic or the listed revision to replace it. Choose all or a comma-separated
list of clients. This includes every login of each client. Keep secrets out.
Worktrees share project instructions. Add --global to reach all projects.
Both scopes appear when a topic matches both. Read again after a change.
Guidance grants no permission and writes no client files.";

const USAGE: &str = "Check the arguments with vapor guidance --help.";

fn clients(s: &str) -> Result<Vec<ProviderKind>, String> {
    use ProviderKind::*;
    if s == "all" {
        return Ok(vec![Claude, Codex, Antigravity]);
    }
    s.split(',')
        .map(|c| match c {
            "claude" => Ok(Claude),
            "codex" => Ok(Codex),
            "agy" | "antigravity" => Ok(Antigravity),
            _ => Err("Choose all or a list like claude,codex,agy.".into()),
        })
        .collect()
}

fn parse(args: &[String]) -> Result<(Option<Entry>, bool), String> {
    let mut words: Vec<_> = args.iter().map(String::as_str).collect();
    let mut json = false;
    let mut global = false;
    while let Some(flag) = words.last().copied() {
        match flag {
            "--json" if !json => json = true,
            "--global" if !global => global = true,
            _ if flag.starts_with("--") => return Err(USAGE.into()),
            _ => break,
        }
        words.pop();
    }
    let (topic, revision, instruction) = match words.as_slice() {
        [] if !global => return Ok((None, json)),
        ["set", topic, rev, list, text] => (
            *topic,
            *rev,
            Instruction::Share {
                clients: clients(list)?,
                text: text.to_string(),
            },
        ),
        ["revoke", topic, rev] => (*topic, *rev, Instruction::Revoke),
        _ => return Err(USAGE.into()),
    };
    if !revision.bytes().all(|b| b.is_ascii_digit()) {
        return Err(USAGE.into());
    }
    let entry = Entry {
        topic: topic.into(),
        global,
        revision: revision.parse().map_err(|_| USAGE)?,
        instruction,
    };
    entry.validate()?;
    Ok((Some(entry), json))
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    if args == ["--help"] || args == ["-h"] {
        println!("{HELP}");
        return Ok(0);
    }
    let (edit, json) = parse(args)?;
    if edit.is_some() || !client::has_session_credential_env() {
        client::require_person_context("Editing guidance or reading it outside a session")?;
    }
    let folder = std::env::current_dir()
        .ok()
        .and_then(|d| d.into_os_string().into_string().ok())
        .ok_or("Open the project folder first.")?;
    let client = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&Request { folder, edit }).map_err(|_| USAGE)?;
    let (status, bytes) =
        shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20)).await?;
    if status == 404 {
        return Err("The running daemon does not support vapor guidance.".into());
    }
    let text = shared::answer(status, &bytes)?;
    let entries: Vec<Entry> = serde_json::from_slice(text.as_bytes())
        .map_err(|_| "Vapor could not read the guidance reply.")?;
    if json {
        println!("{}", shared::terminal_safe(&text));
    } else if entries.is_empty() {
        println!("No instructions to show.");
    } else {
        println!("Shared instructions grant no permission.");
        for entry in entries {
            let scope = if entry.global { "Global" } else { "Project" };
            let line = match entry.instruction {
                Instruction::Share { clients, text } => {
                    let names = clients
                        .iter()
                        .map(|c| c.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    format!("{names} · {text}")
                }
                Instruction::Revoke => "Revoked".into(),
            };
            println!(
                "{}",
                shared::terminal_safe(&format!(
                    "{scope} · {} · revision {} · {line}",
                    entry.topic, entry.revision
                ))
            );
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(args: &[&str]) -> Result<(Option<Entry>, bool), String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn scope_and_recipients_are_explicit() {
        assert_eq!(plan(&["--json"]).unwrap(), (None, true));
        let (Some(entry), true) = plan(&[
            "set",
            "release.test",
            "0",
            "claude,codex,agy",
            "Use a guest.",
            "--global",
            "--json",
        ])
        .unwrap() else {
            panic!("Expected an edit.");
        };
        assert!(entry.global);
        assert_eq!(
            entry.instruction,
            Instruction::Share {
                clients: clients("all").unwrap(),
                text: "Use a guest.".into()
            }
        );
        let (Some(remove), false) = plan(&["revoke", "release.test", "9"]).unwrap() else {
            panic!("Expected a revocation.");
        };
        assert!(!remove.global);
        assert_eq!(remove.instruction, Instruction::Revoke);
        for args in [
            &["--global"][..],
            &["set", "t", "0", "codex", "--global"],
            &["set", "t", "0", "codex", "x", "--global", "--global"],
            &["set", "t", "0", "claude,unknown", "x"],
            &["set", "t", "0", "agy,antigravity", "x"],
            &["set", "t", "+0", "all", "x"],
            &["set", "t", "0", "all", "x\nsecond"],
            &["set", "t", "0", "all", "x\u{202e}y"],
            &["revoke", "t", "0"],
            &["revoke", "t", "18446744073709551615"],
        ] {
            assert!(plan(args).is_err());
        }
    }
}
