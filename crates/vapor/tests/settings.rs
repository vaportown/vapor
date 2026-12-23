// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};
use vapor::client;
use vapor_proto::home::{self as wire, Home, HomeEvent, HomeReply, HomeRequest};
use vapor_proto::settings::{Row, Setting, Settings};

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
                },
                Row {
                    setting: Setting::RenewSignIns,
                    on: false,
                    fixed: Some("VAPOR_AUTO_RENEW_SIGN_IN turns this off.".into()),
                },
            ],
            quality: None,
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
    let one = run("claim-resets");
    assert!(one.contains(Setting::ClaimResets.says()));
    assert!(!one.contains("renew-sign-ins"));
    let changed = run("claim-resets off");
    assert!(changed.contains("off  claim-resets"));
    assert!(!changed.contains("renew-sign-ins"));
    let all: Settings = serde_json::from_str(&run("--json claim-resets")).unwrap();
    assert!(!all.confirmed && !all.row(Setting::ClaimResets).unwrap().on);
    assert_eq!(all.rows.len(), 2);
    assert_eq!(
        *writes.lock().unwrap(),
        vec![HomeRequest::Set {
            to: [(Setting::ClaimResets, false)].into(),
            quality: None,
            confirm: false,
        }]
    );
}

#[test]
fn settings_person_refuses_sessions_and_bad_arguments_before_contacting_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let at = "127.0.0.1:0".parse().unwrap();
    for args in ["", "claim-resets off", "--json"] {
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

#[test]
fn a_lost_reply_never_repeats_a_change_or_reports_success() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let at = stand_in::serve(move |asked| {
        seen.lock().unwrap().push(asked.what.clone());
        asked.answer(200, "{");
    });
    let out = command(&dir, at, "claim-resets off").output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("vapor settings"));
    assert_eq!(
        *requests.lock().unwrap(),
        vec![format!("POST {}", wire::ACT)]
    );
}
