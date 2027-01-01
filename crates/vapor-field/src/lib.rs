// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Project identity, input checks, and output shared by both Field commands.

#![forbid(unsafe_code)]

mod coordination;
pub use coordination::{conflict_message, conflict_reply};
pub mod stats;
pub use vapor_store::field::stats::enabled as stats_enabled;
pub mod verification;
pub use verification::{check_fence, pin_checks, require_checks};

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use vapor_os::time::{parse_rfc3339_to_unix_secs, rfc3339};
use vapor_proto::field::{
    Action, Board, BoardProject, Change, Draft, Kind, MatchReason, ProjectSource, Query,
    Reservation, Reserve, Status, chapter_id, valid_id,
};

/// A Git project spans worktrees. Other folders stay separate.
pub fn project(folder: &str) -> Option<String> {
    let folder = Path::new(folder);
    if !folder.is_absolute() || !folder.is_dir() {
        return None;
    }
    match vapor_os::paths::repository(folder) {
        Some(repo) => Some(format!("git:{}", repo.to_str()?)),
        None => Some(format!("dir:{}", folder.canonicalize().ok()?.to_str()?)),
    }
}

/// Compare the project keys used by storage without printing a private path.
pub fn board_project(key: &str, source: ProjectSource) -> BoardProject {
    let mut id = format!("{:x}", Sha256::digest(key.as_bytes()));
    id.truncate(12);
    BoardProject { id, source }
}

/// Apply the same privacy checks before either command stores a record.
pub fn check_draft(draft: &Draft) -> Result<(), String> {
    draft.check()?;
    for value in [
        Some(&draft.text),
        Some(&draft.topic),
        draft.file.as_ref(),
        // A chapter fingerprint looks like a private value. The caller must
        // verify the exact chapter before accepting its ID.
        draft.source.as_ref().filter(|s| !chapter_id(s)),
    ]
    .into_iter()
    .flatten()
    {
        check_value(value)?;
    }
    Ok(())
}

fn check_value(value: &str) -> Result<(), String> {
    if vapor_core::secrets::redact_secrets(value) != value
        || vapor_store::scrub_text_secrets(value).1 > 0
    {
        return Err("Leave private values out of shared records.".into());
    }
    Ok(())
}

