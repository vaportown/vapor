// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use std::sync::Barrier;
use vapor_proto::field::{Query, Reservation};

const WRITER: Author<'_> = Author::Session("one");
const PEER: Author<'_> = Author::Session("two");

fn work(files: &[&str]) -> Reserve {
    Reserve {
        files: files.iter().map(|s| (*s).into()).collect(),
        topic: "parse".into(),
        text: "Read the header.".into(),
        source: None,
        worker: Some("reader".into()),
        key: None,
    }
}

fn targets(entries: &[Entry]) -> Change {
    Change {
        targets: entries
            .iter()
            .map(|e| Reservation {
                id: e.id,
                revision: e.revision.unwrap(),
            })
            .collect(),
        key: None,
    }
}

fn history(db: &VaporStore, until: Option<u64>, now: u64) -> Vec<Entry> {
    db.field_read(
        "app",
        &Query {
            until,
            history: true,
            ..Query::default()
        },
        now,
    )
    .unwrap()
    .entries
}

// [field.project]
#[test]
fn conflicts_name_all_holders_without_taking_any_free_file() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let acquire =
        |author, files: &[&str]| reserve(&db, "app", author, &work(files), || 10).unwrap();
    let first = acquire(WRITER, &["src/a"]).entries;
    let second = acquire(PEER, &["src/b"]).entries;
    let answer = acquire(WRITER, &["src/b", "src/c", "src/a"]);
    assert!(answer.entries.is_empty());
    assert_eq!(answer.conflicts.len(), 2);
    for (c, (kind, e)) in answer.conflicts.iter().zip([
        (ConflictKind::Reserved, &second[0]),
        (ConflictKind::AlreadyYours, &first[0]),
    ]) {
        assert_eq!((c.kind, c.id, c.entry.as_ref()), (kind, e.id, Some(e)));
    }
    assert_eq!(history(&db, None, 10).len(), 2);
    assert_eq!(acquire(PEER, &["src/c"]).entries.len(), 1);
}

// [field.project]
#[test]
fn an_hour_from_each_renewal_even_when_the_clock_moves_back() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let first = reserve(&db, "app", WRITER, &work(&["a"]), || 10)
        .unwrap()
        .entries;
    assert_eq!(first[0].worker.as_deref(), Some("reader"));
    assert_eq!((first[0].revision, first[0].expires), (Some(1), Some(3610)));
    let renew = |entries, now| {
        change(&db, "app", WRITER, &targets(entries), true, || now)
            .unwrap()
            .entries
    };
    let second = renew(&first, 3609);
    assert_eq!(
        (second[0].revision, second[0].expires),
        (Some(2), Some(7209))
    );
    let third = renew(&second, 1);
    assert_eq!((third[0].revision, third[0].expires), (Some(3), Some(7209)));
    assert_eq!(third[0].id, first[0].id);
    assert_eq!(history(&db, None, 1), third);
    let fourth = renew(&third, 4000);
    assert_eq!(history(&db, Some(3609), 5000), first);
    assert_eq!(history(&db, Some(3610), 5000), third);
    assert_eq!(history(&db, Some(4000), 5000), third);
    assert_eq!(history(&db, Some(4001), 5000), fourth);
    assert_eq!(fourth[0].expires, Some(7600));
    for renew in [true, false] {
        let result = change(&db, "app", WRITER, &targets(&fourth), renew, || 7600).unwrap();
        assert_eq!(result.conflicts[0].kind, ConflictKind::Ended);
        assert_eq!(
            result.conflicts[0].entry.as_ref().unwrap().ended,
            Some(7600)
        );
    }
    assert_eq!(
        reserve(&db, "app", PEER, &work(&["a"]), || 7600)
            .unwrap()
            .entries
            .len(),
        1
    );
}

