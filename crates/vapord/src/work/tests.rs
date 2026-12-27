// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
#[path = "notice_tests.rs"]
mod notice_tests;
#[path = "upgrade_tests.rs"]
mod upgrade_tests;
use crate::home::sessions::tests::task;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use vapor_core::RoutingPolicy;
use vapor_proto::{
    SessionId,
    home::Role,
    missions::{self, Author},
    work::ROUTE,
};
use vapor_store::missions::NewMission;

pub(super) struct Fixture {
    dir: tempfile::TempDir,
    pub(super) state: DaemonState,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(dir.path().join("pool.json")),
            None,
        );
        state.set_local_token("person".into());
        Self { dir, state }
    }

    pub(super) fn session(
        &self,
        id: &str,
        folder: &str,
        mission: Option<&str>,
    ) -> (String, String) {
        let path = self.dir.path().join(folder);
        std::fs::create_dir_all(&path).unwrap();
        let mut t = task(id);
        t.cwd = path.display().to_string();
        t.session_id = Some(SessionId(id.into()));
        t.host_id = Some(self.state.host_id().clone());
        if let Some(m) = mission {
            t.facets
                .insert(missions::FACET.into(), missions::facet(m, Role::Worker));
        }
        self.state.hold_tasks().upsert(t);
        self.state.tokens().issue(id, "report").unwrap().unwrap()
    }

    pub(super) async fn send(&self, who: &str, body: Value, expected: StatusCode) -> Value {
        let req = Request::post(ROUTE)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {who}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = crate::http::router(self.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(status, expected, "{reply}");
        assert!(
            !reply
                .to_string()
                .contains(&self.dir.path().display().to_string())
        );
        reply
    }
}

pub(super) fn change(revision: u64, edit: Value) -> Value {
    json!({"action":{"change":{"id":1,"revision":revision,"edit":edit}}})
}
pub(super) fn start() -> Value {
    json!({"action":{"start":{"key":"upload","title":"Retry once","next":"Private owner note"}}})
}

const OK: StatusCode = StatusCode::OK;
const NO: StatusCode = StatusCode::FORBIDDEN;
const CONFLICT: StatusCode = StatusCode::CONFLICT;

// [work.request]
#[tokio::test]
async fn review_reveals_only_the_assignment_and_requires_the_named_session() {
    let f = Fixture::new();
    let (wrapper, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    let (_, other) = f.session("other", "elsewhere", None);
    assert!(cards(&f.state).is_empty());
    f.send(&wrapper, start(), NO).await;
    let mut bad = start();
    bad["action"]["start"]["title"] = json!("bad\nrecord");
    f.send(&writer, bad, CONFLICT).await;
    f.send(&writer, start(), OK).await;
    assert_eq!(
        f.send(&writer, start(), OK).await["items"][0]["record"]["revision"],
        1
    );
    let show = json!({"action":{"show":{"id":1}}});
    f.send(&peer, show.clone(), NO).await;
    f.send(
        &peer,
        json!({"owner":{"session":"writer"},"action":"list"}),
        NO,
    )
    .await;
    let head = "a".repeat(40);
    let target = |reviewer: &str| change(1, json!({"target":{"head":head,"reviewer":reviewer}}));
    f.send(&writer, target("other"), CONFLICT).await;
    f.send(&writer, target("writer"), CONFLICT).await;
    f.send(&writer, target("peer"), OK).await;
    let seen = f.send(&peer, json!({"action":"list"}), OK).await;
    assert_eq!(seen["items"][0]["record"]["target"]["head"], head);
    assert!(!seen.to_string().contains("Private owner note"));
    f.send(&other, show.clone(), NO).await;
    f.send(
        &peer,
        change(2, json!({"progress":{"next":"Take over"}})),
        NO,
    )
    .await;
    let pass = change(
        2,
        json!({"review":{"head":head,"pass":true,"finding":"One upload"}}),
    );
    f.send(&writer, pass.clone(), NO).await;
    f.send("person", pass.clone(), NO).await;
    f.send(&peer, pass.clone(), OK).await;
    f.send(&peer, pass, OK).await;
    let read = f.send(&writer, show, OK).await;
    assert_eq!(read["items"][0]["history"].as_array().unwrap().len(), 2);
    f.send(&writer, change(2, json!("cancel")), CONFLICT).await;
    assert_eq!(cards(&f.state).len(), 1);
    f.send(
        &writer,
        change(3, json!({"finish":{"result":"Ready for draft"}})),
        OK,
    )
    .await;
    assert!(cards(&f.state).is_empty());
}

// [work.request] The reviewed head belongs to the assignment. The owner's
// completion receipt stays private after the assignment closes.
#[tokio::test]
async fn closed_review_hides_the_owners_merge_receipt() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    f.send(&writer, start(), OK).await;
    let head = "a".repeat(40);
    let receipt = "b".repeat(40);
    f.send(
        &writer,
        change(1, json!({"target":{"head":head,"reviewer":"peer"}})),
        OK,
    )
    .await;
    f.send(
        &peer,
        change(
            2,
            json!({"review":{"head":head,"pass":true,"finding":"Ready"}}),
        ),
        OK,
    )
    .await;
    let db = f.state.vapor_store().unwrap();
    db.work_change(
        1,
        3,
        "person",
        &Edit::Finish {
            result: "Done".into(),
        },
        12,
        None,
        None,
        |record| {
            record.result = Some("Done".into());
            record.merge_commit = Some(receipt.clone());
            Ok(())
        },
    )
    .unwrap();
    let show = json!({"action":{"show":{"id":1}}});
    let owner = f.send(&writer, show.clone(), OK).await;
    assert_eq!(owner["items"][0]["record"]["merge_commit"], receipt);
    let reviewer = f.send(&peer, show, OK).await;
    assert_eq!(reviewer["items"][0]["record"]["target"]["head"], head);
    assert!(!reviewer.to_string().contains(&receipt));
}

