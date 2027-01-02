// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
        Ok(Plan::Send { request, .. }) => *request,
        other => panic!("{args:?}: {other:?}"),
    }
}

// [missions.list] A service update can leave its local address unbound for ten seconds.
#[tokio::test(start_paused = true)]
async fn reconnect_reads_after_an_update() {
    use std::io::ErrorKind::ConnectionRefused;
    use tokio::time::Instant;

    let local = DaemonEndpoint::parse(crate::client::DEFAULT_DAEMON_URL).unwrap();
    let show = request(&["show", "m-12345678", "--log", "50"]);
    let list = request(&["list", "--json"]);
    for (read, session, following) in [
        (&show, true, false),
        (&list, true, false),
        (&show, false, true),
    ] {
        let began = Instant::now();
        let gap = Duration::from_secs(10);
        let reply = exchange(read, Some(&local), session, following, |wait| async move {
            if began.elapsed() < gap {
                return Err(RequestFailure::Connect(ConnectionRefused.into()));
            }
            assert!(wait <= Duration::from_secs(20) - gap);
            Ok((200, b"snapshot".to_vec()))
        })
        .await;
        assert_eq!(reply, Ok((200, b"snapshot".to_vec())));
        assert!(began.elapsed() < Duration::from_secs(20));
    }
}

#[tokio::test(start_paused = true)]
async fn reconnect_stops_at_the_deadline() {
    let local = DaemonEndpoint::parse(crate::client::DEFAULT_DAEMON_URL).unwrap();
    let began = tokio::time::Instant::now();
    let reply = exchange(&request(&["list"]), Some(&local), true, false, |_| async {
        Err(RequestFailure::Connect(
            std::io::ErrorKind::ConnectionRefused.into(),
        ))
    })
    .await;
    assert!(reply.is_err());
    assert!((Duration::from_secs(10)..=Duration::from_secs(20)).contains(&began.elapsed()));
}

// [missions.list] A write and a read share the same POST route.
#[tokio::test(start_paused = true)]
async fn reconnect_never_replays_an_edit_or_a_request_that_reached_the_daemon() {
    use std::io::ErrorKind::{ConnectionRefused, PermissionDenied};
    let local = DaemonEndpoint::parse(crate::client::DEFAULT_DAEMON_URL).unwrap();
    let other = DaemonEndpoint::parse("http://127.0.0.1:12345").unwrap();
    let read = request(&["show"]);
    let write = request(&["pause", "m-12345678"]);
    let refused = || RequestFailure::Connect(ConnectionRefused.into());
    let began = tokio::time::Instant::now();
    for (request, endpoint, session, failure) in [
        (&write, &local, true, refused()),
        (&read, &local, false, refused()),
        (&read, &other, true, refused()),
        (
            &read,
            &local,
            true,
            RequestFailure::Connect(PermissionDenied.into()),
        ),
        (
            &read,
            &local,
            true,
            RequestFailure::Other("Connection refused after write".into()),
        ),
    ] {
        let mut first = Some(Err(failure));
        let result = exchange(request, Some(endpoint), session, false, |_| {
            std::future::ready(first.take().expect("unexpected replay"))
        })
        .await;
        assert!(result.is_err());
    }
    for status in [401, 403, 503] {
        let mut first = Some(Ok((status, Vec::new())));
        let reply = exchange(&read, Some(&local), true, false, |_| {
            std::future::ready(first.take().expect("unexpected replay"))
        })
        .await;
        assert_eq!(reply, Ok((status, Vec::new())));
    }
    assert_eq!(began.elapsed(), Duration::ZERO);
}

// [missions.stop]
#[test]
fn a_finding_and_its_receiving_mission_have_separate_requests() {
    let record = request(&[
        "finding",
        "retry",
        "--priority",
        "P1",
        "--title",
        "Lost reply",
        "--state",
        "reported",
        "--detail",
        "Retry once.",
        "--mission",
        "m-audit",
        "--json",
    ]);
    assert_eq!(
        serde_json::to_value(record).unwrap(),
        serde_json::json!({
            "do":"arrange", "mission":"m-audit", "action":{
                "do":"finding","key":"retry","priority":"P1","title":"Lost reply",
                "state":"reported","detail":"Retry once."
            }
        })
    );
    assert_eq!(
        request(&[
            "take",
            "retry",
            "pause",
            "--from",
            "m-audit",
            "--mission",
            "m-fix"
        ]),
        Request::Take {
            from: "m-audit".into(),
            mission: Some("m-fix".into()),
            replace_owner: None,
            keys: vec!["retry".into(), "pause".into()]
        }
    );
    assert!(matches!(
        request(&["take", "retry", "--from", "m-audit", "--replace-owner", "m-fix", "--mission", "m-next"]),
        Request::Take { replace_owner: Some(old), .. } if old == "m-fix"
    ));
    for args in [
        &["take", "retry"][..],
        &["take", "--from", "m-audit"],
        &["take", "retry", "retry", "--from", "m-audit"],
        &[
            "finding",
            "retry",
            "--state",
            "transferred",
            "--detail",
            "No receipt.",
        ],
        &["finding", "retry", "--state", "verified"],
        &[
            "finding",
            "retry",
            "--state",
            "complete",
            "--detail",
            "Not tested",
        ],
        &[
            "finding",
            "retry",
            "--state",
            "open",
            "--detail",
            "Check",
            "--priority",
            "P7",
        ],
    ] {
        assert!(plan(args, "").is_err(), "{args:?}");
    }
}

proptest::proptest! {
    // [missions.stop] A handoff cannot lose a key or switch owners when
    // options appear among the keys. A duplicate invalidates the batch.
    #[test]
    fn a_handoff_preserves_the_named_findings(
        prefix in "[A-Za-z0-9][A-Za-z0-9._-]{0,42}",
        count in 1usize..=129,
        offset in 0usize..=129,
    ) {
        let keys: Vec<_> = (0..count).map(|n| format!("{prefix}-{n}")).collect();
        let split = offset.min(count);
        let mut args = vec!["take"];
        args.extend(keys[..split].iter().map(String::as_str));
        args.extend(["--mission", "m-next", "--from", "m-report", "--replace-owner", "m-fix"]);
        args.extend(keys[split..].iter().map(String::as_str));
        if count <= 128 {
            let expected = Request::Take {
                mission: Some("m-next".into()),
                from: "m-report".into(),
                replace_owner: Some("m-fix".into()),
                keys: keys.clone(),
            };
            proptest::prop_assert_eq!(request(&args), expected);
        } else {
            proptest::prop_assert!(plan(&args, "").is_err());
        }
        args.push(&keys[offset % count]);
        proptest::prop_assert!(plan(&args, "").is_err());
    }
}

