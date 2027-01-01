// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project]

use super::*;
use crate::field::{Author, reservations};
use crate::sqlite_ffi::QUERY_STEPS;
use proptest::prelude::*;
use std::collections::BTreeMap;
use vapor_proto::field::{Change, Draft, Entry, Kind::*, Reservation};

fn put(db: &VaporStore, kind: Kind, file: &str, text: &str, replaces: Option<u64>, at: u64) -> u64 {
    let draft = Draft {
        kind,
        topic: "build".into(),
        text: text.into(),
        file: Some(file.into()),
        replaces,
        source: None,
    };
    db.field_write("app", Author::Person, &draft, || at)
        .unwrap()
        .id
}

fn renew(db: &VaporStore, id: u64, at: u64) {
    let change = Change {
        targets: vec![Reservation { id, revision: 1 }],
        key: None,
    };
    let result = reservations::change(db, "app", Author::Person, &change, true, || at).unwrap();
    assert!(result.conflicts.is_empty());
}

fn read(db: &VaporStore, request: &Status, at: u64) -> Board {
    status(db, "app", request, at).unwrap()
}

fn ids(board: &Board) -> Vec<u64> {
    board.entries.iter().map(|e| e.id).collect()
}

fn follow(request: &Status, board: &Board) -> Status {
    let page = board.status.as_ref().unwrap();
    assert_eq!(board.more, page.next.is_some());
    assert_ne!(board.more, page.cursor.is_some());
    assert!(board.entries.len() + page.removed.len() <= PAGE);
    Status {
        after: page.cursor.clone(),
        next: page.next.clone(),
        ..request.clone()
    }
}

#[test]
fn changes_at_one_second_move_a_decision_release_and_renew_across_files() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status {
        files: vec!["a".into(), "b".into()],
        ..Status::default()
    };
    let start = follow(&scope, &read(&db, &scope, 10));
    let first = put(&db, Decision, "a", "Pin.", None, 10);
    let released = put(&db, Work, "a", "Build.", None, 10);
    let renewed = put(&db, Work, "b", "Test.", None, 10);
    let initial = read(&db, &start, 10);
    assert_eq!(ids(&initial), [renewed, released, first]);

    let before = follow(&scope, &initial);
    let moved = put(&db, Decision, "c", "Move.", Some(first), 10);
    db.field_done("app", Author::Person, released, || 10)
        .unwrap();
    renew(&db, renewed, 10);
    let delta = read(&db, &before, 10);
    assert_eq!(ids(&delta), [renewed]);
    assert_eq!(delta.entries[0].revision, Some(2));
    let page = delta.status.as_ref().unwrap();
    assert_eq!(page.removed, [released, first]);
    assert_eq!(page.next_expiry, Some(3610));
    // A lost response can be retried with the last complete cursor.
    assert_eq!(
        serde_json::to_value(&delta).unwrap(),
        serde_json::to_value(read(&db, &before, 10)).unwrap()
    );
    let no_change = read(&db, &follow(&scope, &delta), 10);
    assert!(no_change.entries.is_empty());
    assert!(no_change.status.as_ref().unwrap().removed.is_empty());
    let back = put(&db, Decision, "b", "Return.", Some(moved), 10);
    let result = read(&db, &follow(&scope, &no_change), 10);
    assert_eq!(ids(&result), [back]);
    assert!(result.status.unwrap().removed.is_empty());
}

#[test]
fn expiry_fires_without_writes_and_a_renewal_moves_the_deadline() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status {
        files: vec!["a".into()],
        kind: Some(Work),
        ..Status::default()
    };
    put(&db, Work, "other", "Build.", None, 1);
    let job = put(&db, Work, "a", "Build.", None, 2);
    let initial = read(&db, &scope, 2);
    assert_eq!(initial.status.as_ref().unwrap().next_expiry, Some(3602));
    renew(&db, job, 20);
    let changed = read(&db, &follow(&scope, &initial), 3602);
    assert_eq!(ids(&changed), [job]);
    assert_eq!(changed.status.as_ref().unwrap().next_expiry, Some(3620));
    let expired = read(&db, &follow(&scope, &changed), 3620);
    assert!(expired.entries.is_empty());
    let page = expired.status.as_ref().unwrap();
    assert_eq!(page.removed, [job]);
    assert_eq!(page.next_expiry, None);
    let again = read(&db, &follow(&scope, &expired), 3621);
    assert!(again.status.unwrap().removed.is_empty());
}

