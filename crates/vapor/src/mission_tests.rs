// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::home::{Gap, MissionState};
use vapor_proto::missions::{Author, MissionRecord, Status, Worker};

/// Tuesday, 22 December 2026, 18:00 UTC.
const NOW: Secs = 1_797_962_400;

fn plan(args: &[&str], stdin: &str) -> Result<Plan, String> {
    let args: Vec<String> = args.iter().map(|a| (*a).into()).collect();
    parse(&args, NOW, || Ok(stdin.into()))
}

fn request(args: &[&str]) -> Request {
    match plan(args, "From standard input.") {
        Ok(Plan::Send { request, .. }) => request,
        other => panic!("{args:?}: {other:?}"),
    }
}

#[test]
fn each_command_asks_for_one_thing() {
    assert_eq!(request(&[]), Request::List { all: false });
    assert_eq!(request(&["list", "--all"]), Request::List { all: true });
    let mission = Some("Ship 0.8".to_owned());
    assert_eq!(
        request(&["show", "Ship", "0.8", "--log", "3"]),
        Request::Show {
            mission: mission.clone(),
            log: 3
        }
    );
    for (verb, act) in [
        ("pause", MissionAct::Pause),
        ("resume", MissionAct::Resume),
        ("archive", MissionAct::Archive),
        ("reopen", MissionAct::Reopen),
    ] {
        assert_eq!(request(&[verb]), Request::Set { mission: None, act });
    }
    let start = request(&[
        "worker",
        "start",
        "-",
        "--model",
        "sol",
        "--effort",
        "HIGH",
        "--mission",
        "Ship 0.8",
    ]);
    assert_eq!(
        start,
        Request::StartWorker {
            mission,
            brief: "From standard input.".into(),
            model: Some(Family::Sol),
            effort: Some(Effort::High),
        }
    );
    assert_eq!(
        request(&["worker", "tell", "w2", "Use", "SQLite."]),
        Request::TellWorker {
            mission: None,
            worker: "w2".into(),
            text: "Use SQLite.".into()
        }
    );
    assert_eq!(
        request(&["worker", "stop", "w2"]),
        Request::StopWorker {
            mission: None,
            worker: "w2".into()
        }
    );
    assert_eq!(
        plan(&["ask-question", "--text", "Which one?"], ""),
        Ok(Plan::Ask("Which one?".into()))
    );
}

#[test]
fn every_log_entry_has_its_own_key() {
    let log = |args: &[&str]| match request(args) {
        Request::Log {
            to,
            kind,
            text,
            key,
        } => ((to, kind, text), key),
        other => panic!("{other:?}"),
    };
    let (entry, key) = log(&["log", "Tests", "pass.", "--result"]);
    assert_eq!(entry, (None, EntryKind::Result, "Tests pass.".into()));
    let (entry, other) = log(&["log", "-", "--to", "Docs"]);
    let text = "From standard input.".to_owned();
    assert_eq!(entry, (Some("Docs".into()), EntryKind::Note, text));
    assert_ne!(key, other);
}

#[test]
fn an_edit_changes_what_it_names() {
    let edit = |args: &[&str]| match request(&[&["edit"], args].concat()) {
        Request::Edit { edit, .. } => edit,
        other => panic!("{other:?}"),
    };
    let day = 86_400;
    let next = NOW + 40 * 3_600;
    let schedule = |args: &[&str]| edit(args).schedule;
    assert_eq!(
        schedule(&["--every", "1d", "--next", "2026-12-24T06:00:00-04:00"]),
        Some(Schedule::Every { secs: day, next })
    );
    assert_eq!(
        schedule(&["--every", "2w"]),
        Some(Schedule::Every {
            secs: 14 * day,
            next: NOW + 14 * day
        })
    );
    assert_eq!(schedule(&["--every", "off"]), Some(Schedule::Off));
    let all = edit(&["--brief-stdin", "--workers", "2", "--models", "opus, Sol"]);
    assert_eq!(all.brief.as_deref(), Some("From standard input."));
    assert_eq!(all.max_workers, Some(2));
    assert_eq!(all.models, Some(vec![Family::Opus, Family::Sol]));
    assert_eq!(edit(&["--models", "all"]).models, Some(Vec::new()));
    assert_eq!((all.title, all.folder, all.schedule), (None, None, None));
    let limit = |fuel| edit(&["--limit", fuel]).limit;
    assert_eq!(limit("1,500"), Some(Limit::Fuel(1_500)));
    assert_eq!((limit("off"), all.limit), (Some(Limit::Off), None));
}

#[test]
fn a_wrong_command_says_what_to_write() {
    for (args, say) in [
        (&["log"][..], "Write what to add"),
        (&["log", "a", "--result", "--problem"], "not both"),
        (&["log", "a", "--to"], "Write a value after --to"),
        (&["show", "--all"], "Unknown option --all"),
        (&["show", "--log", "many"], "Write a whole number"),
        (&["worker", "start"], "Write what the worker should do"),
        (&["worker", "tell", "w2"], "Write what to tell"),
        (&["worker", "stop", "w2", "--model", "sol"], "new worker"),
        (&["worker", "start", "a", "--model", "gpt"], "called gpt"),
        (&["worker"], "worker start"),
        (&["edit"], "Say what to change"),
        (&["edit", "--every", "daily"], "30m, 12h, 1d"),
        (&["edit", "--limit", "$5"], "a whole number of fuel"),
        (&["edit", "--limit", "-5"], "a whole number of fuel"),
        (&["edit", "--limit", "10,5"], "a whole number of fuel"),
        (&["edit", "--every", "1d", "--next", "9am"], "2026-12-24T"),
        (
            &["edit", "--next", "2026-12-24T06:00:00Z"],
            "together with --every",
        ),
        (&["dance"], "Unknown command dance"),
    ] {
        let error = plan(args, "").unwrap_err();
        assert!(error.contains(say), "{args:?}: {error}");
    }
    let json = plan(&["edit", "--brief-stdin"], "{\"title\": \"Old\"}");
    assert!(json.unwrap_err().contains("not as JSON"));
}

