// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Synthetic days and boards, including failed measurements.

use super::*;
use vapor_proto::field::{
    Change, Citation, Conflict, Draft, Entry, Match, Query, RequestImpact, Reservation, Reserve,
    Status, StatusPage,
};
use vapor_proto::home::Chapter;

const READER: Author<'_> = Author::Session("reader-private");

fn read() -> Action {
    Action::Read(Query::find(
        "query-private".into(),
        Some("file-private".into()),
    ))
}

fn encoded(board: &Board) -> Option<(&Board, usize)> {
    Some((board, serde_json::to_vec(board).unwrap().len()))
}

fn entry(session: &str, kind: Kind) -> Entry {
    Entry {
        id: 23,
        at: DAY,
        session: Some(session.into()),
        expires: None,
        ended: None,
        revision: Some(3),
        worker: Some("worker-private".into()),
        draft: Draft {
            kind,
            topic: "topic-private".into(),
            text: "body-private".into(),
            file: Some("file-private".into()),
            source: None,
            replaces: None,
        },
    }
}

fn miss(db: &VaporStore, project: &str, at: u64) {
    let action = read();
    let key = Key::new(project, READER, &action, at).unwrap();
    let counts = measure(
        READER,
        &action,
        encoded(&Board::default()),
        at,
        Duration::from_micros(100),
    );
    enqueue(db, key, counts);
}

fn stats(db: &VaporStore, project: &str, days: u32, at: u64) -> Stats {
    report(db, project, days, false, at).unwrap().stats.unwrap()
}

#[test]
fn opt_out_and_reading_the_report_are_side_effect_free() {
    for value in ["1", "yes", "TRUE"] {
        assert!(!enabled_for(None, Some(value)));
    }
    for value in ["0", "false", " FALSE "] {
        assert!(enabled_for(None, Some(value)));
        assert!(!enabled_for(Some(value), None));
    }
    assert!(enabled_for(None, None));
    assert!(enabled_for(Some("1"), Some("")));
    let db = VaporStore::open_in_memory("host").unwrap();
    let before = db.commit_count();
    for days in [0, MAX_DAYS + 1, u32::MAX] {
        assert!(report(&db, "p", days, false, DAY).is_err());
    }
    let board = report(&db, "p", 1, false, DAY).unwrap();
    record(
        &db,
        "p",
        Client::Vapor(READER),
        &Action::Stats {
            days: 1,
            storage: false,
        },
        encoded(&board),
        DAY,
        Duration::ZERO,
    );
    assert!(stats(&db, "p", 1, DAY).rows.is_empty());
    assert_eq!(db.commit_count(), before);
}

// [field.project] Old rows have no breakdown. Use only measured reads in
// the denominator and add each interval once, even after a flush.
#[test]
fn read_intervals_survive_a_flush_and_do_not_charge_older_requests() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let action = read();
    let key = Key::new("p", READER, &action, DAY).unwrap();
    let old: Counts = serde_json::from_value(serde_json::json!({"calls":3})).unwrap();
    enqueue(&db, key, old);
    let start = Instant::now();
    let mut timing = ReadTiming::new(start);
    for (i, phase) in [
        Phase::Caller,
        Phase::Project,
        Phase::Store,
        Phase::Reader,
        Phase::Records,
        Phase::Chapters,
    ]
    .into_iter()
    .enumerate()
    {
        timing.mark_at(
            phase,
            start + Duration::from_micros([2, 5, 10, 17, 28, 41][i]),
        );
    }
    let mut sample = Counts {
        calls: 1,
        ..Counts::default()
    };
    timing.add_to(&mut sample);
    enqueue(&db, key, sample.clone());
    enqueue(&db, key, sample);
    let c = stats(&db, "p", 1, DAY).total;
    assert_eq!((c.calls, c.timed_reads), (5, 2));
    assert_eq!((c.caller_us, c.project_us, c.store_us), (4, 6, 10));
    assert_eq!((c.reader_us, c.records_us, c.chapters_us), (14, 22, 26));
}