#[test]
fn pages_detect_a_shift_even_if_the_first_page_only_lost_one_holder() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status::default();
    let cursor = follow(&scope, &read(&db, &scope, 10));
    for i in 0..=PAGE {
        put(&db, Work, &format!("src/{i}"), "Build.", None, 10);
    }
    for request in [&scope, &cursor] {
        let a = read(&db, request, 10);
        assert_eq!(a.entries.len(), PAGE);
        let next = follow(request, &a);
        let b = read(&db, &next, 11);
        assert_eq!(ids(&b), [1]);
        assert!(!b.more);
        assert!(status(&db, "app", &next, 3610).is_err());
    }
    let next = follow(&scope, &read(&db, &scope, 10));
    let delta_next = follow(&cursor, &read(&db, &cursor, 10));
    db.field_done("app", Author::Person, PAGE as u64 + 1, || 10)
        .unwrap();
    for request in [next, delta_next] {
        assert!(status(&db, "app", &request, 10).is_err());
    }
    let refreshed = read(&db, &scope, 10);
    assert_eq!(refreshed.entries.len(), PAGE);
    assert_eq!(refreshed.entries.last().unwrap().id, 1);
}

#[test]
fn appended_rows_wait_for_the_next_delta_while_unrelated_edits_do_not_interrupt_pages() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status {
        files: (0..=PAGE + 1).map(|n| format!("src/{n}")).collect(),
        notes: 1,
        ..Status::default()
    };
    let outside = put(&db, Work, "elsewhere", "Build.", None, 1);
    let old_note = put(&db, Note, "src/0", "Old.", None, 1);
    let before = follow(&scope, &read(&db, &scope, 1));
    for file in &scope.files[..=PAGE] {
        put(&db, Work, file, "Build.", None, 1);
    }
    let snapshot = read(&db, &scope, 1);
    let delta = read(&db, &before, 1);
    assert_eq!(ids(&snapshot), ids(&delta));
    let job = put(&db, Work, &scope.files[PAGE + 1], "Later.", None, 2);
    let new_note = put(&db, Note, "src/0", "New.", None, 2);
    renew(&db, job, 2);
    db.field_done("app", Author::Person, outside, || 2).unwrap();
    for (first, expected) in [
        (&snapshot, vec![old_note + 1, old_note]),
        (&delta, vec![old_note + 1]),
    ] {
        let last = read(&db, &follow(&scope, first), 2);
        assert_eq!(ids(&last), expected);
        let page = last.status.as_ref().unwrap();
        assert_eq!(page.at, 1);
        assert_eq!(page.next_expiry, Some(3601));
        assert!(!page.more_notes);
        let changes = read(&db, &follow(&scope, &last), 2);
        assert_eq!(ids(&changes), [job, new_note]);
        assert_eq!(changes.entries[0].revision, Some(2));
        assert_eq!(changes.status.unwrap().removed, [old_note]);
    }
}

#[test]
fn a_work_inventory_ignores_decision_edits_but_detects_a_same_second_renewal() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status {
        kind: Some(Work),
        ..Status::default()
    };
    let old = put(&db, Decision, "src/0", "Rule.", None, 1);
    for n in 0..=PAGE {
        put(&db, Work, &format!("src/{n}"), "Build.", None, 1);
    }
    let first = read(&db, &scope, 1);
    let next = follow(&scope, &first);
    put(&db, Decision, "src/0", "Change.", Some(old), 1);
    let second = read(&db, &next, 1);
    assert_eq!(ids(&second), [old + 1]);
    renew(&db, old + 1, 1);
    assert!(status(&db, "app", &next, 1).is_err());
    let catch_up = read(&db, &follow(&scope, &second), 1);
    assert_eq!(ids(&catch_up), [old + 1]);
    assert_eq!(catch_up.entries[0].revision, Some(2));
}

#[test]
fn preview_is_per_path_and_evicts_only_notes_previously_returned() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status {
        files: vec!["b".into(), "a".into()],
        notes: 1,
        ..Status::default()
    };
    put(&db, Note, "a", "Old.", None, 1);
    let a = put(&db, Note, "a", "A.", None, 1);
    let b = put(&db, Note, "b", "B.", None, 1);
    let c = put(&db, Note, "c", "C.", None, 1);
    let decision = put(&db, Decision, "a", "Ship.", None, 1);
    let work = put(&db, Work, "b", "Review.", None, 1);
    let first = read(&db, &scope, 1);
    assert_eq!(ids(&first), [work, decision, b, a]);
    assert!(first.status.as_ref().unwrap().more_notes);
    let global = Status {
        files: vec![],
        ..scope.clone()
    };
    assert_eq!(ids(&read(&db, &global, 1)), [work, decision, c]);
    let hidden = read(
        &db,
        &Status {
            notes: 0,
            ..scope.clone()
        },
        1,
    );
    assert_eq!(ids(&hidden), [work, decision]);
    assert!(hidden.status.unwrap().more_notes);
    let work_only = read(
        &db,
        &Status {
            kind: Some(Work),
            ..scope.clone()
        },
        1,
    );
    assert_eq!(ids(&work_only), [work]);
    assert!(!work_only.status.unwrap().more_notes);
    let mut after = follow(&scope, &first);
    after.files.reverse();
    put(&db, Note, "b", "Hidden.", None, 1);
    let newest = put(&db, Note, "b", "Visible.", None, 1);
    let delta = read(&db, &after, 1);
    assert_eq!(ids(&delta), [newest]);
    let page = delta.status.unwrap();
    assert_eq!(page.removed, [b]);
    assert!(page.more_notes);
}

