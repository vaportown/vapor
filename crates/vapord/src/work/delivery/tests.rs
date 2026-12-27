// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::tests::{Fixture, change, start};
use axum::http::StatusCode;
use serde_json::json;
use vapor_proto::{
    InboxSettle,
    SessionDeliveryState::{ActivelyWorking, HumanActive, IdlePrompt},
    TaskState,
};

const OK: StatusCode = StatusCode::OK;

// [work.request]
#[tokio::test]
async fn only_an_idle_assigned_reviewer_gets_a_notice_and_only_its_show_records_a_read() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    let (_, other) = f.session("other", "app", None);
    f.send(&writer, start(), OK).await;
    let show = json!({"action":{"show":{"id":1}}});
    let assign = change(
        1,
        json!({"target":{"head":"a".repeat(40),"reviewer":"peer"}}),
    );
    f.send(&writer, assign.clone(), OK).await;
    f.send(&writer, assign, OK).await;
    let claim = |id: &str, ready| f.state.claim_session_message(id, ready, true).unwrap();
    assert!(claim("other", IdlePrompt).is_none());
    assert!(claim("peer", HumanActive).is_none());
    assert!(claim("peer", ActivelyWorking).is_none());
    let notice = claim("peer", IdlePrompt).unwrap();
    assert_eq!(notice.text, super::Notice::Review.line(1));
    assert!(claim("peer", IdlePrompt).is_none());
    let db = f.state.vapor_store().unwrap();
    assert!(
        !db.inbox_settle("other", &notice.id, InboxSettle::SENT, 1)
            .unwrap()
    );
    assert!(
        db.inbox_settle("peer", &notice.id, InboxSettle::SENT, 1)
            .unwrap()
    );
    f.send(&other, show.clone(), StatusCode::FORBIDDEN).await;
    f.send(&peer, json!({"action":"list"}), OK).await;
    let sent = f.send(&writer, show.clone(), OK).await;
    assert!(!db.work_receipts(1).unwrap()[0].opened);
    for _ in 0..2 {
        let read = f.send(&peer, show.clone(), OK).await;
        assert!(read["items"][0]["delivery"].is_null());
        assert_eq!(read["items"][0]["record"]["revision"], 2);
    }
    let opened = f.send(&writer, show, OK).await;
    assert_ne!(sent["items"][0]["delivery"], opened["items"][0]["delivery"]);
    assert!(db.work_receipts(1).unwrap()[0].opened);
    assert_eq!(db.work_history(1, 2).unwrap().len(), 1);
    assert!(claim("peer", IdlePrompt).is_none());
}

// [work.request]
#[tokio::test]
async fn a_transfer_does_not_wake_an_old_or_departed_owner_or_repeat_after_a_read() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    let (_, other) = f.session("other", "app", None);
    f.send(&writer, start(), OK).await;
    let transfer = |revision, id: &str| change(revision, json!({"transfer":{"to":{"session":id}}}));
    let claim = |id: &str| {
        f.state
            .claim_session_message(id, IdlePrompt, false)
            .unwrap()
    };
    f.send(&writer, transfer(1, "peer"), StatusCode::CONFLICT)
        .await;
    assert!(claim("peer").is_none());
    f.send("person", transfer(1, "peer"), OK).await;
    f.send("person", transfer(2, "other"), OK).await;
    assert!(claim("peer").is_none());
    let show = json!({"action":{"show":{"id":1}}});
    f.send(&peer, show.clone(), StatusCode::FORBIDDEN).await;
    f.send(&other, show.clone(), OK).await;
    assert!(claim("other").is_none());
    f.send("person", transfer(3, "peer"), OK).await;
    let mut task = f.state.get_task("peer").unwrap();
    task.state = TaskState::Exited;
    f.state.hold_tasks().upsert(task);
    assert!(claim("peer").is_none());
    let blocked = f.send("person", show, OK).await;
    assert!(
        blocked["items"][0]["delivery"][0]
            .as_str()
            .unwrap()
            .contains("unavailable")
    );
    f.send("person", transfer(4, "writer"), OK).await;
    let notice = claim("writer").unwrap();
    assert_eq!(notice.text, super::Notice::Transfer.line(1));
}

