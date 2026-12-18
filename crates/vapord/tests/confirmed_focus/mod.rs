// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    MockRexClient, TaskRecord, attach, claim_existing_pane, dispatch_req, state_with_project,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;
use vapord::relay::execute_rpc;

fn receipt(task: &TaskRecord) -> Value {
    let hash = |value: &str| format!("{:x}", Sha256::digest(value.as_bytes()));
    json!({
        "task_id": task.id, "host_id": task.host_id, "created_at_secs": task.created_at_secs,
        "provider": task.provider, "account_id": task.account_id, "session_id": task.session_id,
        "pid": task.pid, "rex_session": task.rex_session, "rex_window": task.rex_window,
        "rex_block": task.rex_block, "prompt_sha256": hash(&task.prompt),
        "cwd_sha256": hash(&task.cwd), "project_sha256": hash(&task.project)
    })
}

#[tokio::test]
async fn confirmed_focus_checks_rex_coordinates_and_keeps_the_session_label_local() {
    let rex = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with_project("confirmed-reply", &rex);
    let task = state
        .dispatch_task(dispatch_req("One chat"))
        .await
        .unwrap()
        .task;
    let app = vapord::http::router(state);
    let path = format!("/v1/tasks/{}/focus-confirmed", task.id);
    let post = || execute_rpc(&app, "POST", &path, Some(receipt(&task)));
    rex.inner.lock().unwrap().sessions[0].label = "private title".into();
    let (status, response) = post().await;
    assert_eq!(status, 200);
    assert!(response.get("rex_session_label").is_none());
    rex.inner.lock().unwrap().sessions[0].id = "elsewhere".into();
    assert_eq!(post().await.0, 412);
    {
        let mut current = rex.inner.lock().unwrap();
        current.sessions[0].id.clone_from(&task.rex_session);
        current.sessions[0].windows[0].id = "new-window".into();
    }
    assert_eq!(post().await.0, 412);
}

// spec[verify mission.reader.target]
#[tokio::test]
async fn confirmed_focus_opens_only_the_dispatched_chat_that_the_phone_reviewed() {
    let rex = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with_project("confirmed-focus", &rex);
    let first = state
        .dispatch_task(dispatch_req("Review café"))
        .await
        .unwrap()
        .task;
    let app = vapord::http::router(state.clone());
    let path = format!("/v1/tasks/{}/focus-confirmed", first.id);
    let post = |body| execute_rpc(&app, "POST", &path, Some(body));
    let initial = receipt(&first);
    assert_eq!(post(initial.clone()).await.0, 200);
    attach(&state, &first, "wrapper").await;
    assert_eq!(post(initial).await.0, 412);
    let task = state.get_task(&first.id).unwrap();
    let target = receipt(&task);
    for (key, wrong) in [
        ("host_id", json!("other")),
        ("task_id", json!("other")),
        ("provider", json!("codex")),
        ("created_at_secs", json!(first.created_at_secs + 1)),
        ("account_id", Value::Null),
        ("session_id", Value::Null),
        ("pid", Value::Null),
        ("rex_session", json!("other")),
        ("rex_window", json!("other")),
        ("rex_block", json!("other")),
        ("prompt_sha256", json!("0".repeat(64))),
        ("project_sha256", json!("0".repeat(64))),
        ("cwd_sha256", json!("0".repeat(64))),
    ] {
        let mut stale = target.clone();
        stale[key] = wrong;
        assert_eq!(post(stale).await.0, 412, "{key}");
        let mut missing = target.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(matches!(post(missing).await.0, 400 | 403 | 422), "{key}");
    }
    let mut extra = target.clone();
    extra["prompt"] = json!("unrequested");
    assert!(matches!(post(extra).await.0, 400 | 403 | 422));
    assert_eq!(rex.inner.lock().unwrap().focus_calls.len(), 1);
    let (status, response) = post(target.clone()).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["focused_block"], true);
    assert_eq!(response["rex_block"], target["rex_block"]);
    let other = state
        .dispatch_task(dispatch_req("A separate question"))
        .await
        .unwrap()
        .task;
    assert_eq!(post(receipt(&other)).await.0, 412);
    let competing = claim_existing_pane(&state, task.rex_block.as_deref().unwrap());
    state.adopt_session(competing).await.unwrap();
    assert_eq!(post(target).await.0, 412);
    assert_eq!(rex.inner.lock().unwrap().focus_calls.len(), 2);
}

#[tokio::test]
async fn confirmed_focus_rechecks_the_queued_receipt_and_reserves_only_the_pane_in_use() {
    let rex = Arc::new(MockRexClient::new());
    let (_dir, state) = state_with_project("focus-queue", &rex);
    let a = state
        .dispatch_task(dispatch_req("First chat"))
        .await
        .unwrap()
        .task;
    let b = state
        .dispatch_task(dispatch_req("Second chat"))
        .await
        .unwrap()
        .task;
    let (notify, started) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    rex.inner.lock().unwrap().focus_hold = Some((notify, wait));
    let router = vapord::http::router(state.clone());
    let open = |row: TaskRecord| {
        let app = router.clone();
        tokio::spawn(async move {
            let path = format!("/v1/tasks/{}/focus-confirmed", row.id);
            execute_rpc(&app, "POST", &path, Some(receipt(&row)))
                .await
                .0
        })
    };
    let limit = Duration::from_secs(5);
    let first = open(a.clone());
    timeout(limit, started).await.unwrap().unwrap();
    let queued = open(b.clone());
    super::settle().await;
    let claim = claim_existing_pane(&state, a.rex_block.as_deref().unwrap());
    let denied = timeout(limit, state.adopt_session(claim.clone()))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(denied.kind(), std::io::ErrorKind::WouldBlock);
    // A different pane can acquire its wrapper while the first is busy.
    timeout(limit, attach(&state, &b, "new-wrapper"))
        .await
        .unwrap();
    release.send(()).unwrap();
    assert_eq!(timeout(limit, first).await.unwrap().unwrap(), 200);
    assert_eq!(timeout(limit, queued).await.unwrap().unwrap(), 412);
    assert_eq!(rex.inner.lock().unwrap().focus_calls.len(), 1);
    timeout(limit, state.adopt_session(claim))
        .await
        .unwrap()
        .unwrap();
}
