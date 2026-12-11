// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A packaged reader exchanges frames with a real, isolated, reviewed host.
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdout, Command};
use vapor_proto::session_views::*;
use vapor_proto::{HostId, TaskRecord};
use vapord::state::DaemonState;

async fn update(lines: &mut Lines<BufReader<ChildStdout>>, generation: u64) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let line = lines.next_line().await.unwrap().expect("reader closed");
            let (seq, data) = line.split_once('\t').unwrap();
            let value: Value = serde_json::from_str(data).unwrap();
            if seq.parse::<u64>().unwrap() == generation && value["kind"] != "loading" {
                return value;
            }
        }
    })
    .await
    .expect("reader failed to deliver its page")
}

async fn mount(
    home: &std::path::Path,
    endpoint: &str,
    grant: &SessionViewProfile,
    mount: &str,
) -> (
    tokio::process::Child,
    tokio::process::ChildStdin,
    Lines<BufReader<ChildStdout>>,
) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vapor-plugin-host"))
        .arg("--sessions-view")
        .env_clear()
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let start = json!({"endpoint":endpoint,"reader":grant,"mount":mount});
    input
        .write_all(format!("{start}\n").as_bytes())
        .await
        .unwrap();
    (child, input, lines)
}

#[tokio::test]
#[ignore = "after the timed run: exercises the packaged helper process (see long_run)"]
async fn packaged_reader_finds_a_moved_row_and_withholds_a_retired_revision() {
    let home = tempfile::tempdir().unwrap();
    let host = "scoped-test";
    let state = DaemonState::new(Default::default(), None, None)
        .with_host_id(HostId(host.into()))
        .with_home_dir(home.path().into());
    let db = state.vapor_store().unwrap();
    let grant = db
        .create_session_view(&CreateSessionView {
            host_id: host.into(),
            project: "test".into(),
            instance_id: "reader".into(),
        })
        .unwrap()
        .unwrap();
    let admit = |id: &str, name: &str, when| {
        let task: TaskRecord = serde_json::from_value(json!({"id":id,"title":"unreviewed title",
            "prompt":"private source","cwd":"/fixture","project":"test","rex_session":"fixture",
            "state":"launching","headline":"private headline","provider":"codex","created_at_secs":1,
            "updated_at_secs":when,"host_id":host}))
        .unwrap();
        db.create_local_session_task(host, &task).unwrap();
        let prepared = db
            .prepare_session_view(
                &PrepareSessionView {
                    host_id: host.into(),
                    grant_id: grant.grant_id.clone(),
                    task_id: id.into(),
                    mode: SessionViewMode::Live,
                    name: Some(name.into()),
                    project_label: None,
                },
                &|_| Ok(true),
            )
            .unwrap()
            .unwrap();
        assert!(
            db.admit_session_view(
                &AdmitSessionView {
                    host_id: host.into(),
                    grant_id: grant.grant_id.clone(),
                    receipt: prepared.receipt
                },
                &|_| Ok(true)
            )
            .unwrap()
        );
        (task, prepared.row)
    };
    let (mut other, _) = admit("one", "First", 1u64);
    let (_, saved) = admit("two", "Second", 2);
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(vapord::http::serve_tcp(socket, state));
    let (mut child, mut input, mut lines) = mount(home.path(), &endpoint, &grant, "terminal").await;
    let first = update(&mut lines, 0).await;
    assert_eq!(first["rows"][0]["id"], saved.id);
    assert!(!first.to_string().contains("private") && !first.to_string().contains("unreviewed"));
    other.updated_at_secs = 3;
    db.upsert_task(&other).unwrap();
    let locate = format!("locate {} {}\n", saved.id, saved.revision);
    input.write_all(locate.as_bytes()).await.unwrap();
    let answer = update(&mut lines, 1).await;
    assert_eq!(answer["rows"][1], serde_json::to_value(&saved).unwrap());
    input.write_all(b"stop\n").await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(
        db.forget_session_view_row(&ForgetSessionViewRow {
            host_id: host.into(),
            grant_id: grant.grant_id.clone(),
            row_id: saved.id,
        })
        .unwrap()
    );
    let (mut child, mut input, mut lines) = mount(home.path(), &endpoint, &grant, "reopened").await;
    assert_eq!(update(&mut lines, 0).await["total"], 1);
    input.write_all(locate.as_bytes()).await.unwrap();
    assert_eq!(update(&mut lines, 1).await, json!({"kind":"unavailable"}));
    input.write_all(b"stop\n").await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    server.abort();
}
