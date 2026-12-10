// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Forum question posts in the event log, and the Mission wakes they carry.
//!
//! With the daemon's `forum.wake_by_event` switch on, answering a question records
//! `forum.post.changed` in the transaction of the answer, and the Mission supervisor
//! reads those events with its own cursor and sets the waiting Mission due. An
//! event's id is a hash of the question and the clock the answer left on it, the same
//! on every path that records it. Each event the supervisor handles leaves a row keyed
//! by that id, written with the cursor's move, so an event handled again (a cursor
//! moved back, a repeated pass) wakes nothing twice.
//!
//! The SQL triggers `mission_forum_insert` and `mission_forum_answer` stay: they set
//! the same column to the same value in the answer's own transaction, so a build
//! without the switch keeps working on the same file, and the two paths meet in one
//! due time and one run.

use sha2::{Digest, Sha256};
use vapor_events::map::{POST, forum_question_changed};
use vapor_events::{Append, Origin, Timestamp};
use vapor_proto::ForumQuestion;

use super::{VaporStore, forum_question_from_row};
use crate::events::{head, insert, pruned_through};
use crate::plugins::hex_encode;
use crate::sqlite_ffi::{SqlVal, SqliteConn};

/// The cursor name the Mission supervisor keeps in `event_cursors` for Forum wakes.
pub const FORUM_WAKE_CONSUMER: &str = "missions.forum-wake";
/// How many events one pass reads.
const PAGE: usize = 64;

fn int(value: u64) -> SqlVal {
    SqlVal::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

fn question(conn: &SqliteConn, id: &str) -> Result<Option<ForumQuestion>, String> {
    Ok(conn
        .query(
            "SELECT id, project, audience, author, question, answer, answered_by, \
             promoted_decision_id, created_at_secs, updated_at_secs \
             FROM plugin_forum__questions WHERE id = ?1",
            &[id.into()],
        )?
        .pop()
        .map(forum_question_from_row))
}

/// The Mission a question belongs to: the one waiting on it, else the one whose
/// pass asked it.
fn mission_of(conn: &SqliteConn, q: &ForumQuestion) -> Result<Option<String>, String> {
    let waiting = conn.query(
        "SELECT id FROM mission_records WHERE waiting_question = ?1 AND project = ?2 \
         ORDER BY id LIMIT 1",
        &[q.id.as_str().into(), q.project.as_str().into()],
    )?;
    if let Some(row) = waiting.first() {
        return Ok(Some(row.get_string(0)));
    }
    Ok(conn
        .query(
            "SELECT mission_id FROM mission_runs WHERE id = ?1",
            &[q.author.as_str().into()],
        )?
        .first()
        .map(|row| row.get_string(0)))
}

/// Records `forum.post.changed` for `q` inside the caller's transaction, after the
/// write. Its id hashes the question's id and the clock the write left on the row, so
/// every path that records one change, on any device, names it alike. Returns the
/// position, or `None` when the id was recorded before or the envelope cannot carry
/// the question's id.
pub(crate) fn record_change(
    conn: &SqliteConn,
    host: &str,
    q: &ForumQuestion,
    from_state: Option<&str>,
    reconciled: bool,
    now_ms: u64,
) -> Result<Option<u64>, String> {
    let mission = mission_of(conn, q)?;
    let Some(draft) = forum_question_changed(q, from_state, mission.as_deref(), reconciled) else {
        return Ok(None);
    };
    let hlc = conn
        .query(
            "SELECT hlc FROM plugin_forum__questions WHERE id = ?1",
            &[q.id.as_str().into()],
        )?
        .first()
        .map(|row| row.get_string(0))
        .ok_or("question not found")?;
    let id = hex_encode(&Sha256::digest(format!("{}\n{hlc}", q.id)));
    let mut append = Append::built_in(
        draft,
        host,
        Origin::INTERNAL,
        Timestamp::from_millis(now_ms),
    )?;
    append.id = Some(id);
    append.check()?;
    let data = serde_json::to_string(&append.data).map_err(|e| e.to_string())?;
    Ok(insert(conn, &append, &data)?.map(|event| event.seq))
}

/// A question row before a change from another device is applied to it.
pub(crate) struct Before(Option<Option<String>>);

impl Before {
    pub(crate) fn read(conn: &SqliteConn, id: &str) -> Result<Self, String> {
        Ok(Self(
            conn.query(
                "SELECT answer FROM plugin_forum__questions WHERE id = ?1",
                &[id.into()],
            )?
            .first()
            .map(|row| row.get_opt_string(0)),
        ))
    }

    /// Records the change when it gave the question an answer or a different one:
    /// the writes after which the SQL triggers set a waiting Mission due.
    pub(crate) fn record_if_answered(
        self,
        conn: &SqliteConn,
        host: &str,
        id: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let Some(after) = question(conn, id)? else {
            return Ok(());
        };
        if after.answer.is_none() || self.0.as_ref() == Some(&after.answer) {
            return Ok(());
        }
        let from = self
            .0
            .map(|answer| if answer.is_some() { "answered" } else { "open" });
        record_change(conn, host, &after, from, false, now_ms)?;
        Ok(())
    }
}

/// Where the supervisor stands in the log. A first read starts at the latest
/// position: answers before it were handled by the SQL triggers, and startup
/// reconciliation records the ones a waiting Mission has not seen.
fn cursor(conn: &SqliteConn, now_ms: u64) -> Result<u64, String> {
    conn.execute(
        "INSERT OR IGNORE INTO event_cursors(consumer, seq, updated) VALUES (?1, ?2, ?3)",
        &[FORUM_WAKE_CONSUMER.into(), int(head(conn)?), int(now_ms)],
    )?;
    Ok(conn
        .query(
            "SELECT seq FROM event_cursors WHERE consumer = ?1",
            &[FORUM_WAKE_CONSUMER.into()],
        )?
        .first()
        .map_or(0, |row| row.get_u64(0)))
}

/// What one pass over the log did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ForumWakePass {
    /// Events handled for the first time.
    pub handled: usize,
    /// Waiting Missions those events set due.
    pub missions: usize,
    /// Whether the log holds more after this pass.
    pub more: bool,
}