// [field.project]
#[test]
fn stale_or_unauthorized_targets_block_the_whole_change() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let own = reserve(&db, "app", WRITER, &work(&["a", "b"]), || 10)
        .unwrap()
        .entries;
    let peer = reserve(&db, "app", PEER, &work(&["c"]), || 10)
        .unwrap()
        .entries;
    let other = reserve(&db, "other", WRITER, &work(&["d"]), || 10)
        .unwrap()
        .entries;
    let apply = |author, request: &Change, renew| {
        change(&db, "app", author, request, renew, || 11).unwrap()
    };
    let next = apply(WRITER, &targets(&own[1..]), true).entries;
    let before = history(&db, None, 11);
    let mut request = targets(&own);
    request.targets.extend(targets(&peer).targets);
    request.targets.extend(targets(&other).targets);
    for renew in [true, false] {
        let reply = apply(WRITER, &request, renew);
        assert!(reply.entries.is_empty());
        assert_eq!(
            reply.conflicts.iter().map(|c| c.kind).collect::<Vec<_>>(),
            [
                ConflictKind::Stale,
                ConflictKind::WrongWriter,
                ConflictKind::Missing
            ]
        );
        assert_eq!(reply.conflicts[0].entry.as_ref(), Some(&next[0]));
        assert!(reply.conflicts[2].entry.is_none());
        assert_eq!(history(&db, None, 11), before);
        assert_eq!(
            apply(Author::local(Some("one")).unwrap(), &targets(&next), renew).conflicts[0].kind,
            ConflictKind::WrongWriter
        );
    }
    assert_eq!(
        apply(Author::Person, &targets(&next), true).conflicts[0].kind,
        ConflictKind::WrongWriter
    );
    assert_eq!(
        apply(Author::Person, &targets(&own), false).conflicts[0].kind,
        ConflictKind::Stale
    );
    let released = apply(Author::Person, &targets(&next), false).entries;
    assert_eq!(released[0].ended, Some(11));
    assert_eq!(released[0].session.as_deref(), Some("one"));
    let log = db
        .lock()
        .conn
        .query(
            "SELECT op,author FROM field_changes WHERE entry=?1 ORDER BY seq",
            &[next[0].id.into()],
        )
        .unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].text(0), "write");
    assert_eq!(log[1].text(0), "done");
    assert_eq!(log[1].get_opt_string(1), None);
}

// [field.project]
#[test]
fn lost_replies_recover_original_ids_in_their_current_state() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut start = work(&["a", "b"]);
    start.key = Some("begin".into());
    let begin = |at| reserve(&db, "app", WRITER, &start, || at).unwrap();
    let first = begin(10);
    assert!(!first.replayed);
    let peer = |at| reserve(&db, "app", PEER, &start, || at).unwrap();
    assert_eq!(peer(11).conflicts.len(), 2);
    let again = begin(11);
    assert!(again.replayed);
    assert_eq!(again.entries, first.entries);
    assert!(again.conflicts.is_empty());
    let mut different = start.clone();
    different.worker = None;
    assert!(reserve(&db, "app", WRITER, &different, || 11).is_err());
    assert_eq!(
        reserve(&db, "other", WRITER, &start, || 11)
            .unwrap()
            .entries
            .len(),
        2
    );
    let mut extend = targets(&first.entries);
    extend.key = Some("extend".into());
    let renew = |at| change(&db, "app", WRITER, &extend, true, || at).unwrap();
    let renewed = renew(20);
    assert_eq!(renew(30).entries, renewed.entries);
    assert_eq!(begin(30).entries, renewed.entries);
    assert!(change(&db, "app", WRITER, &extend, false, || 31).is_err());
    let mut finish = targets(&renewed.entries);
    finish.key = Some("end".into());
    let done = |at| change(&db, "app", WRITER, &finish, false, || at).unwrap();
    let ended = done(40);
    let claimed = peer(41);
    assert!(!claimed.replayed);
    assert_eq!(claimed.entries.len(), 2);
    for retry in [begin(42), renew(42), done(42)] {
        assert!(retry.replayed);
        assert_eq!(retry.entries, ended.entries);
        assert!(retry.entries.iter().all(|e| e.ended == Some(40)));
    }
    for receipt in [begin(42), renew(42)] {
        assert_eq!(receipt.conflicts.len(), 2);
        assert!(
            receipt
                .conflicts
                .iter()
                .all(|c| c.kind == ConflictKind::Ended)
        );
    }
    assert!(done(42).conflicts.is_empty());
    let expired = peer(3641);
    assert!(expired.replayed);
    assert_eq!(expired.conflicts.len(), 2);
    assert_eq!(targets(&expired.entries), targets(&claimed.entries));
    assert!(expired.entries.iter().all(|e| e.ended == Some(3641)));
    assert_eq!(history(&db, None, 3641).len(), 4);
}

