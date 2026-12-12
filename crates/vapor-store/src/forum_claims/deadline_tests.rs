// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

#[test]
fn a_replica_cannot_allocate_a_host_owned_forum_claim_through_the_legacy_writer() {
    let replica = VaporStore::open_in_memory("phone").unwrap();
    let id = format!("claim.{}.abc", crate::hlc::normalize_device_hex16("host"));
    assert!(
        replica
            .forum_claim_task("demo", &id, "Repair", "s1", &[], &[], 1)
            .is_err()
    );
    assert!(replica.forum_snapshot("demo").unwrap().tasks.is_empty());
}

use ClaimOperation::*;
use vapor_proto::forum_claim::{ClaimCommand, ClaimLookup, ClaimOperation};

fn command(db: &VaporStore, key: &str, fence: i64, operation: ClaimOperation) -> ClaimCommand {
    ClaimCommand {
        request_id: key.into(),
        project: "demo".into(),
        work_item_id: format!("claim.{}.report", db.device_id()),
        expected_fence: fence,
        operation,
    }
}

fn acquire() -> ClaimOperation {
    Claim {
        title: "Review the report".into(),
        advisory_paths: vec!["src/a".into()],
        depends_on: vec![],
        lease_secs: 20,
    }
}

#[test]
fn a_deadline_removes_work_from_the_brief_without_committing_a_transition() {
    let db = VaporStore::open_in_memory("host").unwrap();
    db.forum_claim_task("demo", "prior", "Untimed work", "other", &[], &[], 90)
        .unwrap();
    let claim = command(&db, "start", 0, acquire());
    let receipt = db.forum_apply_claim("first", &claim, 100).unwrap();
    for scope in ["demo", "*"] {
        for time in [119, 120, 121] {
            let guard = db.inner.lock().unwrap();
            let brief = crate::forum_prime::build(&guard.conn, scope, 1000, time).unwrap();
            assert_eq!(brief.active_tasks, 1 + usize::from(time < 120));
            assert!(brief.markdown.contains("Untimed work"));
            assert_eq!(brief.markdown.contains("Review the report"), time < 120);
            assert_eq!(brief.markdown.contains("due="), time < 120);
        }
        let brief = db.forum_prime(scope, 1000).unwrap();
        assert_eq!(brief.active_tasks, 1);
        assert!(brief.markdown.contains("Untimed work"));
        assert!(!brief.markdown.contains("Review the report"));
    }
    for view in [db.forum_snapshot("demo"), db.forum_index("demo")] {
        let task = &view.unwrap().tasks[0];
        assert_eq!(task.status, "expired");
        assert_eq!(task.fence, receipt.fence);
        assert_eq!(task.assignee.as_deref(), Some("first"));
        assert_eq!(task.expires_at_secs, Some(120));
    }
    assert_eq!(db.event_head().unwrap(), receipt.event_seq);
    let take = command(&db, "take", receipt.fence, TakeOver { lease_secs: 15 });
    assert_eq!(db.forum_apply_claim("second", &take, 120).unwrap().fence, 2);
}

#[test]
fn legacy_overlap_warnings_end_at_the_timed_claim_deadline() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let claim = command(&db, "start", 0, acquire());
    db.forum_apply_claim("first", &claim, 100).unwrap();
    for time in [119, 120, 121] {
        let result = db
            .forum_claim_task(
                "demo",
                "prior",
                "Untimed work",
                "other",
                &["src".into()],
                &[],
                time,
            )
            .unwrap();
        assert_eq!(
            result.overlapping_tasks.contains(&claim.work_item_id),
            time < 120
        );
    }
}

