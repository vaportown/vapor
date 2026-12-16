// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the paired WebSocket from command admission through opening the provider wrapper.
#![cfg(unix)]

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
use tower::ServiceExt;
use vapor_proto::{
    AccountId, AccountReadiness, AttachTaskRequest, PoolEvent, ProviderKind, SessionId,
};
use vapord::{
    DaemonState,
    relay::{RelayConfig, RelaySessionOutcome, run_relay_session},
};

#[tokio::test]
async fn selected_model_uses_the_paired_hosts_catalog_before_opening_rex() {
    const CHILD: &str = "VAPOR_TEST_PAIRED_MODEL_HOME";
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
                "selected_model_uses_the_paired_hosts_catalog_before_opening_rex",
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
        return;
    };
    let rex = home.join("rex");
    vapor_test_support::write_executable(
        &rex,
        r#"#!/bin/sh
case "$1 $2" in
    "session ls") echo '[]' ;;
    "session new")
        if [ -f "$HOME/pane-argv" ]; then block=rex-b-file; else block=rex-b; fi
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
    let host = vapor_proto::HostId("paired-studio".into());
    let policy = vapor_core::RoutingPolicy {
        frontier_sessions_per_account: 0,
        ..Default::default()
    };
    let state = DaemonState::new(policy, Some(home.join("state.json")), None)
        .with_home_dir(home.clone())
        .with_host_id(host.clone())
        // Dispatch sends a prompt and a folder, so the host must share content.
        .with_relay_content()
        .with_plugins(vapord::plugins::PluginRegistry::load_from_dir(
            &home.join("none"),
        ))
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = RelayConfig {
        relay_url: format!("http://{}", listener.local_addr().unwrap()),
        token: "fixture".into(),
        host_id: host.0.clone(),
        host_name: "Fixture host".into(),
    };
    let (shutdown, mut stop) = watch::channel(false);
    let daemon = state.clone();
    let relay = tokio::spawn(async move { run_relay_session(&cfg, &daemon, &mut stop).await });
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut wire = tokio_tungstenite::accept_async(socket).await.unwrap();
    let prompt = "    run the tests\n";
    let send = async |wire: &mut WebSocketStream<TcpStream>,
                      target: &str,
                      choice: &str,
                      prompt: &str| {
        let mut frame = json!({"type":"rpc_request","request_id":"dispatch","method":"POST","path":"/v2/dispatch",
            "body":{"host_id":target,"prompt":prompt,"cwd":home,"route":{"choice":choice,"ultra":false}}});
        if prompt == "read the file" {
            frame["body"]["capture"] = json!({"kind":"text","data":"YWJj"});
        }
        wire.send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let message = wire.next().await.unwrap().unwrap();
                if let Message::Text(text) = message {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    if frame["type"] == "rpc_response" && frame["request_id"] == "dispatch" {
                        return (frame["status"].as_u64().unwrap(), frame["body"].clone());
                    }
                }
            }
        })
        .await
        .expect("daemon did not answer a model dispatch")
    };
    assert_eq!(
        send(&mut wire, "other-studio", "hydrogen", prompt).await.0,
        409
    );
    // spec[ref routing.explain.output] The composer can offer another choice
    // after a refusal, but cannot send a pinned prompt to the available client.
    let (status, reason) = send(&mut wire, &host.0, "astra", prompt).await;
    assert_eq!(status, 422, "{reason}");
    let message = reason["error"].as_str().unwrap();
    assert!(
        message.contains("Codex") && message.contains("Auto"),
        "{message}"
    );
    assert!(!home.join("pane-argv").exists());
    assert!(state.list_tasks().is_empty());
    let (status, reason) = send(&mut wire, &host.0, "sonnet", prompt).await;
    assert_eq!(status, 422, "{reason}");
    assert!(state.list_tasks().is_empty());
    let (status, reason) = send(&mut wire, &host.0, "hydrogen", prompt).await;
    assert_eq!(status, 422, "{reason}");
    assert!(reason["error"].as_str().unwrap().contains("wrapper"));
    let long_prompt = "x".repeat(vapor_core::dispatch::MAX_DIRECT_PROMPT_BYTES + 1);
    for bad in [&long_prompt[..], "null\0byte"] {
        assert_eq!(send(&mut wire, &host.0, "hydrogen", bad).await.0, 422);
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
    // spec[ref routing.explain.output] A release can disappear and return without a CLI update.
    std::fs::write(home.join("withdrawn"), "").unwrap();
    // A missing family, a confirmed offer at its limit, and a failed probe
    // each need different advice. None may open a pane or switch providers.
    for (choice, unreadable, detail, action) in [
        ("hydrogen", false, "no matching model", "Choose"),
        ("carbon", false, "Frontier", "Standard"),
        ("frontier", false, "Frontier", "Standard"),
        ("carbon", true, "verify", "Harnesses"),
    ] {
        if unreadable {
            std::fs::write(home.join("unreadable"), "").unwrap();
        }
        let (status, reason) = send(&mut wire, &host.0, choice, prompt).await;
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
    std::fs::remove_file(home.join("withdrawn")).unwrap();
    let config = home.join(".config/vapor");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("routing.toml"),
        "[[rules]]\nprompt_contains = ['migration']\nset_provider = 'codex'\n\
         [[rules]]\nprompt_contains = ['read the file']\nset_provider = 'antigravity'\n",
    )
    .unwrap();
    let (status, reason) = send(&mut wire, &host.0, "hydrogen", "Review the migration").await;
    assert_eq!(status, 422, "{reason}");
    assert!(
        reason["error"]
            .as_str()
            .unwrap()
            .contains("assigned provider")
    );
    assert!(!home.join("pane-argv").exists());
    assert!(state.list_tasks().is_empty());
    let (status, receipt) = send(&mut wire, &host.0, "hydrogen", prompt).await;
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
    let first_task_id = task["id"].as_str().unwrap().to_owned();
    let routing = &task["facets"]["vapor.routing"];
    assert_eq!(routing["choice"], "hydrogen");
    assert_eq!(routing["family_order"], json!(["hydrogen"]));
    assert!(task["facets"].get("vapor.initial_provider").is_none());
    assert_eq!(state.list_tasks().len(), 1);
    let (status, receipt) = send(&mut wire, &host.0, "hydrogen", "read the file").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["task"]["provider"], "antigravity");
    assert_eq!(receipt["task"]["facets"]["vapor.initial_provider"], true);
    let file_task_id = receipt["task"]["id"].as_str().unwrap().to_owned();
    let prompt = receipt["task"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("vapor files cat f_"), "{prompt}");
    assert!(!prompt.contains("vapor files path"), "{prompt}");
    assert!(!receipt.to_string().contains("YWJj"));

    let id_start = prompt.find("f_").unwrap();
    let file_id = &prompt[id_start..id_start + 28];

    state.set_local_token("local-person".into());
    let app = vapord::http::router(state.clone());
    for (task_id, wrapper_name, block) in [
        (&first_task_id, "wrapper-ungranted", "rex-b"),
        (&file_task_id, "wrapper-granted", "rex-b-file"),
    ] {
        state
            .attach_task(
                task_id,
                AttachTaskRequest {
                    native_session_id: None,
                    account_id: AccountId("fixture-hydrogen".into()),
                    session_id: SessionId(wrapper_name.into()),
                    pid: std::process::id(),
                    host_id: Some(host.clone()),
                    rex_block: Some(block.into()),
                },
            )
            .await
            .unwrap()
            .expect("attached local wrapper to dispatched task");
    }

    let issue_session_token = |wrapper_name: &'static str, report_id: &'static str| {
        let app = app.clone();
        let cwd = home.to_string_lossy().into_owned();
        async move {
            let started = PoolEvent::SessionStarted {
                session_id: SessionId(wrapper_name.into()),
                account_id: AccountId("fixture-hydrogen".into()),
                provider: ProviderKind::Antigravity,
                cwd,
                started_at_secs: 1_765_000_000,
            };
            let body = json!({"id": report_id, "type": "session.started", "event": started});
            let req = Request::builder()
                .method(Method::POST)
                .uri("/v2/events/reports")
                .header("host", "127.0.0.1:7845")
                .header("content-type", "application/json")
                .header("authorization", "Bearer local-person")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let parsed: Value = serde_json::from_slice(&bytes).unwrap();
            parsed["session_token"].as_str().unwrap().to_owned()
        }
    };

    let ungranted_token = issue_session_token("wrapper-ungranted", "rep-1").await;
    let granted_token = issue_session_token("wrapper-granted", "rep-2").await;

    let call_files = |uri: String, token: String| {
        let app = app.clone();
        async move {
            let req = Request::builder()
                .method(Method::GET)
                .uri(uri)
                .header("host", "127.0.0.1:7845")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let code = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (code, bytes.to_vec())
        }
    };

    let (code, body) = call_files(format!("/v2/files/{file_id}"), granted_token.clone()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body, b"abc");

    let (code, path_body) =
        call_files(format!("/v2/files/{file_id}/meta?path=true"), granted_token).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    assert!(!String::from_utf8_lossy(&path_body).contains("files/objects"));

    let (code, _) = call_files(format!("/v2/files/{file_id}"), ungranted_token).await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    shutdown.send(true).unwrap();
    assert_eq!(relay.await.unwrap(), RelaySessionOutcome::Shutdown);
}
