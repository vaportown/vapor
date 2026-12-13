// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the paired WebSocket from command admission through opening the provider wrapper.
#![cfg(unix)]

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
use vapor_proto::{AccountId, AccountReadiness, ProviderKind};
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
        printf '%s\n' "$@" > "$HOME/pane-argv"
        echo '{"session_id":"rex-s","initial_windows":[{"window_id":"rex-w","block_ids":["rex-b"]}]}'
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
    let routing = &task["facets"]["vapor.routing"];
    assert_eq!(routing["choice"], "hydrogen");
    assert_eq!(routing["family_order"], json!(["hydrogen"]));
    assert_eq!(state.list_tasks().len(), 1);
    let (status, receipt) = send(&mut wire, &host.0, "hydrogen", "read the file").await;
    assert_eq!(status, 200, "{receipt}");
    let prompt = receipt["task"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("vapor files path f_"));
    assert!(!receipt.to_string().contains("YWJj"));
    shutdown.send(true).unwrap();
    assert_eq!(relay.await.unwrap(), RelaySessionOutcome::Shutdown);
}
