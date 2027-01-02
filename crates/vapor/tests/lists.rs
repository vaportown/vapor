// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor prints in a terminal names folders, logins, and pull requests, and other programs
//! chose those names. Each one is printed as text, in its own row.

use serde_json::{Value, json};
use std::net::SocketAddr;
use std::process::Command;
// The stand-ins are also part of the program's own tests, where the pool file is `crate::client`.
use vapor::client;

#[path = "../src/onboarding/stand_in.rs"]
#[allow(dead_code)]
mod stand_in;

/// The name of a folder with escape sequences, a new line, and a change of direction.
const FOLDER: &str = "api\u{1b}[2J\nred\u{9b}31m\u{7}\u{202e}end";

/// What the daemon knows about the folder's session, login, and pull request.
fn known(path: &str) -> Value {
    match path {
        "GET /v1/tasks" => json!([{
            "id": "lost", "prompt": "", "title": FOLDER, "provider": "claude", "cwd": FOLDER,
            "project": FOLDER, "rex_session": "vapor", "state": "failed", "headline": FOLDER,
            "created_at_secs": 1, "updated_at_secs": 1,
            "facets": {
                "vapor.lost": {},
                "vapor.native_session": {"id": "11223344-5566-7788-99aa-bbccddeeff00"}
            }
        }]),
        "GET /v1/health" => json!({"status": FOLDER, "version": FOLDER}),
        "GET /v1/snapshot" => json!({
            "generated_at_secs": 1, "leases": [], "metadata": {},
            "accounts": [{
                "id": FOLDER, "label": FOLDER, "provider": "claude", "config_dir": FOLDER,
                "readiness": "ready", "active_sessions": 0, "active_frontier_sessions": 0,
                "supports_images": true
            }]
        }),
        "GET /v1/accounts/health" => json!({
            "generated_at_secs": 1,
            "harnesses": [{
                "account_id": FOLDER, "label": FOLDER, "provider": "claude", "attempts_5m": 0,
                "transient_errors_5m": 0, "early_rate_limits_5m": 0, "auth_failures_5m": 0,
                "stalls_5m": 0, "measured_fuel_7d_micro": 0, "completed_attempts_7d": 0,
                "resets_observed_7d": 0, "earned_resets_7d": 0, "cooldown_secs_7d": 0,
                "health_score_bps": 10000, "degraded": false
            }]
        }),
        "GET /v1/harnesses/resets" => json!({
            "generated_at_secs": 1, "since_secs": 0,
            "marks": [{
                "account_id": FOLDER, "provider": "claude", "kind": "reset", "window": "weekly",
                "group": FOLDER, "observed_at_secs": 1
            }],
            "summaries": [{
                "account_id": FOLDER, "provider": "claude", "window": "weekly", "group": FOLDER,
                "resets": 1, "early_resets": 0, "claimed_resets": 0, "limits_reached": 0
            }]
        }),
        "GET /v1/prs" => json!([{
            "id": FOLDER, "forge": "gitlab", "forge_host": FOLDER, "repo": FOLDER, "pr": 7,
            "url": FOLDER, "kind": "internal", "state": FOLDER, "created_at_secs": 1,
            "updated_at_secs": 1, "followup": {"target_repo": FOLDER, "goal": FOLDER}
        }]),
        "GET /v1/prs/revivals" => json!([{
            "event_key": FOLDER, "repo": FOLDER, "pr": 7, "url": FOLDER, "head_sha": FOLDER,
            "action": "stale", "summary": FOLDER, "evaluation_prompt": FOLDER
        }]),
        _ => json!({}),
    }
}

fn add_by_email(home: &std::path::Path, daemon: String) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
    cmd.env_clear()
        .env("HOME", home)
        .env("VAPOR_DAEMON_URL", daemon)
        .env("VAPOR_AUTH_TOKEN", "fixture")
        .current_dir(home)
        .args(["harness", "add", "--provider", "claude"])
        .args(["--email", "dev@example.org"]);
    cmd
}

fn harness_add(home: &std::path::Path, daemon: String) -> Command {
    let mut cmd = add_by_email(home, daemon);
    cmd.arg("--config-dir").arg(home);
    cmd
}