// [field.project]
#[test]
fn a_receipt_lookup_cannot_grant_work_when_a_chapter_is_unavailable() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut request = work(&["a", "b"]);
    request.source = Some(format!("ch-{}", "1".repeat(32)));
    request.key = Some("begin".into());
    let first = reserve(&db, "app", WRITER, &request, || 10).unwrap();
    let done = targets(&first.entries[..1]);
    change(&db, "app", WRITER, &done, false, || 11).unwrap();
    db.lock().conn.exec_batch("PRAGMA query_only=ON").unwrap();
    let recover = |project: &str, actor, request: &Reserve| {
        db.field_reservation_receipt(project, actor, request, || 12)
    };
    let receipt = recover("app", WRITER, &request).unwrap().unwrap();
    assert!(receipt.replayed);
    assert_eq!(receipt.conflicts.len(), 1);
    assert_eq!(receipt.conflicts[0].kind, ConflictKind::Ended);
    assert_eq!(receipt.entries[0].ended, Some(11));
    assert_eq!(receipt.entries[1], first.entries[1]);
    assert!(recover("other", WRITER, &request).unwrap().is_none());
    assert!(recover("app", PEER, &request).unwrap().is_none());
    request.files = vec!["free".into()];
    assert!(recover("app", WRITER, &request).is_err());
    request.key = Some("unused".into());
    assert!(recover("app", WRITER, &request).unwrap().is_none());
    request.key = None;
    assert!(recover("app", WRITER, &request).unwrap().is_none());
}

// [field.project]
#[test]
fn an_interruption_rolls_back_the_reservations_their_events_and_retry_key() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let sql = |s: &str| db.lock().conn.exec_batch(s).unwrap();
    let mut request = work(&["a", "b"]);
    request.key = Some("begin".into());
    let start = || reserve(&db, "app", WRITER, &request, || 10);
    sql(
        "CREATE TRIGGER fail BEFORE INSERT ON field_retries BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    );
    assert!(start().is_err());
    assert!(history(&db, None, 10).is_empty());
    sql("DROP TRIGGER fail");
    let first = start().unwrap().entries;
    let mut batch = targets(&first);
    batch.key = Some("change".into());
    for (renew, table) in [(true, "field_renewals"), (false, "field_changes")] {
        sql(&format!(
            "CREATE TRIGGER fail BEFORE INSERT ON {table} WHEN NEW.entry={} BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
            first[1].id
        ));
        assert!(change(&db, "app", WRITER, &batch, renew, || 11).is_err());
        sql("DROP TRIGGER fail");
        assert_eq!(start().unwrap().entries, first);
    }
    assert_eq!(
        change(&db, "app", WRITER, &batch, true, || 12)
            .unwrap()
            .entries
            .len(),
        2
    );
}

// [field.project]
#[test]
fn invalid_batches_fail_before_the_transaction() {
    let db = VaporStore::open_in_memory("host").unwrap();
    for mut request in [
        work(&[]),
        work(&["a", "a"]),
        work(&["a", "../other"]),
        work(&["a"]),
    ] {
        if request.files.len() == 1 {
            request.key = Some("invalid key".into());
        }
        assert!(reserve(&db, "app", WRITER, &request, || panic!()).is_err());
    }
    let mut request = Change {
        targets: vec![Reservation { id: 1, revision: 0 }],
        key: None,
    };
    assert!(change(&db, "app", WRITER, &request, true, || panic!()).is_err());
    request.targets[0].revision = 1;
    request.targets.push(request.targets[0]);
    assert!(change(&db, "app", WRITER, &request, false, || panic!()).is_err());
    assert!(
        reserve(
            &db,
            "app",
            Author::Session("local:one"),
            &work(&["a"]),
            || panic!()
        )
        .is_err()
    );
    assert!(reserve(&db, "app", WRITER, &work(&["a"]), || u64::MAX).is_err());
    assert!(history(&db, None, 10).is_empty());
}

