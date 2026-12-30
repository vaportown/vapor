// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::{
    landings::{INBOX_CLAIM_SECS, INBOX_KEEP_SECS, InboxPut},
    missions::NewMission,
};
use vapor_proto::{
    InboxSettle,
    home::MissionAct,
    missions::{Author, StopPolicy},
};

fn start(db: &VaporStore) -> Record {
    db.work_start(
        &Subject::Session("writer".into()),
        "git:/app",
        "a",
        "Retry an upload",
        "Private next step",
        1,
        "/app",
    )
    .unwrap()
}

fn transfer(db: &VaporStore, work: &Record, mission: Option<&str>) -> Result<Record, String> {
    let to = Subject::Session("receiver".into());
    let recipient = Recipient {
        session: "receiver".into(),
        wrapper: "wrapper".into(),
        mission: mission.map(str::to_owned),
    };
    db.work_change_with_delivery(
        work.id,
        work.revision,
        "person",
        &Edit::Transfer { to: to.clone() },
        2,
        None,
        None,
        Some(&recipient),
        |r| {
            r.owner = to;
            Ok(())
        },
    )
}

// [work.request]
#[test]
fn an_interrupted_assignment_rolls_back_and_a_lost_claim_recovers_once() {
    let dir = crate::TestDir::new("work-claim");
    let path = dir.join("store");
    let db = VaporStore::open(&path, "local").unwrap();
    let before = start(&db);
    db.lock()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER interrupt_assignment BEFORE INSERT ON session_inbox
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert!(transfer(&db, &before, None).is_err());
    assert_eq!(db.work_get(before.id).unwrap(), before);
    assert!(db.work_receipts(before.id).unwrap().is_empty());
    db.lock()
        .conn
        .exec_batch("DROP TRIGGER interrupt_assignment")
        .unwrap();
    let moved = transfer(&db, &before, None).unwrap();
    drop(db);
    let db = VaporStore::open(&path, "local").unwrap();
    assert_eq!(transfer(&db, &before, None).unwrap(), moved);
    assert!(db.inbox_claim("other", 3).unwrap().is_none());
    assert!(
        db.work_offers("receiver", "later", None, || Some("git:/foreign".into()))
            .unwrap()
            .is_empty()
    );
    let offered = db
        .work_offers("receiver", "later", None, || Some("git:/app".into()))
        .unwrap();
    assert!(db.inbox_claim("wrapper", 3).unwrap().is_none());
    assert!(db.work_waiting().unwrap());
    let first = db.inbox_claim("later", 3).unwrap().unwrap();
    assert!(!db.work_receipts(before.id).unwrap()[0].queued);
    assert_eq!(offered, std::slice::from_ref(&first.0));
    assert_eq!(first.1, Notice::Transfer.line(moved.id));
    assert!(!first.1.contains(&before.next));
    drop(db);
    let db = VaporStore::open(&path, "local").unwrap();
    assert!(db.inbox_claim("later", 4).unwrap().is_none());
    // The original wrapper might have typed its claim. Only that wrapper
    // can safely deduplicate the same line after a crash.
    assert!(
        db.work_offers("receiver", "third", None, || Some("git:/app".into()))
            .unwrap()
            .is_empty()
    );
    let retry = 4 + INBOX_CLAIM_SECS;
    assert_eq!(db.inbox_claim("later", retry).unwrap().unwrap(), first);
    assert!(
        db.inbox_settle("later", &first.0, InboxSettle::SENT, retry)
            .unwrap()
    );
    assert!(db.work_receipts(before.id).unwrap()[0].sent);
    assert!(!db.work_waiting().unwrap());
    db.work_opened(&before, "receiver", retry).unwrap();
    db.work_opened(&moved, "stranger", retry).unwrap();
    assert!(!db.work_receipts(before.id).unwrap()[0].opened);
    db.work_opened(&moved, "receiver", retry).unwrap();
    db.work_opened(&moved, "receiver", retry + 1).unwrap();
    assert_eq!(
        db.lock()
            .conn
            .query("SELECT opened FROM work_delivery", &[])
            .unwrap()[0]
            .get_u64(0),
        retry
    );
    assert!(db.work_receipts(before.id).unwrap()[0].opened);
    assert!(db.inbox_claim("later", retry + 1).unwrap().is_none());
    assert_eq!(db.work_get(moved.id).unwrap(), moved);
}

fn assignment_to_mission_worker() -> (VaporStore, String) {
    assignment_with_stop(None)
}

fn assignment_with_stop(auto_stop: Option<StopPolicy>) -> (VaporStore, String) {
    let db = VaporStore::open_in_memory("local").unwrap();
    let (m, _) = db
        .create_mission(
            &NewMission {
                key: "upload".into(),
                title: "Uploads".into(),
                brief: "Test retries".into(),
                folder: "/app".into(),
                by: Author::Person,
                auto_stop,
            },
            1,
        )
        .unwrap();
    let before = start(&db);
    transfer(&db, &before, Some(&m.id)).unwrap();
    (db, m.id)
}

// [missions.stop] A transfer and an upgrade share the same deadline check.
#[test]
fn a_transfer_observes_auto_stop_before_the_scheduler_runs() {
    for at in [3, 4, 5] {
        let (db, _) = assignment_with_stop(Some(StopPolicy {
            until: Some(4),
            max_checks: None,
        }));
        assert_eq!(db.inbox_claim("wrapper", at).unwrap().is_some(), at < 4);
    }
}