#[test]
fn a_released_claim_accepts_the_dependencies_shown_in_its_snapshot() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut operation = acquire();
    let Claim { depends_on, .. } = &mut operation else {
        unreachable!()
    };
    *depends_on = vec!["b".into(), "a".into(), "a".into()];
    let start = command(&db, "start", 0, operation.clone());
    db.forum_apply_claim("first", &start, 100).unwrap();
    db.forum_apply_claim("first", &command(&db, "release", 1, Release {}), 102)
        .unwrap();
    let row = db.forum_snapshot("demo").unwrap().tasks.remove(0);
    assert_eq!(row.depends_on, ["a", "b"]);
    let Claim { depends_on, .. } = &mut operation else {
        unreachable!()
    };
    *depends_on = row.depends_on;
    let reordered = command(&db, "start", 0, operation.clone());
    assert!(db.forum_apply_claim("first", &reordered, 103).is_err());
    let different = command(&db, "different", row.fence, acquire());
    assert!(db.forum_apply_claim("second", &different, 103).is_err());
    let next = command(&db, "next", row.fence, operation);
    assert_eq!(db.forum_apply_claim("second", &next, 103).unwrap().fence, 3);
}

// spec[verify forum.hold.stale-fence]
#[test]
fn read_one_host_fence_after_one_hundred_newer_items_push_it_off_the_page() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let start = command(&db, "start", 0, acquire());
    let receipt = db.forum_apply_claim("first", &start, 100).unwrap();
    let lookup = ClaimLookup {
        project: start.project,
        work_item_id: start.work_item_id,
    };
    for index in 0..100 {
        db.forum_claim_task(
            "demo",
            &format!("item-{index}"),
            "Review",
            "other",
            &[],
            &[],
            101,
        )
        .unwrap();
    }
    let page = db.forum_snapshot("demo").unwrap();
    assert_eq!(page.tasks.len(), 100);
    assert!(page.tasks.iter().all(|task| task.id != lookup.work_item_id));
    let pending = db.pending_outbox_ops(200).unwrap();
    let read = |time| db.read_forum_claim("host", None, &lookup, || time).unwrap();
    for time in [119, 120, 121] {
        let view = read(time);
        assert_eq!(view.work_item_id, receipt.work_item_id);
        assert_eq!(view.fence, receipt.fence);
        assert_eq!(view.holder, receipt.holder);
        assert_eq!(view.expires_at_secs, receipt.expires_at_secs);
        assert_eq!(view.as_of_secs, time);
        assert_eq!(view.status, if time < 120 { "claimed" } else { "expired" });
    }
    let other = ClaimLookup {
        project: "elsewhere".into(),
        ..lookup.clone()
    };
    assert!(db.read_forum_claim("host", None, &other, || 120).is_err());
    assert!(
        db.read_forum_claim("another", None, &lookup, || 120)
            .is_err()
    );
    assert_eq!(db.event_head().unwrap(), receipt.event_seq);
    assert_eq!(db.pending_outbox_ops(200).unwrap(), pending);
    let take = command(&db, "take", read(120).fence, TakeOver { lease_secs: 20 });
    db.forum_apply_claim("next", &take, 120).unwrap();
    let current = read(121);
    assert_eq!(current.fence, 2);
    assert_eq!(current.holder.as_deref(), Some("next"));
    let stale = command(&db, "stale", receipt.fence, Complete {});
    assert!(db.forum_apply_claim("next", &stale, 121).is_err());
    assert_eq!(read(121), current);
}

