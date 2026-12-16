// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use std::task::{Context, Poll, Waker};
use vapor_proto::{ForumQuestionAudience, HlcStamp, SyncOp};

mod uploads;

type Response<'a> = dyn Fn(&str, &str, Vec<u8>) -> Result<Vec<u8>, String> + Sync + 'a;

struct Relay<F>(F);

impl<F: Fn(&str, &str, Vec<u8>) -> Result<Vec<u8>, String> + Sync> ReplicaTransport for Relay<F> {
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        _mime: &str,
    ) -> Result<Vec<u8>, String> {
        (self.0)(method, path, body)
    }
}

fn run(
    db: &VaporStore,
    pull: bool,
    send: bool,
    call: impl Fn(&str, &str, Vec<u8>) -> Result<Vec<u8>, String> + Sync,
) -> ExchangePage {
    // Compile the async exchange once for all failure schedules.
    let relay = Relay(&call as &Response<'_>);
    let mut future = std::pin::pin!(exchange(&relay, db, "laptop", pull, send));
    let mut context = Context::from_waker(Waker::noop());
    let Poll::Ready(result) = future.as_mut().poll(&mut context) else {
        panic!("fixture transport unexpectedly yielded");
    };
    result.unwrap()
}

fn receipt(body: &[u8]) -> Result<Vec<u8>, String> {
    let request: SyncPushRequest = serde_json::from_slice(body).unwrap();
    Ok(json!({"accepted": request.ops.len(), "serverSeq": 42})
        .to_string()
        .into_bytes())
}

#[test]
fn a_detached_replica_cannot_start_or_confirm_a_paired_sync() {
    let dir = crate::TestDir::new("vapor-paired-move");
    let db = VaporStore::open(&dir.join("replica.db"), "phone").unwrap();
    db.confirm_paired_sync(0, 100).unwrap();
    if let Err(e) = std::fs::rename(dir.join("replica.db.session-views"), dir.join("moved")) {
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        return;
    }
    assert_eq!(db.paired_replica_status().unwrap().0, 0);
    assert!(db.confirm_paired_sync(0, 101).is_err());
    assert!(db.paired_generation().is_err());
    assert!(db.suspend_paired_sync().is_err());
}

#[test]
fn restoring_either_file_cannot_restore_a_suspended_sign_in() {
    for restored in ["replica.db", "replica.db.session-views"] {
        let dir = crate::TestDir::new("vapor-paired-restore");
        let path = dir.join("replica.db");
        let open = || VaporStore::open(&path, "phone").unwrap();
        let db = open();
        db.bind_sync_account("https://relay.invalid", "owner")
            .unwrap();
        db.confirm_paired_sync(0, 100).unwrap();
        drop(db);
        let backup = dir.join(restored);
        let original = std::fs::read(&backup).unwrap();

        let db = open();
        assert_eq!(db.paired_replica_status().unwrap().0, 100);
        db.suspend_paired_sync().unwrap();
        let first = db.paired_generation().unwrap();
        db.confirm_paired_sync(first, 200).unwrap();
        db.suspend_paired_sync().unwrap();
        let second = db.paired_generation().unwrap();
        drop(db);

        std::fs::write(&backup, original).unwrap();
        let db = open();
        assert_eq!(db.paired_replica_status().unwrap().0, 0);
        for stale in [0, first, second] {
            assert!(db.confirm_paired_sync(stale, 300).is_err());
            assert!(db.suspend_paired_sync_if_current(stale).is_err());
        }
        let current = db.paired_generation().unwrap();
        db.confirm_paired_sync(current, 400).unwrap();
        drop(db);
        let db = open();
        assert!(db.suspend_paired_sync_if_current(second).is_err());
        assert_eq!(db.paired_replica_status().unwrap().0, 400);
        db.suspend_paired_sync_if_current(current).unwrap();
        assert_eq!(db.paired_replica_status().unwrap().0, 0);
    }
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn a_legacy_sender_cannot_publish_after_sealed_cutover() {
    for pin in [
        "INSERT INTO _vapor_meta(key,value) VALUES('sync_legacy_off','1')",
        "CREATE TABLE _vapor_sealed_head (id INTEGER PRIMARY KEY, head TEXT NOT NULL);
         INSERT INTO _vapor_sealed_head VALUES(1,'old-head')",
    ] {
        let db = VaporStore::open_in_memory("writer").unwrap();
        db.bind_sync_account("https://fixture.invalid", "owner")
            .unwrap();
        assert!(db.legacy_content_allowed().unwrap());
        db.forum_post(
            "project",
            None,
            "topic",
            "author",
            &"hidden".repeat(3000),
            1,
        )
        .unwrap();
        db.inner.lock().unwrap().conn.exec_batch(pin).unwrap();
        assert!(!db.legacy_content_allowed().unwrap());
        run(&db, false, true, |method, _, _| {
            panic!("unexpected {method}")
        });
        assert_eq!(db.outbox_len().unwrap(), 2);
    }
}

fn change(op: &SyncOp, seq: i64) -> SyncChange {
    let mut envelope = op.envelope.clone();
    let clocks = envelope
        .as_object_mut()
        .unwrap()
        .remove("_col_hlcs")
        .unwrap_or(json!({}));
    serde_json::from_value(json!({
        "serverSeq":seq, "namespace":op.namespace, "table":op.table, "pk":op.pk,
        "op":op.op, "hlc":op.hlc, "fence":op.fence, "envelope":envelope, "colHlcs":clocks,
    }))
    .unwrap()
}

fn ask(db: &VaporStore, text: &str) -> String {
    db.forum_ask_question("demo", ForumQuestionAudience::Owner, "agent", text, 1)
        .unwrap()
        .id
}

#[test]
fn pack_the_combined_row_after_escaping_excluding_column_clocks() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let id = ask(&db, &"q".repeat(5_000));
    let text = "\"a\n".repeat(1_000);
    db.forum_answer_question(&id, "owner", &text, false, 2)
        .unwrap();
    let request = make_push(&db, "device", 0).unwrap();
    let op = request
        .ops
        .iter()
        .find(|op| op.table == "questions")
        .unwrap();
    let row = change(op, 1);
    assert!(row.envelope.to_string().len() <= 8192);
    assert!(
        !crate::sync_blobs::column_refs(&op.envelope)
            .unwrap()
            .is_empty()
    );
    for (key, value) in &op.changed_cols {
        assert_eq!(value, &op.envelope[key]);
    }
}

#[test]
fn one_refused_row_does_not_freeze_or_ack_its_neighbors() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    for title in ["before", "blocked", "after"] {
        ask(&db, title);
    }
    run(&db, false, true, |_, _, body| {
        let request: SyncPushRequest = serde_json::from_slice(&body).unwrap();
        if request
            .ops
            .iter()
            .any(|op| op.envelope["question"] == "blocked")
        {
            return Err("relay returned HTTP 413".into());
        }
        receipt(&body)
    });
    assert_eq!(db.outbox_len().unwrap(), 1);
    assert!(!db.has_sendable_ops().unwrap());
}