#[test]
fn empty_projects_keep_separate_counts_without_creating_boards_or_storing_text() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let project = "dir:/project-private";
    let action = read();
    let key = Key::new(project, READER, &action, DAY).unwrap();
    let board = Board {
        entries: vec![
            entry("writer-private", Kind::Note),
            entry("reader-private", Kind::Work),
        ],
        ..Board::default()
    };
    let mut hit = measure(
        READER,
        &action,
        encoded(&board),
        DAY,
        Duration::from_micros(101),
    );
    follow_through(&db.field_stats, key, READER, &board, DAY, &mut hit);
    enqueue(&db, key, hit);
    enqueue(
        &db,
        key,
        measure(READER, &action, None, DAY, Duration::from_micros(101)),
    );
    miss(&db, "other-private", DAY);
    let s = stats(&db, project, 1, DAY);
    assert_eq!(
        (s.rows.len(), s.total.calls, s.total.errors, s.pending),
        (1, 2, 1, 0)
    );
    assert_eq!(s.rows[0].operation, Operation::Search);
    assert_eq!(s.rows[0].caller, Caller::Session);
    assert_eq!(
        (s.total.activity_samples, s.total.active_sessions_sum_60s),
        (1, 1)
    );
    assert_eq!((s.total.peer_records, s.total.own_records), (1, 1));
    assert_eq!(s.total.p95_us, Some(250));
    // [field.project] Additional failures without a board do not add bytes.
    assert_eq!(
        s.total.response_bytes,
        serde_json::to_vec(&board).unwrap().len() as u64
    );
    let wire = serde_json::to_string(&s).unwrap();
    assert!(!wire.contains("private"));
    let decoded: Stats = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded.rows[0].counts, decoded.total);
    let guard = db.lock();
    let rows = guard
        .conn
        .query(
            "SELECT project_hash,day,dimensions,counts FROM field_stats",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(!format!("{rows:?}").contains("private"));
    assert!(
        guard
            .conn
            .query("SELECT 1 FROM field_boards", &[])
            .unwrap()
            .is_empty()
    );
    assert!(
        guard
            .conn
            .query("SELECT 1 FROM field_changes", &[])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn chapter_and_related_hits_count_responses_and_exclude_direct_matches() {
    let chapters = (1..=2)
        .map(|number| Citation {
            file_mention: true,
            source: "chapter".into(),
            chapter: Chapter {
                session: "peer".into(),
                number,
                title: "Test".into(),
                summary: "Test".into(),
                at: DAY,
            },
        })
        .collect();
    let board = Board {
        chapters,
        searched_chapters: true,
        ..Board::default()
    };
    let find = Action::Read(Query {
        chapters: true,
        ..Query::default()
    });
    let c = measure(READER, &find, encoded(&board), DAY, Duration::ZERO);
    let skipped = measure(
        READER,
        &find,
        encoded(&Board::default()),
        DAY,
        Duration::ZERO,
    );
    assert_eq!(skipped.chapter_lookups, 0);
    assert_eq!(
        (c.hits, c.chapter_lookups, c.chapter_hits, c.chapters),
        (1, 1, 1, 2)
    );

    let mut q = Query::ask("Test?".into(), None).unwrap();
    q.related = true;
    let ask = Action::Read(q);
    for (reason, expected) in [(MatchReason::Title, 0), (MatchReason::RelatedNote, 1)] {
        let board = Board {
            entries: vec![entry("peer", Kind::Decision)],
            matches: vec![Match {
                id: 23,
                reason,
                matched_words: 1,
            }],
            ..Board::default()
        };
        let c = measure(READER, &ask, encoded(&board), DAY, Duration::ZERO);
        assert_eq!(
            (c.hits, c.related_lookups, c.related_hits),
            (1, 1, expected)
        );
    }
}

#[test]
fn peer_exposure_ages_and_links_have_separate_denominators() {
    let action = Action::Status(Status {
        after: Some("cursor".into()),
        ..Status::default()
    });
    let board = Board {
        entries: vec![
            entry("peer", Kind::Note),
            entry("peer", Kind::Decision),
            entry("peer", Kind::Work),
        ],
        request_impact: vec![RequestImpact {
            topic: "test".into(),
            requests: 4,
            stale: 2,
            checks: 1,
        }],
        status: Some(StatusPage {
            more_notes: true,
            removed: vec![42],
            ..StatusPage::default()
        }),
        ..Board::default()
    };
    let c = measure(READER, &action, encoded(&board), 8 * DAY, Duration::ZERO);
    assert_eq!(
        (c.hits, c.misses, c.peer_hits, c.peer_records),
        (1, 0, 1, 3)
    );
    assert_eq!(
        (c.peer_notes, c.peer_notes_over_day, c.peer_notes_over_week),
        (1, 1, 1)
    );
    assert_eq!(
        (c.peer_decisions, c.peer_active_work, c.removed, c.truncated),
        (1, 1, 1, 1)
    );
    assert_eq!(
        (c.linked_requests, c.stale_requests, c.checked_requests),
        (4, 2, 1)
    );
    let anonymous = measure(
        Author::Person,
        &action,
        encoded(&board),
        DAY,
        Duration::ZERO,
    );
    assert_eq!(
        (anonymous.peer_hits, anonymous.unattributed_records),
        (0, 3)
    );
    assert_eq!(
        Key::new("p", READER, &action, 0).unwrap().operation,
        Operation::Changes
    );
}

#[test]
fn note_retries_count_on_the_day_of_the_retry_and_keep_the_original_reply() {
    // [field.project] A retried note can have the original timestamp, even
    // across a UTC day boundary. Count the outcome of the write itself.
    let db = VaporStore::open_in_memory("host").unwrap();
    let action = Action::Write(entry("writer", Kind::Note).draft);
    let mut original = None;
    for (at, author, replays) in [
        (DAY - 1, READER, 0),
        (DAY - 1, READER, 1),
        (DAY, READER, 1),
        (DAY, Author::Session("another"), 0),
    ] {
        let board = db.field_action("app", author, &action, || at).unwrap();
        let counts = measure(author, &action, encoded(&board), at, Duration::ZERO);
        assert_eq!((counts.calls, counts.replays), (1, replays));
        let bytes = serde_json::to_vec(&board).unwrap();
        if replays != 0 {
            assert_eq!(original.as_ref(), Some(&bytes));
        } else {
            original = Some(bytes);
        }
        enqueue(&db, Key::new("app", author, &action, at).unwrap(), counts);
    }
    let today = stats(&db, "app", 1, DAY).total;
    assert_eq!((today.calls, today.replays), (2, 1));
    let both = stats(&db, "app", 2, DAY).total;
    assert_eq!(
        both.calls - both.replays,
        census(&db, "app", DAY).unwrap().notes
    );
}

#[test]
fn conflicts_and_replays_count_attempts_without_inflating_acquisitions_or_renewals() {
    let reserve = Action::Reserve(Reserve {
        files: vec!["a".into(), "b".into()],
        topic: "work".into(),
        text: "Test".into(),
        source: None,
        worker: None,
        key: Some("retry".into()),
    });
    let mut b = Board {
        conflicts: [ConflictKind::Reserved, ConflictKind::AlreadyYours]
            .into_iter()
            .map(|kind| Conflict {
                kind,
                id: 1,
                entry: None,
            })
            .collect(),
        ..Board::default()
    };
    let sample =
        |action: &Action, b: &Board| measure(READER, action, encoded(b), DAY, Duration::ZERO);
    let c = sample(&reserve, &b);
    assert_eq!(
        (
            c.files_attempted,
            c.files_acquired,
            c.peer_conflicts,
            c.own_conflicts
        ),
        (2, 0, 1, 1)
    );
    b.conflicts.clear();
    b.entries = vec![entry("reader", Kind::Work); 2];
    assert_eq!(sample(&reserve, &b).files_acquired, 2);
    let renew = Action::Renew(Change {
        targets: vec![
            Reservation { id: 1, revision: 2 },
            Reservation { id: 2, revision: 1 },
        ],
        key: None,
    });
    b.entries[1].revision = Some(2);
    let c = sample(&renew, &b);
    assert_eq!((c.files_renewed, c.repeat_renewals), (2, 1));
    b.replayed = true;
    let c = sample(&renew, &b);
    assert_eq!((c.files_attempted, c.files_renewed, c.replays), (2, 0, 1));
    assert_eq!(sample(&reserve, &b).files_acquired, 0);
}

#[test]
fn days_are_inclusive_and_old_counters_expire_across_projects() {
    let db = VaporStore::open_in_memory("host").unwrap();
    miss(&db, "old", DAY - 1);
    miss(&db, "p", DAY);
    miss(&db, "p", 30 * DAY - 1);
    miss(&db, "p", 30 * DAY);
    assert_eq!(stats(&db, "p", 1, 30 * DAY).total.misses, 1);
    assert_eq!(stats(&db, "p", MAX_DAYS, 30 * DAY).total.misses, 3);
    assert_eq!(stats(&db, "p", MAX_DAYS, 29 * DAY).total.misses, 2);
    assert_eq!(stats(&db, "old", MAX_DAYS, DAY).total.misses, 0);
    assert_eq!(
        db.lock()
            .conn
            .query("SELECT 1 FROM field_stats", &[])
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn each_flush_prunes_at_most_64_expired_rows_oldest_first() {
    // [field.project] A long gap can leave many projects past the cutoff.
    let db = VaporStore::open_in_memory("host").unwrap();
    db.lock()
        .conn
        .exec_batch(
            r#"WITH RECURSIVE projects(n) AS (
                  VALUES(1) UNION ALL SELECT n+1 FROM projects WHERE n<64
               )
               INSERT INTO field_stats(project_hash,day,dimensions,counts)
               SELECT CAST(printf('%032d',n) AS BLOB),0,'["search","session"]','{}'
               FROM projects"#,
        )
        .unwrap();
    miss(&db, "next", DAY);
    miss(&db, "keep", 2 * DAY);
    for remaining in [1, 0] {
        miss(&db, "active", 31 * DAY);
        assert_eq!(stats(&db, "next", 1, DAY).total.calls, remaining);
        assert_eq!(stats(&db, "keep", MAX_DAYS, 31 * DAY).total.calls, 1);
        assert!(
            db.lock()
                .conn
                .query("SELECT 1 FROM field_stats WHERE day=0", &[])
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn an_unreadable_counter_stays_intact_without_blocking_other_projects() {
    // [field.project] This histogram has valid JSON but too few buckets.
    let db = VaporStore::open_in_memory("host").unwrap();
    miss(&db, "broken", DAY);
    let malformed = r#"{"latency":[0]}"#;
    let writer = db.lock();
    writer
        .conn
        .execute("UPDATE field_stats SET counts=?1", &[malformed.into()])
        .unwrap();
    miss(&db, "broken", DAY);
    miss(&db, "other", DAY);
    drop(writer);
    flush(&db);
    let s = stats(&db, "other", 1, DAY);
    assert_eq!((s.pending, s.total.calls), (0, 1));
    assert!(!pending(&db));
    assert!(report(&db, "broken", 1, false, DAY).is_err());
    let saved = db
        .lock()
        .conn
        .query(
            "SELECT counts FROM field_stats WHERE project_hash=?1",
            &[scope("broken").to_vec().into()],
        )
        .unwrap();
    assert_eq!(saved[0].text(0), malformed);
}

#[test]
fn one_shot_counts_restore_the_timeout_even_on_failure() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let guard = db.lock();
    let conn = &guard.conn;
    let timeout = || conn.query("PRAGMA busy_timeout", &[]).unwrap()[0].get_u64(0);
    conn.set_busy_timeout(Duration::from_millis(51)).unwrap();
    for fail in [false, true] {
        let result = conn.with_tx_for(Duration::from_millis(2), |_| {
            assert_eq!(timeout(), 51);
            if fail {
                Err("interrupted".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result.is_err(), fail);
        assert_eq!(timeout(), 51);
    }
    conn.with_tx(|_| {
        assert!(
            conn.with_tx_for(Duration::from_millis(2), |_| Ok(()))
                .is_err()
        );
        assert_eq!(timeout(), 51);
        Ok(())
    })
    .unwrap();
}

#[test]
fn queued_readers_never_wait_for_the_writer_and_recovery_counts_each_call_once() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let writer = db.lock();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..8 {
                    miss(&db, "p", DAY);
                }
            });
        }
    });
    miss(&db, "q", DAY);
    writer
        .conn
        .exec_batch(
            "CREATE TRIGGER interrupt_stats AFTER INSERT ON field_stats
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    drop(writer);
    flush(&db);
    assert!(
        db.lock()
            .conn
            .query("SELECT 1 FROM field_stats", &[])
            .unwrap()
            .is_empty()
    );
    let s = stats(&db, "p", 1, DAY);
    assert_eq!((s.pending, s.total.calls), (32, 32));
    assert!(pending(&db));
    db.lock()
        .conn
        .exec_batch("DROP TRIGGER interrupt_stats")
        .unwrap();
    flush(&db);
    flush(&db);
    assert!(!pending(&db));
    let s = stats(&db, "p", 1, DAY);
    assert_eq!((s.pending, s.total.calls), (0, 32));
    assert_eq!(stats(&db, "q", 1, DAY).total.calls, 1);
}

#[test]
fn queue_capacity_and_latency_buckets_are_bounded() {
    let mut p = Pending::default();
    let mut c = Counts::default();
    let action = read();
    for n in 0..=MAX_PENDING {
        let key = Key::new(&n.to_string(), READER, &action, DAY).unwrap();
        p.add(
            key,
            &Counts {
                calls: 1,
                ..Counts::default()
            },
        );
    }
    assert_eq!(p.rows.len(), MAX_PENDING);
    assert_eq!(p.dropped.values().sum::<u64>(), 1);
    for _ in 0..19 {
        c.add(&measure(
            READER,
            &action,
            None,
            DAY,
            Duration::from_micros(100),
        ));
    }
    let overflow = measure(READER, &action, None, DAY, Duration::MAX);
    c.add(&overflow);
    assert_eq!(c.p95_us, Some(100));
    c.add(&overflow);
    assert_eq!(c.p95_us, Some(u64::MAX));
    assert_eq!(c.latency.iter().sum::<u64>(), 21);
}

#[test]
fn overflow_is_scoped_and_counted_separately_before_and_after_flush() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let writer = db.lock();
    for n in 0..MAX_PENDING + MAX_DROPPED + 1 {
        miss(&db, &n.to_string(), DAY);
    }
    let project = MAX_PENDING.to_string();
    miss(&db, &project, DAY);
    let p = db.field_stats.pending.lock().unwrap();
    assert_eq!((p.rows.len(), p.dropped.len()), (MAX_PENDING, MAX_DROPPED));
    drop(p);
    drop(writer);
    for _ in 0..2 {
        let c = stats(&db, &project, 1, DAY).total;
        assert_eq!((c.calls, c.dropped, c.p95_us), (0, 2, None));
        let c = stats(&db, "0", 1, DAY).total;
        assert_eq!((c.calls, c.dropped), (1, 0));
        flush(&db);
    }
}

fn observe(
    buffer: &Buffer,
    project: &str,
    author: Author<'_>,
    action: &Action,
    board: &Board,
    at: u64,
) -> Counts {
    let mut c = measure(author, action, encoded(board), at, Duration::ZERO);
    let key = Key::new(project, author, action, at).unwrap();
    follow_through(buffer, key, author, board, at, &mut c);
    c
}

fn markers(buffer: &Buffer, at: u64) {
    let note = Board {
        entries: vec![entry("peer", Kind::Note)],
        ..Board::default()
    };
    let held = Board {
        conflicts: vec![Conflict {
            kind: ConflictKind::Reserved,
            id: 23,
            entry: Some(entry("peer", Kind::Work)),
        }],
        ..Board::default()
    };
    let finished = Board {
        entries: vec![entry("reader-private", Kind::Work)],
        ..Board::default()
    };
    let work = Action::Write(finished.entries[0].draft.clone());
    observe(buffer, "p", READER, &read(), &note, at);
    observe(buffer, "p", READER, &work, &held, at);
    observe(buffer, "p", READER, &Action::Done(23), &finished, at);
}

fn grant(
    buffer: &Buffer,
    project: &str,
    author: Author<'_>,
    file: &str,
    replayed: bool,
    at: u64,
) -> [u64; 3] {
    let mut work = entry("reader-private", Kind::Work);
    work.session = author.identity().unwrap();
    work.draft.file = Some(file.into());
    let action = Action::Write(work.draft.clone());
    let board = Board {
        entries: vec![work],
        replayed,
        ..Board::default()
    };
    let c = observe(buffer, project, author, &action, &board, at);
    [
        c.files_after_peer_conflict_1h,
        c.files_after_peer_note_30m,
        c.files_after_own_finish_60s,
    ]
}

#[test]
fn markers_are_scoped_to_one_session_project_and_path_and_consumed_only_by_a_new_grant() {
    let b = Buffer::default();
    let file = "file-private";
    markers(&b, 100);
    markers(&b, 101);
    for author in [
        Author::Session("other"),
        Author::Person,
        Author::local(Some("reader-private")).unwrap(),
    ] {
        assert_eq!(grant(&b, "p", author, file, false, 120), [0; 3]);
    }
    assert_eq!(grant(&b, "q", READER, file, false, 120), [0; 3]);
    assert_eq!(grant(&b, "p", READER, "elsewhere", false, 120), [0; 3]);
    assert_eq!(grant(&b, "p", READER, file, true, 120), [0; 3]);
    assert_eq!(grant(&b, "p", READER, file, false, 161), [1; 3]);
    assert_eq!(grant(&b, "p", READER, file, false, 162), [0; 3]);
    let replay = Board {
        entries: vec![entry("reader-private", Kind::Work)],
        replayed: true,
        ..Board::default()
    };
    observe(&b, "p", READER, &Action::Done(23), &replay, 163);
    assert_eq!(grant(&b, "p", READER, file, false, 164), [0; 3]);
}

#[test]
fn a_marker_expires_on_timeout_or_clock_reversal() {
    let b = Buffer::default();
    for (at, expected) in [
        (99, [0; 3]),
        (100, [1; 3]),
        (161, [1, 1, 0]),
        (1900, [1, 1, 0]),
        (1901, [1, 0, 0]),
        (3700, [1, 0, 0]),
        (3701, [0; 3]),
    ] {
        markers(&b, 100);
        assert_eq!(grant(&b, "p", READER, "file-private", false, at), expected);
        assert_eq!(grant(&b, "p", READER, "file-private", false, 101), [0; 3]);
    }
}

#[test]
fn concurrent_handoffs_keep_colliding_markers_until_the_bucket_is_full() {
    // [field.project] Two simultaneous handoffs used to overwrite each
    // other even with 2,047 free slots. Exercise all tags in one bucket.
    let mut recent = Recent::default();
    let tag = |i: u64| 17 + i * SLOTS as u64;
    recent.mark(tag(0), 100);
    recent.mark(tag(1), 101);
    assert_eq!(recent.get(tag(0)), Some(100));
    recent.mark(tag(2), 102);
    recent.mark(tag(3), 103);
    recent.mark(tag(0), 104);
    recent.mark(tag(4), 105);
    assert_eq!(recent.get(tag(1)), None);
    assert_eq!(recent.take(tag(3)), Some(103));
    // Updating a tag past a hole must not leave a duplicate behind.
    recent.mark(tag(2), 106);
    recent.mark(tag(5), 107);
    for (i, at) in [(0, 104), (2, 106), (4, 105), (5, 107)] {
        assert_eq!(recent.get(tag(i)), Some(at));
        assert_eq!(recent.consume(tag(i), 108, 60), 1);
        assert_eq!(recent.consume(tag(i), 108, 60), 0);
    }
    assert_eq!(recent.0.len(), SLOTS);
}

// [field.project] A census is independent of the selected counter window.
// Count saved bodies in bytes and count a renewed reservation only once.
#[test]
fn storage_is_opt_in_scoped_and_separates_expiry_from_release() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let get = |storage| {
        db.field_action(
            "a",
            Author::Person,
            &Action::Stats { days: 1, storage },
            || DAY,
        )
        .unwrap()
        .stats
        .unwrap()
        .storage
    };
    assert!(get(false).is_none());
    assert_eq!(get(true).unwrap().body_bytes, 0);
    db.lock()
        .conn
        .exec_batch(
            "INSERT INTO field_entries(project,at,kind,topic,body,file,expires,ended) VALUES
        ('other',1,'note','n','private',NULL,NULL,NULL),
        ('a',1,'note','n','é',NULL,NULL,NULL),
        ('a',1,'decision','d','a',NULL,NULL,2),
        ('a',2,'decision','d','b',NULL,NULL,NULL),
        ('a',1,'work','w','old','src/1',100,NULL),
        ('a',2,'work','w','done','src/2',100,3),
        ('a',86300,'work','w','open','src/3',89900,NULL);",
        )
        .unwrap();
    db.field_action(
        "a",
        Author::Person,
        &Action::Renew(vapor_proto::field::Change {
            targets: vec![vapor_proto::field::Reservation { id: 7, revision: 1 }],
            key: None,
        }),
        || DAY,
    )
    .unwrap();
    let s = get(true).unwrap();
    assert_eq!((s.notes, s.decisions, s.replaced), (1, 1, 1));
    assert_eq!((s.active, s.finished, s.expired, s.renewals), (1, 1, 1, 1));
    assert_eq!((s.body_bytes, s.past_work_body_bytes), (15, 7));
}
// [field.project] Count nearby sessions without retaining names or a daily identity.
#[test]
fn recent_activity_counts_distinct_successful_session_callers_in_this_project() {
    let b = Buffer::default();
    let sample = |project: &str, author: Author<'_>, at: u64| {
        let c = observe(&b, project, author, &read(), &Board::default(), at);
        (
            c.activity_samples,
            c.active_sessions_sum_60s,
            c.calls_with_four_sessions_60s,
        )
    };
    assert_eq!(sample("p", Author::Person, 100), (0, 0, 0));
    assert_eq!(sample("p", READER, 100), (1, 1, 0));
    assert_eq!(sample("q", READER, 101), (1, 1, 0));
    assert_eq!(sample("p", READER, 101), (1, 1, 0));
    assert_eq!(sample("p", Author::Session("b"), 103), (1, 2, 0));
    assert_eq!(sample("p", Author::Session("c"), 150), (1, 3, 0));
    assert_eq!(sample("p", Author::Session("d"), 161), (1, 4, 1));
    assert_eq!(sample("p", Author::Session("d"), 162), (1, 3, 0));
    assert_eq!(sample("p", Author::Session("d"), 101), (1, 1, 0));
    for n in 0..200 {
        let s = format!("r{n}");
        assert_eq!(sample("p", Author::Session(&s), 500).1, (n + 1).min(128));
    }
}

