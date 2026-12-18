// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The switch read end to end: a version another writer wrote, which the files do not
//! hold, is what placement, the model route, and the preview read.

use super::*;
use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use tower::ServiceExt;
use vapor_proto::{AccountId, AccountReadiness, DispatchRequest, ProviderKind, TaskRecord};
use vapor_store::definitions::DefinitionHead;

struct Rex;

fn spawned() -> Result<crate::rex_client::RexSpawnResult, String> {
    Ok(crate::rex_client::RexSpawnResult {
        session_id: "rex-s".into(),
        window_id: Some("rex-w".into()),
        block_id: Some("rex-b".into()),
    })
}

impl crate::rex_client::RexClient for Rex {
    fn list_sessions(&self) -> Result<Vec<vapor_core::RexSessionInfo>, String> {
        Ok(Vec::new())
    }
    fn create_session(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<crate::rex_client::RexSpawnResult, String> {
        spawned()
    }
    fn create_window(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<crate::rex_client::RexSpawnResult, String> {
        spawned()
    }
    fn split_block(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: vapor_core::SplitDirection,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<crate::rex_client::RexSpawnResult, String> {
        spawned()
    }
    fn focus_block(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<vapor_proto::FocusTaskResponse, String> {
        Err("not in this test".into())
    }
}

async fn post(app: axum::Router, path: &str, body: Value) -> Value {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200, "{path}");
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

/// Writes the next version as a person would, from `head` with `edit` applied.
fn person_writes(db: &VaporStore, head: &DefinitionHead, edit: impl FnOnce(&mut Value)) -> String {
    let mut document: Value = serde_json::from_slice(&head.body).unwrap();
    edit(&mut document);
    let body = settings::canonical_bytes(&document).unwrap();
    db.definition_append(&NewDefinitionVersion {
        owner: GLOBAL_OWNER,
        expected_revision: Some(head.revision),
        body: &body,
        author: "person",
        author_session: None,
        cause: "person",
        reason: "A test edit.",
        diff: None,
        decision: None,
        created: 1,
    })
    .unwrap()
    .expect("the head the test read")
    .hash
}

type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

#[tokio::test]
async fn a_version_another_writer_wrote_is_what_placement_and_the_model_route_read() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_owned();
    let project = home.join("src").join("sample");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let config = home.join(".config").join("vapor");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("routing.toml"),
        "default_provider = \"codex\"\n",
    )
    .unwrap();
    std::fs::write(
        config.join("mission-routing.json"),
        r#"{"version":1,"taste":["opus"],"complex":["sol"],"routine":["opus"]}"#,
    )
    .unwrap();

    let state = DaemonState::new(Default::default(), None, None)
        .with_home_dir(home.clone())
        .with_plugins(crate::plugins::PluginRegistry::load_from_dir(
            &home.join("none"),
        ))
        .with_rex_client(Arc::new(Rex));
    state.set_routing_scoped(true);
    let db = state.vapor_store().unwrap();
    state
        .upsert_account(vapor_proto::AccountRecord {
            facets: BTreeMap::new(),
            id: AccountId("local".into()),
            label: "local".into(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        })
        .await
        .unwrap();
    // The harness probes stand in: the first family of the orders the route read wins.
    // `during` runs inside one route resolution, as a concurrent writer would.
    let during: Hook = Arc::default();
    let fake: FakeRoutes = {
        let (home, during) = (home.clone(), Arc::clone(&during));
        Arc::new(move |class, orders| {
            let file = vapor_providers::mission_routing::load_preferences(&home);
            let family = orders
                .cloned()
                .unwrap_or_else(|| file.unwrap())
                .order(class)[0];
            if let Some(hook) = during.lock().unwrap().take() {
                hook();
            }
            let route = json!({"account_id":"local", "provider":family.provider(),
                "family":family, "model":"m", "effort":"high", "program":"/none"});
            Ok(vec![serde_json::from_value(route).unwrap()])
        })
    };
    *state.scoped_notes().fake_routes.lock().unwrap() = Some(fake);

    let dispatch = || async {
        let request = DispatchRequest {
            host_id: None,
            prompt: "@sample tidy the guide".into(),
            project: None,
            cwd: None,
            provider: None,
        };
        state.dispatch_task(request).await.unwrap().task
    };
    let read = |task: &TaskRecord| task.facets["vapor.settings"]["config"]["global"].clone();

    // The files are carried first.
    let task = dispatch().await;
    assert_eq!(task.provider, ProviderKind::Codex);
    let carried = db.definition_head(GLOBAL_OWNER).unwrap().unwrap();
    assert_eq!((carried.revision, carried.cause.as_str()), (1, "convert"));

    // A person's version that the files do not hold is what every reader follows.
    let written = person_writes(&db, &carried, |doc| {
        doc["settings"]["placement"]["default_provider"] = json!("antigravity");
        doc["settings"]["route"]["class_orders"]["taste"] = json!(["neon"]);
    });
    let task = dispatch().await;
    assert_eq!(task.provider, ProviderKind::Antigravity);
    assert_eq!(read(&task), json!(written));
    // The placement default pins this provider, so the wrapper does not classify it.
    assert!(!task.facets.contains_key("vapor.routing"));
    assert!(
        task.facets["vapor.settings"]["set_by"]
            .get("/route/class_orders")
            .is_none()
    );
    let app = crate::http::router(state.clone());
    let preview = json!({"project":"sample", "cwd":project, "work_class":"taste"});
    let previewed = post(app.clone(), "/v1/routing/preview", preview).await;
    assert_eq!(previewed["routes"][0]["family"], "neon", "{previewed}");
    assert_eq!(previewed["waiting"], json!([]), "{previewed}");

    // A mission's launch: its route reads the person's version, and its record names
    // that version even though another version lands while the route resolves.
    let host = state.host_id().0.clone();
    let brief = json!({"title":"Guide","project":"sample","cwd":project,"instructions":"Tidy",
        "work_class":"taste","daily_microfuel":0,"capacity_microfuel":100,"estimate_microfuel":40,
        "wake":{"kind":"at","at_secs":1}});
    let create = json!({"host":host,"mission_id":"guide","request_id":"create","expected_revision":0,
        "action":{"kind":"create","brief":brief}});
    post(app.clone(), "/v1/missions/commands", create).await;
    let run = db
        .mission_admit(&host, DaemonState::now_secs())
        .unwrap()
        .unwrap();
    let record = db.mission_run(&host, &run.id).unwrap().unwrap();
    let (provider, scoped) = state
        .mission_provider(&record, project.clone())
        .await
        .unwrap();
    assert_eq!(provider, ProviderKind::Antigravity);
    assert_eq!(scoped.unwrap().global, written);
    let later = {
        let db = db.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        *during.lock().unwrap() = Some(Box::new(move || {
            let head = db.definition_head(GLOBAL_OWNER).unwrap().unwrap();
            tx.send(person_writes(&db, &head, |doc| {
                doc["settings"]["route"]["class_orders"]["taste"] = json!(["opus"]);
            }))
            .unwrap();
        }));
        rx
    };
    state.launch_mission(&db, &record).await.unwrap();
    let later = later
        .try_recv()
        .expect("a version landed during the launch");
    let launched = db
        .list_tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.id == run.id)
        .unwrap();
    assert_eq!(launched.provider, ProviderKind::Antigravity);
    assert_eq!(read(&launched), json!(written));
    assert_eq!(
        launched.facets["vapor.settings"]["set_by"],
        json!({"/route/class_orders": "global"})
    );
    let head = db.definition_head(GLOBAL_OWNER).unwrap().unwrap();
    assert_eq!((head.revision, &head.hash), (3, &later));
    // The wrapper starts after the new head landed. It reads the exact version that
    // picked its provider, even though the orders in the file and new head differ.
    let response = app
        .oneshot(
            Request::get(format!("/v1/routing/launch/{}", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let raw = response.into_body().collect().await.unwrap().to_bytes();
    let orders = MissionRoutingPreferences::parse(&raw).unwrap();
    assert_eq!(serde_json::to_value(orders.taste).unwrap(), json!(["neon"]));

    assert!(state.set_task_facet(
        &run.id,
        "vapor.settings",
        json!({"config":{"global":"missing"}})
    ));
    let missing = crate::http::router(state.clone())
        .oneshot(
            Request::get(format!("/v1/routing/launch/{}", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), 409);
    let remote = crate::http::relay_router(state.clone())
        .oneshot(
            Request::get(format!("/v1/routing/launch/{}", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(remote.status(), 404);

    // The files are no longer carried: an edit adds no version and is not read.
    std::fs::write(
        config.join("routing.toml"),
        "default_provider = \"claude\"\n",
    )
    .unwrap();
    std::fs::write(config.join("mission-routing.json"), "{ not json").unwrap();
    let task = dispatch().await;
    assert_eq!(task.provider, ProviderKind::Antigravity);
    assert_eq!(read(&task), json!(later));
    assert_eq!(
        db.definition_head(GLOBAL_OWNER).unwrap().unwrap().revision,
        3
    );
    assert_eq!(state.routing_scoped_fallback(), None);

    // An ordinary dispatch with no pinned provider classifies the prompt. It must
    // carry the same family orders to the wrapper as a Mission run does.
    let unpinned = person_writes(&db, &head, |doc| {
        doc["settings"]["placement"]
            .as_object_mut()
            .unwrap()
            .remove("default_provider");
    });
    let classified = dispatch().await;
    assert!(classified.facets.contains_key("vapor.routing"));
    assert_eq!(read(&classified), json!(unpinned));
    assert_eq!(
        classified.facets["vapor.settings"]["set_by"]["/route/class_orders"],
        "global"
    );
    let head = db.definition_head(GLOBAL_OWNER).unwrap().unwrap();
    let bad = person_writes(&db, &head, |doc| *doc = json!([]));
    assert!(state.set_task_facet(&run.id, "vapor.settings", json!({"config":{"global":bad}})));
    let invalid = crate::http::router(state.clone())
        .oneshot(
            Request::get(format!("/v1/routing/launch/{}", run.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        invalid.status(),
        409,
        "a non-definition cannot supply default family orders"
    );
    assert!(state.scoped_snapshot().await.is_none());
    assert!(state.routing_scoped_fallback().is_some());
}

/// A pipe where `approvals.json` belongs is never opened, which would wait for a writer
/// with the cache lock held: the read falls back and says why.
#[test]
fn a_pipe_at_the_approvals_path_falls_back_without_waiting() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_owned();
    let config = home.join(".config").join("vapor");
    std::fs::create_dir_all(&config).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(config.join("approvals.json"))
        .status()
        .unwrap();
    assert!(made.success());
    let state = DaemonState::new(Default::default(), None, None).with_home_dir(home.clone());
    state.set_routing_scoped(true);
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = state.clone();
    std::thread::spawn(move || {
        let _ = tx.send(reader.scoped_snapshot_blocking(&home).is_some());
    });
    let read = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the read waited on the pipe");
    assert!(!read);
    assert_eq!(
        state.routing_scoped_fallback().as_deref(),
        Some("approvals.json is not a regular file")
    );
}