#[test]
fn invalid_outcome_keeps_the_exact_batch_pending() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    ask(&db, "before");
    let page = run(&db, false, true, |_, _, _| {
        Ok(json!({"accepted":1,"serverSeq":1,"outcomes":[
            {"status":"applied","serverSeq":1,"fence":0,"localSeq":99}
        ]})
        .to_string()
        .into_bytes())
    });
    assert!(page.write_error.is_some());
    assert_eq!(db.outbox_len().unwrap(), 1);
}

#[test]
fn matching_sequence_does_not_retire_a_different_local_payload() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    ask(&db, "before");
    let page = run(&db, false, true, |_, _, body| {
        // Model an in-place repair or a restored writer reusing both sequence
        // and HLC while a request for the earlier bytes is in flight.
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE _vapor_outbox SET envelope_json=
            json_set(envelope_json,'$.question','replacement') WHERE local_seq=1",
                &[],
            )
            .unwrap();
        receipt(&body)
    });
    assert!(page.write_error.is_some());
    assert_eq!(
        db.pending_outbox_ops(1).unwrap()[0].envelope["question"],
        "replacement"
    );
}

#[test]
fn a_revision_id_cannot_authorize_an_unrelated_answer() {
    let writer = VaporStore::open_in_memory("writer").unwrap();
    let reader = VaporStore::open_in_memory("reader").unwrap();
    let id = ask(&writer, "Which?");
    writer
        .forum_answer_question(&id, "owner", "Blue", false, 2)
        .unwrap();
    let ops = writer.pending_outbox_ops(10).unwrap();
    let mut forged = change(&ops[1], 2);
    forged.envelope["answer"] = json!("Different");
    reader
        .apply_remote_changes(&[change(&ops[0], 1), forged], 2)
        .unwrap();
    assert_eq!(reader.mission_question_answer("demo", &id).unwrap(), None);
    assert!(reader.forum_answer_state("demo", &id).unwrap().unresolved);
}

fn waiting_on_answer_choice(now_secs: u64) -> (VaporStore, String, SyncOp) {
    let (db, id, choice, _) = competing_choices(now_secs);
    (db, id, choice)
}

fn competing_choices(now_secs: u64) -> (VaporStore, String, SyncOp, VaporStore) {
    use vapor_proto::missions::{
        MissionAction, MissionBrief, MissionCommand, MissionWake, WorkClass,
    };
    let db = VaporStore::open_in_memory("writer").unwrap();
    db.bind_sync_account("https://fixture.invalid", "fixture")
        .unwrap();
    let id = ask(&db, "Which?");
    let brief = MissionBrief {
        title: "Choose a color".into(),
        project: "demo".into(),
        cwd: "/project".into(),
        instructions: "Use the selected answer".into(),
        source_task_id: None,
        spare_capacity: None,
        work_class: WorkClass::Taste,
        daily_microfuel: 86400,
        capacity_microfuel: 30,
        estimate_microfuel: 20,
        wake: MissionWake::Question {
            question_id: id.clone(),
        },
    };
    db.mission_command(
        "writer",
        &MissionCommand {
            request_id: "create".into(),
            mission_id: "m".into(),
            host: "writer".into(),
            expected_revision: 0,
            action: MissionAction::Create { brief },
        },
        100,
    )
    .unwrap();
    db.forum_answer_question(&id, "owner", "Blue", false, 2)
        .unwrap();
    let peer = VaporStore::open_in_memory("peer").unwrap();
    let history = db
        .pending_outbox_ops(10)
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, op)| change(op, i as i64 + 1))
        .collect::<Vec<_>>();
    peer.apply_remote_changes(&history, 1).unwrap();
    db.ack_pushed_ops(i64::MAX).unwrap();
    let other: SyncChange = serde_json::from_value(json!({
        "serverSeq":1,"namespace":"plugin:forum","table":"questions","pk":id,"op":"upsert",
        "hlc":HlcStamp::format(4_000_000_000_000, 0, "0123456789abcdef"),
        "envelope":{"project":"demo","id":id,"audience":"owner","author":"agent",
                    "question":"Which?","answer":"Green","answered_by":"green",
                    "created_at_secs":1,"updated_at_secs":3}
    }))
    .unwrap();
    let mut remote = other.clone();
    remote.server_seq = 3;
    peer.apply_remote_changes(&[remote], 1).unwrap();
    db.apply_remote_changes(&[other], 1).unwrap();
    let issues = db.unresolved_answers(None, 1).unwrap();
    assert_eq!(issues[0].question_id, id);
    assert!(db.unresolved_answers(Some(&id), 1).unwrap().is_empty());
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    let state = db.forum_answer_state("demo", &id).unwrap();
    let selected = state.selected_id.as_deref().unwrap();
    db.forum_select_answer("demo", &id, selected, &state.version, selected, now_secs)
        .unwrap();
    assert_eq!(db.mission_question_answer("demo", &id).unwrap(), None);
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    let pending = db.pending_outbox_ops(1).unwrap().remove(0);
    (db, id, pending, peer)
}