// [field.project] An unscoped note can reappear on another read of the board.
#[test]
fn recent_reads_count_repeated_peer_notes_across_views_even_without_a_file() {
    let b = Buffer::default();
    let run = |project: &str, author: Author<'_>, action: &Action, id, at| {
        let mut note = entry("peer", Kind::Note);
        note.id = id;
        note.draft.file = None;
        let board = Board {
            entries: vec![note],
            ..Board::default()
        };
        observe(&b, project, author, action, &board, at).repeat_peer_notes_30m
    };
    let status = Action::Status(Status::default());
    assert_eq!(run("p", READER, &read(), 9, 110), 0);
    assert_eq!(run("p", READER, &status, 9, 1910), 1);
    assert_eq!(run("p", READER, &read(), 9, 1911), 1);
    assert_eq!(run("p", READER, &status, 9, 3712), 0);
    assert_eq!(run("q", READER, &status, 9, 3713), 0);
    assert_eq!(run("p", READER, &status, 10, 3713), 0);
    assert_eq!(run("p", Author::Session("another"), &status, 9, 3714), 0);
    assert_eq!(run("p", Author::Session("peer"), &status, 9, 3715), 0);
    assert_eq!(run("p", Author::Session("peer"), &status, 9, 3716), 0);
}

// [field.project] A release must be the end of the reservation that blocked this reader.
#[test]
fn recent_handoffs_match_the_exact_blocker_and_ignore_late_or_replayed_releases() {
    let work = entry("reader-private", Kind::Work);
    let action = Action::Write(work.draft.clone());
    let fresh = Board {
        entries: vec![work],
        ..Board::default()
    };
    let blocked = Board {
        conflicts: vec![Conflict {
            kind: ConflictKind::Reserved,
            id: 23,
            entry: Some(entry("owner", Kind::Work)),
        }],
        ..Board::default()
    };
    for (id, release, replayed, at, count, delay) in [
        (23, 110, false, 115, 1, 5),
        (23, 110, false, 110, 1, 0),
        (24, 110, false, 115, 0, 0),
        (23, 110, true, 115, 0, 0),
        (23, 99, false, 115, 0, 0),
        (23, 120, false, 115, 0, 0),
        (23, 110, false, 3701, 0, 0),
    ] {
        let b = Buffer::default();
        observe(&b, "p", READER, &action, &blocked, 100);
        let mut item = entry("owner", Kind::Work);
        item.id = id;
        let done = Board {
            entries: vec![item],
            replayed,
            ..Board::default()
        };
        observe(
            &b,
            "p",
            Author::Session("owner"),
            &Action::Done(id),
            &done,
            release,
        );
        let acquire = || observe(&b, "p", READER, &action, &fresh, at);
        let c = acquire();
        assert_eq!((c.observed_handoffs, c.handoff_seconds), (count, delay));
        assert_eq!(acquire().observed_handoffs, 0);
    }
}