// [work.request]
#[tokio::test]
async fn one_off_to_mission_preserves_the_hold_and_retires_the_previous_owner() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let db = f.state.vapor_store().unwrap();
    let (m, _) = db
        .create_mission(
            &NewMission {
                key: "retries".into(),
                title: "Uploads".into(),
                brief: "Test retries".into(),
                folder: f.dir.path().join("app").display().to_string(),
                by: Author::Person,
                auto_stop: None,
            },
            1,
        )
        .unwrap();
    let (_, worker) = f.session("worker", "app", Some(&m.id));
    f.send(&writer, start(), OK).await;
    let hold = change(1, json!({"hold":{"reason":"Wait for owner"}}));
    f.send(&writer, hold.clone(), CONFLICT).await;
    f.send("person", hold, OK).await;
    let transfer = change(2, json!({"transfer":{"to":{"mission":m.id}}}));
    f.send(&writer, transfer.clone(), CONFLICT).await;
    let mut scoped = transfer;
    scoped["owner"] = json!({"session":"writer"});
    f.send("person", scoped.clone(), OK).await;
    f.send("person", scoped, OK).await;
    assert!(db.mission_has_open_work(&m.id).unwrap());
    f.send(&writer, start(), NO).await;
    f.send(&writer, json!({"action":{"show":{"id":1}}}), NO)
        .await;
    let read = f.send(&worker, json!({"action":"list"}), OK).await;
    assert_eq!(read["items"][0]["record"]["hold"], "Wait for owner");
    let release = change(3, json!("release"));
    f.send(&worker, release.clone(), CONFLICT).await;
    f.send(
        &worker,
        change(3, json!({"finish":{"result":"Done"}})),
        CONFLICT,
    )
    .await;
    f.send("person", release, OK).await;
    f.send(&worker, change(4, json!({"finish":{"result":"Done"}})), OK)
        .await;
    assert!(!db.mission_has_open_work(&m.id).unwrap());
    assert!(cards(&f.state).is_empty());
}

// [work.request] A stale or absent required replay must not disappear on the
// fast path. Rendering this card cannot require a Git process.
#[tokio::test]
async fn summary_carries_a_missing_replay_instead_of_suggesting_a_finish() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    f.send(&writer, start(), OK).await;
    let db = f.state.vapor_store().unwrap();
    db.work_change(
        1,
        1,
        "person",
        &Edit::Require {
            checks: vec!["upload.retry".into()],
        },
        11,
        None,
        None,
        |record| {
            record.checks.push(vapor_proto::verification::Requirement {
                id: "upload.retry".into(),
                digest: "a".repeat(64),
            });
            Ok(())
        },
    )
    .unwrap();
    let status = cards(&f.state)[0].status.clone();
    assert!(status.contains("upload.retry"), "{status}");
    let list = f.send(&writer, json!({"action":"list"}), OK).await;
    assert_eq!(list["items"][0]["card"]["status"], status);
}

// [work.request] Folder arguments cannot redirect a session to another
// project. Scope filters are applied before paging through past results.
#[tokio::test]
async fn project_history_and_export_respect_the_actor_and_folder() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    let folder = f.dir.path().join("app").display().to_string();
    let request = |verb: &str| json!({"action":{(verb):{"folder":folder,"days":7}}});
    let lookup = json!({"action":{"find":{"folder":folder,"key":"upload"}}});
    f.send(&writer, start(), OK).await;
    let share = json!({"action":{"share":{"id":1}}});
    for who in [&writer, &peer] {
        f.send(who, request("stats"), NO).await;
        f.send(who, share.clone(), NO).await;
    }
    f.send("person", share, OK).await;
    f.send(&writer, change(1, json!({"finish":{"result":"OK"}})), OK)
        .await;
    assert_eq!(
        f.send("person", request("stats"), OK).await["flow"]["finished"],
        1
    );
    for who in [&writer[..], "person"] {
        assert_eq!(
            f.send(who, lookup.clone(), OK).await["items"][0]["record"]["result"],
            "OK"
        );
    }
    assert_eq!(f.send(&peer, lookup, OK).await["items"], json!([]));
    assert_eq!(
        f.send(&writer, json!({"action":"list"}), OK).await["items"],
        json!([])
    );
}