fn choose(db: &VaporStore, id: &str, color: &str, time: u64) -> Result<(), String> {
    let state = db.forum_answer_state("demo", id).unwrap();
    let selected = state.selected_id.as_deref().unwrap();
    let chosen = &state
        .revisions
        .iter()
        .find(|a| a.answer == color)
        .unwrap()
        .id;
    db.forum_select_answer("demo", id, selected, &state.version, chosen, time)
        .map(|_| ())
}

#[test]
fn a_bound_choice_cannot_replace_its_pending_base() {
    let (db, id, pending) = waiting_on_answer_choice(4_000_000_010);
    assert!(choose(&db, &id, "Blue", 4_000_000_011).is_err());
    assert_eq!(db.pending_outbox_ops(1).unwrap(), [pending]);
    let other = ask(&db, "Another?");
    db.forum_answer_question(&other, "owner", "Orange", false, 4_000_000_012)
        .unwrap();
    let ops = db.pending_outbox_ops(10).unwrap();
    let mut competing = change(ops.last().unwrap(), 2);
    competing.hlc = HlcStamp::format(4_000_000_011_000, 0, "0123456789abcdef");
    competing.col_hlcs.clear();
    competing.envelope["answer"] = json!("Violet");
    competing.envelope["answer_revision_id"] = json!(null);
    db.apply_remote_changes(&[competing], 1).unwrap();
    assert!(choose(&db, &other, "Violet", 4_000_000_013).is_err());
    assert_eq!(db.pending_outbox_ops(10).unwrap(), ops);
}

#[test]
fn a_missing_relay_revision_cannot_enter_a_selection_the_person_never_saw() {
    let (db, id, pending) = waiting_on_answer_choice(4_000_000_010);
    db.sync_upload_preview().unwrap();
    let mut unknown = change(&pending, 2);
    unknown.envelope["answer_revision_id"] = json!("0".repeat(64));
    db.apply_remote_changes(&[unknown], 1).unwrap();
    let before = db.pending_outbox_ops(10).unwrap();
    assert!(choose(&db, &id, "Blue", 4_000_000_011).is_err());
    assert_eq!(db.pending_outbox_ops(10).unwrap(), before);
    db.apply_remote_changes(&[change(&pending, 3)], 1).unwrap();
    choose(&db, &id, "Blue", 4_000_000_012).unwrap();
}

#[test]
fn an_answer_receipt_advances_the_base_only_until_a_later_pull() {
    for (status, accepted) in [("applied", 1), ("identical", 0)] {
        for pull_first in [true, false] {
            let (db, id, pending, peer) = competing_choices(4_000_000_010);
            peer.apply_remote_changes(&[change(&pending, 4)], 1)
                .unwrap();
            choose(&peer, &id, "Blue", 4_000_000_011).unwrap();
            let winner = peer.pending_outbox_ops(1).unwrap().remove(0);
            let page = run(&db, false, true, |_, _, _| {
                if pull_first {
                    db.apply_remote_changes(&[change(&winner, 3)], 1).unwrap();
                }
                Ok(
                    json!({"accepted":accepted,"serverSeq":2,"outcomes":[{"status":status,
                    "localSeq":pending.local_seq,"serverSeq":2,"fence":0}]})
                    .to_string()
                    .into_bytes(),
                )
            });
            assert_eq!(page.write_error, None);
            let (base, color) = if pull_first {
                (&winner, "Green")
            } else {
                (&pending, "Blue")
            };
            choose(&db, &id, color, 4_000_000_012).unwrap();
            let next = db.pending_outbox_ops(1).unwrap().remove(0);
            let selection = &next.envelope["answer_selection"];
            assert_eq!(selection["from_hlc"], base.hlc.as_str());
            assert_eq!(selection["from"], base.envelope["answer_revision_id"]);
        }
    }
}

#[test]
fn the_clock_of_a_rejected_choice_cannot_hide_a_following_choice() {
    let (db, id, pending, peer) = competing_choices(4_000_000_010);
    let page = run(&db, false, true, |_, _, _| {
        Ok(json!({
            "accepted":0,"serverSeq":2,"outcomes":[{"status":"superseded",
            "localSeq":pending.local_seq,"serverSeq":2,"fence":0}]
        })
        .to_string()
        .into_bytes())
    });
    assert_eq!(page.write_error, None);
    for (seq, color, time) in [(2, "Blue", 4_000_000_005), (3, "Green", 4_000_000_006)] {
        choose(&peer, &id, color, time).unwrap();
        let winner = peer.pending_outbox_ops(1).unwrap().remove(0);
        peer.ack_pushed_ops(i64::MAX).unwrap();
        assert!(winner.hlc < pending.hlc);
        db.apply_remote_changes(&[change(&winner, seq)], 1).unwrap();
        assert_eq!(
            db.mission_question_answer("demo", &id).unwrap().as_deref(),
            Some(color)
        );
        assert_eq!(db.sync_queue_status().unwrap().cursor, seq);
    }
}

