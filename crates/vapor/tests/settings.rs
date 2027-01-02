// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};
use vapor::client;
use vapor_proto::home::{self as wire, Home, HomeEvent, HomeReply, HomeRequest};
use vapor_proto::settings::{Quality, QualityRow, Row, Setting, Settings};

#[path = "../src/onboarding/stand_in.rs"]
#[allow(dead_code)]
mod stand_in;

fn command(dir: &tempfile::TempDir, daemon: SocketAddr, args: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
    cmd.env_clear()
        .env("HOME", dir.path())
        .env("VAPOR_DAEMON_URL", format!("http://{daemon}"))
        .env("VAPOR_AUTH_TOKEN", "fixture")
        .current_dir(dir.path())
        .arg("settings")
        .args(args.split_whitespace());
    cmd
}

#[test]
fn the_saved_summary_notice_replaces_the_default_without_changing_anything() {
    use vapor_proto::settings::SummaryReaders;
    let dir = tempfile::tempdir().unwrap();
    let notice = SummaryReaders::ClaudeCodexAntigravity.notice();
    let at = stand_in::serve(move |asked| {
        assert_eq!(
            asked.what,
            format!("GET {}?format={}", wire::FEED, wire::FORMAT)
        );
        let mut home = Home::empty();
        home.settings.rows.push(Row {
            setting: Setting::SummarizeSessions,
            on: true,
            fixed: None,
            note: Some(notice.into()),
        });
        let line = serde_json::to_string(&HomeEvent::All(Box::new(home))).unwrap();
        asked.answer(200, &format!("{line}\n"));
    });
    let out = command(&dir, at, "summarize-sessions").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert_eq!(text.lines().nth(1).unwrap().trim(), notice);
}

#[test]
fn settings_now_shows_the_daemons_answer_and_changes_only_one_row() {
    let dir = tempfile::tempdir().unwrap();
    let writes = Arc::new(Mutex::new(Vec::new()));
    let saved = writes.clone();
    let at = stand_in::serve(move |asked| {
        if asked.what == format!("POST {}", wire::ACT) {
            let request: HomeRequest = serde_json::from_slice(&asked.body).unwrap();
            saved.lock().unwrap().push(request);
            asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap());
            return;
        }
        assert_eq!(
            asked.what,
            format!("GET {}?format={}", wire::FEED, wire::FORMAT)
        );
        let mut home = Home::empty();
        home.settings = Settings {
            confirmed: false,
            rows: vec![
                Row {
                    setting: Setting::ClaimResets,
                    on: saved.lock().unwrap().is_empty(),
                    fixed: None,
                    note: None,
                },
                Row {
                    setting: Setting::RenewSignIns,
                    on: false,
                    fixed: Some("VAPOR_AUTO_RENEW_SIGN_IN turns this off.".into()),
                    note: None,
                },
                Row {
                    setting: Setting::SummarizeSessions,
                    on: true,
                    fixed: None,
                    note: Some("Trail has no price. Vapor retries every minute.".into()),
                },
            ],
            quality: None,
            local_model: None,
        };
        let line = serde_json::to_string(&HomeEvent::All(Box::new(home))).unwrap();
        asked.answer(200, &format!("{line}\nmore\n"));
    });
    let run = |args| {
        let out = command(&dir, at, args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let list = run("");
    assert!(list.contains("Claim usage resets") && list.contains("on   claim-resets"));
    assert!(list.contains("renew-sign-ins") && list.contains("VAPOR_AUTO_RENEW_SIGN_IN"));
    let note = "Trail has no price. Vapor retries every minute.";
    assert!(list.contains(note));
    let delayed = run("summarize-sessions");
    assert_eq!(delayed.matches(note).count(), 1);
    assert!(!delayed.contains(Setting::SummarizeSessions.says()));
    let one = run("claim-resets");
    assert!(one.contains(Setting::ClaimResets.says()));
    assert!(!one.contains("renew-sign-ins"));
    assert!(!one.contains(note));
    let changed = run("claim-resets off");
    assert!(changed.contains("off  claim-resets"));
    assert!(!changed.contains("renew-sign-ins"));
    let all: Settings = serde_json::from_str(&run("--json claim-resets")).unwrap();
    assert!(!all.confirmed && !all.row(Setting::ClaimResets).unwrap().on);
    assert_eq!(all.rows.len(), 3);
    let summary = all.row(Setting::SummarizeSessions).unwrap();
    assert!(summary.on && summary.fixed.is_none());
    assert_eq!(summary.says(), note);
    assert_eq!(
        *writes.lock().unwrap(),
        vec![HomeRequest::Set {
            to: [(Setting::ClaimResets, false)].into(),
            quality: None,
            local_model: None,
            confirm: false,
        }]
    );
}

fn feed_with_quality(quality: Option<QualityRow>) -> String {
    let mut home = Home::empty();
    home.settings.rows.push(Row {
        setting: Setting::ClaimResets,
        on: true,
        fixed: None,
        note: None,
    });
    home.settings.quality = quality;
    home.choices.personal.revision = "reviewed".into();
    let line = serde_json::to_string(&HomeEvent::All(Box::new(home))).unwrap();
    format!("{line}\n")
}

// [prompt.default] Earlier services accept Set and erase saved subscription models.
#[test]
fn changing_effort_never_writes_to_an_older_service() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let at = stand_in::serve(move |asked| {
        seen.lock().unwrap().push(asked.what.clone());
        if asked.what.starts_with("POST ") {
            asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap());
        } else {
            asked.answer(426, "");
        }
    });
    let out = command(&dir, at, "model-quality balanced")
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("vapor daemon restart"));
    assert_eq!(
        *requests.lock().unwrap(),
        [format!("GET {}?format={}", wire::FEED, wire::FORMAT)]
    );
}

