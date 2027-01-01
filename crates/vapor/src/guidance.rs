// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::{VaporClient, client, shared};
use std::time::Duration;
use vapor_proto::{
    AccountId, ProviderKind,
    guidance::{Entry, Instruction, ROUTE, Request},
};

const HELP: &str = "\
Read instructions shared with Vapor sessions on this computer.

  vapor guidance [--for LOGIN] [--json]
  vapor guidance set TOPIC REV CLIENTS TEXT [--global] [--json]
  vapor guidance revoke TOPIC REV [--global] [--json]

  vapor guidance set release.tests 0 claude,codex,agy \"Use disposable guests for upgrades.\"

In your own terminal, use --for with a login ID from vapor harness ls to see
what a session on that login can read. Keep separate turns off future reads.
A project topic takes precedence over a global one for the same client.

Only you can edit guidance, outside sessions. Run vapor guidance to see both
scopes. Use 0 for a new topic or the listed revision to replace it. Choose
all or a comma-separated list of clients. This includes future logins unless
kept separate. Keep secrets out. Worktrees share project instructions.
Add --global to reach all projects. Read again after a change.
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

#[derive(Debug, PartialEq)]
enum Action {
    Read,
    Preview(AccountId),
    Edit(Entry),
}

fn parse(args: &[String]) -> Result<(Action, bool), String> {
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
        [] if !global => return Ok((Action::Read, json)),
        ["--for", id]
            if !global
                && !id.starts_with('-')
                && id.trim() == *id
                && vapor_proto::valid_display_text(id, 1024) =>
        {
            return Ok((Action::Preview(AccountId(id.to_string())), json));
        }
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
    Ok((Action::Edit(entry), json))
}

async fn exchange<F>(
    session_read: bool,
    mut send: impl FnMut() -> F,
) -> Result<(u16, Vec<u8>), String>
where
    F: Future<Output = Result<(u16, Vec<u8>), String>>,
{
    let (mut status, mut bytes) = send().await?;
    // [field.project] Only retry a read that overlapped a login switch.
    for delay in [100, 300, 600, 1000] {
        if !session_read || status != 425 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(delay)).await;
        (status, bytes) = send().await?;
    }
    Ok((status, bytes))
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    if args == ["--help"] || args == ["-h"] {
        println!("{HELP}");
        return Ok(0);
    }
    let (action, json) = parse(args)?;
    let session_read = action == Action::Read && client::has_session_credential_env();
    if !session_read {
        client::require_person_context("Editing or previewing guidance outside a session")?;
    }
    let previewing = matches!(action, Action::Preview(_));
    let (edit, preview) = match action {
        Action::Read => (None, None),
        Action::Preview(id) => (None, Some(id)),
        Action::Edit(entry) => (Some(entry), None),
    };
    let folder = std::env::current_dir()
        .ok()
        .and_then(|d| d.into_os_string().into_string().ok())
        .ok_or("Open the project folder first.")?;
    let client = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&Request {
        folder,
        edit,
        preview,
    })
    .map_err(|_| USAGE)?;
    let send = || shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20));
    let (status, bytes) = exchange(session_read, send).await?;
    if status == 404 {
        return Err("The running daemon does not support vapor guidance.".into());
    }
    if status == 422 {
        return Err("Use a matching CLI and daemon with support for guidance by login.".into());
    }
    if status == 204 && previewing {
        if json {
            println!("[]");
        } else {
            println!("This login is separate. Shared guidance is off.");
        }
        return Ok(0);
    }
    let text = shared::answer(status, &bytes)?;
    let entries: Vec<Entry> = serde_json::from_slice(text.as_bytes())
        .map_err(|_| "Vapor could not read the guidance reply.")?;
    if json {
        println!("{}", shared::terminal_safe(&text));
    } else if entries.is_empty() && previewing {
        println!("No shared instructions match this login and project.");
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

    fn plan(args: &[&str]) -> Result<(Action, bool), String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn scope_and_recipients_are_explicit() {
        assert_eq!(plan(&["--json"]).unwrap(), (Action::Read, true));
        let (Action::Edit(entry), true) = plan(&[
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
        let (Action::Edit(remove), false) = plan(&["revoke", "release.test", "9"]).unwrap() else {
            panic!("Expected a revocation.");
        };
        assert!(!remove.global);
        assert_eq!(remove.instruction, Instruction::Revoke);
        for args in [
            &["--for"][..],
            &["--for", ""],
            &["--for", "a\nb"],
            &["--for", "--json"],
            &["--for", "claude:a", "--global"],
            &["--for", "a", "revoke", "tests", "1"],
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

    #[test]
    fn preview_is_a_read_only_login_selection() {
        let preview = || Action::Preview(AccountId("codex:work".into()));
        assert_eq!(plan(&["--for", "codex:work"]).unwrap(), (preview(), false));
        assert_eq!(
            plan(&["--for", "codex:work", "--json"]).unwrap(),
            (preview(), true)
        );
    }

    // [field.project] A switch can resolve itself. Never replay edits or
    // turn a permission failure into a request for more access.
    #[tokio::test(start_paused = true)]
    async fn only_session_reads_wait_for_a_switch_and_the_wait_ends() {
        for (read, replies, expected) in [
            (true, &[425, 425, 200][..], 200),
            (true, &[425, 403], 403),
            (true, &[425; 5], 425),
            (false, &[425], 425),
            (true, &[422], 422),
        ] {
            let mut statuses = replies.iter();
            let send = || std::future::ready(Ok((*statuses.next().unwrap(), Vec::new())));
            assert_eq!(exchange(read, send).await.unwrap().0, expected);
            assert!(statuses.next().is_none());
        }
    }
}
