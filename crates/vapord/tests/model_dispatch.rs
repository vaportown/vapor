// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Starts a session with a chosen model, from the person's request to the provider wrapper.
#![cfg(unix)]

use axum::{Router, body::Body, http::Request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tower::ServiceExt;
use vapor_proto::{AccountId, AccountReadiness, ProviderKind};
use vapord::DaemonState;

/// Asks as the person to start `prompt` with `choice` on `host`.
async fn start(app: &Router, host: &str, choice: &str, prompt: &str) -> (u16, Value) {
    send(app, &body(host, choice, prompt)).await
}

fn body(host: &str, choice: &str, prompt: &str) -> Value {
    json!({
        "host_id": host,
        "prompt": prompt,
        "cwd": std::env::var("HOME").unwrap(),
        "route": {"choice": choice, "ultra": false},
    })
}

async fn send(app: &Router, body: &Value) -> (u16, Value) {
    let request = Request::post("/v2/dispatch")
        .header("content-type", "application/json")
        .header("authorization", "Bearer local-person")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_chosen_model_opens_rex_only_when_this_host_offers_it() {
    const CHILD: &str = "VAPOR_TEST_CHOSEN_MODEL_HOME";
    let Some(home) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        vapor_test_support::write_executable(
            home.join("agy"),
            r#"#!/bin/sh
[ "$1" = models ] || exit 1
if [ -f "$HOME/unreadable" ]; then
    echo 'private probe output' >&2
    exit 1
fi
if [ -f "$HOME/withdrawn" ]; then
    printf 'gemini-10-carbon-max\tCarbon\n'
else
    printf 'gemini-10-hydrogen-max\tHydrogen\n'
fi
"#,
            0o700,
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_chosen_model_opens_rex_only_when_this_host_offers_it",
                "--nocapture",
            ])
            .env(CHILD, home)
            .env("HOME", home)
            .env("PATH", home)
            .env_remove("VAPOR_AGY_BIN")
            .env_remove("OH_AGY_BIN")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The session that named an attached file said that it left the file out.
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(
            log.contains("the session starts without the attached file"),
            "{log}"
        );
        return;
    };
    let rex = home.join("rex");
    vapor_test_support::write_executable(
        &rex,
        r#"#!/bin/sh
case "$1 $2" in
    "session ls") echo '[]' ;;
    "session new")
        block=rex-b
        [ -f "$HOME/pane-argv" ] || block=rex-a
        printf '%s\n' "$@" > "$HOME/pane-argv"
        echo "{\"session_id\":\"rex-s\",\"initial_windows\":[{\"window_id\":\"rex-w\",\"block_ids\":[\"$block\"]}]}"
        ;;