// [sessions.open] [settings.now]
#[test]
fn close_finished_reads_and_changes_only_the_chosen_switch() {
    let dir = tempfile::tempdir().unwrap();
    let setting = Setting::CloseFinished;
    let saved = Mutex::new(false);
    let at = stand_in::serve(move |asked| {
        if asked.what == format!("POST {}", wire::ACT) {
            let mut on = saved.lock().unwrap();
            assert_eq!(
                serde_json::from_slice::<HomeRequest>(&asked.body).unwrap(),
                HomeRequest::Set {
                    to: [(setting, !*on)].into(),
                    quality: None,
                    local_model: None,
                    confirm: false,
                }
            );
            *on = !*on;
            asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap());
            return;
        }
        assert_eq!(
            asked.what,
            format!("GET {}?format={}", wire::FEED, wire::FORMAT)
        );
        let mut home = Home::empty();
        home.settings.rows.push(Row {
            setting,
            on: *saved.lock().unwrap(),
            fixed: None,
            note: None,
        });
        let line = serde_json::to_string(&HomeEvent::All(Box::new(home))).unwrap();
        asked.answer(200, &format!("{line}\n"));
    });
    let read = command(&dir, at, "close-finished").output().unwrap();
    let text = String::from_utf8(read.stdout).unwrap();
    assert!(
        read.status.success() && text.contains("off  close-finished"),
        "{text}"
    );
    assert!(text.contains(setting.says()));
    for (choice, on) in [("on", true), ("off", false)] {
        let out = command(&dir, at, &format!("close-finished {choice} --json"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let settings: Settings = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(settings.row(setting).unwrap().on, on);
    }
    let old = stand_in::serve(|asked| {
        asked.answer(200, &feed_with_quality(None));
    });
    let out = command(&dir, old, "close-finished --json")
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[test]
fn quality_checks_the_returned_value_even_when_the_service_reports_success() {
    let dir = tempfile::tempdir().unwrap();
    for reported in [None, Some(Quality::Best), Some(Quality::Balanced)] {
        let feed = feed_with_quality(reported.map(|value| QualityRow {
            value,
            fixed: None,
            best: "strongest choice".into(),
            balanced: "usual choice".into(),
            saved: None,
            note: None,
        }));
        let at = stand_in::serve(move |asked| {
            if asked.what == format!("POST {}", wire::ACT) {
                assert_eq!(
                    serde_json::from_slice::<HomeRequest>(&asked.body).unwrap(),
                    HomeRequest::ChangeDefault {
                        revision: "reviewed".into(),
                        edit: wire::DefaultEdit::Effort {
                            quality: Quality::Balanced,
                        },
                    }
                );
                asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap());
                return;
            }
            asked.answer(200, &feed);
        });
        let list = command(&dir, at, "").output().unwrap();
        assert!(list.status.success());
        let list = String::from_utf8(list.stdout).unwrap();
        assert_eq!(list.starts_with(Quality::LABEL), reported.is_some());
        assert!(list.contains("claim-resets"));
        for args in ["model-quality balanced", "--json model-quality balanced"] {
            let out = command(&dir, at, args).output().unwrap();
            if reported != Some(Quality::Balanced) {
                assert!(!out.status.success() && out.stdout.is_empty());
                assert!(String::from_utf8_lossy(&out.stderr).contains(
                    "Vapor's service is older than this command. Restart it with `vapor daemon restart`."
                ));
            } else if args.starts_with("--json") {
                assert!(out.status.success());
                let settings: Settings = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(settings.quality.unwrap().value, Quality::Balanced);
            } else {
                assert!(out.status.success());
                assert!(String::from_utf8_lossy(&out.stdout).contains("Balanced"));
            }
        }
        if let Some(value) = reported {
            let out = command(&dir, at, "model-quality").output().unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(out.status.success() && text.contains(value.says()));
            assert_eq!(text.contains("strongest choice"), value == Quality::Best);
            assert_eq!(text.contains("usual choice"), value == Quality::Balanced);
            assert!(!text.contains("claim-resets"));
        }
    }
}

#[test]
fn quality_shows_why_it_is_fixed_on_read_and_write() {
    let dir = tempfile::tempdir().unwrap();
    let reason = "Vapor couldn't read settings.json.";
    let feed = feed_with_quality(Some(QualityRow {
        value: Quality::Best,
        fixed: Some(reason.into()),
        best: String::new(),
        balanced: String::new(),
        saved: None,
        note: None,
    }));
    let at = stand_in::serve(move |asked| {
        if asked.what.starts_with("GET ") {
            asked.answer(200, &feed);
            return;
        }
        assert_eq!(asked.what, format!("POST {}", wire::ACT));
        let reply = HomeReply::Refused {
            why: wire::Refusal::Failed,
            say: reason.into(),
        };
        asked.answer(200, &serde_json::to_string(&reply).unwrap());
    });
    for args in ["", "model-quality"] {
        let out = command(&dir, at, args).output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.starts_with(Quality::LABEL) && text.contains(reason));
    }
    let out = command(&dir, at, "model-quality best --json")
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains(reason));
}

