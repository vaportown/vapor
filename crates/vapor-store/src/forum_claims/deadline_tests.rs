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
use vapor_proto::forum_claim::{ClaimCommand, ClaimOperation};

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
    let changed = command(&db, "renew", 1, Release);
    assert!(db.forum_apply_claim(first, &changed, 105).is_err());
    let take = command(&db, "take", 2, TakeOver { lease_secs: 10 });
    assert!(db.forum_apply_claim(next, &take, 129).is_err());
    assert!(
        db.forum_apply_claim(first, &command(&db, "late", 2, Complete), 130)
            .is_err()
    );
    drop(db);
    let db = VaporStore::open(&path, "forum-host").unwrap();
    let successor = db.forum_apply_claim(next, &take, 130).unwrap();
    assert_eq!(db.forum_apply_claim(first, &claim, 131).unwrap(), receipt);
    assert_eq!(db.forum_apply_claim(next, &take, 132).unwrap(), successor);
    for op in [Release, Complete, Renew { lease_secs: 20 }] {
        assert!(
            db.forum_apply_claim(first, &command(&db, "stale", 2, op), 135)
                .is_err()
        );
    }
    assert!(
        db.forum_apply_claim(first, &command(&db, "early-expiry", 3, Expire), 139)
            .is_err()
    );
    let expired = db
        .forum_apply_claim(first, &command(&db, "expiry", 3, Expire), 140)
        .unwrap();
    assert!(expired.holder.is_none());
    let again = db
        .forum_apply_claim(next, &command(&db, "reclaim", 4, acquire()), 141)
        .unwrap();
    let done = db
        .forum_apply_claim(next, &command(&db, "complete", again.fence, Complete), 142)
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
    let brief = phone.forum_prime("demo", 1000).unwrap();
    assert_eq!(brief.active_tasks, 0);
    assert!(!brief.markdown.contains("due="));
    let release = command(&host, "release", 1, Release);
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
    assert!(
        db.forum_apply_claim("second", &command(&db, "no-adoption", 3, Complete), 4)
            .is_err()
    );
}
