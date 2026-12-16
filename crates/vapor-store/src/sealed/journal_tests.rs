// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sealed::tests::Fixture;

// spec[verify crypto.sync.opaque-keys-and-blobs]
#[test]
fn detached_primary_cannot_keep_authorizing_sealed_access() {
    let fixture = Fixture::new();
    let dir = std::env::temp_dir().join(format!(
        "vapor-detached-{}-{}",
        std::process::id(),
        crate::now_ms_system()
    ));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("primary.db");
    {
        let db = VaporStore::open(&file, "device").unwrap();
        bind(&db, &fixture);
        let reader = fixture.reader();
        assert!(db.sealed_head_matches(&reader));
        // Some platforms prevent moving a database that has an open handle.
        if std::fs::rename(&file, dir.join("moved.db")).is_ok() {
            assert!(!db.sealed_head_matches(&reader));
            assert!(db.sealed_progress(&reader).is_err());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn verified_cutover_blocks_legacy_in_the_same_transaction_as_the_head() {
    use crate::replication::UploadKind;
    use crate::sealed::fixture::{clock, pair};
    use vapor_device::ServedAt;
    let (chain, a, b) = pair();
    let first = Writer::new(&chain, &a).unwrap();
    let second = Writer::new(&chain, &b).unwrap();
    let ads = [first.advertise(), second.advertise()];
    let cutoff = first.end_legacy(&ads, clock(3), ServedAt(3)).unwrap();
    let sealed = Reader::new(&cutoff, &a).unwrap();
    let db = VaporStore::open_in_memory("journal").unwrap();
    db.bind_sync_account("https://relay.invalid/", "test")
        .unwrap();
    let is_off = || {
        let guard = db.inner.lock().unwrap();
        !guard
            .conn
            .query("SELECT 1 FROM _vapor_meta WHERE key='sync_legacy_off'", &[])
            .unwrap()
            .is_empty()
    };
    db.pin_sealed_head(first.reader(), None).unwrap();
    db.forum_post("fixture", None, "title", "author", "private body", 4)
        .unwrap();
    let prior = db.sync_upload_preview().unwrap();
    assert!(!prior.legacy_off);
    let selection = db
        .set_sync_uploads(&prior.revision, &[UploadKind::Forum], &[])
        .unwrap();
    assert!(db.has_approved_ops().unwrap());
    assert!(!is_off());
    assert!(db.pin_sealed_head(&sealed, Some("stale")).is_err());
    assert!(!is_off());
    db.pin_sealed_head(&sealed, Some(&first.head())).unwrap();
    assert!(is_off());
    let protected = db.sync_upload_preview().unwrap();
    assert!(protected.legacy_off);
    assert!(!db.has_approved_ops().unwrap());
    assert!(!db.has_sendable_ops().unwrap());
    assert_eq!(db.outbox_len().unwrap(), 2);
    for revision in [&selection.revision, &protected.revision] {
        assert!(
            db.set_sync_uploads(revision, &[UploadKind::Forum], &[])
                .is_err()
        );
    }
    assert!(
        db.pin_sealed_head(first.reader(), Some(&sealed.head()))
            .is_err()
    );
    assert!(is_off());
}

fn bind(db: &VaporStore, f: &Fixture) {
    db.bind_sync_account("https://relay.invalid/", "test")
        .unwrap();
    db.pin_sealed_head(&f.reader(), None).unwrap();
}

fn store(f: &Fixture) -> VaporStore {
    let db = VaporStore::open_in_memory("journal").unwrap();
    bind(&db, f);
    db
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn only_the_winning_file_in_a_verified_prefix_is_delivered() {
    let f = Fixture::new();
    let db = store(&f);
    let reader = f.reader();
    let stage = |key: &str, ms| {
        let field = Field {
            table_name: "file".into(),
            col_name: "manifest".into(),
            pk: key.repeat(64),
            blob_refs: vec!["1".repeat(64)],
            ..f.field(ms)
        };
        db.queue_sealed_field(&f.writer(), field, b"reference")
            .unwrap()
    };
    let b = stage("b", 1);
    let a = stage("a", 2);
    assert!(!db.sealed_delivered(&reader, &b).unwrap());
    assert!(db.sealed_files_after(&reader, None, 1).unwrap().is_empty());
    assert!(db.receive_sealed(&reader, &[(2, a.clone())], 5, 5).is_err());
    assert!(!db.sealed_delivered(&reader, &a).unwrap());
    db.receive_sealed(&reader, &[(1, b.clone()), (2, a.clone())], 5, 5)
        .unwrap();
    assert!(db.sealed_delivered(&reader, &b).unwrap());
    let mut wrong = b.clone();
    wrong.sig.clear();
    assert!(!db.sealed_delivered(&reader, &wrong).unwrap_or(false));
    assert_eq!(
        db.sealed_files_after(&reader, None, 1).unwrap(),
        std::slice::from_ref(&a)
    );
    assert_eq!(
        db.sealed_files_after(&reader, Some(&a.field.pk), 2)
            .unwrap(),
        std::slice::from_ref(&b)
    );
    assert!(db.sealed_files_after(&reader, None, 0).is_err());
    assert!(db.sealed_files_after(&reader, None, 101).is_err());
    assert!(db.sealed_files_after(&reader, Some("a"), 1).is_err());
    let next = stage("a", 3);
    assert!(!db.sealed_delivered(&reader, &a).unwrap());
    assert!(!db.sealed_delivered(&reader, &next).unwrap());
    assert_eq!(db.sealed_files_after(&reader, None, 10).unwrap(), [b]);
    db.receive_sealed(&reader, &[(3, next.clone())], 5, 5)
        .unwrap();
    assert!(db.sealed_delivered(&reader, &next).unwrap());
    assert_eq!(
        db.sealed_files_after(&reader, None, 1).unwrap(),
        std::slice::from_ref(&next)
    );
    // A tombstone hides the old manifest without consuming a slot.
    let mut retired = next.field;
    retired.blob_refs.clear();
    retired.col_hlc = f.field(4).col_hlc;
    let delete = db
        .queue_sealed_field(&f.writer(), retired, b"retired")
        .unwrap();
    db.receive_sealed(&reader, &[(4, delete)], 5, 5).unwrap();
    assert_eq!(
        db.sealed_files_after(&reader, None, 1).unwrap()[0].field.pk,
        "b".repeat(64)
    );
}

fn peer(f: &Fixture, ms: u64, previous: Option<&Item>) -> Item {
    let (ictr, hash) = previous.map_or((1, "0".repeat(64)), |p| (p.ictr + 1, p.hash()));
    f.peer()
        .seal(f.peer_field(ms), b"peer", ictr, &hash)
        .unwrap()
}

// spec[verify crypto.sync.column-sealed]
#[test]
fn commit_seals_once_and_a_retry_after_restart_reuses_every_byte() {
    let f = Fixture::new();
    let dir = std::env::temp_dir().join(format!(
        "vapor-journal-{}-{}",
        std::process::id(),
        crate::now_ms_system()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("replica.db");
    let field = f.field(100);
    let first = {
        let db = VaporStore::open(&path, "journal").unwrap();
        assert!(db.pin_sealed_head(&f.reader(), None).is_err());
        bind(&db, &f);
        let failed = db.queue_sealed_edit(&f.writer(), field.clone(), b"draft", |conn| {
            conn.execute("INSERT INTO _vapor_meta VALUES('test_edit','1')", &[])?;
            Err("edit failed".into())
        });
        assert!(failed.is_err());
        assert!(db.pending_sealed(&f.writer(), 1).unwrap().is_empty());
        let first = db
            .queue_sealed_edit(&f.writer(), field.clone(), b"local edit", |conn| {
                conn.execute("INSERT INTO _vapor_meta VALUES('test_edit','2')", &[])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(first.ictr, 1);
        assert_eq!(first.prev, "0".repeat(64));
        assert_eq!(db.outbox_len().unwrap(), 0);
        assert_eq!(
            db.sealed_winner(&f.reader(), &field).unwrap(),
            Some(first.clone())
        );
        first
    };
    {
        let db = VaporStore::open(&path, "journal").unwrap();
        assert!(
            db.bind_sync_account("https://other.invalid/", "test")
                .is_err()
        );
        assert_eq!(
            db.pending_sealed(&f.writer(), 1).unwrap(),
            std::slice::from_ref(&first)
        );
        let replay = db
            .queue_sealed_edit(&f.writer(), field.clone(), b"local edit", |_| {
                panic!("duplicate local edit")
            })
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&replay).unwrap(),
            serde_json::to_vec(&first).unwrap()
        );
        assert!(
            db.queue_sealed_field(&f.writer(), field, b"different")
                .is_err()
        );
        let next = db
            .queue_sealed_field(&f.writer(), f.field(200), b"later")
            .unwrap();
        assert_eq!((next.ictr, next.prev), (2, first.hash()));
        assert_eq!(db.sealed_progress(&f.reader()).unwrap().pending, 2);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_reported_position_cannot_retire_an_edit_before_a_verified_pull() {
    let f = Fixture::new();
    let db = store(&f);
    let a = db
        .queue_sealed_field(&f.writer(), f.field(10), b"first")
        .unwrap();
    let b = db
        .queue_sealed_field(&f.writer(), f.field(11), b"second")
        .unwrap();
    let fork = f
        .writer()
        .seal(f.field(10), b"different", 1, &"0".repeat(64))
        .unwrap();
    for page in [
        vec![(0, a.clone())],
        vec![(u64::MAX, a.clone())],
        vec![(2, a.clone())],
        vec![(1, b.clone())],
        vec![(1, fork)],
        vec![(1, a.clone()), (2, a.clone())],
    ] {
        assert!(db.receive_sealed(&f.reader(), &page, 20, 20).is_err());
        let progress = db.sealed_progress(&f.reader()).unwrap();
        assert_eq!((progress.cursor, progress.pending), (0, 2));
    }
    let first = db
        .receive_sealed(&f.reader(), &[(1, a.clone())], 20, 20)
        .unwrap();
    assert_eq!((first.cursor, first.pending), (1, 1));
    assert_eq!(
        db.pending_sealed(&f.writer(), 10).unwrap(),
        std::slice::from_ref(&b)
    );
    // The reply for b was lost. A verified echo acknowledges only that item.
    let page = [(1, a), (2, b)];
    for _ in 0..2 {
        let p = db.receive_sealed(&f.reader(), &page, 20, 20).unwrap();
        assert_eq!((p.cursor, p.pending), (2, 0));
    }
    assert_eq!(db.sync_watermark_seq().unwrap(), 0);
}

#[test]
fn a_bad_page_commits_neither_winners_nor_cursor() {
    let f = Fixture::new();
    let db = store(&f);
    let first = peer(&f, 10, None);
    let second = peer(&f, 20, Some(&first));
    let mut altered = second.clone();
    altered.ciphertext.push('x');
    let fork = f
        .peer()
        .seal(f.peer_field(15), b"fork", 2, &"f".repeat(64))
        .unwrap();
    for (seq, bad) in [
        (3, second.clone()),
        (2, first.clone()),
        (2, altered),
        (2, fork),
    ] {
        assert!(
            db.receive_sealed(&f.reader(), &[(1, first.clone()), (seq, bad)], 30, 30)
                .is_err()
        );
        assert_eq!(db.sealed_progress(&f.reader()).unwrap().cursor, 0);
        assert!(
            db.sealed_winner(&f.reader(), &first.field)
                .unwrap()
                .is_none()
        );
    }
    db.receive_sealed(
        &f.reader(),
        &[(1, first.clone()), (2, second.clone())],
        30,
        30,
    )
    .unwrap();
    assert!(
        db.receive_sealed(&f.reader(), &[(1, second.clone())], 30, 30)
            .is_err()
    );
    assert_eq!(
        db.sealed_winner(&f.reader(), &first.field).unwrap(),
        Some(second)
    );
}

#[test]
fn future_fields_wait_for_a_bounded_clock_and_release_on_an_empty_page() {
    let f = Fixture::new();
    let db = store(&f);
    let now = 100;
    let far = now + 86_400_000 + crate::sync_clock::SKEW_BOUND_MS + 1;
    let first = peer(&f, far, None);
    let p = db
        .receive_sealed(&f.reader(), &[(1, first.clone())], now, u64::MAX)
        .unwrap();
    assert_eq!((p.cursor, p.held), (1, 1));
    assert!(
        db.sealed_winner(&f.reader(), &first.field)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        db.sealed_next_stamp(&f.writer(), now).unwrap(),
        f.field(now).col_hlc
    );
    let released = db.receive_sealed(&f.reader(), &[], far, far).unwrap();
    assert_eq!((released.cursor, released.held), (1, 0));
    assert_eq!(
        db.sealed_winner(&f.reader(), &first.field).unwrap(),
        Some(first.clone())
    );
    let next = db.sealed_next_stamp(&f.writer(), 1).unwrap();
    assert!(next > first.field.col_hlc);
    assert!(db.sealed_next_stamp(&f.writer(), 0).unwrap() > next);
}

#[test]
fn a_shorter_freeze_reselects_from_history_and_rejects_the_old_head() {
    let mut f = Fixture::new();
    let db = store(&f);
    let a = peer(&f, 10, None);
    let b = peer(&f, 30, Some(&a));
    db.receive_sealed(&f.reader(), &[(1, a.clone()), (2, b.clone())], 40, 40)
        .unwrap();
    let local = db
        .queue_sealed_field(&f.writer(), f.field(20), b"local")
        .unwrap();
    assert_eq!(db.sealed_winner(&f.reader(), &a.field).unwrap(), Some(b));
    let old = f.reader().head();
    f.remove_peer(1, &a.hash());
    assert!(db.pin_sealed_head(&f.reader(), None).is_err());
    assert!(db.pin_sealed_head(&f.reader(), Some("wrong")).is_err());
    assert!(db.sealed_winner(&f.reader(), &a.field).is_err());
    db.pin_sealed_head(&f.reader(), Some(&old)).unwrap();
    assert_eq!(
        db.sealed_winner(&f.reader(), &a.field).unwrap(),
        Some(local)
    );
    assert_eq!(db.sealed_progress(&f.reader()).unwrap().excluded, 1);
    assert!(db.pin_sealed_head(&f.reader(), Some(&old)).is_err());
}

#[test]
fn a_new_device_waits_for_the_removed_members_exact_signed_prefix() {
    let mut f = Fixture::new();
    let a = peer(&f, 10, None);
    let b = peer(&f, 20, Some(&a));
    let c = peer(&f, 30, Some(&b));
    f.remove_peer(2, &b.hash());
    let db = store(&f);
    let p = db
        .receive_sealed(&f.reader(), &[(1, a.clone())], 100, 100)
        .unwrap();
    assert_eq!(p.waiting_for_freeze, 1);
    assert!(db.sealed_winner(&f.reader(), &a.field).unwrap().is_none());
    let p = db
        .receive_sealed(&f.reader(), &[(2, b.clone()), (3, c)], 100, 100)
        .unwrap();
    assert_eq!((p.waiting_for_freeze, p.excluded, p.cursor), (0, 1, 3));
    assert_eq!(db.sealed_winner(&f.reader(), &a.field).unwrap(), Some(b));
}

#[test]
fn a_fork_below_a_removal_is_reported_and_cannot_win() {
    let mut f = Fixture::new();
    let db = store(&f);
    let a = peer(&f, 10, None);
    let b = peer(&f, 11, None);
    db.receive_sealed(&f.reader(), &[(1, a.clone())], 100, 100)
        .unwrap();
    let old = f.reader().head();
    f.remove_peer(1, &b.hash());
    db.pin_sealed_head(&f.reader(), Some(&old)).unwrap();
    let p = db.sealed_progress(&f.reader()).unwrap();
    assert_eq!(p.conflicting_freezes, 1);
    assert!(db.sealed_winner(&f.reader(), &a.field).unwrap().is_none());
    let fresh = store(&f);
    assert!(
        fresh
            .receive_sealed(&f.reader(), &[(1, a)], 100, 100)
            .is_err()
    );
    assert_eq!(fresh.sealed_progress(&f.reader()).unwrap().cursor, 0);
}

#[test]
fn rotation_preserves_an_uncertain_suffix_until_a_verified_echo_arrives() {
    let mut f = Fixture::new();
    let db = store(&f);
    let prior = f.reader().head();
    let a = db
        .queue_sealed_field(&f.writer(), f.field(10), b"uncertain")
        .unwrap();
    let peer = peer(&f, 20, None);
    f.remove_peer(1, &peer.hash());
    db.pin_sealed_head(&f.reader(), Some(&prior)).unwrap();
    assert!(db.pending_sealed(&f.writer(), 40).is_err());
    assert!(
        db.queue_sealed_field(&f.writer(), f.field(30), b"new epoch")
            .is_err()
    );
    assert_eq!(
        db.sealed_recovery(&f.reader(), &a.author, 0, 1).unwrap(),
        std::slice::from_ref(&a)
    );
    db.receive_sealed(&f.reader(), &[(1, a.clone())], 100, 100)
        .unwrap();
    assert!(
        db.sealed_recovery(&f.reader(), &a.author, 0, 1)
            .unwrap()
            .is_empty()
    );
    let b = db
        .queue_sealed_field(&f.writer(), f.field(30), b"new epoch")
        .unwrap();
    assert_eq!(b.prev, a.hash());
    assert_eq!(db.pending_sealed(&f.writer(), 40).unwrap(), [b]);
}

#[test]
fn row_and_byte_limits_never_skip_an_unstored_future_item() {
    let f = Fixture::new();
    let db = store(&f);
    let a = peer(&f, 1_000_000, None);
    let b = peer(&f, 1_000_001, Some(&a));
    let limits = HoldLimits {
        rows: 1,
        bytes: serde_json::to_vec(&a).unwrap().len() as u64,
        set_aside: 0,
    };
    let first = [(1, a)];
    let second = [(2, b)];
    let r = f.reader();
    assert!(
        db.receive_sealed_bounded(
            &r,
            &first,
            1,
            1,
            HoldLimits {
                bytes: limits.bytes - 1,
                ..limits
            }
        )
        .is_err()
    );
    assert_eq!(db.sealed_progress(&r).unwrap().cursor, 0);
    let p = db.receive_sealed_bounded(&r, &first, 1, 1, limits).unwrap();
    assert_eq!((p.cursor, p.held), (1, 1));
    assert!(
        db.receive_sealed_bounded(
            &r,
            &second,
            1,
            1,
            HoldLimits {
                bytes: u64::MAX,
                ..limits
            }
        )
        .is_err()
    );
    assert_eq!(db.sealed_progress(&r).unwrap(), p);
    let p = db
        .receive_sealed_bounded(&r, &second, 1_000_002, 1, limits)
        .unwrap();
    assert_eq!((p.cursor, p.held), (2, 0));
}

#[test]
fn a_duplicate_stamp_cannot_substitute_a_blob_or_the_ciphertext() {
    let f = Fixture::new();
    let db = store(&f);
    let mut field = f.field(5);
    field.col_name = "attachment".into();
    field.blob_refs = vec!["a".repeat(64)];
    let first = db
        .queue_sealed_field(&f.writer(), field.clone(), b"attachment")
        .unwrap();
    field.blob_refs = vec!["b".repeat(64)];
    assert!(
        db.queue_sealed_field(&f.writer(), field, b"attachment")
            .is_err()
    );
    let reused = f
        .writer()
        .seal(first.field.clone(), b"other", 2, &first.hash())
        .unwrap();
    assert!(
        db.receive_sealed(&f.reader(), &[(1, first.clone()), (2, reused)], 100, 100)
            .is_err()
    );
    assert_eq!(db.pending_sealed(&f.writer(), 1).unwrap(), [first]);
    assert_eq!(db.sealed_progress(&f.reader()).unwrap().cursor, 0);
}

// spec[verify crypto.sync.opaque-keys-and-blobs]
#[test]
fn a_bad_local_edit_cannot_enter_either_sync_queue() {
    let f = Fixture::new();
    let db = store(&f);
    let mut field = f.field(1);
    field.pk = "/synthetic/project".into();
    assert!(
        db.queue_sealed_edit(&f.writer(), field, b"secret", |_| panic!("invalid edit"))
            .is_err()
    );
    assert_eq!(
        db.sealed_progress(&f.reader()).unwrap(),
        SealedProgress::default()
    );
    assert_eq!(db.outbox_len().unwrap(), 0);
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn protected_edits_cannot_feed_or_change_the_plaintext_queue() {
    let f = Fixture::new();
    let db = store(&f);
    let insert = |conn: &SqliteConn, id: &str| -> Result<(), String> {
        conn.execute(
            "INSERT INTO plugin_forum__posts(id,thread_id,project,author,body,hlc,envelope_json,created_at_secs)
             VALUES(?1,'thread','project','author','text',?2,'{\"body\":\"text\"}',5)",
            &[id.into(),f.field(5).col_hlc.into()],
        )?;
        Ok(())
    };
    insert(&db.inner.lock().unwrap().conn, "legacy").unwrap();
    let before = db.pending_outbox_ops(10).unwrap();
    assert_eq!(before.len(), 1);
    let attempted = db.queue_sealed_edit(&f.writer(), f.field(6), b"private", |conn| {
        insert(conn, "sealed")
    });
    assert!(
        attempted.is_err(),
        "The Forum trigger must roll back with its parent edit."
    );
    for sql in [
        "UPDATE _vapor_outbox SET envelope_json='{}'",
        "DELETE FROM _vapor_outbox",
    ] {
        assert!(
            db.queue_sealed_edit(&f.writer(), f.field(6), b"private", |conn| {
                conn.execute(sql, &[])?;
                Ok(())
            })
            .is_err()
        );
    }
    assert_eq!(db.pending_outbox_ops(10).unwrap(), before);
    assert_eq!(
        db.sealed_progress(&f.reader()).unwrap(),
        SealedProgress::default()
    );
    db.queue_sealed_field(&f.writer(), f.field(6), b"private")
        .unwrap();
    // The connection must accept a subsequent ordinary v1 edit as usual.
    insert(&db.inner.lock().unwrap().conn, "sealed").unwrap();
    assert_eq!(db.outbox_len().unwrap(), 2);
}

#[test]
fn a_named_version_must_be_authenticated_and_valid_at_the_current_head() {
    let mut f = Fixture::new();
    let db = store(&f);
    let a = peer(&f, 1, None);
    let b = peer(&f, 2, Some(&a));
    let c = peer(&f, 500_000, Some(&b));
    db.receive_sealed(
        &f.reader(),
        &[(1, a.clone()), (2, b.clone()), (3, c.clone())],
        100,
        100,
    )
    .unwrap();
    assert_eq!(
        db.sealed_version(&f.reader(), &a.hash()).unwrap(),
        Some(a.clone())
    );
    assert!(db.sealed_version(&f.reader(), &c.hash()).unwrap().is_none());
    let head = f.reader().head();
    f.remove_peer(1, &a.hash());
    assert!(db.sealed_version(&f.reader(), &a.hash()).is_err());
    db.pin_sealed_head(&f.reader(), Some(&head)).unwrap();
    assert!(db.sealed_version(&f.reader(), &b.hash()).unwrap().is_none());
    assert_eq!(
        db.sealed_version(&f.reader(), &a.hash()).unwrap(),
        Some(a.clone())
    );
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE _vapor_sealed_item SET payload='{}' WHERE digest=?1",
            &[a.hash().into()],
        )
        .unwrap();
    assert!(db.sealed_version(&f.reader(), &a.hash()).is_err());
}

#[test]
fn an_empty_outbox_lookup_does_not_walk_acknowledged_writer_history() {
    let db = store(&Fixture::new());
    let rows = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            &format!("EXPLAIN QUERY PLAN {PENDING_SQL}"),
            &["writer".into(), 0_i64.into(), 40_i64.into()],
        )
        .unwrap();
    let plan = rows.iter().map(|row| row.get_string(3)).collect::<Vec<_>>();
    assert!(
        plan.iter().any(|line| line.contains("idx_sealed_pending")),
        "{plan:?}"
    );
}

#[test]
fn a_tombstone_must_reference_the_immediately_preceding_visible_field() {
    let mut f = Fixture::new();
    let db = store(&f);
    let original = db
        .queue_sealed_field(&f.writer(), f.field(1), b"original")
        .unwrap();
    let tombstone = db
        .queue_sealed_field(&f.writer(), f.field(3), b"retired")
        .unwrap();
    let late = peer(&f, 2, None);
    db.receive_sealed(&f.reader(), &[(1, late.clone())], 10, 10)
        .unwrap();
    let previous = db.sealed_predecessor(&f.reader(), &tombstone).unwrap();
    assert!(
        previous.as_ref() == Some(&late),
        "a later replacement displaced the named version"
    );
    assert_eq!(
        db.sealed_winner(&f.reader(), &original.field).unwrap(),
        Some(tombstone.clone())
    );
    assert!(db.sealed_predecessor(&f.reader(), &late).unwrap().is_none());
    let mut changed = tombstone.clone();
    changed.ciphertext.push('x');
    assert!(
        db.sealed_predecessor(&f.reader(), &changed)
            .unwrap()
            .is_none()
    );

    let old = f.reader().head();
    f.remove_peer(0, &"0".repeat(64));
    db.pin_sealed_head(&f.reader(), Some(&old)).unwrap();
    assert_eq!(
        db.sealed_predecessor(&f.reader(), &tombstone).unwrap(),
        Some(original.clone())
    );
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE _vapor_sealed_item SET payload='{}' WHERE digest=?1",
            &[original.hash().into()],
        )
        .unwrap();
    assert!(db.sealed_predecessor(&f.reader(), &tombstone).is_err());
}

#[test]
fn protected_requests_must_match_the_exact_bound_origin_account_and_group() {
    let mut f = Fixture::new();
    let db = VaporStore::open_in_memory("journal").unwrap();
    let origin = "https://relay.invalid/";
    assert!(!db.sealed_origin_matches(&f.reader(), origin, "test"));
    bind(&db, &f);
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("PRAGMA query_only=ON;")
        .unwrap();
    let matches = |url: &str, account: &str| db.sealed_origin_matches(&f.reader(), url, account);
    assert!(matches(origin, "test"));
    assert!(!matches("https://other.invalid/", "test"));
    assert!(!matches("https://relay.invalid", "test"));
    assert!(!matches(origin, "different"));
    assert!(db.sealed_head_matches(&f.reader()));
    f.remove_peer(0, &"0".repeat(64));
    assert!(!db.sealed_origin_matches(&f.reader(), origin, "test"));
}

// spec[verify crypto.sync.column-sealed]
#[test]
fn a_reviewed_local_edit_can_survive_rotation_without_forking_the_writer() {
    use crate::sealed::fixture::{clock, cutover_pair};
    use vapor_device::ServedAt;
    let (chain, a, b) = cutover_pair();
    let old = Writer::new(&chain, &a).unwrap();
    let db = VaporStore::open_in_memory("handoff").unwrap();
    db.bind_sync_account("https://relay.invalid/", "test")
        .unwrap();
    db.pin_sealed_head(old.reader(), None).unwrap();
    let f = Fixture::new();
    let covered = db.queue_sealed_field(&old, f.field(8), b"earlier").unwrap();
    let original = db
        .queue_sealed_field(&old, f.field(9), b"reviewed")
        .unwrap();
    let file = db
        .queue_sealed_field(
            &old,
            Field {
                col_name: "attachment".into(),
                blob_refs: vec!["a".repeat(64)],
                ..f.field(10)
            },
            b"historical file",
        )
        .unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    assert!(db.reissue_sealed_field(&peer, &original, 11).is_err());

    let next = old.rotate(clock(4), ServedAt(4)).unwrap();
    let stalled = Writer::new(&next, &a).unwrap();
    let fresh = Writer::new(&next, &b).unwrap();
    db.pin_sealed_head(fresh.reader(), Some(&old.head()))
        .unwrap();
    assert!(db.pending_sealed(&stalled, 40).is_err());
    for ineligible in [&covered, &file] {
        assert!(db.reissue_sealed_field(&fresh, ineligible, 11).is_err());
    }
    assert!(db.reissue_sealed_field(&stalled, &original, 11).is_err());
    assert!(db.reissue_sealed_field(&peer, &original, 11).is_err());
    let mut altered = original.clone();
    altered.prev = "1".repeat(64);
    assert!(db.reissue_sealed_field(&fresh, &altered, 11).is_err());
    assert!(db.pending_sealed(&fresh, 1).unwrap().is_empty());

    // Failure after reserving the stamp and sealing must roll back both.
    let sql = |statement: &str| db.inner.lock().unwrap().conn.exec_batch(statement).unwrap();
    sql(
        "CREATE TRIGGER fail_reissue BEFORE INSERT ON _vapor_sealed_reissue
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    );
    assert!(db.reissue_sealed_field(&fresh, &original, 11).is_err());
    assert!(db.pending_sealed(&fresh, 1).unwrap().is_empty());
    sql("DROP TRIGGER fail_reissue;");
    let replacement = db.reissue_sealed_field(&fresh, &original, 11).unwrap();
    let replay = db.reissue_sealed_field(&fresh, &original, 12).unwrap();
    assert_eq!(replay, replacement);
    assert_eq!(replacement.ictr, 1);
    assert_eq!(replacement.field, f.peer_field(11));
    assert_ne!(replacement.key_epoch, original.key_epoch);
    assert_eq!(&*fresh.reader().open(&replacement).unwrap(), b"reviewed");
    assert!(old.reader().open(&replacement).is_err());
    assert_eq!(db.sealed_progress(fresh.reader()).unwrap().reissued, 1);
    assert_eq!(
        db.pending_sealed(&fresh, 40).unwrap(),
        std::slice::from_ref(&replacement)
    );
    assert_eq!(
        db.sealed_recovery(fresh.reader(), &old.author(), 0, 40)
            .unwrap(),
        [covered.clone(), original.clone(), file.clone()]
    );
    // A late echo does not overwrite the new winner or split its chain.
    let page = [
        (1, replacement.clone()),
        (2, covered),
        (3, original.clone()),
        (4, file),
    ];
    let p = db.receive_sealed(fresh.reader(), &page, 12, 12).unwrap();
    assert_eq!((p.cursor, p.pending, p.reissued), (4, 0, 0));
    assert_eq!(
        db.sealed_winner(fresh.reader(), &original.field).unwrap(),
        Some(replacement.clone())
    );
    let later = db
        .queue_sealed_field(&fresh, f.peer_field(13), b"new edit")
        .unwrap();
    assert_eq!(later.prev, replacement.hash());
    assert_eq!(
        db.reissue_sealed_field(&fresh, &original, 14).unwrap(),
        replacement
    );
    assert_eq!(db.pending_sealed(&fresh, 40).unwrap(), [later]);
    assert_eq!(db.outbox_len().unwrap(), 0);
}

// spec[verify crypto.sync.opaque-keys-and-blobs]
#[test]
fn copying_a_reviewed_attachment_requires_a_new_graph_and_a_current_approval() {
    use crate::sealed::fixture::{clock, cutover_pair};
    use vapor_device::ServedAt;
    let (chain, a, b) = cutover_pair();
    let old = Writer::new(&chain, &a).unwrap();
    let db = VaporStore::open_in_memory("review").unwrap();
    db.bind_sync_account("https://relay.invalid/", "test")
        .unwrap();
    db.pin_sealed_head(old.reader(), None).unwrap();
    let f = Fixture::new();
    let source = Field {
        col_name: "attachment".into(),
        blob_refs: vec!["a".repeat(64)],
        ..f.field(1)
    };
    let first = db.queue_sealed_field(&old, source, b"old").unwrap();
    let other = db
        .queue_sealed_field(
            &old,
            Field {
                pk: "5".repeat(64),
                ..f.field(2)
            },
            b"other",
        )
        .unwrap();
    let digest = first.hash();
    let next = old.rotate(clock(4), ServedAt(4)).unwrap();
    let fresh = Writer::new(&next, &b).unwrap();
    db.pin_sealed_head(fresh.reader(), Some(&old.head()))
        .unwrap();
    assert_eq!(db.sealed_reissue_source(&fresh, &digest).unwrap(), first);
    let field = Field {
        col_name: "attachment".into(),
        blob_refs: vec!["b".repeat(64)],
        ..f.peer_field(3)
    };
    for invalid in [
        Field {
            pk: "3".repeat(64),
            ..field.clone()
        },
        Field {
            blob_refs: first.field.blob_refs.clone(),
            ..field.clone()
        },
        Field {
            col_hlc: f.peer_field(0).col_hlc,
            ..field.clone()
        },
        Field {
            blob_refs: vec![],
            ..field.clone()
        },
    ] {
        assert!(
            db.reissue_sealed_attachment(&fresh, &digest, invalid, b"new", |_| panic!())
                .is_err()
        );
    }
    assert!(
        db.reissue_sealed_attachment(&fresh, &digest, field.clone(), b"new", |_| Err(
            "placement".into()
        ))
        .is_err()
    );
    assert_eq!(db.sealed_progress(fresh.reader()).unwrap().reissued, 0);
    assert_eq!(
        db.sealed_attachment_receipt(fresh.reader(), &field, Some(&digest), b"new")
            .unwrap(),
        None
    );
    let copy = db
        .reissue_sealed_attachment(&fresh, &digest, field.clone(), b"new", |_| Ok(()))
        .unwrap();
    assert_eq!(copy.ictr, 1);
    let other_digest = other.hash();
    let wrong_graph = Field {
        blob_refs: first.field.blob_refs.clone(),
        ..field.clone()
    };
    for (target, review, clear) in [
        (&field, None, b"new".as_slice()),
        (&field, Some(other_digest.as_str()), b"new"),
        (&wrong_graph, Some(digest.as_str()), b"new"),
        (&field, Some(digest.as_str()), b"old"),
    ] {
        assert!(
            db.sealed_attachment_receipt(fresh.reader(), target, review, clear)
                .is_err()
        );
    }
    assert_eq!(
        db.sealed_attachment_receipt(fresh.reader(), &field, Some(&digest), b"new")
            .unwrap(),
        Some(copy.clone())
    );
    assert!(db.sealed_reissue_source(&fresh, &digest).is_err());
    assert!(
        db.reissue_sealed_attachment(&fresh, &digest, field.clone(), b"different", |_| panic!())
            .is_err()
    );
    assert_eq!(
        db.reissue_sealed_attachment(&fresh, &digest, field, b"new", |_| panic!())
            .unwrap(),
        copy
    );
    assert!(db.sealed_reissue_source(&fresh, &other.hash()).is_ok());
    db.receive_sealed(fresh.reader(), &[(1, first), (2, other.clone())], 4, 4)
        .unwrap();
    assert!(db.reissue_sealed_field(&fresh, &other, 5).is_err());
    assert_eq!(db.pending_sealed(&fresh, 40).unwrap(), [copy]);
}
