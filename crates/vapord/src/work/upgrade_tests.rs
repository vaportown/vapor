// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use vapor_proto::{
    home::MissionAct,
    work::{Outcome, UpgradePhase},
};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn proposal() -> Value {
    json!({"propose":{"plan":{
        "from":"1".repeat(64), "to":"2".repeat(64), "runner":"lab", "image":"3".repeat(64),
        "plan":"4".repeat(64)
    }}})
}

pub(super) fn operation(id: u64, rev: u64, op: Value) -> Value {
    let mut body = change(rev, json!({"upgrade":{"change":op}}));
    body["action"]["change"]["id"] = json!(id);
    body
}

fn record(reply: Value) -> Record {
    serde_json::from_value(reply["items"][0]["record"].clone()).unwrap()
}

fn signer() -> Ed25519KeyPair {
    // Public test fixture. Never generate a runner key in a Vapor session.
    Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap()
}

pub(super) fn authorize() -> Value {
    json!({"authorize":{"public_key":hex(signer().public_key().as_ref())}})
}

fn claim(r: &Record) -> Value {
    let bytes = work::statement(r, None).unwrap();
    operation(
        r.id,
        r.revision,
        json!({"claim":{"signature":hex(signer().sign(&bytes).as_ref())}}),
    )
}

pub(super) fn mission(f: &Fixture) -> String {
    mission_from(f, "release")
}

fn mission_from(f: &Fixture, key: &str) -> String {
    f.state
        .vapor_store()
        .unwrap()
        .create_mission(
            &NewMission {
                key: key.into(),
                title: "Release".into(),
                brief: "Check an upgrade".into(),
                folder: f.dir.path().join("app").display().to_string(),
                by: Author::Person,
                auto_stop: None,
            },
            1,
        )
        .unwrap()
        .0
        .id
}

// [work.request] Wire bytes, SQLite transaction, and reply projection. A
// timed-out claim, a hold and an owner transfer must leave one job to check.
#[tokio::test]
async fn a_signed_receipt_follows_the_claim_across_transfer() {
    let f = Fixture::new();
    let (_, author) = f.session("author", "app", None);
    let m = mission(&f);
    let (_, worker) = f.session("next", "app", Some(&m));
    f.send(&author, start(), OK).await;
    f.send(&author, operation(1, 1, proposal()), OK).await;
    f.send(&author, operation(1, 2, authorize()), CONFLICT)
        .await;
    let order = record(f.send("person", operation(1, 2, authorize()), OK).await);
    assert_eq!(order.project.len(), 64);
    let start = claim(&order);
    let mut tampered = order.clone();
    tampered.upgrade.as_mut().unwrap().plan.to = "9".repeat(64);
    f.send(&author, claim(&tampered), CONFLICT).await;
    let running = record(f.send(&author, start.clone(), OK).await);
    f.send(&author, start, CONFLICT).await;
    let id = &running.upgrade.as_ref().unwrap().job;
    assert_eq!(&running.pending.as_ref().unwrap().0, id);
    f.send(
        &author,
        change(4, json!({"resolve":{"key":id,"receipt":"looks good"}})),
        CONFLICT,
    )
    .await;
    f.send(
        "person",
        change(4, json!({"hold":{"reason":"Check the release"}})),
        OK,
    )
    .await;
    let moved = record(
        f.send(
            "person",
            change(5, json!({"transfer":{"to":{"mission":m}}})),
            OK,
        )
        .await,
    );
    let receipt = Some((Outcome::Passed, "vm-2"));
    let bytes = work::statement(&running, receipt).unwrap();
    assert_eq!(bytes, work::statement(&moved, receipt).unwrap());
    let sig = hex(signer().sign(&bytes).as_ref());
    let result = |clone: &str| {
        operation(
            1,
            6,
            json!({"receipt":{"outcome":"passed","clone_id":clone,"signature":sig}}),
        )
    };
    f.send(&author, result("vm-2"), NO).await;
    f.send(&worker, result("vm-1"), CONFLICT).await;
    let done = record(f.send(&worker, result("vm-2"), OK).await);
    assert!(done.pending.is_none());
    assert_eq!(
        done.upgrade.as_ref().unwrap().phase,
        UpgradePhase::Settled(Outcome::Passed)
    );
    assert!(done.hold.is_some() && done.open());
    f.send(&worker, result("vm-2"), OK).await;
    assert_eq!(
        f.state.vapor_store().unwrap().work_get(1).unwrap().revision,
        7
    );
    f.send("person", change(7, json!("release")), OK).await;
    let pending = |key: &str| change(8, json!({"pending":{"key":key,"effect":"Check candidate"}}));
    f.send(&worker, pending(id), CONFLICT).await;
    f.send(&worker, pending("new-action"), OK).await;
}

// [work.request] A pause followed immediately by resume never revives a claim.
#[tokio::test]
async fn pausing_withdraws_a_queued_job_even_after_resume() {
    let f = Fixture::new();
    let (_, author) = f.session("author", "app", None);
    let m = mission(&f);
    let (_, worker) = f.session("worker", "app", Some(&m));
    f.send(&author, start(), OK).await;
    f.send(
        "person",
        change(1, json!({"transfer":{"to":{"mission":m}}})),
        OK,
    )
    .await;
    f.send(&worker, operation(1, 2, proposal()), OK).await;
    let order = record(f.send("person", operation(1, 3, authorize()), OK).await);
    let db = f.state.vapor_store().unwrap();
    let now = DaemonState::now_secs();
    for act in [MissionAct::Pause, MissionAct::Resume] {
        db.set_mission(&f.state.host_id().0, &m, act, now).unwrap();
        f.send(&worker, claim(&order), CONFLICT).await;
    }
    let after = record(
        f.send(&worker, json!({"action":{"show":{"id":1}}}), OK)
            .await,
    );
    assert_eq!(after.upgrade.unwrap().phase, UpgradePhase::Revoked);
    assert_eq!(after.revision, 5);
}