esac
"#,
        0o700,
    );
    let wrapper = home.join(".local/bin/vapor");
    std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    vapor_test_support::write_executable(&wrapper, "#!/bin/sh\nexit 2\n", 0o700);
    let profile = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&profile).unwrap();
    let host = vapor_proto::HostId("studio".into());
    let state = DaemonState::new(Default::default(), Some(home.join("state.json")), None)
        .with_home_dir(home.clone())
        .with_host_id(host.clone())
        .with_rex_client(Arc::new(vapord::rex_client::CliRexClient::with_binary(rex)));
    state
        .upsert_account(vapor_proto::AccountRecord {
            id: AccountId("fixture-hydrogen".into()),
            label: "Fixture".into(),
            provider: ProviderKind::Antigravity,
            readiness: AccountReadiness::Ready,
            config_dir: Some(profile.to_string_lossy().into_owned()),
            host_id: None,
            pinned_host: None,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            facets: BTreeMap::new(),
        })
        .await
        .unwrap();
    state.set_local_token("local-person".into());
    let app = vapord::http::router(state.clone());
    let prompt = "    run the tests\n";
    let (status, reason) = start(&app, "other-studio", "hydrogen", prompt).await;
    assert_eq!(status, 422, "{reason}");
    assert!(
        reason["error"]
            .as_str()
            .unwrap()
            .contains("Select the host")
    );
    // The composer can offer another choice
    // after a refusal, but cannot send a pinned prompt to the available client.
    let (status, reason) = start(&app, &host.0, "astra", prompt).await;
    assert_eq!(status, 422, "{reason}");
    let message = reason["error"].as_str().unwrap();
    assert!(
        message.contains("Codex") && message.contains("Auto"),
        "{message}"
    );
    assert!(!home.join("pane-argv").exists());
    assert!(state.list_tasks().is_empty());
    let (status, reason) = start(&app, &host.0, "sonnet", prompt).await;
    assert_eq!(status, 422, "{reason}");
    assert!(state.list_tasks().is_empty());
    let (status, reason) = start(&app, &host.0, "hydrogen", prompt).await;
    assert_eq!(status, 422, "{reason}");
    assert!(reason["error"].as_str().unwrap().contains("wrapper"));
    let long_prompt = "x".repeat(vapor_core::dispatch::MAX_DIRECT_PROMPT_BYTES + 1);
    for bad in [&long_prompt[..], "null\0byte"] {
        assert_eq!(start(&app, &host.0, "hydrogen", bad).await.0, 422);
    }
    assert!(!home.join("pane-argv").exists());
    assert!(state.list_tasks().is_empty());
    vapor_test_support::write_executable(
        &wrapper,
        r#"#!/bin/sh
[ "$1 $2" = "model-wrapper --probe" ]
"#,
        0o700,
    );
    // A release can disappear and return without a CLI update.
    std::fs::write(home.join("withdrawn"), "").unwrap();
    // A missing family and a failed probe each need different advice.
    // Neither may open a pane or switch providers.
    for (choice, unreadable, detail, action) in [
        ("hydrogen", false, "no matching model", "Choose"),
        ("carbon", true, "verify", "Harnesses"),
    ] {
        if unreadable {
            std::fs::write(home.join("unreadable"), "").unwrap();
        }
        let (status, reason) = start(&app, &host.0, choice, prompt).await;
        assert_eq!(status, 422, "{reason}");
        let message = reason["error"].as_str().unwrap();
        assert!(
            message.contains(detail) && message.contains(action),
            "{message}"
        );
        assert!(!message.contains("private") && !message.contains("routing rules"));
        assert!(message.len() <= 256 && !message.chars().any(char::is_control));
    }
    assert!(!home.join("pane-argv").exists());
    assert!(state.list_tasks().is_empty());
    std::fs::remove_file(home.join("unreadable")).unwrap();
    // However many sessions already use the best models of a login, the person's choice starts.
    for i in 0..3 {
        let held = vapor_proto::AcquireLeaseRequest {
            session_id: vapor_proto::SessionId(format!("busy-{i}")),
            host_id: host.clone(),
            provider: ProviderKind::Antigravity,
            tier: vapor_proto::ModelTier::Frontier,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 600,
        };
        assert!(state.acquire_lease(held).await.unwrap().is_some());
    }
    let (status, receipt) = start(&app, &host.0, "carbon", prompt).await;
    assert_eq!(status, 200, "{receipt}");
    let routing = &receipt["task"]["facets"]["vapor.routing"];
    assert_eq!(routing["family_order"], json!(["carbon"]));
    std::fs::remove_file(home.join("withdrawn")).unwrap();
    // Vapor stores no files, so a start that names one opens without it.
    let mut attached = body(&host.0, "hydrogen", prompt);
    attached["capture"] = json!({"kind":"text","data":"YWJj"});
    let (status, receipt) = send(&app, &attached).await;
    assert_eq!(status, 200, "{receipt}");
    let task = &receipt["task"];
    assert_eq!(task["rex_block"], "rex-b");
    assert_eq!(task["prompt"], prompt);
    let args = std::fs::read_to_string(home.join("pane-argv")).unwrap();
    assert!(
        args.ends_with(&format!(
            "model-wrapper\nagy\n--task\n{}\n",
            task["id"].as_str().unwrap()
        )),
        "{args}"
    );
    let routing = &task["facets"]["vapor.routing"];
    assert_eq!(routing["choice"], "hydrogen");
    assert_eq!(routing["family_order"], json!(["hydrogen"]));
    assert!(task["facets"].get("vapor.initial_provider").is_none());
    // The same launch key sent twice starts one session.
    let mut keyed = body(&host.0, "hydrogen", prompt);
    keyed["receipt"] = json!({"id":"0123456789abcdef0123456789abcdef", "action":"start"});
    let (status, first) = send(&app, &keyed).await;
    assert_eq!(status, 200, "{first}");
    std::fs::remove_file(home.join("pane-argv")).unwrap();
    let (status, again) = send(&app, &keyed).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["task"]["id"], first["task"]["id"]);
    assert!(!home.join("pane-argv").exists());
    assert_eq!(state.list_tasks().len(), 3);
}
