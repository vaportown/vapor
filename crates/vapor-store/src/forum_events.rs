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
    use vapor_proto::ForumQuestionAudience;

    const HOST: &str = "test-host";

    fn forum_events(db: &VaporStore) -> Vec<vapor_events::Event> {
        let filter = crate::events::EventFilter {
            event_type: Some("forum.post.changed".into()),
            subject: None,
        };
        db.events_after(HOST, 0, 100, &filter).unwrap().events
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
}