#[test]
fn timed_forum_claims_race_reopen_expire_and_recover_the_same_receipt() {
    use std::sync::{Arc, Barrier};
    let dir = std::env::temp_dir().join(format!("vapor-forum-claim-race-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("vapor.db");
    let db = VaporStore::open(&path, "forum-host").unwrap();
    db.forum_claim_task(
        "demo",
        "legacy",
        "Other work",
        "peer",
        &["src".into()],
        &[],
        90,
    )
    .unwrap();
    let claim = command(&db, "claim", 0, acquire());
    let barrier = Arc::new(Barrier::new(2));
    let runners = ["a", "b"].map(|actor| {
        let other = VaporStore::open(&path, "forum-host").unwrap();
        let barrier = barrier.clone();
        let claim = claim.clone();
        std::thread::spawn(move || {
            barrier.wait();
            other.forum_apply_claim(actor, &claim, 100)
        })
    });
    let outcomes = runners.map(|r| r.join().unwrap());
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    let receipt = outcomes.into_iter().find_map(Result::ok).unwrap();
    let first = receipt.holder.as_deref().unwrap();
    let next = if first == "a" { "b" } else { "a" };
    assert_eq!(receipt.overlapping_tasks, ["legacy"]);
    assert_eq!(receipt.expires_at_secs, Some(120));
    let renew = command(&db, "renew", 1, Renew { lease_secs: 25 });
    assert!(db.forum_apply_claim(next, &renew, 105).is_err());
    assert_eq!(
        db.forum_apply_claim(first, &renew, 105)
            .unwrap()
            .expires_at_secs,
        Some(130)
    );
    let changed = command(&db, "renew", 1, Release {});
    assert!(db.forum_apply_claim(first, &changed, 105).is_err());
    let take = command(&db, "take", 2, TakeOver { lease_secs: 10 });
    assert!(db.forum_apply_claim(next, &take, 129).is_err());
    assert!(
        db.forum_apply_claim(first, &command(&db, "late", 2, Complete {}), 130)
            .is_err()
    );
    drop(db);
    let db = VaporStore::open(&path, "forum-host").unwrap();
    let successor = db.forum_apply_claim(next, &take, 130).unwrap();
    assert_eq!(db.forum_apply_claim(first, &claim, 131).unwrap(), receipt);
    assert_eq!(db.forum_apply_claim(next, &take, 132).unwrap(), successor);
    for op in [Release {}, Complete {}, Renew { lease_secs: 20 }] {
        assert!(
            db.forum_apply_claim(first, &command(&db, "stale", 2, op), 135)
                .is_err()
        );
    }
    assert!(
        db.forum_apply_claim(first, &command(&db, "early-expiry", 3, Expire {}), 139)
            .is_err()
    );
    let expired = db
        .forum_apply_claim(first, &command(&db, "expiry", 3, Expire {}), 140)
        .unwrap();
    assert!(expired.holder.is_none());
    let again = db
        .forum_apply_claim(next, &command(&db, "reclaim", 4, acquire()), 141)
        .unwrap();
    let done = db
        .forum_apply_claim(
            next,
            &command(&db, "complete", again.fence, Complete {}),
            142,
        )
        .unwrap();
    assert_eq!(done.status, "done");
    assert!(
        db.forum_apply_claim(
            first,
            &command(&db, "past-done", done.fence, acquire()),
            143
        )
        .is_err()
    );
    assert_eq!(
        db.inner
            .lock()
            .unwrap()
            .conn
            .query("SELECT count(*) FROM _vapor_forum_claim_receipts", &[])
            .unwrap()[0]
            .get_i64(0),
        6
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_claim_received_by_an_older_replica_is_advisory_after_upgrade() {
    let dir =
        std::env::temp_dir().join(format!("vapor-forum-claim-upgrade-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("vapor.db");
    let host = VaporStore::open_in_memory("workstation").unwrap();
    let cmd = command(&host, "start", 0, acquire());
    let now = 4_000_000_000;
    host.forum_apply_claim("first", &cmd, now).unwrap();
    let op = host.pending_outbox_ops(1).unwrap().remove(0);
    let original = SyncChange {
        server_seq: 1,
        op: op.op,
        namespace: op.namespace,
        table: op.table,
        pk: op.pk,
        hlc: op.hlc,
        changed_cols: vec![],
        col_hlcs: Default::default(),
        device_id: Some(host.device_id()),
        fence: op.fence,
        envelope: op.envelope,
    };
    let replica = VaporStore::open(&path, "phone").unwrap();
    // The previous reader stored the sender's status alongside the raw envelope.
    crate::apply_remote_forum_task(
        &replica.inner.lock().unwrap().conn,
        &original,
        &mut crate::ApplySyncReport::default(),
        false,
    )
    .unwrap();
    let before = replica.pending_outbox_ops(10).unwrap();
    drop(replica);
    let replica = VaporStore::open(&path, "phone").unwrap();
    for replayed in [false, true] {
        if replayed {
            replica
                .apply_remote_changes(std::slice::from_ref(&original), (now + 1) * 1000)
                .unwrap();
        }
        let task = replica.forum_snapshot("demo").unwrap().tasks.remove(0);
        assert_eq!(task.status, "unconfirmed");
        assert_eq!(task.fence, original.fence);
        assert_eq!(task.assignee.as_deref(), Some("first"));
        for project in ["demo", "*"] {
            assert_eq!(replica.forum_prime(project, 1000).unwrap().active_tasks, 0);
        }
        assert_eq!(replica.pending_outbox_ops(10).unwrap(), before);
    }
    let next = replica
        .forum_claim_task(
            "demo",
            "other",
            "Other work",
            "peer",
            &["src".into()],
            &[],
            now + 1,
        )
        .unwrap();
    assert!(next.overlapping_tasks.is_empty());
    let local = command(&replica, "local", 0, acquire());
    let granted = replica
        .forum_apply_claim("person", &local, now + 2)
        .unwrap();
    assert_eq!(granted.overlapping_tasks, ["other"]);
    drop(replica);
    // A second process can open the same local store with a different label.
    let helper = VaporStore::open(&path, "bundle-installer").unwrap();
    assert_eq!(helper.forum_prime("demo", 1000).unwrap().active_tasks, 2);
    let tasks = helper.forum_snapshot("*").unwrap().tasks;
    let status = |id: &str| tasks.iter().find(|t| t.id == id).unwrap().status.as_str();
    assert_eq!(status(&cmd.work_item_id), "unconfirmed");
    assert_eq!(status(&local.work_item_id), "claimed");
    assert_eq!(status("other"), "claimed");
    drop(helper);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn offline_forum_reports_are_visible_and_excluded_from_active_work() {
    let host = VaporStore::open_in_memory("workstation").unwrap();
    let phone = VaporStore::open_in_memory("phone").unwrap();
    let cmd = command(&host, "start", 0, acquire());
    let claim = host.forum_apply_claim("first", &cmd, 10).unwrap();
    let snapshot = |db: &VaporStore| db.forum_snapshot("demo").unwrap().tasks.remove(0);
    let envelope = |seq: i64| {
        let op = host.pending_outbox_ops(1).unwrap().remove(0);
        SyncChange {
            server_seq: seq,
            op: op.op,
            namespace: op.namespace,
            table: op.table,
            pk: op.pk,
            hlc: op.hlc,
            changed_cols: vec![],
            col_hlcs: Default::default(),
            device_id: Some(host.device_id()),
            fence: op.fence,
            envelope: op.envelope,
        }
    };
    let original = envelope(1);
    phone
        .apply_remote_changes(std::slice::from_ref(&original), 10_000)
        .unwrap();
    assert_eq!(snapshot(&phone).expires_at_secs, Some(30));
    assert_eq!(snapshot(&phone).status, "unconfirmed");
    let lookup = ClaimLookup {
        project: cmd.project.clone(),
        work_item_id: cmd.work_item_id.clone(),
    };
    for host_name in ["phone", "workstation"] {
        assert!(
            phone
                .read_forum_claim(host_name, None, &lookup, || 10)
                .is_err()
        );
    }
    let brief = phone.forum_prime("demo", 1000).unwrap();
    assert_eq!(brief.active_tasks, 0);
    assert!(!brief.markdown.contains("due="));
    let release = command(&host, "release", 1, Release {});
    assert!(phone.person_forum_claim("phone", &release, || 20).is_err());
    let released = host.forum_apply_claim("first", &release, 20).unwrap();
    assert_eq!(snapshot(&phone).assignee.as_deref(), Some("first"));
    phone.apply_remote_changes(&[envelope(2)], 20_000).unwrap();
    let projection = snapshot(&phone);
    assert_eq!(projection.expires_at_secs, None);
    assert_eq!(projection.assignee, None);
    assert_eq!(projection.fence, released.fence);
    // Replaying the same fence cannot replace a committed revision, including
    // a conflicting envelope carrying the same origin and HLC.
    let mut duplicate = envelope(3);
    duplicate.envelope["title"] = serde_json::json!("Conflicting same-fence title");
    phone.apply_remote_changes(&[duplicate], 20_001).unwrap();
    assert_eq!(snapshot(&phone), projection);
    let mut old = original;
    old.server_seq = 4;
    phone
        .apply_remote_changes(std::slice::from_ref(&old), 21_000)
        .unwrap();
    assert_eq!(snapshot(&phone), projection);
    // The originating host refuses even a higher-fenced replica projection and tombstone.
    old.fence = 100;
    old.envelope["fence"] = serde_json::json!(100);
    host.apply_remote_changes(std::slice::from_ref(&old), 22_000)
        .unwrap();
    old.server_seq = 5;
    old.op = "delete".into();
    host.apply_remote_changes(&[old], 23_000).unwrap();
    assert_eq!(snapshot(&host).status, "ready");
    assert_eq!(snapshot(&host).fence, projection.fence);
    assert_eq!(projection.status, "unconfirmed");
    assert!(released.event_seq > claim.event_seq);
    assert_eq!(host.event_head().unwrap(), released.event_seq);
    let saved = host.forum_apply_claim("first", &cmd, 23).unwrap();
    assert_eq!(saved, claim);
    assert_eq!(host.event_head().unwrap(), released.event_seq);
}

#[test]
fn a_free_form_id_from_an_older_host_remains_editable_when_it_matches_the_new_spelling() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let id = format!("claim.{}.report", db.device_id());
    let mut legacy = db
        .forum_claim_task("demo", "old", "Legacy", "prior", &[], &[], 1)
        .unwrap()
        .task;
    legacy.id = id.clone();
    // A local record written before the timed protocol remains a legacy claim.
    let stamp = HlcStamp::format(1000, 1, &db.device_id());
    write_claim(&db.inner.lock().unwrap().conn, &stamp, &legacy, false).unwrap();
    // A newly paired device has no earlier row establishing this legacy scheme.
    let phone = VaporStore::open_in_memory("new phone").unwrap();
    let change = SyncChange {
        server_seq: 1,
        op: "upsert".into(),
        namespace: "plugin:forum".into(),
        table: "tasks".into(),
        pk: legacy.id.clone(),
        hlc: stamp,
        changed_cols: vec![],
        col_hlcs: Default::default(),
        device_id: None,
        fence: legacy.fence,
        envelope: serde_json::to_value(&legacy).unwrap(),
    };
    phone.apply_remote_changes(&[change], 1_000).unwrap();
    assert!(phone.forum_snapshot("demo").unwrap().tasks.is_empty());
    let ready = db.forum_release_claim(&legacy, 2).unwrap();
    assert_eq!(ready.fence, 2);
    let saved = db
        .forum_claim_task("demo", &legacy.id, "Still legacy", "second", &[], &[], 3)
        .unwrap();
    assert_eq!(saved.task.fence, 3);
    let lookup = ClaimLookup {
        project: legacy.project,
        work_item_id: legacy.id,
    };
    assert!(db.read_forum_claim("host", None, &lookup, || 3).is_err());
    assert!(
        db.forum_apply_claim("second", &command(&db, "no-adoption", 3, Complete {}), 4)
            .is_err()
    );
}