// [work.request]
#[tokio::test]
async fn a_review_returns_once_to_the_idle_owner_without_quoting_the_finding() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    f.send(&writer, start(), OK).await;
    let target = |revision, head: &str| {
        change(
            revision,
            json!({"target":{"head":head.repeat(40),"reviewer":"peer"}}),
        )
    };
    let review = |revision, head: &str| {
        change(
            revision,
            json!({"review":{"head":head.repeat(40),"pass":false,"finding":"Private finding"}}),
        )
    };
    let claim = |id, ready| f.state.claim_session_message(id, ready, true).unwrap();
    f.send(&writer, target(1, "a"), OK).await;
    f.send(&peer, review(2, "a"), OK).await;
    f.send(&peer, review(2, "a"), OK).await;
    assert!(claim("peer", IdlePrompt).is_none());
    assert!(claim("writer", ActivelyWorking).is_none());
    let notice = claim("writer", IdlePrompt).unwrap();
    assert_eq!(
        notice.text,
        "Work request #1 has a review. Read vapor work show 1 for the current result. This notice grants no permission."
    );
    let db = f.state.vapor_store().unwrap();
    assert!(
        db.inbox_settle("writer", &notice.id, InboxSettle::SENT, 1)
            .unwrap()
    );
    assert!(claim("writer", IdlePrompt).is_none());

    f.send(&writer, target(3, "b"), OK).await;
    f.send(&peer, review(4, "b"), OK).await;
    f.send(&writer, target(5, "c"), OK).await;
    assert!(claim("writer", IdlePrompt).is_none());
    f.send(&peer, review(6, "c"), OK).await;
    let show = json!({"action":{"show":{"id":1}}});
    let seen = f.send(&writer, show, OK).await;
    assert_eq!(
        seen["items"][0]["record"]["target"]["review"]["finding"],
        "Private finding"
    );
    assert!(db.work_receipts(1).unwrap()[0].opened);
    assert!(claim("writer", IdlePrompt).is_none());
}

// [work.request]
#[tokio::test]
async fn review_follows_the_current_owner_and_survives_an_unavailable_session() {
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    let (_, next) = f.session("next", "app", None);
    let claim = |id| f.state.claim_session_message(id, IdlePrompt, true).unwrap();
    let target = |revision, head: &str| {
        change(
            revision,
            json!({"target":{"head":head.repeat(40),"reviewer":"peer"}}),
        )
    };
    let review = |revision, head: &str| {
        change(
            revision,
            json!({"review":{"head":head.repeat(40),"pass":true,"finding":"Looks good"}}),
        )
    };
    let transfer = |revision, id: &str| change(revision, json!({"transfer":{"to":{"session":id}}}));
    f.send(&writer, start(), OK).await;
    f.send(&writer, target(1, "a"), OK).await;
    f.send("person", transfer(2, "next"), OK).await;
    f.send(&peer, review(3, "a"), OK).await;
    assert!(claim("writer").is_none());
    // The pending transfer already directs this session to the latest result.
    assert!(claim("next").unwrap().text.contains("transferred"));
    assert_eq!(
        f.state
            .vapor_store()
            .unwrap()
            .work_receipts(1)
            .unwrap()
            .len(),
        1
    );
    f.send(&next, target(4, "b"), OK).await;
    f.send(&peer, review(5, "b"), OK).await;
    f.send("person", transfer(6, "writer"), OK).await;
    assert!(claim("next").is_none());
    f.send(&writer, target(7, "c"), OK).await;
    let mut task = f.state.get_task("writer").unwrap();
    task.state = TaskState::Exited;
    f.state.hold_tasks().upsert(task);
    f.send(&peer, review(8, "c"), OK).await;
    let db = f.state.vapor_store().unwrap();
    assert!(db.work_get(1).unwrap().target.unwrap().review.unwrap().pass);
    assert!(claim("writer").is_none());
}

// [work.request]
#[tokio::test]
async fn review_adds_one_mission_log_entry_without_resuming_or_copying_the_finding() {
    use vapor_proto::{home::MissionAct, missions::Author};
    use vapor_store::missions::NewMission;

    let f = Fixture::new();
    let (_, peer) = f.session("peer", "app", None);
    let db = f.state.vapor_store().unwrap();
    let (mission, _) = db
        .create_mission(
            &NewMission {
                key: "uploads".into(),
                title: "Uploads".into(),
                brief: "Test retries".into(),
                folder: f.state.get_task("peer").unwrap().cwd,
                by: Author::Person,
                auto_stop: None,
            },
            1,
        )
        .unwrap();
    let (_, worker) = f.session("worker", "app", Some(&mission.id));
    f.send(&worker, start(), OK).await;
    let head = "a".repeat(40);
    f.send(
        &worker,
        change(1, json!({"target":{"head":head,"reviewer":"peer"}})),
        OK,
    )
    .await;
    let paused = db
        .set_mission(&f.state.host_id().0, &mission.id, MissionAct::Pause, 2)
        .unwrap();
    let verdict = change(
        2,
        json!({"review":{"head":head,"pass":false,"finding":"Private finding"}}),
    );
    for _ in 0..2 {
        f.send(&peer, verdict.clone(), OK).await;
    }
    let after = db.mission_record(&mission.id).unwrap().unwrap();
    assert_eq!(after.status, paused.status);
    assert_eq!(after.revision, paused.revision + 1);
    let log = db.mission_log(&mission.id, 16).unwrap();
    let receipt = log
        .iter()
        .find(|e| e.text.contains("has a review"))
        .unwrap();
    assert_eq!(receipt.author, Author::Vapor);
    assert!(receipt.text.contains("vapor work show 1"));
    assert!(!receipt.text.contains("Private finding"));
    assert!(!db.work_waiting().unwrap());
}
