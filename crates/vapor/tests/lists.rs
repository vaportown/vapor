// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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

fn harness_add(home: &std::path::Path, daemon: String) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
    cmd.env_clear()
        .env("HOME", home)
        .env("VAPOR_DAEMON_URL", daemon)
        .env("VAPOR_AUTH_TOKEN", "fixture")
        .current_dir(home)
        .args(["harness", "add", "--provider", "claude"])
        .args(["--email", "dev@example.org", "--config-dir"])
        .arg(home);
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
    let mut held = pool.hold_account(&first.id, "Review".into()).unwrap();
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

#[test]
fn harness_add_reports_the_daemons_result_and_prints_the_saved_id_safely() {
    let home = tempfile::tempdir().unwrap();
    for (status, words) in [
        (201, "Added harness"),
        (200, "already"),
        (405, "vapor daemon restart"),
    ] {
        let at = stand_in::serve(move |asked| {
            assert_eq!(
                asked.what,
                "POST /v1/accounts/add?allocate=true&relabel=true"
            );
            let mut row: Value = serde_json::from_slice(&asked.body).unwrap();
            assert_eq!(row["label"], "Work");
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