// [missions.start-once]
#[test]
fn shepherd_mission_sends_the_preview_and_an_old_daemon_cannot_drop_the_schedule() {
    let mut args: Vec<String> = [
        "--json",
        "--model",
        "neon",
        "--every",
        "45m",
        "--instructions-stdin",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let read = || Ok("Report the build volume.".into());
    let Plan::Preview(text) = shepherd_plan(&args, read).unwrap() else {
        panic!()
    };
    let preview: serde_json::Value = serde_json::from_str(&text).unwrap();
    args.push("--enable".into());
    let Plan::Send {
        request,
        json: true,
    } = shepherd_plan(&args, read).unwrap()
    else {
        panic!()
    };
    let Request::Shepherd {
        brief,
        schedule,
        folder,
    } = &*request
    else {
        panic!()
    };
    assert_eq!(preview["brief"], brief.as_str());
    assert!(brief.contains("vapor shepherd sweep --github --json"));
    assert!(brief.contains("Report the build volume."));
    assert_eq!(preview["folder"], folder.as_str());
    assert_eq!(schedule.model, Family::Neon);
    assert_eq!(schedule.every_secs, 2700);
    assert_eq!(serde_json::to_value(&request).unwrap()["do"], "shepherd");
    assert!(answer(&request, 422, b"").unwrap_err().contains("matching"));
    assert!(shepherd_plan(&args, || Err("Interrupted.".into())).is_err());
    for invalid in ["  ", "{}", "hello\0", &"x".repeat(20_001)] {
        assert!(shepherd_plan(&args, || Ok(invalid.into())).is_err());
    }
}

#[test]
fn missions_create_retries_keep_the_folder_brief_and_optional_key() {
    let cwd = std::env::current_dir().unwrap();
    let create = |folder: &std::path::Path, key: Option<&str>| Request::Create {
        brief: "Watch the tests.".into(),
        folder: folder.to_str().unwrap().into(),
        key: key.map(Into::into),
        auto_stop: None,
    };
    let args = ["create", "Watch the tests."];
    let first = request(&args);
    assert_eq!(first, create(&cwd, None));
    assert_eq!(request(&args), first);
    // The daemon decides whether the folder exists.
    let relative = "example project";
    let folder = cwd.join(relative);
    let key = "Docs.2_a-b";
    assert_eq!(
        plan(
            &["create", "-", "--folder", relative, "--key", key, "--json"],
            "Watch the tests."
        ),
        Ok(Plan::Send {
            request: Box::new(create(&folder, Some(key))),
            json: true,
        })
    );
    let path = folder.to_str().unwrap();
    assert_eq!(
        request(&["create", "--folder", path, "Watch the tests.", "--key", key]),
        create(&folder, Some(key))
    );
    assert!(plan(&["create", "x", "--key", &"a".repeat(128)], "").is_ok());
    let stdin = plan(&["create", "-"], "One line.\nAnother.\n");
    let Ok(Plan::Send {
        request: sent,
        json: false,
    }) = stdin
    else {
        panic!()
    };
    assert!(
        matches!(*sent, Request::Create { brief, key: None, .. } if brief == "One line.\nAnother.\n")
    );
    let args = ["create".into(), "-".into()];
    assert_eq!(
        parse(&args, NOW, || Err("Read interrupted.".into())),
        Err("Read interrupted.".into())
    );
}

#[test]
fn create_rejects_legacy_syntax_and_bad_options_before_reading_stdin() {
    for args in [
        &["create"][..],
        &["create", " "],
        &["create", "old-id", "Write notes."],
        &["create", "old-id", "-"],
        &["create", "--json-stdin"],
        &["create", "-", "--brief-stdin"],
        &["create", "x", "--daily-fuel", "10"],
        &["create", "-", "--key"],
        &["create", "-", "--key", "a", "--key", "b"],
        &["create", "-", "--key", "--json"],
        &["create", "-", "--key", "--json-stdin"],
        &["create", "-", "--folder"],
        &["create", "-", "--folder", "--key", "x"],
        &["create", "-", "--folder", "--json"],
        &["create", "-", "--folder", ""],
        &["create", "-", "--folder", ".", "--folder", "."],
        &["create", "-", "--json", "--json"],
    ] {
        let args = args.iter().map(|s| (*s).into()).collect::<Vec<_>>();
        assert!(
            parse(&args, NOW, || panic!("unexpected read")).is_err(),
            "{args:?}"
        );
    }
    for key in ["", "bad key", "a/b", "café", &"x".repeat(129)] {
        assert!(plan(&["create", "x", "--key", key], "").is_err(), "{key}");
    }
    for stdin in [" \n", r#"{"title":"Legacy"}"#] {
        assert!(plan(&["create", "-"], stdin).is_err());
    }
    assert!(plan(&["create", r#"{"title":"Legacy"}"#], "").is_err());
}

#[test]
fn create_points_to_the_command_and_reports_an_older_daemon() {
    assert!(
        crate::embedded_text::mission_help()
            .unwrap()
            .contains("vapor mission create")
    );
    for old in ["setup", "start"] {
        assert!(
            plan(&[old], "")
                .unwrap_err()
                .contains("vapor mission create")
        );
    }
    let list = Request::List {
        all: false,
        summary: false,
    };
    let empty = Reply::Missions { missions: vec![] };
    assert!(words(&list, &empty, NOW, 0).contains("vapor mission create"));
    let create = request(&["create", "Write notes."]);
    let message = answer(&create, 422, b"unknown variant").unwrap_err();
    assert!(message.contains("vapor mission list"));
    assert!(message.contains("vapor mission create"));
    assert!(!answer(&list, 422, b"").unwrap_err().contains("restart"));
}

#[test]
fn each_command_asks_for_one_thing() {
    assert_eq!(
        request(&[]),
        Request::List {
            all: false,
            summary: false
        }
    );
    assert_eq!(
        request(&["list", "--all"]),
        Request::List {
            all: true,
            summary: false
        }
    );
    // [missions.list] Summary is a presentation choice, including on an
    // older service. Only the existing --all option adds archived missions.
    assert_eq!(
        plan(&["list", "--summary"], "").unwrap(),
        Plan::Summaries {
            all: false,
            json: false
        }
    );
    assert_eq!(
        plan(&["list", "--all", "--json", "--summary"], "").unwrap(),
        Plan::Summaries {
            all: true,
            json: true
        }
    );
    assert!(plan(&["show", "--summary"], "").is_err());
    assert!(plan(&["list", "--summary", "ignored"], "").is_err());
    let mission = Some("Ship 0.8".to_owned());
    assert_eq!(
        request(&["resume", "m-0a1b2c3d", "--after-report", "9"]),
        Request::Set {
            mission: Some("m-0a1b2c3d".into()),
            act: MissionAct::ResumeAfterReport { revision: 9 },
        }
    );
    for bad in [
        &["resume", "--after-report", "9"][..],
        &["resume", "ship", "--after-report", "bad"],
        &["pause", "ship", "--after-report", "9"],
    ] {
        assert!(plan(bad, "").is_err());
    }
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

// [missions.chat] Scripts can distinguish a request from a completed edit.
#[test]
fn a_mission_edit_receipt_names_the_request_and_its_status_command() {
    let edit = request(&["edit", "docs", "--workers", "1"]);
    assert_eq!(
        plan(&["edit", "docs", "--workers", "1", "--json"], ""),
        Ok(Plan::Send {
            request: Box::new(edit.clone()),
            json: true,
        })
    );
    let receipt = Reply::Proposed {
        mission: "docs".into(),
        notification: "request-id".into(),
    };
    let encoded = json_reply(&receipt).unwrap();
    assert_eq!(answer(&edit, 200, encoded.as_bytes()).unwrap(), receipt);
    let json: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(json["result"], "proposed");
    let line = words(&edit, &receipt, NOW, 0);
    assert!(line.contains("waiting in Needs you"));
    assert!(line.contains("vapor notification show request-id"));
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
        (
            &["worker", "start", "a", "--model", "deepseek"],
            "called deepseek",
        ),
        (&["worker"], "worker start"),
        (&["edit"], "Say what to change"),
        (&["edit", "docs", "--json"], "Say what to change"),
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
        assert!(error.starts_with(&format!("Unknown command vapor mission {old}. ")));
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
        findings: Default::default(),
        summary: Default::default(),
        expected_findings: None,
        follow_up: Default::default(),
        links: Default::default(),
        plan: None,
        progress: None,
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
            effort: None,
            models: Vec::new(),
            limit: Some(1_500),
            checks: None,
            auto_stop: None,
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
    // [missions.list]
    assert_eq!(
        plan(&["show", "Ship", "0.8", "--log", "2", "--follow"], ""),
        Ok(Plan::Follow {
            mission: Some("Ship 0.8".into()),
            log: 2
        })
    );
    assert!(plan(&["show", "--follow", "--json"], "").is_err());
    // [missions.recover] The last log entry can predate the successful retry.
    let mut retried = shown.clone();
    retried.progress = Some(serde_json::json!({"worker_retries": [
        {"worker":"w2","failures":3,"retry_at":NOW + 60},
        {"worker":"w1","failures":1,"retry_at":0}
    ]}));
    let report = show(&retried, NOW, 0);
    assert!(report.contains("w1  Sol high, working (1 earlier failure)"));
    assert!(report.contains("w2  Opus, waits for w1"));
    assert_eq!(report.matches("earlier failure").count(), 1);
    // A workspace timeout leaves its retry time in place until the new turn finishes.
    for (at, visible) in [(NOW + 1, false), (NOW, true), (NOW - 1, true)] {
        retried.progress.as_mut().unwrap()["worker_retries"][1]["retry_at"] = serde_json::json!(at);
        assert_eq!(
            show(&retried, NOW, 0).contains("w1  Sol high, working (1 earlier failure)"),
            visible,
            "retry at {at}"
        );
    }
    retried.workers[0].waits = Some("is starting".into());
    assert!(!show(&retried, NOW, 0).contains("earlier failure"));
    retried.workers[0].waits = None;
    retried.workers[0].state = Some(SessionState::NeedsYou);
    assert!(!show(&retried, NOW, 0).contains("earlier failure"));
    let update = fresh_log(&shown, 2, None, NOW, 0);
    assert!(update.contains("One test"));
    assert!(!update.contains("Started w1"));
    assert!(fresh_log(&shown, 3, None, NOW, 0).is_empty());
    let mut gap = shown.clone();
    gap.log.drain(..2);
    assert!(fresh_log(&gap, 0, None, NOW, 0).contains("Missed 2"));
    let list = |shown| {
        let missions = vec![shown];
        let list = Request::List {
            all: false,
            summary: false,
        };
        words(&list, &Reply::Missions { missions }, NOW, 0)
    };
    // [missions.list] A report is distinct from the last manager answer.
    let mut data = serde_json::to_value(&shown).unwrap();
    data["state"] = serde_json::json!("resting");
    data["summary"] = serde_json::json!({
        "activity":"landing",
        "latest":{"by":"w1", "kind":"result", "seq":4, "at":NOW - 60, "text":"Uploaded the guide."}
    });
    // A future display hint should not prevent a check-in or be called
    // a result. The scheduling state is still decoded strictly.
    let mut future = data.clone();
    future["summary"]["activity"] = serde_json::json!("future_activity");
    let compatible: Shown = serde_json::from_value(future.clone()).unwrap();
    assert!(compatible.summary.activity.is_none());
    assert_eq!(compatible.summary.latest.unwrap().seq, 4);
    for kind in ["future_report", "decision"] {
        future["summary"]["latest"]["kind"] = serde_json::json!(kind);
        let compatible: Shown = serde_json::from_value(future.clone()).unwrap();
        assert!(compatible.summary.is_empty());
        assert_eq!(compatible.state, MissionState::Resting);
    }
    future["summary"] = serde_json::Value::Null;
    assert!(
        serde_json::from_value::<Shown>(future.clone())
            .unwrap()
            .summary
            .is_empty()
    );
    future["status"] = serde_json::json!("future_status");
    assert!(serde_json::from_value::<Shown>(future).is_err());
    let current: Shown = serde_json::from_value(data).unwrap();
    // [missions.list] Keep evidence and the manager's words separate
    // without copying prompts, checkout paths, histories or whole reports.
    let mut old = shown.clone();
    old.mission.status_line = "試".repeat(40_000);
    old.mission.brief = "private brief".into();
    old.workers[0].brief = "private assignment".into();
    old.progress = Some(serde_json::json!({"watches":{"objectives":{
        "proof":{"state":"uncertain","evidence":"PASSWORD=private","next":"Check the receipt.",
            "changed_at":NOW - 60,"unchanged":2}
    }}}));
    let mut future = old.clone();
    future.progress.as_mut().unwrap()["watches"]["objectives"]["proof"]["state"] = "future".into();
    assert!(check_in(&future).summary.is_empty());
    let mut archived = old.clone();
    archived.mission.status = vapor_proto::missions::Status::Archived;
    assert!(check_in(&archived).summary.is_empty());
    let rows = vec![current.clone(), old];
    let sent = Reply::Summaries {
        missions: rows.iter().map(check_in).collect(),
    };
    let fallback = summary_reply(Reply::Missions { missions: rows }).unwrap();
    let wire = serde_json::to_vec(&sent).unwrap();
    assert!(!String::from_utf8_lossy(&wire).contains("private"));
    let received = summary_reply(serde_json::from_slice(&wire).unwrap()).unwrap();
    assert_eq!(received, fallback);
    let compact = json_reply(&received).unwrap();
    let records: serde_json::Value = serde_json::from_str(&compact).unwrap();
    assert_eq!(records[0]["status"], "active");
    assert_eq!(records[0]["state"], "resting");
    assert_eq!(records[0]["check_at"], NOW + 1200);
    assert_eq!(records[0]["headline"], shown.mission.status_line);
    assert_eq!(records[0]["summary"]["latest"]["seq"], 4);
    assert_eq!(records[0]["summary"]["activity"], "landing");
    assert!(!compact.contains("private"));
    for key in ["log", "brief", "workers", "folder", "progress"] {
        assert!(records[1].get(key).is_none(), "{key}");
    }
    assert!(records[1]["headline"].as_str().unwrap().ends_with('…'));
    assert!(records[1]["summary"]["latest"].is_null());
    let older = &records[1]["summary"];
    assert_eq!(older["objectives"]["uncertain"], 1);
    assert_eq!(older["objectives"]["step"]["next"], "Check the receipt.");
    assert_eq!(
        older["objectives"]["step"]["evidence"],
        "PASSWORD=[redacted]"
    );
    assert!(older["review"].is_null() && older["activity"].is_null());
    let Reply::Summaries { missions: rows } = received else {
        unreachable!()
    };
    let summary = list_rows(&rows, true, NOW, 0);
    for words in [
        "landing",
        "w1 result #4",
        "Uploaded the guide.",
        "Status without this report  One worker fixes",
    ] {
        assert!(summary.contains(words), "{summary}");
    }
    assert!(!summary.contains("private"));
    let mut gap = current.clone();
    gap.summary = serde_json::from_value(serde_json::json!({
        "incomplete":true, "latest":{"seq":4,"by":"w1","at":NOW,"kind":"result","text":"Uploaded the guide."}
    })).unwrap();
    for verbose in [true, false] {
        let text = list_rows(&[check_in(&gap)], verbose, NOW, 0);
        assert!(
            text.contains("History incomplete") && !text.contains("Uploaded"),
            "{text}"
        );
    }
    let mut warning = serde_json::to_value(&current).unwrap();
    warning["summary"]["status_first"] = serde_json::json!(true);
    warning["status_line"] = serde_json::json!("A weaker model had room.");
    let warning: Shown = serde_json::from_value(warning).unwrap();
    for text in [
        list_rows(&[check_in(&warning)], true, NOW, 0),
        show(&warning, NOW, 0),
    ] {
        assert!(
            text.contains("weaker") && text.contains("Uploaded"),
            "{text}"
        );
        assert!(text.find("weaker") < text.find("Uploaded"), "{text}");
    }
    let short = list(warning);
    assert!(
        short.contains("weaker") && !short.contains("Uploaded"),
        "{short}"
    );
    assert_eq!(
        json_reply(&Reply::Summaries { missions: vec![] }).unwrap(),
        "[]"
    );
    let detail = show(&current, NOW, 0);
    assert!(
        detail.contains("Uploaded the guide.")
            && detail.contains("Status without this report")
            && detail.contains("One worker fixes"),
        "{detail}"
    );
    let one = list(current);
    assert!(
        one.contains("landing") && one.contains("w1") && one.contains("Uploaded"),
        "{one}"
    );
    let row = "m-0a1b2c3d  Ship 0.8  1 worker, check in 20m";
    assert_eq!(list(shown.clone()), row);
    let mut idle = shown.clone();
    idle.workers[1].state = Some(SessionState::Done);
    assert_eq!(list(idle.clone()), row);
    idle.workers[0].state = Some(SessionState::Done);
    assert!(list(idle.clone()).ends_with("working, check in 20m"));
    idle.state = MissionState::Done;
    assert!(list(idle).ends_with("brief complete, still checking, next check in 20m"));
    // [missions.stop] The same question can stay open when the check limit pauses the mission.
    let mut asking = shown.clone();
    asking.state = MissionState::NeedsYou;
    asking.mission.auto_stop = Some(Default::default());
    let running = "active, needs you, next check in 20m";
    assert!(list(asking.clone()).ends_with(running));
    assert!(show(&asking, NOW, 0).contains(running));
    asking.mission.check_at = None;
    asking.mission.status = Status::Paused;
    assert!(list(asking.clone()).ends_with("paused, needs you"));
    let detail = show(&asking, NOW, 0);
    assert!(detail.contains("paused, needs you"));
    assert!(!detail.contains("next check"));
    // [missions.chat] A follow-up needs an answer without changing why
    // the manager stopped. Show both facts once, including on an older feed.
    let mut stopped = asking.clone();
    stopped.mission.done = true;
    stopped.progress = Some(serde_json::json!({
        "open_request": true, "stop": {"outcome": "finished"}
    }));
    for state in [MissionState::NeedsYou, MissionState::Done] {
        stopped.state = state;
        let check = check_in(&stopped);
        assert_eq!(
            check.pause,
            Some(vapor_proto::missions::PauseReason::Complete)
        );
        let words = list(stopped.clone());
        assert!(
            words.ends_with("brief complete, scheduled checks stopped, needs you"),
            "{words}"
        );
        assert_eq!(words.matches("needs you").count(), 1);
    }
    let mut paused = asking.clone();
    paused.state = MissionState::Paused;
    paused.mission.auto_stop = None;
    paused.progress = Some(serde_json::json!({"open_request":true}));
    assert!(list(paused.clone()).ends_with("paused, needs you"));
    assert!(show(&paused, NOW, 0).contains("paused, needs you"));
    paused.progress = None;
    assert!(list(paused).ends_with("paused"));
    asking.mission.status = Status::Active;
    asking.mission.check_at = Some(NOW + 60);
    let active = "active, needs you, next check in 1m";
    assert!(list(asking.clone()).ends_with(active));
    // A worker or watch can be due before the manager can try again.
    asking.mission.status_line = "At the hourly limit of six turns.".into();
    asking.progress = Some(serde_json::json!({
        "failures": 1, "rejected_action_limit": 12, "why": "private log line"
    }));
    let refusal = "last answer exceeded 12 actions (none ran)";
    assert!(list(asking.clone()).ends_with(&format!("{active}, {refusal}")));
    asking.state = MissionState::Working;
    let retry = list(asking.clone());
    assert!(retry.ends_with(refusal) && !retry.contains("private log line"));
    asking.mission.status = Status::Paused;
    assert!(!list(asking.clone()).contains(refusal));
    asking.mission.status = Status::Active;
    asking.progress = Some(serde_json::json!({"failures": 0, "rejected_action_limit": null}));
    assert!(!list(asking).contains(refusal));
    let mut partial = shown.clone();
    partial.expected_findings = Some(vapor_proto::missions::FindingTotals { p0: 3, p1: 21 });
    assert!(show(&partial, NOW, 0).contains("3 P0 and 21 P1"));
    assert!(list(partial).contains("3 P0 and 21 P1"));
    // [missions.stop] A finalized report can still contain a P1 without
    // an owner. A planned run must not be presented as the next check.
    let mut report = shown.clone();
    report.mission.check_at = None;
    report.mission.done = true;
    report.mission.status = Status::Paused;
    report.mission.auto_stop = Some(Default::default());
    report.plan = Some(MissionPlan {
        report_at: Some(NOW + 155),
        ..MissionPlan::default()
    });
    report.state = MissionState::Done;
    report.mission.status_line =
        "Kept the earlier version. [Report](file:///work/reports/checks.md)".into();
    report.findings = serde_json::from_value(serde_json::json!({
        "links":{"priority":"P1","title":"Bad link","state":"reported","detail":"Check the example."},
        "upload":{"priority":"P0","title":"Lost upload","state":"open","detail":"One retry.","to":"m-fix"},
        "dns":{"priority":"P2","title":"Old address","state":"verified","detail":"Run 42.","to":"m-dns"}
    })).unwrap();
    report.links.insert("m-fix".into(), MissionState::Paused);
    let output = show(&report, NOW, 0);
    for words in [
        "brief complete, scheduled checks stopped",
        "Report (/work/reports/checks.md)",
        "1 unassigned, 1 open, 1 verified",
        "P1 links · Bad link · unassigned",
        "P0 upload · Lost upload · open · owner m-fix (paused)",
        "P2 dns · Old address · verified · owner m-dns (unavailable)",
        "Run 42.",
    ] {
        assert!(output.contains(words), "{words}: {output}");
    }
    assert!(!output.contains("A worker starts"));
    assert!(!output.contains("Checks stop when"));
    assert!(!output.contains("Pause and report at"));
    assert!(!output.contains("--after-report"));
    assert!(!list(report.clone()).contains("pauses for a report"));
    assert!(output.find("P0 upload").unwrap() < output.find("P1 links").unwrap());
    assert!(list(report).contains("1 unassigned, 1 open"));
    let create = request(&["create", "Ship the new version."]);
    let reply = Reply::Mission {
        mission: Box::new(shown.clone()),
    };
    assert_eq!(words(&create, &reply, NOW, 0), row);
    // [missions.chat] A saved title may be an excerpt from an earlier brief.
    // Identify the mission that actually changed, including a resting one.
    let mut resumed = shown.clone();
    resumed.mission.title = "Review examples. The maintainer requested…".into();
    resumed.state = MissionState::Resting;
    resumed.mission.check_at = Some(NOW + 60);
    resumed.workers.clear();
    let receipt = |args: &[&str], shown: &Shown| {
        let reply = Reply::Mission {
            mission: Box::new(shown.clone()),
        };
        words(&request(args), &reply, NOW, 0)
    };
    let edit = &["edit", "m-0a1b2c3d", "--brief-stdin"];
    // [missions.stop] Show the automatic pause before the first turn.
    let mut scheduled = shown.clone();
    scheduled.plan = Some(MissionPlan {
        report_at: Some(NOW + 1_800),
        ..MissionPlan::default()
    });
    let created = receipt(
        &["create", "Ship the new version.", "--for", "30m"],
        &scheduled,
    );
    assert_eq!(created, format!("{row}, pauses for a report at 6:30pm"));
    assert_eq!(list(scheduled.clone()), created);
    scheduled.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
        until: Some(NOW + 60),
        max_checks: None,
    });
    assert_eq!(list(scheduled), row);
    let active = "m-0a1b2c3d  active, next check in 1m";
    assert_eq!(receipt(&["resume", "m-0a1b2c3d"], &resumed), active);
    assert_eq!(receipt(edit, &resumed), active);
    resumed.mission.check_at = None;
    assert_eq!(receipt(edit, &resumed), "m-0a1b2c3d  active");
    resumed.state = MissionState::Paused;
    resumed.mission.status = Status::Paused;
    assert_eq!(receipt(edit, &resumed), "m-0a1b2c3d  paused");
    // [missions.stop] A manual pause can outlast the timer. Only a saved
    // report at or after that deadline identifies an automatic pause.
    let mut timed = resumed.clone();
    timed.plan = Some(MissionPlan {
        report_at: Some(NOW - 60),
        ..MissionPlan::default()
    });
    assert_eq!(list(timed.clone()), list(resumed.clone()));
    for at in [serde_json::json!(NOW - 61), serde_json::json!("bad")] {
        timed.progress = Some(serde_json::json!({"wake": {"reported_at": at}}));
        assert!(!show(&timed, NOW, 0).contains("--after-report"));
    }
    timed.progress = Some(serde_json::json!({"wake": {"reported_at": NOW}}));
    assert!(list(timed.clone()).contains("paused automatically"));
    let report = show(&timed, NOW, 0);
    assert!(!report.contains("Pause and report at"));
    assert!(report.contains(&format!(
        "vapor mission resume {} --after-report {}",
        timed.mission.id, timed.mission.revision
    )));
    timed.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
        until: Some(NOW + 1),
        max_checks: Some(3),
    });
    assert!(show(&timed, NOW, 0).contains("--after-report"));
    let ended = show(&timed, NOW + 1, 0);
    assert!(!ended.contains("--after-report"));
    assert!(ended.contains("stop limit"));
    timed.progress.as_mut().unwrap()["stop"] = serde_json::json!({"checks": 3});
    assert!(!show(&timed, NOW, 0).contains("--after-report"));
    assert_eq!(
        json_reply(&reply).unwrap(),
        serde_json::to_string_pretty(&shown).unwrap()
    );
    let mut blocked = shown.clone();
    blocked.mission.checks = Some(vapor_proto::missions::Checks {
        required: vec![vapor_proto::verification::Requirement {
            id: "dns".into(),
            digest: "a".repeat(64),
        }],
        problem: Some("Failed replay.".into()),
    });
    for line in [list(blocked.clone()), show(&blocked, NOW, 0)] {
        assert!(line.contains("Required checks (dns)"));
        assert!(line.contains("Failed replay."));
        assert!(!line.contains("aaaaaaaa"));
    }
    // A replay can finish without anyone writing into the mission log.
    let mut passed = blocked.clone();
    passed.mission.checks.as_mut().unwrap().problem = None;
    let before = blocked.mission.checks.as_ref();
    let after = passed.mission.checks.as_ref();
    assert!(fresh_log(&blocked, 3, before, NOW, 0).is_empty());
    assert_eq!(
        fresh_log(&passed, 3, before, NOW, 0),
        "Required checks passed (dns)"
    );
    assert!(fresh_log(&passed, 3, after, NOW, 0).is_empty());
    assert!(fresh_log(&blocked, 3, after, NOW, 0).contains("Failed replay."));
    assert!(fresh_log(&shown, 3, after, NOW, 0).contains("removed"));
    let serialized = json_reply(&Reply::Mission {
        mission: Box::new(blocked),
    })
    .unwrap();
    let data: serde_json::Value = serde_json::from_str(&serialized).unwrap();
    assert_eq!(data["checks"]["required"][0]["id"], "dns");
    assert_eq!(data["checks"]["problem"], "Failed replay.");
    // No login has room, or the mission is at its limit.
    let until = Some(NOW + 30 * 3_600);
    let waits = Shown {
        plan: None,
        progress: None,
        state: MissionState::WaitingForUsage { until },
        ..shown
    };
    let row = "m-0a1b2c3d  Ship 0.8  waits until Thu 12am, check in 20m";
    assert_eq!(list(waits), row);
}

#[test]
fn auto_stop_create_edit_validation_and_show_output() {
    use vapor_proto::missions::{AutoStop, Bound, StopPolicy};

    let cwd = std::env::current_dir()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        request(&["create", "Check DNS.", "--until-done"]),
        Request::Create {
            brief: "Check DNS.".into(),
            folder: cwd.clone(),
            key: None,
            auto_stop: Some(StopPolicy::default()),
        }
    );
    assert_eq!(
        request(&["create", "Check DNS.", "--max-checks", "5", "--until", "6h"]),
        Request::Create {
            brief: "Check DNS.".into(),
            folder: cwd.clone(),
            key: None,
            auto_stop: Some(StopPolicy {
                max_checks: Some(5),
                until: Some(NOW + 6 * 3_600),
            }),
        }
    );
    assert_eq!(
        request(&[
            "create",
            "Check DNS.",
            "--until",
            "2026-12-24T06:00:00-04:00",
        ]),
        Request::Create {
            brief: "Check DNS.".into(),
            folder: cwd,
            key: None,
            auto_stop: Some(StopPolicy {
                max_checks: None,
                until: Some(NOW + 40 * 3_600),
            }),
        }
    );

    let edit = |args: &[&str]| match request(&[&["edit"], args].concat()) {
        Request::Edit { edit, .. } => edit,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        edit(&["--until-done", "--max-checks", "3", "--until", "2d"]).auto_stop,
        Some(AutoStop::WhenDone {
            max_checks: Some(Bound::Set(3)),
            until: Some(Bound::Set(NOW + 2 * 86_400)),
        })
    );
    // Partial edit leaves the omitted bound as `None` so storage preserves it.
    assert_eq!(
        edit(&["--max-checks", "3"]).auto_stop,
        Some(AutoStop::WhenDone {
            max_checks: Some(Bound::Set(3)),
            until: None,
        })
    );
    assert_eq!(
        edit(&["--max-checks", "off", "--until", "off"]).auto_stop,
        Some(AutoStop::WhenDone {
            max_checks: Some(Bound::Off),
            until: Some(Bound::Off),
        })
    );
    assert_eq!(edit(&["--keep-going"]).auto_stop, Some(AutoStop::Off));

    for bad in [
        &["create", "-", "--max-checks", "0"][..],
        &["create", "-", "--max-checks", "off"],
        &["create", "-", "--max-checks", "many"],
        &["create", "-", "--until", "0m"],
        &["create", "-", "--until", "off"],
        &["create", "-", "--until", "2020-01-01T00:00:00Z"],
        &["create", "-", "--until", "tomorrow"],
        &["create", "-", "--until", "--json"],
        &["edit", "--keep-going", "--until-done"],
        &["edit", "--keep-going", "--max-checks", "2"],
        &["edit", "--keep-going", "--until", "1h"],
    ] {
        let args = bad.iter().map(|s| (*s).into()).collect::<Vec<_>>();
        assert!(
            parse(&args, NOW, || panic!("unexpected stdin read")).is_err(),
            "{bad:?}"
        );
    }

    let shown = Shown {
        findings: Default::default(),
        summary: Default::default(),
        expected_findings: None,
        follow_up: Default::default(),
        links: Default::default(),
        plan: None,
        progress: None,
        mission: MissionRecord {
            id: "m-1".into(),
            title: "Verify DNS".into(),
            brief: "Check DNS propagation.".into(),
            folder: "/src/vapor".into(),
            status: Status::Active,
            status_line: "Waiting for propagation.".into(),
            done: false,
            check_at: Some(NOW + 900),
            every_secs: None,
            run_at: None,
            chat: None,
            max_workers: 4,
            effort: None,
            models: Vec::new(),
            limit: None,
            checks: None,
            auto_stop: Some(StopPolicy {
                max_checks: Some(3),
                until: Some(NOW + 1_800),
            }),
            read_to: 1,
            last_line: 1,
            revision: 1,
            brief_revision: 1,
            created: NOW,
            updated: NOW,
        },
        state: MissionState::Resting,
        fuel: None,
        workers: Vec::new(),
        log: Vec::new(),
    };
    let output = show(&shown, NOW, 0);
    assert!(
        output.contains(
            "Checks stop when the brief is complete, at most 3 manager checks, deadline 6:30pm"
        ),
        "{output}"
    );
}