// [missions.limit]
#[test]
fn a_transfer_waits_for_its_missions_flexible_start() {
    let (db, id) = assignment_to_mission_worker();
    let save = |waiting: bool| {
        let manager = serde_json::json!({"pace": {"waiting": waiting}});
        db.lock()
            .conn
            .execute(
                "UPDATE missions SET manager=?1 WHERE id=?2",
                &[manager.to_string().into(), id.as_str().into()],
            )
            .unwrap();
    };
    save(true);
    assert!(db.inbox_claim("wrapper", 3).unwrap().is_none());
    save(false);
    assert!(db.inbox_claim("wrapper", 4).unwrap().is_some());
}

// [work.request]
#[test]
fn a_session_in_a_paused_or_archived_mission_gets_no_new_turn() {
    let (db, mission) = assignment_to_mission_worker();
    db.set_mission("local", &mission, MissionAct::Pause, 3)
        .unwrap();
    assert!(db.inbox_claim("wrapper", 4).unwrap().is_none());
    db.set_mission("local", &mission, MissionAct::Resume, 5)
        .unwrap();
    assert!(db.inbox_claim("wrapper", 6).unwrap().is_some());
    db.set_mission("local", &mission, MissionAct::Archive, 7)
        .unwrap();
    assert!(
        db.inbox_claim("wrapper", 8 + INBOX_CLAIM_SECS)
            .unwrap()
            .is_none()
    );
}

// [work.request] A daemon that predates work invokes the mission guard
// for this stored source. The work key must fail that older check.
#[test]
fn older_daemons_withhold_work_and_current_inbox_readers_see_the_work_sender() {
    let (db, _) = assignment_to_mission_worker();
    let [notice]: [InboxRow; 1] = db.inbox("receiver").unwrap().try_into().unwrap();
    assert_eq!(notice.source, "work");
    assert!(notice.id.starts_with("work/"));
    let guard = db.lock();
    let source = guard
        .conn
        .query(
            "SELECT source FROM session_inbox WHERE id = ?1",
            &[notice.id.as_str().into()],
        )
        .unwrap();
    assert_eq!(source[0].text(0), "mission");
    assert!(!crate::missions::may_tell(&guard.conn, &notice.session, &notice.id, 3).unwrap());
}

// [work.request]
#[test]
fn an_unread_assignment_outlasts_inbox_pruning_while_its_mission_is_paused() {
    for claimed in [false, true] {
        let (db, mission) = assignment_to_mission_worker();
        if claimed {
            assert!(db.inbox_claim("wrapper", 3).unwrap().is_some());
        }
        db.set_mission("local", &mission, MissionAct::Pause, 4)
            .unwrap();
        let day_eight = INBOX_KEEP_SECS + 24 * 60 * 60;
        let unrelated = |id: &str, now| {
            db.inbox_put(
                &InboxPut {
                    id,
                    session: "other",
                    wrapper_session: "other-wrapper",
                    text: "Unrelated",
                    source: "msg",
                },
                now,
            )
            .unwrap()
        };
        assert!(unrelated("msg/1", day_eight));
        assert!(db.work_waiting().unwrap());
        assert!(db.inbox_claim("wrapper", day_eight).unwrap().is_none());
        db.set_mission("local", &mission, MissionAct::Resume, day_eight + 1)
            .unwrap();
        let offered = db
            .work_offers("receiver", "wrapper", Some(&mission), || {
                Some("git:/app".into())
            })
            .unwrap();
        let (id, text) = db.inbox_claim("wrapper", day_eight + 2).unwrap().unwrap();
        assert_eq!(offered, std::slice::from_ref(&id));
        assert_eq!(text, Notice::Transfer.line(1));
        assert!(
            db.inbox_settle("wrapper", &id, InboxSettle::SENT, day_eight + 3)
                .unwrap()
        );
        assert!(unrelated("msg/2", day_eight + 4));
        assert!(db.inbox("receiver").unwrap().is_empty());
    }
}

// [work.request]
#[test]
fn an_unwritable_owner_inbox_cannot_discard_a_review_or_leave_a_partial_receipt() {
    let db = VaporStore::open_in_memory("local").unwrap();
    let work = start(&db);
    let head = "a".repeat(40);
    let recipient = Recipient {
        session: "writer".into(),
        wrapper: "local".into(),
        mission: None,
    };
    db.lock()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER interrupt_notice BEFORE INSERT ON session_inbox
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let edit = Edit::Review {
        head: head.clone(),
        pass: false,
        finding: "Retry failed".into(),
    };
    let reviewed = db
        .work_change_with_delivery(
            work.id,
            work.revision,
            "peer",
            &edit,
            2,
            None,
            None,
            Some(&recipient),
            |r| {
                r.target = Some(vapor_proto::work::Target {
                    head,
                    reviewer: "peer".into(),
                    author: "writer".into(),
                    url: None,
                    review: Some(vapor_proto::work::Review {
                        pass: false,
                        finding: "Retry failed".into(),
                    }),
                });
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(db.work_get(work.id).unwrap(), reviewed);
    assert!(db.work_receipts(work.id).unwrap().is_empty());
    assert!(!db.work_waiting().unwrap());
}