// [field.project]
#[test]
fn concurrent_overlap_and_renewal_against_release_each_have_one_winner() {
    let dir = crate::TestDir::new("vapor-field-reservations");
    let path = dir.join("board.db");
    let db = VaporStore::field_open(&path).unwrap();
    let other = VaporStore::field_open(&path).unwrap();
    let barrier = Barrier::new(2);
    let race = |operation: &(dyn Fn(bool) -> Board + Sync)| {
        std::thread::scope(|scope| {
            let run = |side| {
                barrier.wait();
                operation(side)
            };
            let a = scope.spawn(move || run(true));
            let b = run(false);
            [a.join().unwrap(), b]
        })
    };
    let attempts = race(&|side| {
        let (actor, file) = if side { (WRITER, "a") } else { (PEER, "b") };
        let store = if side { &db } else { &other };
        reserve(store, "app", actor, &work(&[file, "shared"]), || 10).unwrap()
    });
    let owner = attempts.iter().position(|r| r.entries.len() == 2).unwrap();
    assert_eq!(attempts[1 - owner].conflicts.len(), 1);
    let actor = [WRITER, PEER][owner];
    let batch = targets(&attempts[owner].entries);
    let outcomes = race(&|renew| {
        let store = if renew { &db } else { &other };
        change(store, "app", actor, &batch, renew, || 11).unwrap()
    });
    let winner = outcomes.iter().position(|r| r.entries.len() == 2).unwrap();
    assert_eq!(outcomes[1 - winner].conflicts.len(), 2);
    let entries = history(&db, None, 11);
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.ended.is_some() == (winner == 1)));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]
    // [field.project]
    #[test]
    fn renewal_history_matches_the_last_revision_before_each_cutoff(
        steps in prop::collection::vec(0u64..3600, 1..12), cutoff in 1u64..40_000
    ) {
        let db = VaporStore::open_in_memory("host").unwrap();
        let mut at = 1;
        let mut entries = reserve(&db, "app", WRITER, &work(&["a", "b"]), || at).unwrap().entries;
        let mut expected = (1, 3601);
        for delta in steps {
            at += delta;
            entries = change(&db, "app", WRITER, &targets(&entries), true, || at).unwrap().entries;
            if at <= cutoff {
                expected = (expected.0 + 1, at + 3600);
            }
        }
        let as_of = history(&db, Some(cutoff + 1), cutoff);
        prop_assert_eq!(as_of.len(), 2);
        for e in as_of {
            prop_assert_eq!((e.revision, e.expires), (Some(expected.0), Some(expected.1)));
            prop_assert_eq!(e.ended, (expected.1 <= cutoff).then_some(expected.1));
        }
    }
}

// [field.project]
#[test]
fn a_cutoff_before_many_renewals_seeks_once_per_entry() {
    use crate::sqlite_ffi::{QUERY_COUNT, QUERY_STEPS};
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut entries = reserve(&db, "app", WRITER, &work(&["a", "b"]), || 1)
        .unwrap()
        .entries;
    let guard = db.lock();
    guard.conn.exec_batch(
        "WITH RECURSIVE revisions(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM revisions WHERE n<512)
         INSERT INTO field_renewals(project,entry,revision,at,expires,initial_expires)
         SELECT project,id,n,n,n+3600,CASE WHEN n=2 THEN expires END
         FROM field_entries CROSS JOIN revisions;
         UPDATE field_entries SET expires=4112;"
    ).unwrap();
    QUERY_COUNT.set(0);
    QUERY_STEPS.set(0);
    populate(&guard.conn, &mut entries, 512).unwrap();
    let latest = QUERY_STEPS.replace(0);
    assert!(entries.iter().all(|e| e.revision == Some(512)));
    populate(&guard.conn, &mut entries, 1).unwrap();
    assert!(
        entries
            .iter()
            .all(|e| e.revision == Some(1) && e.expires == Some(3601))
    );
    assert_eq!(QUERY_COUNT.get(), 2);
    assert!(QUERY_STEPS.get() < 2 * latest + 100);
}

// [field.project]
#[test]
fn an_older_writer_cannot_release_renewed_work_after_an_upgrade() {
    let dir = crate::TestDir::new("vapor-field-upgrade");
    let path = dir.join("board.db");
    let legacy = SqliteConn::open_durable(&path).unwrap();
    legacy.exec_batch(include_str!("../../field.sql")).unwrap();
    legacy
        .exec_batch(
            "INSERT INTO field_entries(project,session,at,kind,topic,body,file,expires)
        VALUES('app','one',10,'work','parse','Read.','a',50)",
        )
        .unwrap();
    let db = VaporStore::field_open(&path).unwrap();
    let old = history(&db, None, 15);
    assert_eq!(
        (old[0].revision, old[0].expires, old[0].worker.as_deref()),
        (Some(1), Some(50), None)
    );
    let mut request = targets(&old);
    request.key = Some("extend".into());
    let renewed = change(&db, "app", WRITER, &request, true, || 20).unwrap();
    assert_eq!(history(&db, Some(20), 30), old);
    assert!(
        legacy
            .execute(
                "UPDATE field_entries SET ended=21 WHERE id=?1",
                &[old[0].id.into()]
            )
            .is_err()
    );
    drop(db);
    drop(legacy);
    let reopened = VaporStore::field_open(&path).unwrap();
    let again = change(&reopened, "app", WRITER, &request, true, || 22).unwrap();
    assert!(again.replayed);
    assert_eq!(again.entries, renewed.entries);
    let release = change(
        &reopened,
        "app",
        WRITER,
        &targets(&again.entries),
        false,
        || 23,
    )
    .unwrap();
    assert_eq!(release.entries[0].ended, Some(23));
}