// [missions.start-once] The request cannot silently lose its checks on an older daemon.
#[test]
fn mission_checks_are_opt_in_and_only_edit_can_clear_them() {
    let req = request(&[
        "create",
        "Ship.",
        "--until-done",
        "--require-checks",
        "dns,build",
    ]);
    assert!(
        matches!(&req, Request::CreateChecked { require_checks, auto_stop: Some(_), .. } if require_checks == &["dns", "build"])
    );
    assert!(answer(&req, 422, b"").unwrap_err().contains("matching"));
    let edit = |args: &[&str]| match request(&[&["edit"], args].concat()) {
        Request::Edit { edit, .. } => edit,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        edit(&["--require-checks", "dns"]).require_checks.unwrap(),
        ["dns"]
    );
    assert!(edit(&["--clear-checks"]).require_checks.unwrap().is_empty());
    for bad in ["", "foo,", "D", "x,x", ".", "a b", "--clear-checks"] {
        assert!(plan(&["create", "Ship.", "--require-checks", bad], "").is_err());
    }
    assert!(plan(&["create", "Ship.", "--clear-checks"], "").is_err());
    assert!(plan(&["edit", "--clear-checks", "--require-checks", "dns"], "").is_err());
}

// [missions.start-once]
#[test]
fn preview_validates_the_same_wakes_and_limits_as_start() {
    let mut args = vec![
        "create",
        "Watch regressions",
        "--every",
        "2h",
        "--judge",
        "--target",
        "200",
        "--limit",
        "300",
        "--for",
        "5d",
    ];
    let Request::CreatePlanned { launch, .. } = request(&args) else {
        panic!()
    };
    assert_eq!(launch.plan.report_at, Some(NOW + 432_000));
    assert_eq!(launch.limit, Some(300));
    assert!(launch.plan.judge);
    args.push("--preview");
    assert!(matches!(plan(&args, ""), Ok(Plan::Preview(text)) if text.contains("200")));
    for bad in [
        &["--judge"][..],
        &["--every", "0m"],
        &["--target", "400", "--limit", "300"],
        &["--notify-only"],
        &[
            "--github-run",
            "https://untrusted.invalid/o/r/actions/runs/1",
        ],
        &["--for", "0m"],
        &["--flex", "1h"],
        &["--judge-model", "sol"],
    ] {
        let mut command = vec!["create", "Watch", "--preview"];
        command.extend(bad);
        assert!(plan(&command, "").is_err(), "{bad:?}");
    }
}