#[test]
fn a_smaller_winning_clock_for_the_same_answer_unblocks_a_waiting_mission() {
    for pull_first in [true, false] {
        let (db, id, pending) = waiting_on_answer_choice(4_000_000_010);
        let mut winner = change(&pending, 2);
        let stamp = HlcStamp::format(4_000_000_005_000, 0, "2222222222222222");
        assert!(stamp < pending.hlc);
        winner.hlc = stamp.clone();
        for col in pending.changed_cols.keys() {
            winner.col_hlcs.insert(col.clone(), stamp.clone());
        }
        let pull = || {
            db.apply_remote_changes(std::slice::from_ref(&winner), 1)
                .unwrap()
        };
        let ack = || {
            run(&db, false, true, |_, _, _| {
                Ok(json!({
                    "accepted":0, "serverSeq":2, "outcomes":[{"localSeq":pending.local_seq,
                    "status":"superseded", "serverSeq":2,"fence":0}]
                })
                .to_string()
                .into_bytes())
            })
        };
        if pull_first {
            pull();
        } else {
            ack();
        }
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        if pull_first {
            ack();
        } else {
            pull();
        }
        assert_eq!(
            db.mission_question_answer("demo", &id).unwrap().as_deref(),
            Some("Green")
        );
        assert!(db.mission_admit("writer", 500).unwrap().is_some());
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
    }
}

#[test]
fn a_bound_mission_waits_for_conditional_selection_to_commit() {
    let (db, id, pending) = waiting_on_answer_choice(4);
    // An older relay can accept all fields without checking the selection
    // condition. Neither count is evidence that the choice was confirmed.
    for accepted in [0, 1] {
        run(&db, false, true, |_, _, _| {
            Ok(json!({"accepted":accepted,"serverSeq":2})
                .to_string()
                .into_bytes())
        });
        assert_eq!(db.mission_question_answer("demo", &id).unwrap(), None);
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        let issues = db.sync_issues_after(0, 10).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(
            issues[0].reason,
            "retry when the relay can confirm the answer choice"
        );
        assert!(db.retry_sync_issue(pending.local_seq).unwrap());
        assert_eq!(
            db.pending_outbox_ops(1).unwrap(),
            std::slice::from_ref(&pending)
        );
    }
    let bad = run(&db, false, true, |_, _, _| {
        Ok(br#"{"accepted":1,"serverSeq":2,"outcomes":null}"#.to_vec())
    });
    assert!(bad.write_error.is_some());
    assert_eq!(
        db.pending_outbox_ops(1).unwrap(),
        std::slice::from_ref(&pending)
    );
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    run(&db, false, true, |_, _, _| {
        Ok(json!({"accepted":1,"serverSeq":2,"outcomes":[
            {"status":"applied","serverSeq":2,"fence":0,"localSeq":pending.local_seq}
        ]})
        .to_string()
        .into_bytes())
    });
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Green")
    );
    assert!(db.unresolved_answers(None, 1).unwrap().is_empty());
    assert!(db.mission_admit("writer", 500).unwrap().is_some());
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
}

// spec[verify forum.hold.stale-fence]
#[test]
fn stale_title_cannot_outlive_the_canonical_claim() {
    let online = VaporStore::open_in_memory("online").unwrap();
    let laptop = VaporStore::open_in_memory("laptop").unwrap();
    let now = 4_000_000_000;
    let mut current = online
        .forum_claim_task("demo", "item", "original", "worker", &[], &[], now)
        .unwrap()
        .task;
    laptop
        .apply_remote_changes(&[change(&online.pending_outbox_ops(1).unwrap()[0], 1)], 1)
        .unwrap();
    let stale = laptop.forum_snapshot("demo").unwrap().tasks.remove(0);
    let mut changes = vec![];
    for (i, title) in ["first", "online"].into_iter().enumerate() {
        current = online
            .forum_update_claim(&current, title, &[], &[], now + i as u64 + 1)
            .unwrap()
            .task;
        changes.push(change(
            &online.pending_outbox_ops(1).unwrap()[0],
            i as i64 + 2,
        ));
    }
    laptop
        .forum_update_claim(&stale, "offline", &[], &[], now + 3)
        .unwrap();
    let page = run(&laptop, false, true, |_, _, body| {
        let request: SyncPushRequest = serde_json::from_slice(&body).unwrap();
        Ok(json!({"accepted":0,"serverSeq":3,"outcomes":[
            {"status":"stale_fence","serverSeq":3,"fence":3,"localSeq":request.ops[0].local_seq}
        ]})
        .to_string()
        .into_bytes())
    });
    assert_eq!(page.write_error, None);
    laptop.apply_remote_changes(&changes, 1).unwrap();
    assert_eq!(laptop.forum_snapshot("demo").unwrap().tasks[0], current);
    assert_eq!(laptop.outbox_len().unwrap(), 0);
}

// spec[verify forum.migrate.older-devices]
#[test]
fn concurrent_answer_replaces_the_author_and_decision_as_a_unit() {
    let db = VaporStore::open_in_memory("author").unwrap();
    let id = ask(&db, "Which?");
    let (_, kept) = db
        .forum_answer_question(&id, "blue", "Use blue", true, 2)
        .unwrap();
    let blue_clock = db
        .pending_outbox_ops(10)
        .unwrap()
        .into_iter()
        .find(|op| op.table == "questions")
        .unwrap()
        .hlc;
    let mut green: SyncChange = serde_json::from_value(json!({
        "serverSeq":3,"namespace":"plugin:forum","table":"questions","pk":id,"op":"upsert",
        "hlc":HlcStamp::format(4_000_000_000_000, 0, "0123456789abcdef"),
        "envelope":{"project":"demo","id":id,"audience":"owner","author":"agent",
                    "question":"Which?","answer":"Use green","answered_by":"green",
                    "promoted_decision_id":kept.unwrap().id,
                    "created_at_secs":1,"updated_at_secs":3}
    }))
    .unwrap();
    green.col_hlcs.insert("answer".into(), green.hlc.clone());
    green
        .col_hlcs
        .insert("promoted_decision_id".into(), blue_clock);
    db.apply_remote_changes(&[green], 1).unwrap();
    let selected = db.forum_question("demo", &id).unwrap().unwrap();
    assert_eq!(selected.answer.as_deref(), Some("Use green"));
    assert_eq!(selected.answered_by.as_deref(), Some("green"));
    assert_eq!(selected.promoted_decision_id, None);
}