// [work.request] Distinct Work keys cannot double-book a single runner.
#[tokio::test]
async fn runner_busy_until_outstanding_job_is_settled() {
    let f = Fixture::new();
    let (_, author) = f.session("author", "app", None);
    let mut ticket = None;
    for id in 1..=2 {
        let mut ask = start();
        ask["action"]["start"]["key"] = json!(format!("test-{id}"));
        f.send(&author, ask, OK).await;
        f.send(&author, operation(id, 1, proposal()), OK).await;
        let order = record(f.send("person", operation(id, 2, authorize()), OK).await);
        let request = claim(&order);
        f.send(
            &author,
            request.clone(),
            if id == 1 { OK } else { CONFLICT },
        )
        .await;
        ticket = Some(request);
    }
    let resolve = operation(
        1,
        4,
        json!({"inconclusive":{"reason":"Runner stopped. No result."}}),
    );
    f.send(&author, resolve.clone(), CONFLICT).await;
    f.send("person", resolve, OK).await;
    f.send(
        &author,
        change(5, json!({"finish":{"result":"passed"}})),
        CONFLICT,
    )
    .await;
    f.send(&author, ticket.unwrap(), OK).await;
}

// [work.request] A mission worker can also own ordinary work as a session.
// Its own session cannot take an upgrade outside the mission pause rules.
#[tokio::test]
async fn a_mission_worker_cannot_claim_outside_its_mission() {
    let f = Fixture::new();
    let _ = f.session("regular", "app", None);
    let m = mission(&f);
    let (_, worker) = f.session("worker", "app", Some(&m));
    let mut create = start();
    create["owner"] = json!({"session":"worker"});
    f.send(&worker, create, OK).await;
    f.send(&worker, operation(1, 1, proposal()), CONFLICT).await;
    f.send("person", operation(1, 1, proposal()), CONFLICT)
        .await;
}

// [work.request] Shepherd looks after every project. An upgrade needs a mission of its own.
#[tokio::test]
async fn a_project_mission_can_take_an_upgrade_and_shepherd_cannot() {
    for (key, status) in [("release", OK), ("shepherd/4f2a", CONFLICT)] {
        let f = Fixture::new();
        let (_, author) = f.session("author", "app", None);
        let m = mission_from(&f, key);
        f.send(&author, start(), OK).await;
        let give = change(1, json!({"transfer":{"to":{"mission":m}}}));
        f.send("person", give, OK).await;
        let reply = f.send("person", operation(1, 2, proposal()), status).await;
        let refused = reply.to_string().contains("outside Shepherd");
        assert_eq!(refused, status == CONFLICT, "{key}: {reply}");
    }
}

// [work.request] A proposal can arrive while the review result is queued.
#[tokio::test]
async fn upgrade_does_not_hide_an_unread_review_or_leak_inputs_to_reviewer() {
    use vapor_proto::SessionDeliveryState::IdlePrompt;
    let f = Fixture::new();
    let (_, writer) = f.session("writer", "app", None);
    let (_, peer) = f.session("peer", "app", None);
    f.send(&writer, start(), OK).await;
    let head = "a".repeat(40);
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
            json!({"review":{"head":head,"pass":true,"finding":"ok"}}),
        ),
        OK,
    )
    .await;
    f.send(&writer, operation(1, 3, proposal()), OK).await;
    let view = record(f.send(&peer, json!({"action":{"show":{"id":1}}}), OK).await);
    assert!(view.upgrade.is_none() && view.project.is_empty());
    let notice = f
        .state
        .claim_session_message("writer", IdlePrompt, true)
        .unwrap()
        .unwrap();
    assert!(notice.text.contains("has a review"));
}

// [missions.stop] [work.request] Time can pass while the write waits for
// SQLite. Use the decision time inside the transaction, even before the
// scheduler has paused the mission. Results remain admissible afterwards.
#[test]
fn a_mission_deadline_blocks_new_claims_but_allows_receipts() {
    let f = Fixture::new();
    let id = mission(&f);
    let db = f.state.vapor_store().unwrap();
    let m = db
        .edit_mission(
            &id,
            &missions::Edit {
                plan: Some(missions::Plan {
                    report_at: Some(100),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Author::Person,
            None,
            2,
        )
        .unwrap();
    let owner = Subject::Mission(id);
    let apply = |r: &Record, change: Value, sent, decided| {
        let edit = Edit::Upgrade {
            change: serde_json::from_value(change).unwrap(),
        };
        db.work_change(r.id, r.revision, "person", &edit, sent, None, None, |row| {
            work::update_at(
                row,
                Actor::Person,
                &edit,
                &[],
                decided,
                &format!("{:032x}", r.id),
            )
        })
    };
    let start = |key| {
        let r = db
            .work_start(&owner, "fixture", key, "Upgrade", "Test", 3, &m.folder)
            .unwrap();
        let r = apply(&r, proposal(), 4, 4).unwrap();
        apply(&r, authorize(), 5, 5).unwrap()
    };
    let first = start("first");
    let second = start("second");
    let claim = json!({"claim":{"signature":"b".repeat(128)}});
    let first = apply(&first, claim.clone(), 99, 99).unwrap();
    let receipt =
        json!({"receipt":{"outcome":"passed","clone_id":"vm-1","signature":"c".repeat(128)}});
    apply(&first, receipt, 100, 100).unwrap();
    assert!(apply(&second, claim, 99, 100).is_err());
    assert_eq!(db.work_get(second.id).unwrap(), second);
}