// [screen.person-only]
#[test]
fn sessions_and_bad_arguments_are_refused_before_contacting_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let at = "127.0.0.1:0".parse().unwrap();
    for args in ["", "claim-resets off", "model-quality best", "--json"] {
        let out = command(&dir, at, args)
            .env("VAPOR_SESSION_ID", "fixture")
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        let why = String::from_utf8(out.stderr).unwrap();
        assert!(
            why.contains("Only you") && why.lines().count() == 1,
            "{why}"
        );
    }
    for args in [
        "unknown",
        "claim-resets no",
        "claim-resets on off",
        "model-quality off",
        "claim-resets balanced",
        "--json --json",
    ] {
        let out = command(&dir, at, args).output().unwrap();
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("daemon"));
    }
    let down = command(&dir, at, "").output().unwrap();
    assert!(!down.status.success());
    assert!(String::from_utf8_lossy(&down.stderr).contains("vapor daemon start"));
}

// [settings.now] A service can accept a change even when the screen
// cannot read its answer. Check the feed and the requested row first.
#[test]
fn an_incompatible_feed_or_missing_setting_refuses_a_change_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    for status in [426, 200] {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let at = stand_in::serve(move |asked| {
            seen.lock().unwrap().push(asked.what.clone());
            if asked.what.starts_with("POST ") {
                asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap());
            } else {
                asked.answer(status, &feed_with_quality(None));
            }
        });
        for args in [
            "switch-logins off",
            "close-finished on --json",
            "model-quality balanced",
        ] {
            let out = command(&dir, at, args).output().unwrap();
            assert_eq!(
                std::mem::take(&mut *requests.lock().unwrap()),
                [format!("GET {}?format={}", wire::FEED, wire::FORMAT)],
                "{args} with HTTP {status}"
            );
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("vapor daemon restart"));
        }
    }
}