// [missions.start-once] Catch unattended setup conflicts before consuming capacity.
#[test]
fn preview_calls_out_early_stops_and_dependencies_without_running_them() {
    let preview = |flags: &[&str]| {
        let mut args = vec!["create", "Check reports", "--preview"];
        args.extend(flags);
        let Plan::Preview(text) = plan(&args, "").unwrap() else {
            panic!()
        };
        text
    };
    assert!(preview(&["--every", "30d", "--for", "5d"]).contains("first scheduled"));
    assert!(!preview(&["--every", "1d", "--for", "5d"]).contains("first scheduled"));
    assert!(preview(&["--until-done", "--until", "5d"]).contains("extension"));
    let notice = "Vapor pauses the mission automatically";
    assert!(preview(&["--for", "12h"]).contains(notice));
    assert!(!preview(&["--until-done"]).contains(notice));
    // [missions.stop] Distinguish repairs from a report before the first turn.
    let report = preview(&["--until-done", "--for", "12h"]);
    assert!(report.contains("marks the brief complete"));
    assert!(report.contains("unassigned findings"));
    assert!(report.contains(notice));
    assert!(!preview(&["--for", "12h"]).contains("marks the brief complete"));
    let scheduled = preview(&["--every", "6h", "--until-done", "--max-checks", "3"]);
    assert!(scheduled.contains("manager checks"));
    assert!(!preview(&["--every", "6h", "--for", "1d"]).contains("manager checks"));
    let watch = preview(&["--github-run", "example/project#42", "--notify-only"]);
    assert!(watch.contains("gh api repos/example/project/actions/runs/42"));
    assert!(!watch.contains("unassigned findings"));
    assert!(!watch.contains("worker folder"));
}

