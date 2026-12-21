// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::rex_client::{RexClient, RexSpawnResult};
use vapor_core::{RexSessionInfo, SplitDirection};
use vapor_proto::{AdoptSessionRequest, DispatchRequest, FocusTaskResponse, ProviderKind};

fn adoption(cwd: &str) -> AdoptSessionRequest {
    serde_json::from_value(json!({
        "session_id":"stable-wrapper", "cwd":cwd, "pid":0,
        "account_id":"codex:fixture", "provider":"codex", "rex_block":"stable-block"
    }))
    .unwrap()
}

#[tokio::test]
async fn adoption_checks_its_first_persisted_and_returned_title_but_retains_routing_identity() {
    let state = daemon(true);
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    let cwd = format!("/fixture/{VALUE}");
    let request = adoption(&cwd);
    let mut published = state.subscribe();
    let task = state.adopt_session(request.clone()).await.unwrap();
    assert_eq!(task.title, "[connection forge]");
    assert!(
        matches!(published.try_recv().unwrap(), vapor_proto::PoolEvent::TaskUpdated(first) if first.title == task.title)
    );
    assert_eq!(task.cwd, cwd);
    assert_eq!(task.project, VALUE);
    assert_eq!(task.rex_block.as_deref(), Some("stable-block"));
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .get_task(&task.id)
            .unwrap()
            .unwrap()
            .title,
        task.title
    );
    let refreshed = state.adopt_session(request).await.unwrap();
    assert_eq!(refreshed.id, task.id);
    assert_eq!(refreshed.title, task.title);
}

struct InspectLaunch {
    renames: std::sync::Mutex<Vec<String>>,
    db: vapor_store::VaporStore,
    prompt: String,
    cwd: String,
    expected_label: String,
    expected_provider: ProviderKind,
}

impl RexClient for InspectLaunch {
    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
        Ok(Vec::new())
    }

    fn create_session(
        &self,
        _: &str,
        cwd: &str,
        _: &str,
        pane: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let intent = self
            .db
            .get_task(task_id)?
            .expect("intent precedes Rex launch");
        assert_eq!(pane, self.expected_label, "initial Rex pane");
        assert_eq!(intent.title, self.expected_label, "first durable title");
        assert_eq!(intent.prompt, self.prompt, "actual provider prompt");
        assert_eq!(cwd, self.cwd);
        assert_eq!(intent.cwd, self.cwd);
        assert_eq!(provider, self.expected_provider);
        Ok(RexSpawnResult {
            session_id: "rex-stable".into(),
            window_id: None,
            block_id: None,
        })
    }

    fn create_window(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        unreachable!()
    }
    fn split_block(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: SplitDirection,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        unreachable!()
    }
    fn present_panes<'a>(
        &'a self,
        panes: &'a [crate::rex_client::RexPane],
    ) -> crate::rex_client::PaneUpdate<'a> {
        Box::pin(async move {
            self.renames
                .lock()
                .unwrap()
                .extend(panes.iter().map(|pane| {
                    let title = pane.title.as_deref().unwrap_or("<placement>");
                    match (pane.rank, pane.previous) {
                        (Some(rank), Some(previous)) => {
                            format!("{} {title} from {previous} to {rank}", pane.block)
                        }
                        (Some(rank), None) => format!("{} {title} at {rank}", pane.block),
                        (None, _) => format!("{} {title}", pane.block),
                    }
                }));
            // The first pane already has its launch label.
            let (matched, written) = (0..panes.len())
                .filter(|&i| panes[i].title.is_some())
                .partition(|&i| panes[i].block == "one");
            crate::rex_client::PaneLabels { matched, written }
        })
    }
    fn focus_block(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        unreachable!()
    }
}

#[tokio::test]
async fn dispatch_checks_display_sources_before_pane_slugging_and_preserves_the_real_route() {
    for rule in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().to_str().unwrap().to_owned();
        let prompt = format!("Investigate {VALUE}");
        let expected_label = if rule {
            "job-connection-forge"
        } else {
            "investigate-connection-forge"
        };
        let expected_provider = if rule {
            ProviderKind::Codex
        } else {
            ProviderKind::Claude
        };
        if rule {
            let config = home.path().join(".config/vapor");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("routing.toml"), format!("[[rules]]\nprompt_contains = [\"{VALUE}\"]\nset_provider = \"codex\"\nset_pane = \"job {VALUE}\"\n")).unwrap();
        }
        let state = daemon(true).with_home_dir(home.path().into());
        let rex = InspectLaunch {
            renames: Default::default(),
            db: state.vapor_store().unwrap(),
            prompt: prompt.clone(),
            cwd: cwd.clone(),
            expected_label: expected_label.into(),
            expected_provider,
        };
        let state = state.with_rex_client(Arc::new(rex));
        assert!(
            person(&state, "add", add_body("forge"))
                .await
                .0
                .is_success()
        );
        let task = state
            .dispatch_task(DispatchRequest {
                prompt: prompt.clone(),
                cwd: Some(cwd),
                provider: None,
                project: Some("fixture".into()),
                host_id: None,
            })
            .await
            .unwrap()
            .task;
        assert_eq!(task.prompt, prompt);
        assert_eq!(task.title, expected_label);
        assert_eq!(task.provider, expected_provider);
        assert_eq!(task.rex_session, "rex-stable");
    }
}