#[test]
fn a_lost_reply_never_repeats_a_change_or_reports_success() {
    let dir = tempfile::tempdir().unwrap();
    let feed = format!("GET {}?format={}", wire::FEED, wire::FORMAT);
    for lost_readback in [false, true] {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let at = stand_in::serve(move |asked| {
            let mut calls = seen.lock().unwrap();
            calls.push(asked.what.clone());
            match calls.len() {
                1 => asked.answer(200, &feed_with_quality(None)),
                2 if lost_readback => {
                    asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap())
                }
                _ => asked.answer(200, "{"),
            };
        });
        let out = command(&dir, at, "claim-resets off").output().unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("vapor settings"));
        let mut expected = vec![feed.clone(), format!("POST {}", wire::ACT)];
        if lost_readback {
            expected.push(feed.clone());
        }
        assert_eq!(*requests.lock().unwrap(), expected);
    }
}

// [shepherd.disk]
#[test]
fn shepherd_sends_a_local_absolute_folder_and_accepts_only_a_watch_reply() {
    use wire::{DiskAction, DiskReport};
    let dir = tempfile::tempdir().unwrap();
    let path = std::fs::canonicalize(dir.path()).unwrap();
    let folder = path.display().to_string();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let writes = observed.clone();
    let at = stand_in::serve(move |asked| {
        assert_eq!(asked.what, format!("POST {}", wire::ACT));
        let HomeRequest::DiskWatch { action } = serde_json::from_slice(&asked.body).unwrap() else {
            panic!()
        };
        writes.lock().unwrap().push(action.clone());
        let reply = match action {
            DiskAction::Watch {
                directory,
                reserve_bytes,
                recover_bytes,
            } => HomeReply::DiskWatch {
                watch: Some(DiskReport {
                    directory,
                    reserve_bytes,
                    recover_bytes,
                    low_since_ms: Some(1),
                    sampled_at_ms: Some(2),
                    available_bytes: Some(512),
                    update_pending: false,
                }),
            },
            DiskAction::Status => HomeReply::Done,
            DiskAction::Pause => HomeReply::DiskWatch { watch: None },
        };
        asked.answer(200, &serde_json::to_string(&reply).unwrap());
    });
    let run = |args: &str, session: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
        cmd.env_clear()
            .env("HOME", &path)
            .env("VAPOR_DAEMON_URL", format!("http://{at}"))
            .env("VAPOR_AUTH_TOKEN", "fixture")
            .current_dir(&path)
            .arg("shepherd")
            .args(args.split_whitespace());
        if session {
            cmd.env("VAPOR_SESSION_ID", "fixture");
        }
        cmd.output().unwrap()
    };
    assert!(run("watch --help", false).status.success());
    assert!(!run("pause", true).status.success());
    let out = run("watch --dir . --reserve 1GiB --recover 2GiB --json", false);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["watch"]["available_bytes"], 512);
    assert!(!run("status", false).status.success());
    let out = run("pause", false);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "Disk watch is off."
    );
    let actions = observed.lock().unwrap();
    let [
        DiskAction::Watch {
            directory,
            reserve_bytes: 1073741824,
            recover_bytes: 2147483648,
        },
        DiskAction::Status,
        DiskAction::Pause,
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    assert_eq!(
        std::path::Path::new(directory),
        std::path::Path::new(&folder)
    );
}

