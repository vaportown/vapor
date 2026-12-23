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
            }],
            "pool_horizon": {
                "pressure": "abundant", "active_ready_count": 1, "parked_available_count": 0,
                "last_standing_harness": true, "estimated_pool_remaining_microfuel": 0,
                "committed_mission_demand_microfuel": 0, "interactive_reserve_microfuel": 0,
                "missions_admitted": true, "reason": "One login is ready."
            }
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