#[test]
fn v1_release_explicitly_clears_the_holder() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let task = db
        .forum_claim_task("demo", "item", "title", "worker", &[], &[], 1)
        .unwrap()
        .task;
    db.forum_release_claim(&task, 2).unwrap();
    let op = db.pending_outbox_ops(1).unwrap().remove(0);
    assert_eq!(op.changed_cols.get("assignee"), Some(&json!(null)));
    assert_eq!(op.envelope["_col_hlcs"]["assignee"], op.hlc.as_str());
}

#[test]
fn competing_answers_pause_mission_consumption() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let id = ask(&db, "Which?");
    db.forum_answer_question(&id, "blue", "Use blue", true, 2)
        .unwrap();
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Use blue")
    );
    let other: SyncChange = serde_json::from_value(json!({
        "serverSeq":3,"namespace":"plugin:forum","table":"questions","pk":id,"op":"upsert",
        "hlc":HlcStamp::format(4_000_000_000_000, 0, "0123456789abcdef"),
        "envelope":{"project":"demo","id":id,"audience":"owner","author":"agent",
                    "question":"Which?","answer":"Use green","answered_by":"green",
                    "created_at_secs":1,"updated_at_secs":3}
    }))
    .unwrap();
    db.apply_remote_changes(&[other], 1).unwrap();
    assert_eq!(db.mission_question_answer("demo", &id).unwrap(), None);
    let state = db.forum_answer_state("demo", &id).unwrap();
    assert!(state.unresolved);
    assert_eq!(state.revisions.len(), 2);
    let blue = state
        .revisions
        .iter()
        .find(|r| r.answered_by == "blue")
        .unwrap();
    let green = state.selected_id.as_deref().unwrap();
    let chosen = db
        .forum_select_answer("demo", &id, green, &state.version, &blue.id, 4)
        .unwrap();
    assert!(!chosen.unresolved);
    assert_eq!(chosen.selected_id.as_ref(), Some(&blue.id));
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Use blue")
    );
    assert_eq!(
        db.forum_question("demo", &id)
            .unwrap()
            .unwrap()
            .promoted_decision_id,
        blue.promoted_decision_id
    );
    assert_eq!(db.forum_snapshot("demo").unwrap().decisions.len(), 1);
    let repeated = db
        .forum_select_answer("demo", &id, green, &state.version, &blue.id, 5)
        .unwrap();
    assert_eq!(chosen, repeated);
    assert!(
        db.forum_select_answer("demo", &id, green, &state.version, green, 5)
            .is_err()
    );
    let late: SyncChange = serde_json::from_value(json!({
        "serverSeq":4,"namespace":"plugin:forum","table":"questions","pk":id,"op":"upsert",
        "hlc":HlcStamp::format(3_000_000_000_000, 0, "0123456789abcdef"),
        "envelope":{"project":"demo","id":id,"audience":"owner","author":"agent",
                    "question":"Which?","answer":"Use yellow","answered_by":"yellow",
                    "created_at_secs":1,"updated_at_secs":3}
    }))
    .unwrap();
    db.apply_remote_changes(&[late], 1).unwrap();
    let reopened = db.forum_answer_state("demo", &id).unwrap();
    assert!(reopened.unresolved);
    assert_eq!(reopened.revisions.len(), 3);
    assert_eq!(db.mission_question_answer("demo", &id).unwrap(), None);
    assert!(
        db.forum_select_answer("demo", &id, &blue.id, &chosen.version, &blue.id, 6)
            .is_err()
    );
    let renewed = db
        .forum_select_answer("demo", &id, &blue.id, &reopened.version, &blue.id, 7)
        .unwrap();
    assert!(!renewed.unresolved);
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Use blue")
    );
}

#[test]
fn same_fence_collision_accepts_the_relay_holder_even_with_a_later_local_clock() {
    let online = VaporStore::open_in_memory("online").unwrap();
    let laptop = VaporStore::open_in_memory("laptop").unwrap();
    online
        .forum_claim_task("demo", "item", "online", "worker", &[], &[], 4_000_000_000)
        .unwrap();
    laptop
        .forum_claim_task(
            "demo",
            "item",
            "local",
            "different",
            &[],
            &[],
            4_000_000_001,
        )
        .unwrap();
    let pending = laptop.pending_outbox_ops(1).unwrap().remove(0);
    let remote = change(&online.pending_outbox_ops(1).unwrap()[0], 1);
    run(&laptop, false, true, |_, _, _| {
        Ok(json!({"accepted":0,"serverSeq":1,"outcomes":[
            {"status":"superseded","serverSeq":1,"fence":1,"localSeq":pending.local_seq}
        ]})
        .to_string()
        .into_bytes())
    });
    laptop.apply_remote_changes(&[remote], 1).unwrap();
    let current = laptop.forum_snapshot("demo").unwrap().tasks.remove(0);
    assert_eq!(current.assignee.as_deref(), Some("worker"));
    assert_eq!(
        laptop.export_sync_issue(pending.local_seq).unwrap(),
        Some(pending)
    );
}