#[test]
fn scope_and_store_identity_are_bound_to_the_cursor_and_bad_input_fails_closed() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let clone = VaporStore::open_in_memory("host").unwrap();
    for store in [&db, &clone] {
        put(store, Work, "a", "Build.", None, 1);
    }
    let scope = Status::default();
    let after = follow(&scope, &read(&db, &scope, 4));
    assert!(status(&db, "other", &after, 4).is_err());
    assert!(status(&clone, "app", &after, 4).is_err());
    assert!(status(&db, "app", &after, 3).is_err());
    for request in [
        Status {
            files: vec!["a".into()],
            ..after.clone()
        },
        Status {
            kind: Some(Work),
            ..after.clone()
        },
        Status {
            notes: 1,
            ..after.clone()
        },
        Status {
            next: after.after.clone(),
            ..scope.clone()
        },
        Status {
            next: after.after.clone(),
            ..after.clone()
        },
        Status {
            files: vec!["a".into(), "a".into()],
            ..scope.clone()
        },
        Status {
            after: Some(format!("{}0", after.after.unwrap())),
            ..scope.clone()
        },
    ] {
        assert!(status(&db, "app", &request, 4).is_err());
    }
}

#[test]
fn standalone_installs_a_missing_history_identity_once() {
    let dir = crate::TestDir::new("field-origin");
    let path = dir.join("board.db");
    let open = || VaporStore::field_open(&path).unwrap();
    let scope = Status::default();
    let db = open();
    put(&db, Work, "a", "Build.", None, 1);
    let before = follow(&scope, &read(&db, &scope, 1));
    // Simulate the development schema with edit tracking but no origin.
    db.lock()
        .conn
        .exec_batch("DELETE FROM field_edit_ids WHERE seq=0")
        .unwrap();
    drop(db);
    let db = open();
    assert!(status(&db, "app", &before, 1).is_err());
    let fresh = follow(&scope, &read(&db, &scope, 1));
    drop(db);
    let db = open();
    assert!(read(&db, &fresh, 1).entries.is_empty());
    assert_eq!(ids(&read(&db, &scope, 1)), [1]);
}

#[test]
fn independently_upgraded_backups_cannot_share_pages_or_deltas() {
    // [field.project] Before edit tracking, a release changed the board
    // without changing the last write. The earlier copy lacks that release.
    let upgrade = |released: bool| {
        let conn = SqliteConn::open_in_memory().unwrap();
        conn.exec_batch(include_str!("../../field.sql")).unwrap();
        conn.exec_batch(
            "INSERT INTO field_entries(project,kind,topic,file,body,at,expires)
             VALUES ('app','work','build','a','Build.',1,3601);
             UPDATE field_changes SET event='shared-write';",
        )
        .unwrap();
        if released {
            conn.exec_batch(
                "UPDATE field_entries SET ended=2 WHERE id=1;
                 INSERT INTO field_changes(entry,op,at) VALUES(1,'done',2);",
            )
            .unwrap();
        }
        conn.exec_batch(include!("../schema.rs")).unwrap();
        VaporStore::with_conn(conn, "host")
    };
    let open = upgrade(false);
    let closed = upgrade(true);
    let scope = Status::default();
    assert_eq!(ids(&read(&open, &scope, 3)), [1]);
    assert!(read(&closed, &scope, 3).entries.is_empty());
    for (a, b) in [(&open, &closed), (&closed, &open)] {
        let after = follow(&scope, &read(a, &scope, 3));
        a.lock()
            .conn
            .exec_batch(include_str!("../status.sql"))
            .unwrap();
        assert!(read(a, &after, 3).entries.is_empty());
        assert!(status(b, "app", &after, 3).is_err());
    }
    for db in [&open, &closed] {
        for i in 0..=PAGE {
            put(db, Work, &format!("p{i}"), "Pair.", None, 3);
        }
        db.lock()
            .conn
            .exec_batch("UPDATE field_changes SET event=printf('%032x',entry) WHERE op='write'")
            .unwrap();
    }
    for (a, b) in [(&open, &closed), (&closed, &open)] {
        let next = follow(&scope, &read(a, &scope, 3));
        assert!(next.next.is_some());
        assert!(status(b, "app", &next, 3).is_err());
    }
}