#[tokio::test]
async fn an_unreadable_registry_keeps_an_initial_name_out_of_rex_events_and_the_store() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(true).with_home_dir(home.path().into());
    let db = state.vapor_store().unwrap();
    let rex = InspectLaunch {
        renames: Default::default(),
        db: db.clone(),
        prompt: String::new(),
        cwd: String::new(),
        expected_label: String::new(),
        expected_provider: ProviderKind::Claude,
    };
    let state = state.with_rex_client(Arc::new(rex));
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    let store = store_of(&state);
    let key = store
        .keys()
        .unwrap()
        .into_iter()
        .find(|key| key.starts_with(LIVE_PREFIX))
        .unwrap();
    store
        .put(&key, &SecretBytes::copy_of(b"invalid-fixture-item"))
        .unwrap();
    let mut published = state.subscribe();
    let request = adoption(&format!("/fixture/{VALUE}"));
    assert!(state.adopt_session(request).await.is_err());
    let request = DispatchRequest {
        prompt: VALUE.into(),
        cwd: None,
        provider: None,
        project: None,
        host_id: None,
    };
    assert!(
        matches!(state.dispatch_task(request).await, Err(crate::state::DispatchError::Failed(message)) if message=="Session name redaction is unavailable.")
    );
    assert!(db.list_tasks().unwrap().is_empty());
    assert!(matches!(
        published.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

struct HeldRead {
    inner: Arc<dyn SecretStore>,
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    proceed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl SecretStore for HeldRead {
    fn backend(&self) -> vapor_os::secrets::Backend {
        self.inner.backend()
    }
    fn keys(&self) -> std::io::Result<Vec<String>> {
        if let Some(tx) = self.entered.lock().unwrap().take() {
            tx.send(()).unwrap();
            self.proceed
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        }
        self.inner.keys()
    }
    fn get(&self, key: &str) -> std::io::Result<Option<SecretBytes>> {
        self.inner.get(key)
    }
    fn put(&self, key: &str, v: &SecretBytes) -> std::io::Result<()> {
        self.inner.put(key, v)
    }
    fn delete(&self, key: &str) -> std::io::Result<bool> {
        self.inner.delete(key)
    }
}

// spec[verify session.title.regenerated] spec[verify session.title.fallback-scrubbed]
#[tokio::test]
async fn a_terminal_with_only_a_block_gets_the_full_session_title() {
    let state = daemon(true);
    let rex = Arc::new(InspectLaunch {
        renames: Default::default(),
        db: state.vapor_store().unwrap(),
        prompt: String::new(),
        cwd: String::new(),
        expected_label: String::new(),
        expected_provider: ProviderKind::Codex,
    });
    let state = state.with_rex_client(rex.clone());
    let mut task: vapor_proto::TaskRecord = serde_json::from_value(json!({
        "id":"local", "host_id":state.host_id(), "title":"Repair café checkout on iOS", "prompt":"private wording",
        "provider":"codex", "cwd":"/fixture", "project":"fixture", "rex_session":"",
        "rex_block":"active-block", "state":"working", "session_id":"wrapper", "pid":1234,
        "headline":"","created_at_secs":1,"updated_at_secs":1,"origin":"terminal"
    })).unwrap();
    for title in ["Repair café checkout on iOS", "补全支付流程"] {
        task.title = title.into();
        state.hold_tasks().upsert(task.clone());
        state.present_rex_panes().await;
    }
    assert_eq!(
        *rex.renames.lock().unwrap(),
        [
            "active-block Repair café checkout on iOS",
            "active-block 补全支付流程"
        ]
    );
}

// spec[verify session.grid.stable-order]
#[tokio::test]
async fn rex_receives_an_order_once_even_when_labels_refresh_and_the_grid_reopens() {
    let state = daemon(true);
    let rex = Arc::new(InspectLaunch {
        renames: Default::default(),
        db: state.vapor_store().unwrap(),
        prompt: String::new(),
        cwd: String::new(),
        expected_label: String::new(),
        expected_provider: ProviderKind::Codex,
    });
    let state = state.with_rex_client(rex.clone());
    let cell = |id: &str, pid: u32| {
        let task: vapor_proto::TaskRecord = serde_json::from_value(json!({
            "id":id, "host_id":state.host_id(), "title":"Scrolling", "prompt":"private wording",
            "provider":"codex", "cwd":"/fixture", "project":"fixture", "rex_session":"",
            "rex_block":id, "state":"working", "session_id":id, "pid":pid,
            "headline":"","created_at_secs":1,"updated_at_secs":1,"origin":"terminal"
        }))
        .unwrap();
        let cell = vapor_proto::rex_grid::Cell::local(&task, state.host_id()).unwrap();
        state.hold_tasks().upsert(task);
        cell
    };
    let (a, b) = (cell("one", 1234), cell("two", 1235));
    let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
    for (rows, ordered, title) in [
        (vec![&a, &b], true, "Scrolling"),
        (vec![&a, &b], false, ""),
        (vec![&b, &a], true, "<placement>"),
        (vec![&b], false, ""),
    ] {
        let grid = json!({"host_id":state.host_id(),"rows":rows});
        let request = axum::http::Request::post(vapor_proto::rex_grid::PATH)
            .header("content-type", "application/json")
            .header("authorization", "Bearer person")
            .body(axum::body::Body::from(grid.to_string()))
            .unwrap();
        let result = tower::ServiceExt::oneshot(app.clone(), request)
            .await
            .unwrap();
        assert_eq!(result.status(), axum::http::StatusCode::NO_CONTENT);
        for needs_order in [ordered, false] {
            state.present_rex_panes().await;
            let recorded = std::mem::take(&mut *rex.renames.lock().unwrap());
            if !needs_order {
                assert!(recorded.is_empty(), "{recorded:?}");
                continue;
            }
            assert_eq!(recorded.len(), rows.len());
            for (rank, cell) in rows.iter().enumerate() {
                assert!(
                    recorded.contains(&format!("{} {title} at {rank}", cell.block_id)),
                    "{recorded:?}"
                );
            }
        }
    }
    let c = cell("three", 1236);
    state.present_rex_panes().await;
    assert_eq!(
        std::mem::take(&mut *rex.renames.lock().unwrap()),
        ["three Scrolling"]
    );
    // A gesture carries only the interval it crossed. A stale neighbor
    // refuses the entire move. A label refresh never repeats the request.
    for (direction, pid, status, original) in [
        ("earlier", b.pid, 204, [2, 0, 1]),
        ("later", b.pid, 204, [1, 2, 0]),
        ("earlier", b.pid + 1, 409, [2, 0, 1]),
        ("later", b.pid + 1, 409, [1, 2, 0]),
    ] {
        let mut peer = b.clone();
        peer.pid = pid;
        let request = axum::http::Request::post(vapor_proto::rex_grid::PATH)
            .header("content-type", "application/json")
            .header("authorization", "Bearer person")
            .body(axum::body::Body::from(
                json!({
                    "host_id":state.host_id(),"rows":[&a, &peer, &c],"move":direction
                })
                .to_string(),
            ))
            .unwrap();
        let result = tower::ServiceExt::oneshot(app.clone(), request)
            .await
            .unwrap();
        assert_eq!(result.status(), status);
        let recorded = std::mem::take(&mut *rex.renames.lock().unwrap());
        if status == 204 {
            let expected = ["one", "two", "three"]
                .iter()
                .enumerate()
                .map(|(rank, name)| format!("{name} <placement> from {} to {rank}", original[rank]))
                .collect::<Vec<_>>();
            assert_eq!(recorded, expected);
        } else {
            assert!(recorded.is_empty());
        }
        state.present_rex_panes().await;
        assert!(rex.renames.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_rebound_task_while_its_label_is_checked_cannot_rename_the_previous_block() {
    let (entered, wait) = tokio::sync::oneshot::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let store = Arc::new(HeldRead {
        inner: store_of(&daemon(true)),
        entered: std::sync::Mutex::new(Some(entered)),
        proceed: std::sync::Mutex::new(proceed),
    });
    let state = restarted(store);
    let rex = Arc::new(InspectLaunch {
        renames: Default::default(),
        db: state.vapor_store().unwrap(),
        prompt: String::new(),
        cwd: String::new(),
        expected_label: String::new(),
        expected_provider: ProviderKind::Codex,
    });
    let state = state.with_rex_client(rex.clone());
    let task: vapor_proto::TaskRecord = serde_json::from_value(json!({
        "id":"rebound", "title":"Rename me", "prompt":"", "provider":"codex", "cwd":"/fixture",
        "host_id":state.host_id(), "pid":1234, "session_id":"wrapper",
        "project":"fixture","rex_session":"old-session","rex_block":"old-block", "state":"working",
        "headline":"","created_at_secs":1,"updated_at_secs":1,"origin":"dispatch"
    }))
    .unwrap();
    state.hold_tasks().upsert(task.clone());
    let working = state.clone();
    let rename = tokio::spawn(async move { working.present_rex_panes().await });
    wait.await.unwrap();
    let mut bound = task;
    bound.rex_session = "new-session".into();
    bound.rex_block = Some("new-block".into());
    state.hold_tasks().upsert(bound);
    release.send(()).unwrap();
    rename.await.unwrap();
    assert!(rex.renames.lock().unwrap().is_empty());
}