#[cfg(unix)]
#[test]
fn adding_the_same_login_offline_changes_only_an_explicit_label() {
    let home = tempfile::tempdir().unwrap();
    let add = |args: &[&str]| {
        let daemon = format!("unix://{}/absent.sock", home.path().display());
        let out = harness_add(home.path(), daemon)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(add(&["--label", "First"]).contains("Added harness"));
    let pool = client::LocalPoolStore::open(home.path().join(".config/vapor/pool.json")).unwrap();
    let first = pool.snapshot().unwrap().accounts.remove(0);
    let mut held = stand_in::Home(home.path().into()).paused(&first.id, "Review");
    let renamed = add(&["--label", "Work"]);
    assert!(
        renamed.contains("already") && renamed.contains("Work"),
        "{renamed}"
    );
    assert!(!renamed.contains("Added harness"));
    held.label = "Work".into();
    assert_eq!(pool.snapshot().unwrap().accounts, [held]);
    assert_eq!(add(&[]), renamed);
    let named = add(&["--id", &first.id.0, "--label", "Office"]);
    assert!(
        named.contains("already") && named.contains("Office"),
        "{named}"
    );
    assert_eq!(add(&["--id", &first.id.0]), named);
    assert_eq!(pool.snapshot().unwrap().accounts.len(), 1);
}

// [usage.actions] The same local login can be added by address or by folder.
#[test]
fn adding_a_verified_default_claude_login_reuses_its_id_in_either_order() {
    for explicit_first in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let own = home.join(".claude");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"Dev@example.org"}}"#,
        )
        .unwrap();
        let add = |folder: Option<&std::path::Path>| {
            let mut cmd = add_by_email(home, format!("unix://{}/absent.sock", home.display()));
            if let Some(path) = folder {
                cmd.arg("--config-dir").arg(path);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        let path = own.as_path();
        assert!(add(explicit_first.then_some(path)).contains("Added harness"));
        let again = add((!explicit_first).then_some(path));
        assert!(
            again.contains("already has login `claude:dev-example`"),
            "{again}"
        );
        let pool = client::LocalPoolStore::open(home.join(".config/vapor/pool.json")).unwrap();
        let rows = pool.snapshot().unwrap().accounts;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].config_dir.as_deref(), path.to_str());
        // Another folder can hold a different organization for the same address.
        let work = home.join("work");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(
            work.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"dev@example.org"}}"#,
        )
        .unwrap();
        assert!(add(Some(&work)).contains("Added harness"));
        let out = add_by_email(home, format!("unix://{}/absent.sock", home.display()))
            .env("CLAUDE_CONFIG_DIR", &work)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("claude:dev-example-2")
        );
        assert_eq!(pool.snapshot().unwrap().accounts.len(), 2);
    }
}

// [usage.actions] A prior import may have chosen the other macOS keychain login.
#[test]
fn adding_a_verified_default_claude_login_prefers_the_recorded_folder() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let own = home.join(".claude");
    std::fs::create_dir(&own).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"dev@example.org"}}"#,
    )
    .unwrap();
    let add = || add_by_email(home, format!("unix://{}/absent.sock", home.display()));
    for (id, folder) in [("claude:old", false), ("claude:current", true)] {
        let mut cmd = add();
        cmd.args(["--id", id]);
        if folder {
            cmd.arg("--config-dir").arg(&own);
        }
        assert!(cmd.output().unwrap().status.success());
    }
    let state = home.join(".local/state/vapor");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("claude-login-place"), "named").unwrap();
    let out = add().output().unwrap();
    assert!(out.status.success());
    let words = String::from_utf8(out.stdout).unwrap();
    assert!(
        words.contains("already has login `claude:current`"),
        "{words}"
    );
    let pool = client::LocalPoolStore::open(home.join(".config/vapor/pool.json")).unwrap();
    assert_eq!(pool.snapshot().unwrap().accounts.len(), 2);
}