#[test]
fn each_command_from_before_names_what_replaces_it() {
    for old in [
        "setup",
        "chat",
        "create",
        "passes",
        "migrate",
        "wake",
        "end",
        "signal",
        "grant",
        "spare",
        "pool",
        "share",
        "forum-claim-id",
        "forum-claim",
        "forum-claim-show",
        "checkpoint",
        "command",
        "keep",
        "kept",
        "prompt",
        "limits",
        "start",
        "request",
    ] {
        let error = plan(&[old, "--json-stdin"], "").unwrap_err();
        assert!(error.starts_with(&format!("vapor mission {old} is gone. ")));
        for named in error.split("vapor mission ").skip(2) {
            let verb = named.split([' ', '.']).next().unwrap();
            assert!(plan(&[verb, "x"], "").is_ok(), "{error}");
        }
    }
}

#[test]
fn what_a_mission_used_stands_beside_its_limit() {
    let some = MissionFuel {
        week: 380,
        all: 940,
        ..MissionFuel::default()
    };
    // Nothing that it did has a price.
    let none = MissionFuel {
        gap: Some(Gap::Week),
        ..MissionFuel::default()
    };
    let says = |limit, fuel| used(limit, fuel).unwrap_or_default();
    assert_eq!(
        says(None, Some(some)),
        "Used 380 fuel in 7 days, 940 in all"
    );
    assert_eq!(
        says(Some(500), Some(some)),
        "Used 380 of 500 fuel in 7 days, 940 in all"
    );
    for unknown in [None, Some(none)] {
        assert_eq!(says(Some(500), unknown), "At most 500 fuel in 7 days");
        assert_eq!(says(None, unknown), "");
    }
}

#[test]
fn a_mission_reads_from_top_to_bottom() {
    let entry = |seq, author, kind, session: Option<&str>, text: &str| Entry {
        seq,
        at: NOW - 60 * (10 - seq),
        author,
        kind,
        text: text.into(),
        session: session.map(Into::into),
        key: None,
    };
    let shown = Shown {
        mission: MissionRecord {
            id: "m-0a1b2c3d".into(),
            title: "Ship 0.8".into(),
            brief: "Ship the new version.\nThen write the notes.\n".into(),
            folder: "/src/vapor".into(),
            status: Status::Active,
            status_line: "One worker fixes two tests.".into(),
            done: false,
            check_at: Some(NOW + 1_200),
            every_secs: Some(86_400),
            run_at: Some(NOW + 40 * 3_600),
            chat: None,
            max_workers: 4,
            models: Vec::new(),
            limit: Some(1_500),
            read_to: 3,
            last_line: 3,
            revision: 9,
            brief_revision: 1,
            created: NOW - 9_000,
            updated: NOW,
        },
        state: MissionState::Working,
        fuel: Some(MissionFuel {
            week: 380,
            all: 2_940,
            gap: Some(Gap::All),
        }),
        workers: vec![
            Worker {
                name: "w1".into(),
                model: Family::Sol,
                effort: Some(Effort::High),
                brief: "\nFix the tests.\nBoth.".into(),
                waits: None,
                session: Some("m-0a1b2c3d-w1".into()),
                state: Some(SessionState::Working),
            },
            Worker {
                name: "w2".into(),
                model: Family::Opus,
                effort: None,
                brief: "Write the notes.".into(),
                waits: Some("waits for w1".into()),
                session: None,
                state: None,
            },
        ],
        log: vec![
            entry(1, Author::Person, EntryKind::Brief, None, "Ship it."),
            entry(2, Author::Manager, EntryKind::Decision, None, "Started w1."),
            entry(
                3,
                Author::Worker,
                EntryKind::Result,
                Some("m-0a1b2c3d-w1"),
                "One test\nis left.",
            ),
        ],
    };
    assert_eq!(
        show(&shown, NOW, 0),
        "\
Ship 0.8
m-0a1b2c3d  1 worker, check in 20m
/src/vapor
A worker starts every 1d, next Thu 10am
Used 380 of 1,500 fuel in 7 days, at least 2,940 in all
One worker fixes two tests.

Workers
  w1  Sol high, working: Fix the tests.
  w2  Opus, waits for w1: Write the notes.

Brief
  Ship the new version.
  Then write the notes.

Log
  1  9m  person wrote the brief
  2  8m  manager decision
     Started w1.
  3  7m  w1 result
     One test
     is left."
    );
    let list = |shown| {
        let missions = vec![shown];
        let list = Request::List { all: false };
        words(&list, &Reply::Missions { missions }, NOW, 0)
    };
    let row = "m-0a1b2c3d  Ship 0.8  1 worker, check in 20m";
    assert_eq!(list(shown.clone()), row);
    // No login has room, or the mission is at its limit.
    let until = Some(NOW + 30 * 3_600);
    let waits = Shown {
        state: MissionState::WaitingForUsage { until },
        ..shown
    };
    let row = "m-0a1b2c3d  Ship 0.8  waits until Thu 12am, check in 20m";
    assert_eq!(list(waits), row);
}
