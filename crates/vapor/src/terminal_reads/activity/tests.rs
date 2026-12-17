// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use std::{cell::Cell, fs, io::Write, process::Stdio};
use tokio::{io::AsyncReadExt, time::timeout};
use vapor_os::private_file::{self, Create};
use vapor_proto::{PoolSnapshot, TaskRecord};
use vapor_providers::codex::turn_token;

const THREAD: &str = "11111111-2222-4333-8444-555555555555";
const TURN: &str = "aaaaaaaa-2222-4333-8444-555555555555";

fn selected(pool: PoolSnapshot, task: TaskRecord) -> ToolRead {
    let mut state = TuiState::new(pool, vapor_tui::GraphicsMode::UnicodeTruecolor, "", "");
    state.workspace = serde_json::from_str(r#""sessions""#).unwrap();
    state.set_terminal_width(110);
    state.update_tasks(vec![task]);
    state
        .begin_tool_read("fixture-host")
        .expect("selected local task")
}

async fn measured(
    read: &ToolRead,
    first: &Availability,
    second: &Availability,
    previous: Option<Arc<Proof>>,
) -> Option<(Proof, u8)> {
    let initial = Cell::new(true);
    probe(read, previous, || {
        std::future::ready(Some(if initial.replace(false) {
            first.clone()
        } else {
            second.clone()
        }))
    })
    .await
}

// spec[verify session.live.freshness] spec[verify session.activity.no-arguments]
#[tokio::test]
async fn a_local_client_must_own_the_same_rollout_and_turn_throughout_the_read() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    if !vapor_os::codex::ACTIVE_ROLLOUT_SUPPORTED {
        assert!(
            active_rollout(
                std::process::id(),
                &home,
                THREAD,
                1024,
                Instant::now() + WINDOW
            )
            .is_none()
        );
        return;
    }
    let root = home.join("sessions/2026/12/17");
    fs::create_dir_all(&root).unwrap();
    let file = root.join(format!("rollout-2026-12-17T12-34-56-{THREAD}.jsonl"));
    let mut fixture = private_file::open(&file, Create::New).unwrap();
    for (kind, payload) in [
        (
            "session_meta",
            json!({"id":THREAD,"originator":"codex-tui","source":"cli","cwd":"/work","model_provider":"openai"}),
        ),
        ("event_msg", json!({"type":"task_started","turn_id":TURN})),
        (
            "response_item",
            json!({"type":"function_call","name":"read_file","call_id":"first","arguments":"PRIVATE"}),
        ),
        (
            "response_item",
            json!({"type":"function_call","name":"exec_command","call_id":"third","arguments":"PRIVATE"}),
        ),
        (
            "response_item",
            json!({"type":"function_call","name":"exec_command","call_id":"second","arguments":"PRIVATE"}),
        ),
    ] {
        writeln!(
            fixture,
            "{}",
            json!({"type":kind,"timestamp":"2026-12-17T12:34:56.123Z","payload":payload})
        )
        .unwrap();
    }
    drop(fixture);
    // The shell waits on one direct child with a private open writer. Closing
    // our input unblocks it even on an early test failure.
    let mut wrapper = tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"exec 4<&0; (exec 3>>"$1"; printf x; read line <&4 || :) & wait"#,
            "wrapper",
        ])
        .arg(&file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    timeout(
        Duration::from_secs(3),
        wrapper.stdout.as_mut().unwrap().read_u8(),
    )
    .await
    .unwrap()
    .unwrap();
    let pool=serde_json::from_value(json!({"generated_at_secs":11,
        "accounts":[{"id":"codex:fixture","label":"Local","provider":"codex","config_dir":home,"readiness":"ready",
            "active_sessions":1,"active_frontier_sessions":1,"supports_images":true}],
        "leases":[{"token":7,"account_id":"codex:fixture","host_id":"local","session_id":"wrapper","provider":"codex",
            "tier":"frontier","acquired_at_secs":1,"expires_at_secs":19}],"metadata":{}})).unwrap();
    let task=serde_json::from_value(json!({
        "id":"a","state":"working","title":"Check","project":"App","provider":"codex",
        "prompt":"Check the app.","cwd":"/work","rex_session":"desk","headline":"Running commands",
        "created_at_secs":1,"updated_at_secs":10,"host_id":"fixture-host","pid":wrapper.id(),"account_id":"codex:fixture",
        "session_id":"wrapper","facets":{"vapor.native_session":{"provider":"codex","account_id":"codex:fixture","id":THREAD}}
    })).unwrap();
    let read = selected(pool, task);
    let offered: Availability = serde_json::from_value(
        json!({"prompt_revision":1,"idle":false,"steer_turn":turn_token(THREAD,TURN),
        "target":{"subject":read.subject,"instance":"a".repeat(32),"generation":"b".repeat(32)}}),
    )
    .unwrap();
    let (proof, n) = measured(&read, &offered, &offered, None).await.unwrap();
    assert_eq!(n, 2);
    let proof = Arc::new(proof);
    for case in [
        "legacy",
        "idle",
        "replacement",
        "revision",
        "generation",
        "owner",
    ] {
        let mut other = offered.clone();
        match case {
            "legacy" => other.steer_turn = None,
            "idle" => other.idle = true,
            "replacement" => other.steer_turn = Some(turn_token(THREAD, THREAD)),
            "revision" => other.prompt_revision += 1,
            "generation" => other.target.generation = "c".repeat(32),
            "owner" => other.target.subject.host_id = "other".into(),
            _ => unreachable!(),
        }
        assert!(
            measured(&read, &offered, &other, Some(proof.clone()))
                .await
                .is_none(),
            "{case}"
        );
    }
    let mut wrong = read.clone();
    wrong.activity = vapor_proto::LiveActivity::ReadingFiles;
    assert!(measured(&wrong, &offered, &offered, None).await.is_none());
    let renamed = root.join(format!("rollout-2026-12-17T12-34-57-{THREAD}.jsonl"));
    fs::rename(&file, &renamed).unwrap();
    private_file::open(&file, Create::New)
        .unwrap()
        .write_all(&fs::read(&renamed).unwrap())
        .unwrap();
    assert!(
        measured(&read, &offered, &offered, Some(proof))
            .await
            .is_none()
    );
    drop(wrapper.stdin.take());
    assert!(
        timeout(Duration::from_secs(3), wrapper.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(measured(&read, &offered, &offered, None).await.is_none());

    // The signed-package fixture adds the exact task and offer it observed
    // on its disposable PTY. No socket or credentials enter this process.
    if std::env::var_os("VAPOR_TEST_TOOL_OBSERVATION").is_some() {
        packaged_local_tool_observation().await;
        println!("Verified the packaged tool observation.");
    }
}

async fn packaged_local_tool_observation() {
    let (pool, task, offer, expected): (PoolSnapshot, TaskRecord, Availability, Option<u8>) =
        serde_json::from_reader(std::io::stdin().lock().take(64 * 1024)).unwrap();
    let read = selected(pool, task);
    assert_eq!(read.thread, THREAD);
    assert!(read.profile == std::env::current_dir().unwrap().join("profile"));
    assert_eq!(
        measured(&read, &offer, &offer, None).await.map(|(_, n)| n),
        expected
    );
}