impl VaporStore {
    /// Records `forum.post.changed` for question posts under `host` from now on, or
    /// stops with `None`. Only the daemon turns it on, with `forum.wake_by_event`.
    /// Turning it on places the supervisor's cursor first, when it has none, so the
    /// supervisor reads every event recorded from here.
    pub fn record_forum_events(&self, host: Option<&str>, now_ms: u64) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if host.is_some() {
            guard.conn.with_tx(|conn| cursor(conn, now_ms))?;
        }
        guard.forum_events = host.map(str::to_owned);
        Ok(())
    }

    /// Handles the next page of `forum.post.changed` events after the supervisor's
    /// cursor: each answered question sets its waiting Missions due, as the SQL
    /// triggers do, and the cursor moves in the same transaction.
    // spec[impl event.log.atomic]
    pub fn mission_forum_wakes(&self, now_ms: u64) -> Result<ForumWakePass, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let from = cursor(conn, now_ms)?;
            let rows = conn.query(
                "SELECT seq, id, subject, data FROM events WHERE seq > ?1 \
                 AND type = 'forum.post.changed' AND source = 'daemon' AND trust = 'internal' \
                 ORDER BY seq LIMIT ?2",
                &[int(from), int(PAGE as u64)],
            )?;
            let mut pass = ForumWakePass::default();
            for row in &rows {
                let (seq, effect, subject) = (row.get_u64(0), row.get_string(1), row.get_string(2));
                let fresh = conn.execute(
                    "INSERT OR IGNORE INTO mission_forum_wakes(effect, post, seq, at) \
                     VALUES (?1, ?2, ?3, ?4)",
                    &[
                        effect.into(),
                        subject.as_str().into(),
                        int(seq),
                        int(now_ms),
                    ],
                )?;
                if fresh == 0 {
                    continue;
                }
                pass.handled += 1;
                let answered = row
                    .json(3)
                    .is_ok_and(|data: serde_json::Value| data["to_state"] == "answered");
                let post = subject
                    .strip_prefix(POST)
                    .and_then(|id| id.strip_prefix('/'));
                if let (true, Some(id)) = (answered, post) {
                    pass.missions += conn.execute(
                        "UPDATE mission_records SET due = affordable_at \
                         WHERE waiting_question = ?1 AND project = (SELECT project \
                         FROM plugin_forum__questions WHERE id = ?1 AND answer IS NOT NULL)",
                        &[id.into()],
                    )?;
                }
            }
            pass.more = rows.len() == PAGE;
            let to = match rows.last() {
                Some(last) if pass.more => last.get_u64(0),
                _ => head(conn)?.max(from),
            };
            // Rows for events retention removed go with them.
            conn.execute(
                "DELETE FROM mission_forum_wakes WHERE effect IN \
                 (SELECT effect FROM mission_forum_wakes WHERE seq <= ?1 LIMIT 200)",
                &[int(pruned_through(conn)?.min(from))],
            )?;
            if to != from {
                conn.execute(
                    "UPDATE event_cursors SET seq = ?1, updated = ?2 WHERE consumer = ?3",
                    &[int(to), int(now_ms), FORUM_WAKE_CONSUMER.into()],
                )?;
            }
            Ok(pass)
        })
    }

    /// At start: for each Mission of `host` waiting on an answered question whose
    /// answer the log has no `forum.post.changed` for (written by a build without the
    /// switch, or lost in a crash), records that event once, marked `reconciled`. Its
    /// id is the one the answer's own event has, so a later start records nothing
    /// again, even after retention removed the event. Returns how many it recorded.
    pub fn mission_forum_reconcile(&self, host: &str, now_ms: u64) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            // Place the cursor first, so a first start reads what this records.
            cursor(conn, now_ms)?;
            let waiting = conn.query(
                "SELECT DISTINCT q.id FROM mission_records AS m \
                 JOIN plugin_forum__questions AS q \
                 ON q.id = m.waiting_question AND q.project = m.project \
                 WHERE m.host = ?1 AND q.answer IS NOT NULL ORDER BY q.id",
                &[host.into()],
            )?;
            let mut recorded = 0;
            for row in &waiting {
                let id = row.get_string(0);
                let post = format!("{POST}/{id}");
                let known = conn.query(
                    "SELECT 1 FROM events WHERE subject = ?1 AND type = 'forum.post.changed' \
                     UNION ALL SELECT 1 FROM mission_forum_wakes WHERE post = ?1 LIMIT 1",
                    &[post.as_str().into()],
                )?;
                let Some(q) = question(conn, &id)?.filter(|_| known.is_empty()) else {
                    continue;
                };
                if record_change(conn, host, &q, None, true, now_ms)?.is_some() {
                    recorded += 1;
                }
            }
            Ok(recorded)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use vapor_proto::ForumQuestionAudience;
    use vapor_proto::missions::*;

    const HOST: &str = "test-host";

    fn temp_db(label: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vapor-forum-wake-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("vapor.db")
    }

    /// Opens the store as a daemon does at start, with the switch `on` or off.
    fn start(path: &std::path::Path, on: bool) -> VaporStore {
        let db = VaporStore::open(path, HOST).unwrap();
        db.record_forum_events(on.then_some(HOST), 1_000).unwrap();
        db
    }

    /// A question asked in `project` and a Mission `id` waiting on its answer.
    fn waiting(db: &VaporStore, id: &str, text: &str) -> String {
        let q = db
            .forum_ask_question("vapor", ForumQuestionAudience::Owner, "agent", text, 1)
            .unwrap();
        let brief = MissionBrief {
            title: "Keep onboarding usable".into(),
            project: "vapor".into(),
            cwd: "/project".into(),
            instructions: "Inspect onboarding changes".into(),
            source_task_id: None,
            spare_capacity: None,
            work_class: WorkClass::Taste,
            daily_microfuel: 86400,
            capacity_microfuel: 30,
            estimate_microfuel: 20,
            wake: MissionWake::Question {
                question_id: q.id.clone(),
            },
        };
        let create = MissionCommand {
            request_id: format!("create-{id}"),
            mission_id: id.into(),
            host: HOST.into(),
            expected_revision: 0,
            action: MissionAction::Create { brief },
        };
        db.mission_command(HOST, &create, 100).unwrap();
        q.id
    }

    fn drop_sql_triggers(db: &VaporStore) {
        let guard = db.inner.lock().unwrap();
        guard
            .conn
            .exec_batch("DROP TRIGGER mission_forum_insert; DROP TRIGGER mission_forum_answer;")
            .unwrap();
    }

    /// The supervisor's tick: Forum wakes first, then every admission it can make.
    fn tick(db: &VaporStore) -> (ForumWakePass, usize) {
        let mut pass = ForumWakePass::default();
        loop {
            let next = db.mission_forum_wakes(5_000).unwrap();
            pass.handled += next.handled;
            pass.missions += next.missions;
            if !next.more {
                break;
            }
        }
        let mut runs = 0;
        while db.mission_admit(HOST, 500).unwrap().is_some() {
            runs += 1;
        }
        (pass, runs)
    }

    fn forum_events(db: &VaporStore) -> Vec<vapor_events::Event> {
        let filter = crate::events::EventFilter {
            event_type: Some("forum.post.changed".into()),
            subject: None,
        };
        db.events_after(HOST, 0, 100, &filter).unwrap().events
    }

    // An answer committed just before the daemon stopped wakes its Mission once
    // after the restart: with the SQL triggers in place, and with the event alone
    // (the answer written while they were missing, as after they are retired).
    // spec[verify event.log.atomic]
    #[test]
    fn an_answer_before_a_restart_wakes_its_mission_once() {
        for keep_triggers in [true, false] {
            let path = temp_db("restart");
            let db = start(&path, true);
            let q = waiting(&db, "m", "Keep the labels?");
            if !keep_triggers {
                drop_sql_triggers(&db);
            }
            db.forum_answer_question(&q, "owner", "yes", false, 2)
                .unwrap();
            assert_eq!(db.mission_next_due(HOST).unwrap().is_some(), keep_triggers);
            drop(db);

            let db = start(&path, true);
            assert_eq!(db.mission_forum_reconcile(HOST, 5_000).unwrap(), 0);
            let (pass, runs) = tick(&db);
            assert_eq!((pass.handled, pass.missions, runs), (1, 1, 1));
            assert_eq!(tick(&db), (ForumWakePass::default(), 0));
            // Handling the same event again, as after a cursor moved back, wakes
            // nothing: the effect is keyed by the event.
            db.inner
                .lock()
                .unwrap()
                .conn
                .execute("UPDATE event_cursors SET seq = 0", &[])
                .unwrap();
            assert_eq!(tick(&db), (ForumWakePass::default(), 0));
            let event = &forum_events(&db)[0];
            assert_eq!(
                event.data,
                serde_json::json!({"post": format!("post/{q}"), "kind": "question",
                    "from_state": "open", "to_state": "answered", "mission": "m"})
            );
            assert_eq!(event.refs.mission.as_deref(), Some("m"));
            drop(db);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    // With the switch off the store records no Forum event and the SQL trigger
    // wakes the Mission, as before the switch existed. Without the trigger,
    // nothing would.
    #[test]
    fn with_the_switch_off_the_sql_trigger_wakes_and_the_log_stays_unchanged() {
        for keep_triggers in [true, false] {
            let path = temp_db("off");
            let db = start(&path, false);
            let q = waiting(&db, "m", "Keep the labels?");
            if !keep_triggers {
                drop_sql_triggers(&db);
            }
            let head = db.event_head().unwrap();
            db.forum_answer_question(&q, "owner", "yes", false, 2)
                .unwrap();
            assert_eq!(db.event_head().unwrap(), head);
            drop(db);
            let db = start(&path, false);
            let mut runs = 0;
            while db.mission_admit(HOST, 500).unwrap().is_some() {
                runs += 1;
            }
            assert_eq!(runs, usize::from(keep_triggers));
            assert!(forum_events(&db).is_empty());
            drop(db);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    // Two answers to one question race: one wins and wakes its Mission once. Two
    // questions answered at once wake their two Missions.
    #[test]
    fn racing_answers_wake_each_mission_once() {
        let path = temp_db("race");
        let db = start(&path, true);
        let q1 = waiting(&db, "m1", "First?");
        let q2 = waiting(&db, "m2", "Second?");
        let barrier = Arc::new(Barrier::new(4));
        let workers = [&q1, &q1, &q2, &q2]
            .into_iter()
            .map(|q| {
                let (other, barrier, q) = (start(&path, true), barrier.clone(), q.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    other.forum_answer_question(&q, "owner", "yes", false, 2)
                })
            })
            .collect::<Vec<_>>();
        let answered = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(Result::is_ok)
            .count();
        assert_eq!(answered, 2);
        assert_eq!(forum_events(&db).len(), 2);
        let (pass, runs) = tick(&db);
        assert_eq!((pass.handled, pass.missions, runs), (2, 2, 2));
        assert_eq!(tick(&db), (ForumWakePass::default(), 0));
        drop(db);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    // An answer an older build wrote (no event) is recorded once at the next start
    // with the switch on, and never again: not at a second start, not after
    // retention removed the event and the supervisor's note of it.
    #[test]
    fn reconciliation_records_a_missing_answer_once_across_restarts() {
        let path = temp_db("reconcile");
        let db = start(&path, false);
        let q = waiting(&db, "m", "Keep the labels?");
        db.forum_answer_question(&q, "owner", "yes", false, 2)
            .unwrap();
        drop(db);

        let db = start(&path, true);
        assert_eq!(db.mission_forum_reconcile(HOST, 5_000).unwrap(), 1);
        let events = forum_events(&db);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data["reconciled"], true);
        assert_eq!(events[0].data["from_state"], serde_json::Value::Null);
        assert_eq!(db.mission_forum_wakes(5_000).unwrap().handled, 1);
        drop(db);

        // A crash before the Mission ran: it still waits, and its answer is known.
        let db = start(&path, true);
        assert_eq!(db.mission_forum_reconcile(HOST, 6_000).unwrap(), 0);
        db.inner
            .lock()
            .unwrap()
            .conn
            .exec_batch("DELETE FROM events; DELETE FROM mission_forum_wakes;")
            .unwrap();
        assert_eq!(db.mission_forum_reconcile(HOST, 6_000).unwrap(), 0);
        assert!(forum_events(&db).is_empty());
        assert_eq!(tick(&db), (ForumWakePass::default(), 1));
        drop(db);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    // The stored event holds no text of the question, the answer, or who wrote
    // either: every column of its row is searched for planted markers.
    // spec[verify event.content.no-prompt-text]
    #[test]
    fn a_stored_forum_event_holds_no_post_text() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.record_forum_events(Some(HOST), 1_000).unwrap();
        let q = waiting(&db, "m", "QUESTION-MARKER which color?");
        db.forum_answer_question(&q, "ANSWERER-MARKER", "ANSWER-MARKER lantern", true, 2)
            .unwrap();
        let rows = db
            .inner
            .lock()
            .unwrap()
            .conn
            .query(
                "SELECT * FROM events WHERE type = 'forum.post.changed'",
                &[],
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        let stored = format!("{:?}", rows[0].0);
        for marker in [
            "QUESTION-MARKER",
            "ANSWER-MARKER",
            "ANSWERER-MARKER",
            "lantern",
        ] {
            assert!(!stored.contains(marker), "{marker} in {stored}");
        }
    }

    // An answer that arrives from another device records the event as a local
    // answer does, once, and an unchanged copy of it records nothing.
    #[test]
    fn an_answer_synced_from_another_device_records_the_event() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.record_forum_events(Some(HOST), 1_000).unwrap();
        let q = waiting(&db, "m", "Keep the labels?");
        let change = |seq: i64, ms: u64| {
            serde_json::from_value::<vapor_proto::SyncChange>(serde_json::json!({
                "serverSeq": seq, "namespace": "plugin:forum", "table": "questions", "pk": q,
                "op": "upsert", "hlc": crate::HlcStamp::format(ms, 0, "000000000000000a"),
                "envelope": {"id": q, "project": "vapor", "audience": "owner", "author": "agent",
                    "question": "Keep the labels?", "answer": "yes", "answered_by": "owner",
                    "created_at_secs": 1, "updated_at_secs": 2}
            }))
            .unwrap()
        };
        db.apply_remote_changes(&[change(1, 9_000_000)], 1).unwrap();
        db.apply_remote_changes(&[change(2, 9_000_001)], 1).unwrap();
        let events = forum_events(&db);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data["from_state"], "open");
        assert_eq!(events[0].data["mission"], "m");
    }

    fn sql(db: &VaporStore, statement: &str) {
        db.inner.lock().unwrap().conn.exec_batch(statement).unwrap();
    }

    fn rows(db: &VaporStore, query: &str) -> Vec<String> {
        let guard = db.inner.lock().unwrap();
        let found = guard.conn.query(query, &[]).unwrap();
        found.iter().map(|row| format!("{:?}", row.0)).collect()
    }

    fn cursor_at(db: &VaporStore) -> u64 {
        let guard = db.inner.lock().unwrap();
        let found = guard
            .conn
            .query(
                "SELECT seq FROM event_cursors WHERE consumer = ?1",
                &[FORUM_WAKE_CONSUMER.into()],
            )
            .unwrap();
        found[0].get_u64(0)
    }

    /// A remote copy of `q` answered `answer` at clock `ms`.
    fn synced(q: &str, seq: i64, ms: u64, answer: &str) -> vapor_proto::SyncChange {
        serde_json::from_value(serde_json::json!({
            "serverSeq": seq, "namespace": "plugin:forum", "table": "questions", "pk": q,
            "op": "upsert", "hlc": crate::HlcStamp::format(ms, 0, "000000000000000a"),
            "envelope": {"id": q, "project": "vapor", "audience": "owner", "author": "agent",
                "question": "Keep the labels?", "answer": answer, "answered_by": "owner",
                "created_at_secs": 1, "updated_at_secs": 2}
        }))
        .unwrap()
    }

    // The event and the answer commit together: when recording the event fails, the
    // answer is not written either.
    // spec[verify event.log.atomic]
    #[test]
    fn the_answer_and_its_event_commit_or_roll_back_together() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.record_forum_events(Some(HOST), 1_000).unwrap();
        let q = waiting(&db, "m", "Keep the labels?");
        sql(
            &db,
            "CREATE TEMP TRIGGER refuse BEFORE INSERT ON events \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        );
        assert!(
            db.forum_answer_question(&q, "owner", "yes", false, 2)
                .is_err()
        );
        assert_eq!(
            db.forum_question("vapor", &q).unwrap().unwrap().answer,
            None
        );
        assert!(db.mission_next_due(HOST).unwrap().is_none());
        sql(&db, "DROP TRIGGER refuse;");
        db.forum_answer_question(&q, "owner", "yes", false, 2)
            .unwrap();
        assert_eq!(forum_events(&db).len(), 1);
    }

    // A pass moves the cursor to the log's head and keys each effect by the event's
    // id, one per change of answer even for one question. A pass that fails setting
    // a Mission due moves neither.
    #[test]
    fn a_pass_moves_the_cursor_and_keys_each_change_by_its_event() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.record_forum_events(Some(HOST), 1_000).unwrap();
        let q = waiting(&db, "m", "Keep the labels?");
        db.apply_remote_changes(&[synced(&q, 1, 9_000_000, "yes")], 1)
            .unwrap();
        // A second change of the same question, as another device's edit would be.
        sql(
            &db,
            &format!(
                "INSERT INTO events(id, source, type, class, time, received, host, subject, \
                 depth, trust, data) VALUES ('second', 'daemon', 'forum.post.changed', 'fact', \
                 1, 1, 'h', 'post/{q}', 0, 'internal', '{{\"to_state\":\"answered\"}}')"
            ),
        );
        let events = forum_events(&db);
        assert_eq!(events.len(), 2);
        sql(
            &db,
            "CREATE TEMP TRIGGER refuse BEFORE UPDATE ON mission_records \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        );
        let before = cursor_at(&db);
        assert!(db.mission_forum_wakes(5_000).is_err());
        assert_eq!(cursor_at(&db), before);
        assert!(rows(&db, "SELECT 1 FROM mission_forum_wakes").is_empty());
        sql(&db, "DROP TRIGGER refuse;");
        let pass = db.mission_forum_wakes(5_000).unwrap();
        assert_eq!((pass.handled, pass.more), (2, false));
        assert_eq!(cursor_at(&db), db.event_head().unwrap());
        let mut keys = rows(&db, "SELECT effect FROM mission_forum_wakes ORDER BY seq");
        let mut ids: Vec<_> = events
            .iter()
            .map(|e| format!("{:?}", [crate::SqlVal::from(e.id.as_str())]))
            .collect();
        keys.sort();
        ids.sort();
        assert_eq!(keys, ids);
        // An effect row retention removed does not bring back an event the cursor
        // passed, and a consumer placed afresh starts after the latest event.
        sql(&db, "DELETE FROM mission_forum_wakes;");
        assert_eq!(db.mission_forum_wakes(6_000).unwrap().handled, 0);
        sql(&db, "DELETE FROM event_cursors;");
        db.record_forum_events(Some(HOST), 7_000).unwrap();
        assert_eq!(cursor_at(&db), db.event_head().unwrap());
        assert_eq!(db.mission_forum_wakes(7_000).unwrap().handled, 0);
        // Recorded again at start, after retention removed it, the same change has
        // the id its live event had, so nothing is recorded twice.
        sql(&db, "DELETE FROM events; DELETE FROM mission_forum_wakes;");
        assert_eq!(db.mission_forum_reconcile(HOST, 8_000).unwrap(), 0);
    }

    // Past one page, a pass reports more and stops at the page's last event; the next
    // pass reads the rest.
    #[test]
    fn passes_page_through_the_log() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.record_forum_events(Some(HOST), 1_000).unwrap();
        for n in 0..=PAGE {
            let q = db
                .forum_ask_question("vapor", ForumQuestionAudience::Owner, "agent", "Next?", 1)
                .unwrap();
            db.forum_answer_question(&q.id, "owner", &n.to_string(), false, 2)
                .unwrap();
        }
        let events = forum_events(&db);
        let first = db.mission_forum_wakes(5_000).unwrap();
        assert_eq!((first.handled, first.more), (PAGE, true));
        assert_eq!(cursor_at(&db), events[PAGE - 1].seq);
        let second = db.mission_forum_wakes(5_000).unwrap();
        assert_eq!((second.handled, second.more), (1, false));
        assert_eq!(cursor_at(&db), db.event_head().unwrap());
    }

    // Only the daemon's own events wake: one a local program sent through the
    // legacy route is skipped.
    #[test]
    fn a_legacy_forum_event_wakes_nothing() {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.record_forum_events(Some(HOST), 1_000).unwrap();
        let q = waiting(&db, "m", "Keep the labels?");
        sql(
            &db,
            "DROP TRIGGER mission_forum_insert; DROP TRIGGER mission_forum_answer;",
        );
        sql(
            &db,
            &format!(
                "INSERT INTO events(id, source, type, class, time, received, host, subject, \
                 depth, trust, data) VALUES ('x', 'daemon', 'forum.post.changed', 'fact', 1, 1, \
                 'h', 'post/{q}', 0, 'legacy', '{{\"to_state\":\"answered\"}}')"
            ),
        );
        let pass = db.mission_forum_wakes(5_000).unwrap();
        assert_eq!((pass.handled, pass.missions), (0, 0));
    }
}