#[test]
fn page_boundary_keeps_answer_promotion_in_one_request() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    for _ in 0..39 {
        ask(&db, "earlier");
    }
    let id = ask(&db, "last");
    db.forum_answer_question(&id, "owner", "Use blue", true, 2)
        .unwrap();
    let req = make_push(&db, "device", 0).unwrap();
    assert_eq!(req.ops.len(), 39);
    assert!(
        req.ops
            .iter()
            .all(|op| op.envelope["question"] == "earlier")
    );
}

#[test]
fn cached_icon_is_verified_before_the_cursor_advances() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let sha = db.put_blob("image/png", b"expected", 1).unwrap();
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute("UPDATE _vapor_blobs SET data=x'00'", &[])
        .unwrap();
    db.patch_record_facet(
        "session",
        "session-one",
        "session-art",
        &json!({"icon_sha256":sha}),
        2,
    )
    .unwrap();
    let row = change(&db.pending_outbox_ops(1).unwrap()[0], 1);
    let transport = Relay(|_: &str, _: &str, _: Vec<u8>| {
        Ok(json!({"headSeq":1,"changes":[row]})
            .to_string()
            .into_bytes())
    });
    let mut future = std::pin::pin!(exchange(&transport, &db, "reader", true, false));
    assert!(matches!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(Err(_))
    ));
    assert_eq!(db.sync_watermark_seq().unwrap(), 0);
}

#[test]
fn promoted_question_and_decision_cite_the_same_immutable_revision() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let id = ask(&db, "Which?");
    db.forum_answer_question(&id, "owner", "Use blue", true, 2)
        .unwrap();
    let ops = db.pending_outbox_ops(10).unwrap();
    let revision = ops
        .iter()
        .find(|op| op.table == "answer_revisions")
        .unwrap();
    assert_eq!(revision.envelope["question_id"], id);
    assert_eq!(revision.envelope["answer"], "Use blue");
    for table in ["questions", "decisions"] {
        let op = ops.iter().find(|op| op.table == table).unwrap();
        assert_eq!(op.envelope["answer_revision_id"], revision.pk);
    }
}

#[test]
fn session_art_row_transfers_the_icon_before_the_bag_arrives() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let db = VaporStore::open_in_memory("writer").unwrap();
    let bytes = b"fixture icon";
    let sha = db.put_blob("image/png", bytes, 1).unwrap();
    db.patch_record_facet(
        "session",
        "session-one",
        "session-art",
        &json!({"icon_sha256":sha}),
        2,
    )
    .unwrap();
    let row = change(&db.pending_outbox_ops(1).unwrap()[0], 1);
    let uploaded = AtomicBool::new(false);
    run(&db, false, true, |method, path, body| {
        if method == "PUT" {
            assert!(path.ends_with(&sha));
            assert_eq!(body, bytes);
            uploaded.store(true, Ordering::Relaxed);
            return Ok(vec![]);
        }
        assert!(uploaded.load(Ordering::Relaxed));
        receipt(&body)
    });
    let other = VaporStore::open_in_memory("reader").unwrap();
    run(&other, true, false, |_, path, _| {
        if path.ends_with(&sha) {
            return Ok(bytes.to_vec());
        }
        Ok(json!({"headSeq":1,"changes":[row]})
            .to_string()
            .into_bytes())
    });
    assert_eq!(other.get_blob(&sha).unwrap().unwrap().data, bytes);
}

#[test]
fn a_winning_row_which_lost_an_object_does_not_block_an_independent_edit() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let id = ask(&db, "local short text");
    ask(&db, "independent");
    let page = run(&db, false, true, |method, _, body| {
        assert_eq!(method, "POST");
        let request: SyncPushRequest = serde_json::from_slice(&body).unwrap();
        if request.ops.iter().any(|op| op.pk == id) {
            // A reference in an already stored sibling field may be absent
            // even though this device has no bytes it can upload to repair it.
            return Err(vapor_proto::sync_http_error(
                409,
                br#"{"error":{"code":"BLOB_NOT_READY","localSeq":2}}"#,
            ));
        }
        assert_eq!(request.ops.len(), 1);
        receipt(&body)
    });
    assert_eq!(page.write_error, None);
    let issues = db.sync_issues(2).unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].pk, id);
    assert!(db.retry_sync_issue(issues[0].local_seq).unwrap());
    assert_eq!(db.pending_outbox_ops(2).unwrap().len(), 1);
}

#[test]
fn a_blob_repair_or_mime_collision_defers_only_the_local_row_which_used_it() {
    for (code, reason) in [
        (
            "BLOB_REPAIR_REQUIRED",
            "keep the local copy and contact support for blob repair",
        ),
        ("BLOB_METADATA_MISMATCH", "blob metadata differs"),
    ] {
        let db = VaporStore::open_in_memory("writer").unwrap();
        let id = ask(&db, &"q".repeat(9_000));
        ask(&db, "independent");
        let page = run(&db, false, true, |method, _, body| {
            if method == "PUT" {
                return Err(vapor_proto::sync_http_error(
                    409,
                    &serde_json::to_vec(&json!({"error":{"code":code,"localSeq":2}})).unwrap(),
                ));
            }
            let request: SyncPushRequest = serde_json::from_slice(&body).unwrap();
            assert_eq!(request.ops.len(), 1);
            assert_eq!(request.ops[0].envelope["question"], "independent");
            receipt(&body)
        });
        assert_eq!(page.write_error, None);
        let issues = db.sync_issues_after(0, 10).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].pk, id);
        assert_eq!(issues[0].reason, reason);
    }
}