// [usage.actions] A new display name must not hide the address used to find an old profile.
#[cfg(unix)]
#[test]
fn a_claude_label_survives_an_offline_rename_and_import() {
    for explicit in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let saved = stand_in::Home(home.into());
        saved.furnish("127.0.0.1:1".parse().unwrap());
        let daemon = format!("unix://{}/absent.sock", home.display());
        let add = || add_by_email(home, daemon.clone());
        let old = add()
            .args(["--id", "claude:old", "--label", "dev@example.org (local)"])
            .output()
            .unwrap();
        assert!(old.status.success());
        let own = home.join(".claude");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(own.join("own-login"), "dev@example.org/team").unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"Dev@example.org"}}"#,
        )
        .unwrap();
        let expected = [("claude:old".into(), "Work".into(), Some(".claude".into()))];
        for _ in 0..2 {
            let mut cmd = add();
            if explicit {
                cmd.arg("--config-dir").arg(&own);
            }
            let out = cmd.args(["--label", "Work"]).output().unwrap();
            assert!(out.status.success(), "{out:?}");
            assert_eq!(saved.logins(), expected);
        }
        let import = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .env("VAPOR_CLAUDE_BIN", home.join("bin/claude"))
            .env("VAPOR_DAEMON_URL", daemon)
            .current_dir(home)
            .args(["harness", "import"])
            .output()
            .unwrap();
        assert!(import.status.success(), "{import:?}");
        assert_eq!(saved.logins(), expected);
    }
}

// [usage.actions] The two macOS login locations may hold different accounts.
#[test]
fn a_claude_label_cannot_rename_the_other_login_by_inference() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let add = || add_by_email(home, format!("unix://{}/absent.sock", home.display()));
    let own = home.join(".claude");
    std::fs::create_dir(&own).unwrap();
    let settings = r#"{"oauthAccount":{"emailAddress":"dev@example.org"}}"#;
    std::fs::write(home.join(".claude.json"), settings).unwrap();
    let saved = stand_in::Home(home.into());
    for (old, label) in [
        ("dev@example.org", "other@example.org"),
        ("dev@example.org (local)", "Work"),
        ("Personal", "Work"),
    ] {
        let first = add()
            .args(["--id", "claude:old", "--label", old])
            .output()
            .unwrap();
        assert!(first.status.success());
        let other = add()
            .args(["--id", "claude:other", "--label", label])
            .arg("--config-dir")
            .arg(&own)
            .output()
            .unwrap();
        assert!(other.status.success());
        let before = saved.logins();
        assert_eq!(before.len(), 2);
        for args in [&["--label", "Home"][..], &[]] {
            let out = add().args(args).output().unwrap();
            assert!(!out.status.success(), "{old} / {label} {out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("--id"));
            assert_eq!(saved.logins(), before);
        }
        let explicit = add().arg("--config-dir").arg(&own).output().unwrap();
        assert!(explicit.status.success());
        assert!(String::from_utf8_lossy(&explicit.stdout).contains("claude:other"));
        assert_eq!(saved.logins(), before);
    }
    // The old login provides no evidence about an independent, named folder.
    let separate = home.join("separate");
    std::fs::create_dir(&separate).unwrap();
    std::fs::write(separate.join(".claude.json"), settings).unwrap();
    let separate_add = || {
        add()
            .env("CLAUDE_CONFIG_DIR", &separate)
            .args(["--label", "Studio"])
            .output()
            .unwrap()
    };
    assert!(separate_add().status.success());
    let before = saved.logins();
    assert_eq!(before.len(), 3);
    assert!(separate_add().status.success());
    assert_eq!(saved.logins(), before);
}

// [usage.actions] An old command must leave the local login alone without a daemon.
#[test]
fn a_session_cannot_leave_an_indefinite_or_timed_hold_in_the_pool_file() {
    let home = tempfile::tempdir().unwrap();
    let daemon = format!("unix://{}/absent.sock", home.path().display());
    let added = harness_add(home.path(), daemon.clone()).output().unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let pool = client::LocalPoolStore::open(home.path().join(".config/vapor/pool.json")).unwrap();
    let first = pool.snapshot().unwrap().accounts.remove(0);
    for session in [false, true] {
        for extra in [vec![], vec!["--until", "2000000000"]] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
            cmd.env_clear()
                .env("HOME", home.path())
                .env("VAPOR_DAEMON_URL", &daemon)
                .current_dir(home.path())
                .args(["harness", "hold", &first.id.0, "--reason", "weekly limit"])
                .args(extra);
            if session {
                cmd.env("VAPOR_SESSION_ID", "fixture");
            }
            let out = cmd.output().unwrap();
            assert!(!out.status.success(), "{out:?}");
        }
    }
    assert_eq!(pool.snapshot().unwrap().accounts, [first]);
}