// [missions.start-once]
#[test]
fn preview_compares_a_retry_signal_and_regular_checks_in_one_mission() {
    let args = [
        "create",
        "Keep the upload tests passing.",
        "--wait",
        "build=github_run:sample/api#42@2",
        "--watch",
        "publish=signal",
        "--watch",
        "files=directory:inputs",
        "--every",
        "6h",
        "--for",
        "5d",
        "--preview",
    ];
    let Plan::Preview(s) = plan(&args, "").unwrap() else {
        panic!()
    };
    let json: serde_json::Value = serde_json::from_str(&s).unwrap();
    let observations = &json["launch"]["plan"]["watches"];
    assert!(s.contains("gh api repos/sample/api/actions/runs/42/attempts/2"));
    assert_eq!(observations["wait"][0]["key"], "build");
    assert_eq!(observations["watch"].as_array().unwrap().len(), 2);
    assert_eq!(observations["sources"]["files"]["test"], "changed");
    assert_eq!(
        observations["sources"]["build"]["target"],
        "sample/api#42@2"
    );
    assert_eq!(json["launch"]["plan"]["report_at"], NOW + 5 * 86400);
    assert!(plan(&["create", "Build", "--watch", "a=file:../outside"], "").is_err());
    assert!(
        plan(
            &[
                "create",
                "Build",
                "--wait",
                "a=signal",
                "--watch",
                "a=capacity"
            ],
            ""
        )
        .is_err()
    );
    assert!(plan(&["create", "Build", "--maintain", "--until-done"], "").is_err());
    assert!(
        plan(
            &["create", "Build", "--watches", "-"],
            r#"{"wait":[{"key":"a","any":["bad"]}]}"#
        )
        .is_err()
    );
    assert!(
        plan(
            &["create", "Build", "--watches", "-"],
            r#"{"sources":{"a":{"kind":"command","target":"script"}}}"#
        )
        .is_err()
    );
}