#[test]
fn divergent_releases_or_renewals_after_a_restore_cannot_reuse_a_cursor() {
    for release in [true, false] {
        let a = VaporStore::open_in_memory("host").unwrap();
        let b = VaporStore::open_in_memory("host").unwrap();
        for db in [&a, &b] {
            put(db, Work, "a", "One.", None, 10);
            put(db, Work, "b", "Two.", None, 10);
            // Model two copies of a backup taken after the upgrade.
            db.lock()
                .conn
                .exec_batch(
                    "UPDATE field_edit_ids SET event=zeroblob(16) WHERE seq=0;
                     UPDATE field_changes SET event=printf('%032x', entry) WHERE op='write'",
                )
                .unwrap();
        }
        let scope = Status::default();
        let before = follow(&scope, &read(&a, &scope, 10));
        assert!(read(&b, &before, 10).entries.is_empty());
        for (db, id) in [(&a, 1), (&b, 2)] {
            if release {
                db.field_done("app", Author::Person, id, || 11).unwrap();
            } else {
                renew(db, id, 11);
            }
        }
        let after = follow(&scope, &read(&a, &scope, 11));
        assert!(status(&b, "app", &after, 11).is_err());
        // Moving past the conflicting edit in B cannot make the cursor valid.
        put(&b, Note, "a", "Three.", None, 12);
        assert!(status(&b, "app", &after, 12).is_err());
        assert!(read(&a, &after, 12).entries.is_empty());
    }
}

#[test]
fn installing_over_prior_records_tracks_repeat_edits_and_ignores_a_rollback() {
    let conn = SqliteConn::open_in_memory().unwrap();
    conn.exec_batch(include_str!("../../field.sql")).unwrap();
    conn.exec_batch(include_str!("../reservations.sql"))
        .unwrap();
    conn.exec_batch(
        "INSERT INTO field_entries(project,kind,topic,file,body,at,expires)
         VALUES ('app','work','build','a','Build.',1,3601),
                ('other','work','build','a','Build.',1,3601)",
    )
    .unwrap();
    conn.exec_batch(include_str!("../status.sql")).unwrap();
    let db = VaporStore::with_conn(conn, "host");
    let scope = Status::default();
    let first = read(&db, &scope, 1);
    let before = follow(&scope, &first);
    db.lock()
        .conn
        .exec_batch(
            "BEGIN;
         UPDATE field_entries SET ended=1 WHERE id=1;
         ROLLBACK;
         UPDATE field_entries SET ended=1 WHERE id=2;",
        )
        .unwrap();
    let unchanged = read(&db, &before, 1);
    assert!(unchanged.entries.is_empty());
    assert!(unchanged.status.as_ref().unwrap().removed.is_empty());
    assert_eq!(follow(&scope, &unchanged), before);
    renew(&db, 1, 1);
    let renewed = read(&db, &before, 1);
    assert_eq!(ids(&renewed), [1]);
    db.lock()
        .conn
        .exec_batch(include_str!("../status.sql"))
        .unwrap();
    let change = Change {
        targets: vec![Reservation { id: 1, revision: 2 }],
        key: None,
    };
    let done = reservations::change(&db, "app", Author::Person, &change, false, || 1).unwrap();
    assert!(done.conflicts.is_empty());
    let finished = read(&db, &follow(&scope, &renewed), 1);
    assert_eq!(finished.status.unwrap().removed, [1]);
    let edits = db
        .lock()
        .conn
        .query(
            "SELECT count(*),max(seq) FROM field_edits WHERE project='app'",
            &[],
        )
        .unwrap();
    // The rolled-back update consumed no sequence number. The other
    // project's edit took one, and our renewal and release took two.
    assert_eq!((edits[0].get_u64(0), edits[0].get_u64(1)), (1, 3));
}