// [prompt.default] [sessions.by-hand] [usage.actions] [screen.person-only]
#[test]
fn here_reports_subscription_offers_without_requesting_a_persons_feed_for_an_agent() {
    use vapor_proto::home::Room;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".config/vapor/config.toml");
    let text = "[defaults]\ncodex='sol'\nclaude='sonnet'\nagy='carbon'\ngrok='grok'\n";
    vapor_telemetry::fsutil::write_private_atomic(&config, text.as_bytes()).unwrap();
    let mut home = vapor_home::sample::grok();
    let saved = vapor_providers::defaults::read(dir.path())
        .unwrap()
        .unwrap();
    home.choices.models = saved.models.clone();
    home.choices.personal = saved;
    for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
        model.room = Room::Ready;
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let received = requests.clone();
    let line = serde_json::to_string(&HomeEvent::All(Box::new(home))).unwrap();
    let at = stand_in::serve(move |asked| {
        received.lock().unwrap().push(asked.what.clone());
        asked.answer(200, &format!("{line}\n"));
    });
    let inspect = |agent, profile| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
        cmd.env_clear()
            .env("HOME", dir.path())
            .env("DO_NOT_TRACK", "1")
            .env("VAPOR_DAEMON_URL", format!("http://{at}"))
            .env("VAPOR_AUTH_TOKEN", "fixture")
            .current_dir(dir.path())
            .args(["connections", "here", "--json"]);
        if profile {
            cmd.env("CODEX_HOME", dir.path().join("shell-profile"));
        }
        if agent {
            cmd.env("VAPOR_SESSION_ID", "fixture-session");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let output = String::from_utf8(out.stdout).unwrap();
        assert!(!output.contains("claude-a") && !output.contains("fixture"));
        let result: serde_json::Value = serde_json::from_str(&output).unwrap();
        result["clients"].clone()
    };
    let unverified = inspect(true, false);
    assert!(requests.lock().unwrap().is_empty());
    let offered = inspect(false, false);
    for (client, model) in [
        ("codex", "sol"),
        ("claude", "sonnet"),
        ("agy", "carbon"),
        ("grok", "grok"),
    ] {
        let offline = &unverified[client]["subscription"];
        assert_eq!(offline["source"], "saved");
        assert_eq!(offline["preferred_model"], model);
        assert!(offline["available_model"].is_null());
        assert_eq!(offline["reason"], "unverified");
        let verified = &offered[client]["subscription"];
        assert_eq!(verified["available_model"], model);
        assert_eq!(verified["reason"], "ready");
    }
    assert_eq!(
        *requests.lock().unwrap(),
        [format!("GET {}?format={}", wire::FEED, wire::FORMAT)]
    );
    std::fs::write(
        &config,
        "[defaults]\ncodex='private-value'\nclaude='opus'\n",
    )
    .unwrap();
    let invalid = inspect(true, false);
    assert!(!invalid.to_string().contains("private-value"));
    assert_eq!(invalid["codex"]["subscription"]["reason"], "invalid");
    assert_eq!(invalid["claude"]["subscription"]["preferred_model"], "opus");
    assert_eq!(invalid["claude"]["subscription"]["reason"], "unverified");
    // [sessions.by-hand] A separate login selected by the shell can bypass
    // model defaults. Don't claim the feed proves its native start.
    std::fs::write(&config, text).unwrap();
    let profile = inspect(false, true);
    assert_eq!(profile["codex"]["subscription"]["reason"], "unverified");
    assert_eq!(profile["codex"]["subscription"]["preferred_model"], "sol");
    assert!(profile["codex"]["subscription"]["available_model"].is_null());
    assert_eq!(
        profile["claude"]["subscription"]["available_model"],
        "sonnet"
    );
}

// [sessions.by-hand] [prompt.default]
#[test]
fn a_saved_model_cannot_launch_a_native_default_after_a_lost_feed() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".config/vapor/config.toml");
    let text = "[defaults]\ncodex='sol'\nclaude='sonnet'\nagy='carbon'\n";
    vapor_telemetry::fsutil::write_private_atomic(&config, text.as_bytes()).unwrap();
    let at = stand_in::serve(move |asked| {
        asked.answer(200, "{");
    });
    for (client, model) in [("codex", "Sol"), ("claude", "Sonnet"), ("agy", "Carbon")] {
        let out = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .env_clear()
            .env("HOME", dir.path())
            .env("DO_NOT_TRACK", "1")
            .env("VAPOR_DAEMON_URL", format!("http://{at}"))
            .env("VAPOR_AUTH_TOKEN", "fixture")
            .current_dir(dir.path())
            .args([client, "--subscription", "--here", "example request"])
            .output()
            .unwrap();
        let why = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && why.contains(model), "{why}");
        assert!(!why.contains("example request"));
    }
    assert_eq!(std::fs::read_to_string(config).unwrap(), text);
}