#[test]
fn harness_add_reports_the_daemons_result_and_prints_the_saved_id_safely() {
    let home = tempfile::tempdir().unwrap();
    for (status, words) in [
        (201, "Added harness"),
        (200, "already"),
        (404, "vapor daemon restart"),
        (405, "vapor daemon restart"),
    ] {
        let at = stand_in::serve(move |asked| {
            assert_eq!(
                asked.what,
                "POST /v1/accounts/add/claude?allocate=true&relabel=true"
            );
            let mut row: Value = serde_json::from_slice(&asked.body).unwrap();
            assert_eq!(row["label"], "Work");
            assert_eq!(row["claude"]["address"], "dev@example.org");
            assert!(row["claude"]["inferred_folder"].is_null());
            row["id"] = "claude:saved\nname".into();
            asked.answer(status, &row.to_string());
        });
        let out = harness_add(home.path(), format!("http://{at}"))
            .args(["--label", "Work"])
            .output()
            .unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert_eq!(out.status.success(), status < 400, "{said}");
        assert!(said.contains(words), "{said}");
        if out.status.success() {
            assert!(
                said.contains("claude:saved name") && said.contains("Work"),
                "{said}"
            );
        }
    }
}

#[test]
fn a_folders_name_is_printed_as_text_in_its_own_row() {
    let home = tempfile::tempdir().unwrap();
    let knows = stand_in::serve(|asked| {
        let reply = known(asked.what.split('?').next().unwrap()).to_string();
        asked.answer(200, &reply);
    });
    let refuses = stand_in::serve(|asked| {
        asked.answer(409, &format!("The folder {FOLDER} is gone."));
    });
    let printed = |daemon: SocketAddr, args: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .args(args.split(' '))
            .env_clear()
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", format!("http://{daemon}"))
            .current_dir(home.path())
            .output()
            .unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        let text = |c: char| c == '\n' || !c.is_control();
        assert!(said.chars().all(text), "{args}: {said:?}");
        assert!(said.contains("api"), "{args}: {said:?}");
        said
    };
    for list in [
        "daemon status",
        "sessions resume",
        "harness ls",
        "harness health",
        "harness resets",
        "harness status",
        "prs list",
        "prs revivals",
    ] {
        let said = printed(knows, list);
        for row in said.lines().filter(|row| row.contains("api")) {
            assert!(row.contains("end"), "{list}: {said:?}");
        }
        assert!(!said.contains('\u{202e}'), "{list}: {said:?}");
    }
    for refused in ["sessions resume lost", "prs list"] {
        printed(refuses, refused);
    }
}