#[test]
fn a_wait_preserves_the_mission_and_all_of_its_conditions() {
    use vapor_proto::missions::Act;
    let Request::Arrange {
        mission,
        action: Act::Wait { rule },
    } = request(&[
        "wait",
        "verify",
        "--mission",
        "m-42",
        "--any",
        "build@2,publish",
        "--all",
        "room",
        "--after",
        "30m",
        "--debounce",
        "2m",
    ])
    else {
        panic!()
    };
    assert_eq!(mission.as_deref(), Some("m-42"));
    assert_eq!(rule.key, "verify");
    assert_eq!(rule.any, ["build@2", "publish"]);
    assert_eq!(rule.all, ["room"]);
    assert_eq!((rule.after_secs, rule.debounce_secs), (1800, 120));
    assert!(plan(&["cancel", "verify", "--any", "build"], "").is_err());
    assert!(plan(&["signal", "build"], "").is_err());
    assert!(plan(&["watch", "build", "--after", "0m"], "").is_err());
}

// [missions.reads-only] Preview verifies but never executes a script.
#[test]
fn only_the_reviewed_script_can_pass_preview() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("read.sh");
    let text = "printf ok > ran";
    std::fs::write(&path, text).unwrap();
    let digest = format!("{:x}", Sha256::digest(text));
    let settings=serde_json::json!({"sources":{"probe":{"kind":"command","target":"read.sh","sha256":digest}}}).to_string();
    let args = [
        "create",
        "Read a sample.",
        "--folder",
        root.path().to_str().unwrap(),
        "--watches",
        "-",
        "--source",
        "capacity=capacity",
        "--preview",
    ];
    let Plan::Preview(plan_text) = plan(&args, &settings).unwrap() else {
        panic!()
    };
    let json: serde_json::Value = serde_json::from_str(&plan_text).unwrap();
    let watches = &json["launch"]["plan"]["watches"];
    assert_eq!(watches["sources"]["capacity"]["kind"], "capacity");
    assert_eq!(watches["watch"], serde_json::json!([]));
    assert!(!root.path().join("ran").exists());
    std::fs::write(&path, "echo updated").unwrap();
    assert!(plan(&args, &settings).unwrap_err().contains("SHA-256"));
}