#[test]
fn rejected_promotion_is_atomic_visible_and_retryable_as_a_group() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let id = ask(&db, "Which?");
    db.forum_answer_question(&id, "owner", "Blue", true, 2)
        .unwrap();
    ask(&db, "Other");
    let ops = db.pending_outbox_ops(5).unwrap();
    let seq = ops[1].local_seq;
    let page = run(&db, false, true, |_, _, body| {
        let request: SyncPushRequest = serde_json::from_slice(&body).unwrap();
        if request.ops.iter().any(|op| op.local_seq == seq) {
            return Err(format!(
                "relay returned HTTP 409 APPEND_ONLY_VIOLATION localSeq={seq}"
            ));
        }
        assert_eq!(request.ops.len(), 1);
        assert_eq!(request.ops[0].envelope["question"], "Other");
        receipt(&body)
    });
    assert_eq!(page.write_error, None);
    assert_eq!(db.outbox_len().unwrap(), 3);
    let health = db.sync_queue_status().unwrap();
    assert_eq!(
        (
            health.pending,
            health.deferred,
            health.conflicts,
            health.cursor
        ),
        (0, 3, 0, 0)
    );
    let first = db.sync_issues(1).unwrap();
    assert_eq!(first[0].local_seq, ops[0].local_seq);
    let next = db.sync_issues_after(first[0].local_seq, 5).unwrap();
    assert_eq!(next.len(), 2);
    assert!(next[0].retryable);
    assert_eq!(db.export_sync_issue(seq).unwrap(), Some(ops[1].clone()));
    assert!(db.retry_sync_issue(seq).unwrap());
    assert!(!db.retry_sync_issue(seq).unwrap());
    let status = db.sync_queue_status().unwrap();
    assert_eq!(status.pending, 3);
    assert_eq!(
        status.oldest_pending_ms,
        Some(ops[0].hlc.parse_parts().unwrap().0)
    );
    run(&db, false, true, |_, _, body| receipt(&body));
    assert_eq!(db.outbox_len().unwrap(), 0);
}

#[test]
fn upload_retry_and_malformed_error_keep_every_row_queued() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    for text in ["a", "b"] {
        ask(&db, text);
    }
    let before = db.pending_outbox_ops(10).unwrap();
    for error in [
        "relay returned HTTP 409",
        "relay returned HTTP 429",
        "relay returned HTTP 503",
        "relay returned HTTP 400 localSeq=99",
        "connection reset",
    ] {
        let page = run(&db, false, true, |_, _, _| Err(error.into()));
        assert!(page.write_error.is_some());
        assert_eq!(db.pending_outbox_ops(10).unwrap(), before);
        assert!(db.sync_issues(10).unwrap().is_empty());
    }
}

#[test]
fn lost_ack_after_repacking_retries_exactly_the_same_reference() {
    use std::sync::Mutex;
    let db = VaporStore::open_in_memory("writer").unwrap();
    ask(&db, &"a".repeat(3_000));
    let retry = Mutex::new(vec![]);
    let page = run(&db, false, true, |method, _, body| {
        if method == "PUT" {
            return Ok(vec![]);
        }
        let request: SyncPushRequest = serde_json::from_slice(&body).unwrap();
        let op = &request.ops[0];
        if op.envelope["question"].is_string() {
            return Err(format!(
                "relay returned HTTP 413 USE_BLOB_STORAGE localSeq={}",
                op.local_seq
            ));
        }
        assert_eq!(op.envelope["question"], op.changed_cols["question"]);
        *retry.lock().unwrap() = body;
        Err("lost reply".into())
    });
    assert_eq!(page.write_error.as_deref(), Some("lost reply"));
    assert_eq!(db.outbox_len().unwrap(), 1);
    run(&db, false, true, |method, _, body| {
        if method == "PUT" {
            return Ok(vec![]);
        }
        assert_eq!(body, *retry.lock().unwrap());
        receipt(&body)
    });
    assert_eq!(db.outbox_len().unwrap(), 0);
}

#[test]
fn interrupted_receipt_rolls_back_an_entire_page_and_cannot_ack_a_replacement() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let id = ask(&db, "one");
    ask(&db, "two");
    let before = db.pending_outbox_ops(10).unwrap();
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER stop_ack BEFORE DELETE ON _vapor_outbox
        WHEN old.local_seq=2 BEGIN SELECT raise(ABORT,'interrupted'); END;",
        )
        .unwrap();
    let page = run(&db, false, true, |_, _, body| receipt(&body));
    assert!(page.write_error.is_some());
    assert_eq!(db.pending_outbox_ops(10).unwrap(), before);
    {
        let guard = db.inner.lock().unwrap();
        assert!(
            guard
                .conn
                .query("SELECT 1 FROM _vapor_sync_receipts", &[])
                .unwrap()
                .is_empty()
        );
        guard.conn.exec_batch("DROP TRIGGER stop_ack;").unwrap();
    }
    run(&db, false, true, |_, _, body| {
        db.forum_answer_question(&id, "owner", "answer", false, 2)
            .unwrap();
        receipt(&body)
    });
    let after = db.pending_outbox_ops(10).unwrap();
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|op| op.local_seq > before[1].local_seq));
    assert_eq!(after[1].envelope["answer"], "answer");
}