pub fn check_action(action: &Action) -> Result<(), String> {
    action.check()?;
    match action {
        Action::Write(draft) => check_draft(draft)?,
        Action::Reserve(batch) => {
            check_draft(&batch.draft(&batch.files[0]))?;
            for extra in batch
                .files
                .iter()
                .skip(1)
                .chain(&batch.key)
                .chain(&batch.worker)
            {
                check_value(extra)?;
            }
        }
        Action::Renew(change) | Action::Finish(change) => {
            if let Some(key) = &change.key {
                check_value(key)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub const HELP: &str = "\
Read this project's decisions and reservations in Vapor Field. You can also use vapor board.

  vapor field [--file PATH] [--topic TOPIC] [--history]
  vapor field status [--file PATH ...] [--kind KIND] [--notes N] [--next TOKEN | --after TOKEN]
  vapor field stats [--days N] [--storage]
  vapor field ask QUESTION [--file PATH] [--related]
  vapor field find [TEXT] [--since DATE] [--until DATE] [--session ID]
  vapor field note TOPIC TEXT [--file PATH] [--source ID_OR_URL]
  vapor field decide TOPIC TEXT [--file PATH] [--source ID_OR_URL] [--replaces NUMBER]
  vapor field work TOPIC TEXT --file PATH [--file PATH ...] [--worker NAME] [--key KEY]
  vapor field renew NUMBER:REV ... [--key KEY]
  vapor field done NUMBER:REV ... [--key KEY]
  vapor field done NUMBER
  vapor field checks [ID] [--file PATH] [--history | --review]
  vapor field replay ID [--diagnostic] [--json] -- COMMAND

Checks read .vapor/checks.json. Review the tests before running a command.
A replay replaces the shared result when it starts. Use --diagnostic to run
the tests without saving a result. Only a recorded replay from a terminal
outside a session can satisfy a required check.

  vapor field find --file src/parser.rs
  vapor field decide retries \"When should uploads retry? Wait for the lock.\"
  vapor field ask \"When should uploads retry?\"

Worktrees share a board on this computer. Outside Git, each folder has its own.
A Vapor session uses its starting project. Paths are relative to the project root.
Use short lowercase topics such as parser.retries. Write one line per record.
A replacement needs the current number. Only you can replace a terminal decision.
Reserve up to 32 files together. Files stay writable. Renew before the hour
ends with the numbers and revisions you received. Use the latest revisions
to release them. A bare number works only before renewal and without a key.
Use the spelling tracked by Git. Only work and status take multiple paths.
Repeat a key only to retry the same request. A work or renew retry fails if
any reservation ended. Check ended and expires on every entry before editing.
Workers in one session share authority. Pick one to manage reservations.
Use vapor work for requests and reviews.

Status shows reservations, decisions, and five notes. Repeat the same filters
with --next for another page or --after for changes since a complete read.
Stats reports local counts for 1 to 30 days (default 7). Add --storage to
count records and text bytes across this project's history. VAPOR_FIELD_STATS=0
or DO_NOT_TRACK=1 skips counting. No queries, file names, or text go into counts.

Ask suggests up to three distinct decision texts. When matches cover only some words
or the list is empty, add --related to follow a phrase in notes on one topic.
With find or no subcommand, use --file, --topic, --source, --session,
--kind decision|note|work, --since, --until, --history, and --page N.
Dates are UTC days or RFC 3339 times.
--until shows the board before that time. --history includes past decisions and reservations.
Use find to search chapter summaries too. A topic narrows chapters to citations.
For a file, find includes citations and labels other mentions of the path.
Use a chapter's ch- ID or an HTTPS link without a query string as --source.
Vapor saves the reference and never opens the URL. Add --json to any command.";

const USAGE: &str = "See vapor field --help for the commands and their options.";

fn time(s: &str) -> Result<u64, String> {
    let seconds = if s.len() == 10 {
        parse_rfc3339_to_unix_secs(&format!("{s}T00:00:00Z"))
    } else {
        parse_rfc3339_to_unix_secs(s)
    };
    seconds.ok_or_else(|| "Use a UTC date such as 2026-01-31 or an RFC 3339 time.".into())
}

fn id(s: &str) -> Result<u64, String> {
    s.parse()
        .ok()
        .filter(|n| valid_id(*n))
        .ok_or_else(|| "Give an entry number from vapor field.".into())
}

pub fn parse(args: &[String]) -> Result<(Action, bool), String> {
    let mut args = args.iter().map(String::as_str);
    let mut options = BTreeMap::new();
    let mut words = Vec::new();
    let mut files = Vec::new();
    while let Some(arg) = args.next() {
        let value = match arg {
            "--history" | "--json" | "--related" | "--storage" => "",
            "--topic" | "--file" | "--since" | "--until" | "--source" | "--page" | "--session"
            | "--replaces" | "--kind" | "--notes" | "--key" | "--worker" | "--days" | "--next"
            | "--after" => args.next().filter(|s| !s.starts_with('-')).ok_or(USAGE)?,
            _ if arg.starts_with('-') => return Err(USAGE.into()),
            _ => {
                words.push(arg);
                continue;
            }
        };
        if arg == "--file" {
            files.push(value.to_string());
        } else if options.insert(arg, value).is_some() {
            return Err(USAGE.into());
        }
    }
    let json = options.remove("--json").is_some();
    if files.len() > 1 && !matches!(words.first(), Some(&"work" | &"status")) {
        return Err(USAGE.into());
    }
    let file = files.first().cloned();
    let source = options.remove("--source").map(str::to_owned);
    let kind = |s| match s {
        Some("note") => Ok(Some(Kind::Note)),
        Some("decision") => Ok(Some(Kind::Decision)),
        Some("work") => Ok(Some(Kind::Work)),
        None => Ok(None),
        Some(_) => Err(USAGE),
    };
    let number = |value: Option<&str>, default| match value {
        Some(n) => n.parse::<u32>().map_err(|_| USAGE),
        None => Ok(default),
    };
    let action = match words.as_slice() {
        ["ask", words] if source.is_none() => {
            let mut q = Query::ask((*words).into(), file)?;
            q.related = options.remove("--related").is_some();
            Action::Read(q)
        }
        ["status"] if source.is_none() => Action::Status(Status {
            files,
            notes: number(options.remove("--notes"), Status::default().notes)?,
            kind: kind(options.remove("--kind"))?,
            after: options.remove("--after").map(str::to_owned),
            next: options.remove("--next").map(str::to_owned),
        }),
        ["stats"] if source.is_none() && file.is_none() => Action::Stats {
            days: number(options.remove("--days"), 7)?,
            storage: options.remove("--storage").is_some(),
        },
        [] | ["find"] | ["find", _] => {
            let kind = kind(options.remove("--kind"))?;
            let page = match options.remove("--page") {
                Some(s) => s
                    .parse::<u32>()
                    .ok()
                    .and_then(|p| p.checked_sub(1))
                    .ok_or(USAGE)?,
                None => 0,
            };
            let q = Query {
                source,
                kind,
                page,
                chapters: !words.is_empty(),
                topic: options.remove("--topic").map(str::to_owned),
                session: options.remove("--session").map(str::to_owned),
                history: options.remove("--history").is_some(),
                since: options
                    .remove("--since")
                    .map(time)
                    .transpose()?
                    .unwrap_or(0),
                until: options.remove("--until").map(time).transpose()?,
                ..Query::find(words.get(1).copied().unwrap_or_default().to_owned(), file)
            };
            Action::Read(q)
        }
        ["done", number]
            if file.is_none()
                && source.is_none()
                && !number.contains(':')
                && !options.contains_key("--key") =>
        {
            Action::Done(id(number)?)
        }
        [verb @ ("done" | "renew"), numbers @ ..] if file.is_none() && source.is_none() => {
            let targets = numbers
                .iter()
                .map(|pair| {
                    let (n, rev) = pair
                        .split_once(':')
                        .ok_or("Give each reservation as NUMBER:REV, such as 4:1.")?;
                    Ok::<_, String>(Reservation {
                        id: id(n)?,
                        revision: id(rev)?,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let change = Change {
                targets,
                key: options.remove("--key").map(str::to_owned),
            };
            if *verb == "done" {
                Action::Finish(change)
            } else {
                Action::Renew(change)
            }
        }
        ["work", topic, text]
            if files.len() > 1
                || options.contains_key("--worker")
                || options.contains_key("--key") =>
        {
            Action::Reserve(Reserve {
                files,
                topic: (*topic).into(),
                text: (*text).into(),
                source,
                worker: options.remove("--worker").map(str::to_owned),
                key: options.remove("--key").map(str::to_owned),
            })
        }
        [verb, topic, text] => {
            let kind = match *verb {
                "note" => Kind::Note,
                "decide" => Kind::Decision,
                "work" => Kind::Work,
                _ => return Err(USAGE.into()),
            };
            let draft = Draft {
                kind,
                file,
                source,
                topic: (*topic).into(),
                text: (*text).into(),
                replaces: options.remove("--replaces").map(id).transpose()?,
            };
            Action::Write(draft)
        }
        _ => return Err(USAGE.into()),
    };
    if !options.is_empty() {
        return Err(USAGE.into());
    }
    action.check()?;
    Ok((action, json))
}

pub fn render(board: &Board, page: u32, suggest: bool, command: &str) -> String {
    let mut out = String::from("Vapor Field");
    if let Some(project) = &board.project {
        let source = match project.source {
            ProjectSource::SessionStart => "session start",
            ProjectSource::CurrentFolder => "current folder",
        };
        let _ = write!(out, " · project {} ({source})", project.id);
    }
    if let Some(report) = &board.stats {
        return format!("{out}\n{}", stats::render(report));
    }
    if board.replayed {
        out.push_str(
            "\nRetry of a completed request. Showing the same entries at their current revisions.",
        );
    }
    if let Some(status) = &board.status {
        coordination::status(board, status, &mut out);
    } else if suggest {
        if board.entries.is_empty() {
            return format!("{out}\nNo related decision found. Try {command} find with a keyword.");
        }
        out.push_str(
            "\nSuggested decisions. Check each against the current project before using it.",
        );
    } else if board.entries.is_empty()
        && board.chapters.is_empty()
        && board.request_impact.is_empty()
    {
        let _ = write!(
            out,
            "\nNo matches. Run {command} --help for ways to search or add a note."
        );
    }
    for entry in board.entries.iter().filter(|_| board.status.is_none()) {
        let d = &entry.draft;
        if d.kind == Kind::Work {
            let _ = write!(
                out,
                "\n\nReservation #{}:{}  {}",
                entry.id,
                entry.revision.unwrap_or(1),
                d.topic
            );
        } else {
            let _ = write!(out, "\n\n#{}  {}  {}", entry.id, d.kind.name(), d.topic);
        }
        if let Some(hit) = board.matches.iter().find(|hit| hit.id == entry.id) {
            match hit.reason {
                MatchReason::Exact => out.push_str("  · exact match"),
                MatchReason::Title => out.push_str("  · question matches"),
                MatchReason::Words => {
                    let _ = write!(out, "  · {} matching words", hit.matched_words);
                }
                MatchReason::RelatedNote => {
                    out.push_str("  · phrase found in a note on this topic")
                }
            }
        }
        let _ = write!(
            out,
            "\n  {}\n  {}  {}",
            d.text,
            rfc3339(entry.at),
            entry.session.as_deref().unwrap_or("local terminal")
        );
        if let Some(worker) = &entry.worker {
            let _ = write!(out, " ({worker})");
        }
        if let Some(id) = d.replaces {
            let _ = write!(out, "  replaces #{id}");
        }
        if let Some(end) = entry.ended {
            let _ = write!(out, "  ended {}", rfc3339(end));
        } else if let Some(end) = entry.expires {
            let _ = write!(out, "  until {}", rfc3339(end));
        }
        for link in [d.file.as_ref(), d.source.as_ref()].into_iter().flatten() {
            let _ = write!(out, "\n  {link}");
        }
    }
    for impact in &board.request_impact {
        let topic = &impact.topic;
        if !vapor_proto::field::valid_topic(topic) || impact.requests == 0 {
            continue;
        }
        let plural = if impact.requests == 1 { "" } else { "s" };
        let _ = write!(
            out,
            "\n\n{topic} · {} open request{plural}",
            impact.requests
        );
        if impact.stale > 0 {
            let verb = if impact.stale == 1 { "cites" } else { "cite" };
            let _ = write!(out, "\n  {} {verb} a replaced decision.", impact.stale);
        }
        if impact.checks > 0 {
            let verb = if impact.checks == 1 {
                "requires"
            } else {
                "require"
            };
            let _ = write!(out, "\n  {} {verb} the check.", impact.checks);
        }
        if command == "vapor field" {
            let _ = write!(
                out,
                "\n  Find requests you can read with vapor work find {topic}"
            );
        }
    }
    for citation in &board.chapters {
        let c = &citation.chapter;
        let label = if citation.file_mention {
            "File mention in chapter"
        } else {
            "Chapter"
        };
        let _ = write!(
            out,
            "\n\n{label} {}  {}\n  {}\n  {}  {}\n  {}",
            c.number,
            c.title,
            c.summary,
            rfc3339(c.at),
            c.session,
            citation.source
        );
    }
    if board.more && board.status.is_none() {
        let _ = write!(out, "\n\nFor more, use --page {}.", u64::from(page) + 2);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // [field.project]
    #[test]
    fn a_board_identifies_the_project_even_when_there_are_no_matches() {
        let mut answer = serde_json::json!({
            "entries": [], "chapters": [], "more": false,
            "project": {"id": "1030abcd5678", "source": "session_start"}
        });
        let board = |v: &serde_json::Value| serde_json::from_value::<Board>(v.clone()).unwrap();
        for suggest in [false, true] {
            let text = render(&board(&answer), 0, suggest, "vapor field");
            assert!(text.starts_with("Vapor Field · project 1030abcd5678 (session start)\n"));
        }
        answer["project"]["source"] = "current_folder".into();
        assert!(
            render(&board(&answer), 0, false, "vapor-field")
                .starts_with("Vapor Field · project 1030abcd5678 (current folder)\n")
        );
        // A reply from an earlier daemon does not identify the board.
        answer.as_object_mut().unwrap().remove("project");
        assert!(render(&board(&answer), 0, false, "vapor field").starts_with("Vapor Field\n"));
    }

    // [field.project] [work.request]
    #[test]
    fn only_a_valid_topic_can_suggest_a_request_lookup() {
        use vapor_proto::field::RequestImpact;
        let mut board = Board::default();
        board.request_impact.push(RequestImpact {
            topic: "upload.retry".into(),
            requests: 2,
            stale: 1,
            checks: 2,
        });
        let text = render(&board, 0, false, "vapor field");
        assert!(
            text.contains("2 open requests")
                && text.contains("1 cites")
                && text.contains("2 require")
        );
        assert!(text.contains("vapor work find upload.retry") && !text.contains("No matches"));
        assert!(!render(&board, 0, false, "vapor-field").contains("vapor work find"));
        board.request_impact[0].topic = "x;echo bad".into();
        assert!(!render(&board, 0, false, "vapor field").contains("echo bad"));
        let previous: Board =
            serde_json::from_str(r#"{"entries":[],"chapters":[],"more":false}"#).unwrap();
        assert!(previous.request_impact.is_empty());
    }

    fn cli(words: &[&str]) -> Result<(Action, bool), String> {
        parse(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn searches_a_half_open_interval_and_checks_every_option() {
        let (Action::Read(q), true) = cli(&[
            "find",
            "wait",
            "--file",
            "src/parser.rs",
            "--since",
            "2026-01-31",
            "--until",
            "2026-02-01T01:00:00+01:00",
            "--history",
            "--json",
        ])
        .unwrap() else {
            panic!()
        };
        assert!(q.history && q.chapters);
        assert_eq!(q.until, Some(q.since + 86400));
        assert_eq!(q.file.as_deref(), Some("src/parser.rs"));
        assert_eq!(q.words, "wait");
        for bad in [
            &["find", "--until", "2026-02-29"][..],
            &["find", "--since", "2026-+1-01"],
            &["--until", "2026-12-01T+1:30:00Z"],
            &["--page", "0"],
            &["--topic", "UPPER"],
            &["--file", "../app.rs"],
            &["work", "retry", "change"],
            &["note", "retry", "save", "--history"],
            &["done", "1", "--file", "a"],
            &["--file", "a", "--file", "b"],
            &["--until", "--json"],
            &["note", "a", "b", "--source", "https://a.example/?x=1"],
            &["--source", "https://a@b.example"],
            &["--source", "file:///tmp/item"],
            &["select", "old"],
            &["note", "a", "b", "--replaces", "1"],
        ] {
            assert!(cli(bad).is_err(), "{bad:?}");
        }
    }

    // [field.project]
    #[test]
    fn questions_can_scope_a_file_and_follow_matching_notes() {
        let ask = |args: &[&str]| cli(&[&["ask"][..], args].concat());
        let (Action::Read(q), true) = ask(&["Retry uploads?", "--file", "u.rs", "--json"]).unwrap()
        else {
            panic!()
        };
        assert!(q.suggest && !q.chapters && !q.history);
        assert_eq!(q.kind, Some(Kind::Decision));
        assert_eq!(q.file.as_deref(), Some("u.rs"));
        assert_eq!(q.words, "Retry uploads?");
        assert!(
            matches!(ask(&["retry uploads", "--related"]), Ok((Action::Read(q), false)) if q.related)
        );
        for bad in [
            &[][..],
            &[""],
            &["Retry", "uploads?"],
            &["upload", "--file", "../a"],
            &["upload", "--history"],
            &["upload", "--kind", "decision"],
            &["upload", "--page", "1"],
            &["upload", "--topic", "upload"],
            &["upload", "--source", "https://example.org"],
            &["upload", "--since", "2026-01-31"],
            &["upload", "--until", "2026-01-31"],
            &["upload", "--session", "agent"],
            &["upload", "--replaces", "1"],
        ] {
            assert!(ask(bad).is_err(), "{bad:?}");
        }
        let (Action::Read(q), false) = cli(&["find", "ask"]).unwrap() else {
            panic!()
        };
        assert!(q.chapters && !q.suggest);
        assert_eq!(q.words, "ask");
    }

    // [field.project]
    #[test]
    fn new_commands_reject_mixed_actions_and_malformed_revisions() {
        assert!(matches!(cli(&["done", "1"]), Ok((Action::Done(1), false))));
        assert!(matches!(
            cli(&["work", "t", "do", "--file", "a"]),
            Ok((Action::Write(_), false))
        ));
        assert!(matches!(
            cli(&["work", "t", "do", "--file", "a", "--file", "b"]),
            Ok((Action::Reserve(_), false))
        ));
        assert!(
            matches!(cli(&["renew","7:3","8:1"]), Ok((Action::Renew(c),false)) if c.targets[0].revision == 3)
        );
        assert!(
            matches!(cli(&["status","--file","a","--notes","0"]), Ok((Action::Status(q),false)) if q.notes==0)
        );
        assert!(matches!(
            cli(&["stats"]),
            Ok((
                Action::Stats {
                    days: 7,
                    storage: false
                },
                false
            ))
        ));
        for bad in [
            &["status", "--notes", "26"][..],
            &["status", "--next", "x", "--after", "y"],
            &["work", "t", "do", "--worker", "abc"],
            &["work", "t", "do", "--file", "a", "--file", "a"],
            &[
                "work",
                "t",
                "do",
                "--file",
                "a",
                "--key",
                "a",
                "--replaces",
                "1",
            ],
            &["renew", "1"],
            &["renew", "1:0"],
            &["renew", "2:1", "2:2"],
            &["done", "1:1:1"],
            &["done", "1:1", "--file", "a"],
            &["note", "t", "do", "--key", "abc"],
            &["stats", "--days", "0"],
            &["stats", "--topic", "secret"],
            &["find", "--related"],
        ] {
            assert!(cli(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn changing_a_decision_requires_its_number() {
        let (Action::Write(draft), false) = cli(&[
            "decide",
            "parser.retries",
            "Stop after three",
            "--replaces",
            "72",
        ])
        .unwrap() else {
            panic!()
        };
        assert_eq!(draft.replaces, Some(72));
        assert_eq!(draft.kind, Kind::Decision);
        assert!(cli(&["done", "18446744073709551615"]).is_err());
    }
}