#[test]
fn monitor_reads_authenticate_with_local_token_or_session_token_without_auth_env() {
    let home = tempfile::tempdir().unwrap();
    let token_dir = home.path().join(".local/share/vapor");
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("local-token"), "person-local-secret\n").unwrap();
    let session_tok = format!("vapor-session-{}.{}", "a".repeat(16), "b".repeat(64));

    let sample = json!({
        "id": "mon-1",
        "session_id": "vapor-1-100",
        "target": {"kind": "timer"},
        "phase": "active",
        "label": FOLDER,
        "prompt": "Check release.",
        "interval_secs": 300,
        "checks_fired": 0,
        "max_checks": 5,
        "created_at_secs": 100,
        "updated_at_secs": 100,
        "next_check_at_secs": 400,
        "expires_at_secs": 10000,
        "consecutive_errors": 0
    });
    let list_json = serde_json::to_string(&json!([sample])).unwrap();
    let one_json = serde_json::to_string(&sample).unwrap();

    let expected_person = "Bearer person-local-secret".to_owned();
    let expected_session = format!("Bearer {session_tok}");
    let server = stand_in::serve(move |asked| {
        let auth = asked.auth.as_deref().unwrap_or("");
        if auth != expected_person && auth != expected_session {
            asked.answer(401, "missing or wrong bearer token");
            return;
        }
        if asked.what.starts_with("GET /v1/monitors/mon-1") {
            asked.answer(200, &one_json);
        } else if asked.what.starts_with("GET /v1/monitors") {
            asked.answer(200, &list_json);
        } else {
            asked.answer(404, "not found");
        }
    });

    // Person outside a session (VAPOR_AUTH_TOKEN unset) authenticates with local-token file.
    for args in [&["monitor", "ls"][..], &["monitor", "show", "mon-1"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .args(args)
            .env_clear()
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", format!("http://{server}"))
            .current_dir(home.path())
            .output()
            .unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(out.status.success(), "{args:?}: {said}");
        assert!(said.contains("api") && said.contains("end"), "{said:?}");
        assert!(!said.contains('\u{202e}'), "{said:?}");
    }

    // Wrapped session (VAPOR_AUTH_TOKEN unset) authenticates with its session token.
    for args in [&["monitor", "ls"][..], &["monitor", "show", "mon-1"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .args(args)
            .env_clear()
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", format!("http://{server}"))
            .env("VAPOR_SESSION_ID", "vapor-1-100")
            .env("VAPOR_SESSION_TOKEN", &session_tok)
            .current_dir(home.path())
            .output()
            .unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(out.status.success(), "{args:?}: {said}");
        assert!(said.contains("mon-1"), "{said:?}");
    }
}

// [usage.actions] A session gets a new reading through its own credential.
// Keep a previous value and the service's private login data out of the reply.
#[test]
fn refresh_identifies_a_partial_pass_and_keeps_login_details_private() {
    let home = tempfile::tempdir().unwrap();
    let server = stand_in::serve(|asked| {
        if asked.what != "POST /v1/harnesses/refresh"
            || asked.auth.as_deref() != Some("Bearer fixture-session")
            || asked.body != br#""grok""#
        {
            asked.answer(403, "unexpected request");
            return;
        }
        let row = |id: &str| {
            json!({
                "account": {
                    "id":id, "provider":"grok", "label":"private", "config_dir":"private",
                    "readiness":"ready", "active_sessions":0, "active_frontier_sessions":0,
                    "supports_images":true, "facets":{"private":true}
                }
            })
        };
        let mut read = row("grok:a");
        read["account"]["usage"] = json!({
            "observed_at_secs":17, "weekly":{"used":1500,"window_secs":604800},
            "groups":[], "earned_reset_available":false
        });
        read["details"] = json!({"model":"grok-4.7",
            "additional_usage":{"mode":"limited","usedCents":5,"limitCents":100}});
        asked.answer(200, &json!([read, row(FOLDER)]).to_string());
    });
    let run = |options: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .args(["harness", "refresh", "grok"])
            .args(options)
            .env_clear()
            .env("DO_NOT_TRACK", "1")
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", format!("http://{server}"))
            .env("VAPOR_AUTH_TOKEN", "fixture-local")
            .env("VAPOR_SESSION_CREDENTIAL", "fixture-session")
            .current_dir(home.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(!text.contains("private"));
        text
    };
    let printed = run(&[]);
    assert_eq!(printed.lines().count(), 2);
    assert!(printed.contains("85% left") && printed.contains("$0.05 of $1.00"));
    assert!(!printed.contains(['\u{202e}', '\u{1b}']));
    let report: Value = serde_json::from_str(&run(&["--json"])).unwrap();
    assert_eq!(report["complete"], false);
    assert_eq!(report["logins"][0]["fresh"], true);
    assert_eq!(report["logins"][1]["fresh"], false);
    assert_eq!(report["logins"][1]["state"], "unverified");
    assert!(report["logins"][1]["usage"].is_null());
}

// [work.request]
#[test]
fn work_uses_the_callers_credential_and_only_expands_the_record_on_request() {
    use std::sync::mpsc;
    let home = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let reply = json!({"items":[{
        "card":{"id":8,"owner":{"mission":"m"},"title":"Retry once",
                "status":"Review needed","next":"Test the delay"},
        "record":{"id":8,"key":"retry","revision":4,"created":10,"updated":12,
                  "origin":{"session":"author"},"owner":{"mission":"m"},"project":"",
                  "title":"Retry once","next":"Test the delay","dependencies":[],"checks":[],
                  "target":{"head":head,"reviewer":"task-2","author":"author","review":null,
                            "url":"https://github.com/example/demo/pull/8"},"cancelled":false},
        "blockers":["Review needed","CI pending"],
        "history":[{"at":12,"actor":"author","revision":4,"edit":{"progress":{"next":"Test the delay"}}}]
    }]});
    let mut review = reply.clone();
    let item = &mut review["items"][0];
    item["record"]["key"] = json!("");
    item["record"]["origin"] = json!({"mission":"m"});
    item["record"]["next"] = json!("Review the commit");
    item["card"]["next"] = json!("Review the commit");
    item["blockers"] = json!(["Review needed"]);
    item["history"] = json!([]);
    let (tx, rx) = mpsc::channel();
    let server = stand_in::serve(move |asked| {
        let body: Value = serde_json::from_slice(&asked.body).unwrap();
        let auth = match asked.auth.as_deref() {
            Some("Bearer fixture-session") => "session",
            Some("Bearer fixture-local") => "person",
            _ => "unexpected",
        };
        tx.send((asked.what.clone(), auth, body.clone())).unwrap();
        if body["action"].get("change").is_some() {
            asked.answer(409, r#"{"error":"Read revision 5 before editing"}"#);
        } else if auth == "session" {
            asked.answer(200, &review.to_string());
        } else {
            asked.answer(200, &reply.to_string());
        }
    });
    let run = |session: bool, args: &[&str], ok: bool, action: Value| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
        cmd.env_clear()
            .env("HOME", home.path())
            .env("DO_NOT_TRACK", "1")
            .env("VAPOR_DAEMON_URL", format!("http://{server}"))
            .env("VAPOR_AUTH_TOKEN", "fixture-local")
            .current_dir(home.path());
        if session {
            cmd.env("VAPOR_SESSION_CREDENTIAL", "fixture-session");
        }
        let out = cmd.arg("work").args(args).output().unwrap();
        assert_eq!(out.status.success(), ok);
        let (route, auth, body) = rx.try_recv().unwrap();
        assert_eq!(route, "POST /v1/work");
        assert_eq!(auth, if session { "session" } else { "person" });
        assert_eq!(body, json!({"owner":null,"action":action}));
        assert!(rx.try_recv().is_err());
        let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(!text.contains("fixture-"));
        text
    };
    let list = run(false, &[], true, json!("list"));
    assert!(
        list.contains("8  rev 4")
            && list.contains("Review needed")
            && list.contains("Test the delay")
    );
    assert!(!list.contains("CI pending") && !list.contains(&head));
    let shown = run(false, &["show", "8"], true, json!({"show":{"id":8}}));
    assert!(shown.contains(&head) && shown.contains("task-2") && shown.contains("CI pending"));
    assert!(shown.contains("History") && shown.contains("progress"));
    let assigned = run(true, &["show", "8"], true, json!({"show":{"id":8}}));
    assert!(assigned.contains(&format!("vapor work review 8 4 {head}")));
    assert!(!assigned.contains("History") && !assigned.contains("Test the delay"));
    let full = run(
        false,
        &["show", "8", "--json"],
        true,
        json!({"show":{"id":8}}),
    );
    let report: Value = serde_json::from_str(&full).unwrap();
    assert_eq!(report["items"][0]["history"][0]["revision"], 4);
    let refused = run(
        true,
        &["review", "8", "4", &head, "changes", "Duplicate"],
        false,
        json!({"change":{"id":8,"revision":4,"edit":{"review":{"head":head,"pass":false,"finding":"Duplicate"}}}}),
    );
    assert!(refused.contains("revision 5"));
}