// spec[verify forum.hold.stale-fence]
#[test]
fn rebase_only_the_independent_title_when_the_original_stamp_survives() {
    let online = VaporStore::open_in_memory("online").unwrap();
    let laptop = VaporStore::open_in_memory("laptop").unwrap();
    let now = 4_000_000_000;
    let first = online
        .forum_claim_task("demo", "item", "original", "A", &[], &[], now)
        .unwrap()
        .task;
    laptop
        .apply_remote_changes(&[change(&online.pending_outbox_ops(1).unwrap()[0], 1)], 1)
        .unwrap();
    laptop
        .forum_update_claim(&first, "offline", &[], &[], now + 3)
        .unwrap();
    let pending = laptop.pending_outbox_ops(1).unwrap().remove(0);
    online.forum_release_claim(&first, now + 1).unwrap();
    online
        .forum_claim_task("demo", "item", "original", "B", &[], &[], now + 2)
        .unwrap();
    let canonical = change(&online.pending_outbox_ops(1).unwrap()[0], 3);
    run(&laptop, false, true, |_, _, _| {
        Ok(json!({"accepted":0,"serverSeq":3,"outcomes":[
            {"status":"stale_fence","serverSeq":3,"fence":3,"localSeq":pending.local_seq}
        ]})
        .to_string()
        .into_bytes())
    });
    assert_eq!(
        laptop.export_sync_issue(pending.local_seq).unwrap(),
        Some(pending.clone())
    );
    laptop.apply_remote_changes(&[canonical], 1).unwrap();
    let rebase = laptop.pending_outbox_ops(1).unwrap().remove(0);
    assert_eq!(
        rebase.envelope,
        json!({"title":"offline","_col_hlcs":{"title":pending.hlc}})
    );
    assert_eq!(rebase.changed_cols.len(), 1);
    assert_eq!(rebase.fence, 3);
    assert_eq!(
        laptop.forum_snapshot("demo").unwrap().tasks[0]
            .assignee
            .as_deref(),
        Some("B")
    );
    run(&laptop, false, true, |_, _, _| {
        Err("relay returned HTTP 409".into())
    });
    assert_eq!(laptop.pending_outbox_ops(1).unwrap()[0], rebase);
    assert_eq!(laptop.sync_queue_status().unwrap().conflicts, 1);
    run(&laptop, false, true, |_, _, _| {
        Ok(json!({"accepted":1,"serverSeq":4,"outcomes":[
            {"status":"applied","serverSeq":4,"fence":3,"localSeq":rebase.local_seq}
        ]})
        .to_string()
        .into_bytes())
    });
    assert_eq!(laptop.sync_queue_status().unwrap().conflicts, 0);
}

#[test]
// spec[verify forum.migrate.parked]
fn replay_parked_answer_revisions_preserves_unknown_bytes_and_detects_late_alternatives() {
    let writer = VaporStore::open_in_memory("writer").unwrap();
    let reader = VaporStore::open_in_memory("reader").unwrap();
    let id = ask(&writer, "Which?");
    let initial = change(&writer.pending_outbox_ops(1).unwrap()[0], 1);
    reader.apply_remote_changes(&[initial], 1).unwrap();
    reader
        .forum_answer_question(&id, "one", "Blue", false, 2)
        .unwrap();
    writer
        .forum_answer_question(&id, "two", "Green", false, 3)
        .unwrap();
    let op = writer.pending_outbox_ops(2).unwrap().remove(0);
    let serialized = change(&op, 2).envelope.to_string();
    {
        let g = reader.inner.lock().unwrap();
        for (seq, pk) in [(2_i64, op.pk.as_str()), (3, "invalid-future-record")] {
            g.conn
                .execute(
                    "INSERT INTO _vapor_sync_envelopes
                (namespace,table_name,pk,server_seq,hlc,fence,op,col_hlcs,envelope_json)
                VALUES('plugin:forum','answer_revisions',?1,?2,?3,0,'upsert','{}',?4)",
                    &[
                        pk.into(),
                        seq.into(),
                        op.hlc.as_str().into(),
                        serialized.as_str().into(),
                    ],
                )
                .unwrap();
        }
        crate::forum_answers::replay_parked(&g.conn).unwrap();
        crate::forum_answers::replay_parked(&g.conn).unwrap();
        let rows = g
            .conn
            .query("SELECT envelope_json FROM _vapor_sync_envelopes", &[])
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.get_string(0) == serialized));
    }
    let answers = reader.forum_answer_state("demo", &id).unwrap();
    assert!(answers.unresolved);
    assert_eq!(answers.revisions.len(), 2);
    assert_eq!(reader.mission_question_answer("demo", &id).unwrap(), None);
}

#[test]
fn legacy_ack_head_can_follow_the_actual_winning_claim_by_many_rows() {
    let online = VaporStore::open_in_memory("online").unwrap();
    let laptop = VaporStore::open_in_memory("laptop").unwrap();
    online
        .forum_claim_task("demo", "item", "online", "A", &[], &[], 4_000_000_000)
        .unwrap();
    laptop
        .forum_claim_task("demo", "item", "offline", "B", &[], &[], 4_000_000_001)
        .unwrap();
    run(&laptop, false, true, |_, _, _| {
        Ok(json!({"accepted":0,"serverSeq":20})
            .to_string()
            .into_bytes())
    });
    let row = change(&online.pending_outbox_ops(1).unwrap()[0], 1);
    laptop.apply_remote_changes(&[row], 1).unwrap();
    assert_eq!(
        laptop.forum_snapshot("demo").unwrap().tasks[0]
            .assignee
            .as_deref(),
        Some("A")
    );
    assert_eq!(laptop.sync_queue_status().unwrap().conflicts, 1);
}

#[test]
fn aggregate_only_legacy_receipt_keeps_ambiguous_claim_recoverable() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    db.forum_claim_task("demo", "item", "original", "A", &[], &[], 1)
        .unwrap();
    let original = db.pending_outbox_ops(1).unwrap().remove(0);
    run(&db, false, true, |_, _, _| {
        Ok(json!({"accepted":0,"serverSeq":1}).to_string().into_bytes())
    });
    assert_eq!(db.outbox_len().unwrap(), 0);
    assert!(!db.retry_sync_issue(original.local_seq).unwrap());
    assert_eq!(
        db.export_sync_issue(original.local_seq).unwrap(),
        Some(original)
    );
}