#[test]
fn pages_of_removals_use_the_original_cursor_and_can_be_retried() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let scope = Status::default();
    for i in 0..(2 * PAGE + 1) {
        put(&db, Work, &format!("src/{i}"), "Build.", None, 1);
    }
    let mut state = BTreeMap::new();
    let before = accumulate(&db, scope, 1, &mut state);
    let first = read(&db, &before, 3601);
    assert!(first.entries.is_empty());
    assert!(first.more);
    assert_eq!(first.status.as_ref().unwrap().removed.len(), PAGE);
    let next = follow(&before, &first);
    let second = read(&db, &next, 3601);
    assert_eq!(
        second.status.as_ref().unwrap().removed,
        read(&db, &next, 3602).status.unwrap().removed
    );
    let after = accumulate(&db, before, 3601, &mut state);
    assert!(state.is_empty());
    assert!(read(&db, &after, 3602).status.unwrap().removed.is_empty());
}

#[test]
fn polling_with_long_history_reads_no_old_pages_and_never_needs_a_writer() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let paths = Status {
        files: vec!["a".into(), "b".into()],
        ..Status::default()
    };
    put(&db, Note, "elsewhere", "Ready.", None, 1);
    let before = follow(&paths, &read(&db, &paths, 5000));
    db.lock()
        .conn
        .exec_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000)
         INSERT INTO field_entries(project,kind,topic,file,body,at,expires)
         SELECT 'app','work','build','a','Build.',i,i+3600 FROM n;",
        )
        .unwrap();
    let scope = Status::default();
    let initial = read(&db, &scope, 5000);
    let after = follow(&scope, &initial);
    let work = put(&db, Work, "b", "Build.", None, 5000);
    db.lock().conn.exec_batch("PRAGMA query_only=ON").unwrap();
    QUERY_STEPS.set(0);
    let changed = read(&db, &after, 5000);
    assert_eq!(ids(&changed), [work]);
    let idle = read(&db, &follow(&scope, &changed), 5001);
    assert!(idle.entries.is_empty());
    let scoped = read(&db, &paths, 5001);
    assert_eq!(ids(&read(&db, &before, 5001)), [work]);
    assert_eq!(ids(&scoped), [work]);
    assert_eq!(scoped.status.unwrap().next_expiry, Some(8600));
    let steps = QUERY_STEPS.get();
    assert!(steps < 3000, "Polls used {steps} SQLite steps.");
}

fn accumulate(
    db: &VaporStore,
    mut request: Status,
    at: u64,
    state: &mut BTreeMap<u64, Entry>,
) -> Status {
    loop {
        let board = read(db, &request, at);
        request = follow(&request, &board);
        let page = board.status.unwrap();
        for id in page.removed {
            assert!(state.remove(&id).is_some());
        }
        for entry in board.entries {
            state.insert(entry.id, entry);
        }
        if !board.more {
            return request;
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn applying_deltas_yields_the_same_inventory_as_a_new_reader(
        changes in prop::collection::vec(0u8..7, 26..50),
        notes in 0..4u32,
        two_files in any::<bool>(),
        elapsed in 0..7200u64,
    ) {
        let db = VaporStore::open_in_memory("host").unwrap();
        let scope = Status {
            files: if two_files { vec!["a".into(), "b".into()] } else { vec![] },
            notes,
            ..Status::default()
        };
        let mut decisions = put(&db, Decision, "a", "Use.", None, 1);
        let mut holdings = vec![];
        for file in ["a", "b", "c"] {
            holdings.push(put(&db, Work, file, "Build.", None, 1));
            put(&db, Note, file, "Seen.", None, 1);
        }
        let mut state = BTreeMap::new();
        let before = accumulate(&db, scope.clone(), 1, &mut state);
        for (i, action) in changes.into_iter().enumerate() {
            let file = ["a", "b", "c"][i % 3];
            match action {
                0 => decisions = put(&db, Decision, file, "Change.", Some(decisions), 1),
                1 | 2 if !holdings.is_empty() => {
                    let id = holdings.pop().unwrap();
                    if action == 1 {
                        db.field_done("app", Author::Person, id, || 1).unwrap();
                    } else {
                        renew(&db, id, 1);
                    }
                }
                3 | 4 => { put(&db, Work, &format!("src/{i}"), "Check.", None, 1); }
                _ => { put(&db, Note, file, &format!("Step {i}"), None, 1); }
            }
        }
        accumulate(&db, before, elapsed + 1, &mut state);
        let mut fresh = BTreeMap::new();
        accumulate(&db, scope, elapsed + 1, &mut fresh);
        prop_assert_eq!(state, fresh);
    }

    #[test]
    fn malformed_tokens_cannot_request_a_partial_view(token in "[a-zA-Z0-9.:_-]{0,512}", next in any::<bool>()) {
        let db = VaporStore::open_in_memory("host").unwrap();
        let mut scope = Status::default();
        if next {scope.next = Some(token);} else {scope.after = Some(token);}
        prop_assert!(status(&db, "app", &scope, 10).is_err());
    }
}