#[test]
fn maintaining_a_service_precludes_all_automatic_completion_bounds() {
    for flags in [&["--until", "1d"], &["--max-checks", "2"]] {
        assert!(
            plan(
                &[
                    "create",
                    "Maintain",
                    "--maintain",
                    flags[0],
                    flags[1],
                    "--preview"
                ],
                ""
            )
            .is_err()
        );
    }
}

// [missions.stop]
#[test]
fn repair_routes_preview_first_and_require_an_explicit_scope() {
    use vapor_proto::missions::repairs::RouteAction;
    let args = [
        "route", "--from", "m-desk", "--to", "m-fix", "--prefix", "docs-",
    ];
    assert_eq!(
        request(&args),
        Request::Route {
            from: "m-desk".into(),
            to: "m-fix".into(),
            prefix: "docs-".into(),
            action: RouteAction::Preview,
        }
    );
    for (flag, action) in [
        ("--accept", RouteAction::Accept),
        ("--remove", RouteAction::Remove),
    ] {
        let mut full = args.to_vec();
        full.push(flag);
        assert!(matches!(request(&full), Request::Route {action: a, ..} if a == action));
    }
    for extra in [
        &[][..],
        &["--prefix", "*"],
        &["--all", "--prefix", "x"],
        &["--accept", "--remove", "--all"],
        &["--all", "--preview", "--accept"],
        &["--prefix", ""],
        &["--prefix", "bad/key"],
    ] {
        let mut bad = args[..5].to_vec();
        bad.extend_from_slice(extra);
        assert!(plan(&bad, "").is_err(), "{bad:?}");
    }
    assert!(plan(&["route", "--from", "m-a", "--to", "m-a", "--all"], "").is_err());
    let repair = request(&[
        "repair",
        "docs-upload",
        "--stage",
        "review",
        "--pr",
        "https://github.com/example/docs/pull/7",
        "--detail",
        "Two pages arrive.",
        "--mission",
        "m-fix",
    ]);
    assert_eq!(
        serde_json::to_value(repair).unwrap(),
        serde_json::json!({
            "do":"arrange", "mission":"m-fix", "action":{
                "do":"repair","key":"docs-upload","stage":"review","pr":"https://github.com/example/docs/pull/7",
                "detail":"Two pages arrive."
            }
        })
    );
    assert!(
        plan(
            &["repair", "x", "--stage", "verified", "--detail", "Merged."],
            ""
        )
        .is_err()
    );
}

#[test]
fn repairs_reads_a_snapshot_and_takes_no_repair_or_routing_flags() {
    assert_eq!(
        plan(&["repairs", "--all", "--json", "--summary"], "").unwrap(),
        Plan::Repairs {
            all: true,
            json: true,
            summary: true,
        }
    );
    for arg in [
        "--accept",
        "--to",
        "--remove",
        "retry",
        "--stage",
        "--summary-only",
    ] {
        assert!(plan(&["repairs", arg], "").is_err());
    }
}
