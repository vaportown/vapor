// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Landings and the session inbox in `vapor.db`.
//!
//! A landing is one pull request `vapord` watches until it merges: the row keeps
//! the reducer's state as JSON and when to read the forge next. The inbox holds
//! the one-line messages a session's wrapper claims, types at an empty prompt, and
//! settles. Both are host-local: neither feeds the replication outbox.

use vapor_proto::InboxSettle;

use super::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

/// A claim the wrapper has not settled after this long returns to the queue.
pub const INBOX_CLAIM_SECS: u64 = 120;
/// Messages older than this are deleted, whatever became of them.
pub const INBOX_KEEP_SECS: u64 = 7 * 24 * 60 * 60;
/// A wrapper session recorded as asking for its messages is forgotten after this
/// long. The daemon records each one again when it next starts and the session asks.
pub const INBOX_READER_KEEP_SECS: u64 = 90 * 24 * 60 * 60;

const LANDING_COLUMNS: &str = "id, host, repo, pr, url, merge, phase, head_sha, merge_sha, \
    state_json, created, updated, next_poll, cancel_requested";

/// Adds the `cancel_requested` column to a `landings` table made before it.
/// Another process opening the same file may add it first, between the check and
/// this: the column is there either way.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    match conn.exec_batch("ALTER TABLE landings ADD COLUMN cancel_requested INTEGER") {
        Err(err) if err.contains("duplicate column") => Ok(()),
        other => other,
    }
}
const INBOX_COLUMNS: &str = "id, session, wrapper_session, text, source, state, created, \
    claimed_at, settled_at, outcome";

/// One session record registered on a landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingSession {
    /// The session record's id.
    pub session: String,
    /// The wrapper session it ran as when it registered.
    pub wrapper_session: Option<String>,
    pub registered: u64,
}

/// One stored landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingRow {
    pub id: String,
    pub host: String,
    /// `owner/name`.
    pub repo: String,
    pub pr: u64,
    pub url: String,
    /// Whether to queue the merge. `false` once any registration asked to only watch.
    pub merge: bool,
    /// The wire name of the phase.
    pub phase: String,
    pub head_sha: Option<String>,
    /// The head commit a merge was last queued for.
    pub merge_sha: Option<String>,
    /// The reducer's state.
    pub state_json: String,
    pub created: u64,
    pub updated: u64,
    /// When to read the forge next. `None` once the landing is over.
    pub next_poll: Option<u64>,
    /// When a cancel was accepted that the daemon has yet to carry out. Kept
    /// here and not in memory, so a daemon started again carries it out.
    pub cancel_requested: Option<u64>,
    /// The registered session records, the newest last.
    pub sessions: Vec<LandingSession>,
}

/// A registration: the landing to create when the pull request has none running.
#[derive(Debug, Clone, Copy)]
pub struct NewLanding<'a> {
    /// The id a created landing takes. A pull request already being landed keeps its own.
    pub id: &'a str,
    pub host: &'a str,
    pub repo: &'a str,
    pub pr: u64,
    pub url: &'a str,
    pub merge: bool,
    pub phase: &'a str,
    pub state_json: &'a str,
    /// The session record that asked, and the wrapper session it runs as.
    pub session: Option<(&'a str, Option<&'a str>)>,
}

/// What one step of a landing leaves to store.
#[derive(Debug, Clone, Copy)]
pub struct LandingSave<'a> {
    pub id: &'a str,
    pub phase: &'a str,
    pub head_sha: Option<&'a str>,
    pub merge_sha: Option<&'a str>,
    pub state_json: &'a str,
    /// `None` ends the landing: it is never due again.
    pub next_poll: Option<u64>,
}

/// A message to hold for a session.
#[derive(Debug, Clone, Copy)]
pub struct InboxPut<'a> {
    /// The sender's key. A second message under it is dropped.
    pub id: &'a str,
    /// The session record the message is for.
    pub session: &'a str,
    /// The wrapper session that will type it.
    pub wrapper_session: &'a str,
    pub text: &'a str,
    /// Who sent it, such as `landing`.
    pub source: &'a str,
}

/// One stored message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxRow {
    pub id: String,
    pub session: String,
    pub wrapper_session: String,
    pub text: String,
    pub source: String,
    /// `queued`, `claimed`, `delivered`, or `failed`.
    pub state: String,
    pub created: u64,
    pub claimed_at: Option<u64>,
    pub settled_at: Option<u64>,
    pub outcome: Option<String>,
}

fn opt_u64(row: &SqlRow, idx: usize) -> Option<u64> {
    row.0
        .get(idx)
        .and_then(SqlVal::as_i64)
        .map(|v| v.max(0) as u64)
}

fn opt(value: Option<u64>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn opt_text(value: Option<&str>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

fn landing_row(conn: &SqliteConn, row: &SqlRow) -> Result<LandingRow, String> {
    let id = row.get_string(0);
    let sessions = conn
        .query(
            "SELECT session, wrapper_session, registered FROM landing_sessions \
             WHERE landing_id = ?1 ORDER BY registered, session",
            &[id.as_str().into()],
        )?
        .iter()
        .map(|s| LandingSession {
            session: s.get_string(0),
            wrapper_session: s.get_opt_string(1),
            registered: s.get_u64(2),
        })
        .collect();
    Ok(LandingRow {
        id,
        host: row.get_string(1),
        repo: row.get_string(2),
        pr: row.get_u64(3),
        url: row.get_string(4),
        merge: row.get_i64(5) != 0,
        phase: row.get_string(6),
        head_sha: row.get_opt_string(7),
        merge_sha: row.get_opt_string(8),
        state_json: row.get_string(9),
        created: row.get_u64(10),
        updated: row.get_u64(11),
        next_poll: opt_u64(row, 12),
        cancel_requested: opt_u64(row, 13),
        sessions,
    })
}

fn landing_rows(
    conn: &SqliteConn,
    tail: &str,
    params: &[SqlVal],
) -> Result<Vec<LandingRow>, String> {
    conn.query(
        &format!("SELECT {LANDING_COLUMNS} FROM landings {tail}"),
        params,
    )?
    .iter()
    .map(|row| landing_row(conn, row))
    .collect()
}

fn inbox_row(row: &SqlRow) -> InboxRow {
    InboxRow {
        id: row.get_string(0),
        session: row.get_string(1),
        wrapper_session: row.get_string(2),
        text: row.get_string(3),
        source: row.get_string(4),
        state: row.get_string(5),
        created: row.get_u64(6),
        claimed_at: opt_u64(row, 7),
        settled_at: opt_u64(row, 8),
        outcome: row.get_opt_string(9),
    }
}

impl VaporStore {
    /// Registers a session on the landing of one pull request and returns the
    /// landing with whether it was created.
    ///
    /// A pull request that is being landed keeps its landing: the session joins it,
    /// and it is due at once. It queues the merge only while every registration
    /// asked for that: one that asks to only watch makes it watch only for good.
    /// A landing that is over is replaced by a new one under `new.id`, with only
    /// this session.
    ///
    /// Fails for a running landing with a cancel that waits to be carried out;
    /// [`Self::landing_join`] tells that case apart.
    pub fn landing_register(
        &self,
        new: &NewLanding<'_>,
        now: u64,
    ) -> Result<(LandingRow, bool), String> {
        self.landing_join(new, now)?
            .ok_or_else(|| "the landing of this pull request is being cancelled".to_owned())
    }

    /// [`Self::landing_register`], with `None` and nothing changed when the pull
    /// request's running landing has a cancel that waits to be carried out. The
    /// cancel wins: nothing joins that landing. Decided in the transaction that
    /// registers, so a cancel stored at the same moment is not missed.
    pub fn landing_join(
        &self,
        new: &NewLanding<'_>,
        now: u64,
    ) -> Result<Option<(LandingRow, bool)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let key: [SqlVal; 3] = [new.host.into(), new.repo.into(), new.pr.into()];
            let existing = conn.query(
                "SELECT id, next_poll IS NOT NULL, cancel_requested IS NOT NULL FROM landings \
                 WHERE host = ?1 AND repo = ?2 AND pr = ?3",
                &key,
            )?;
            let running = existing.first().filter(|row| row.get_i64(1) != 0);
            if running.is_some_and(|row| row.get_i64(2) != 0) {
                return Ok(None);
            }
            let (id, created) = match running {
                Some(row) => {
                    let id = row.get_string(0);
                    conn.execute(
                        "UPDATE landings SET merge = MIN(merge, ?2), updated = ?3, next_poll = ?3 \
                         WHERE id = ?1",
                        &[id.as_str().into(), new.merge.into(), now.into()],
                    )?;
                    (id, false)
                }
                None => {
                    if let Some(over) = existing.first() {
                        let old = over.get_string(0);
                        conn.execute(
                            "DELETE FROM landing_sessions WHERE landing_id = ?1",
                            &[old.as_str().into()],
                        )?;
                        conn.execute("DELETE FROM landings WHERE id = ?1", &[old.into()])?;
                    }
                    conn.execute(
                        "INSERT INTO landings (id, host, repo, pr, url, merge, phase, state_json, \
                         created, updated, next_poll) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)",
                        &[
                            new.id.into(),
                            new.host.into(),
                            new.repo.into(),
                            new.pr.into(),
                            new.url.into(),
                            new.merge.into(),
                            new.phase.into(),
                            new.state_json.into(),
                            now.into(),
                        ],
                    )?;
                    (new.id.to_owned(), true)
                }
            };
            if let Some((session, wrapper)) = new.session {
                conn.execute(
                    "INSERT INTO landing_sessions (landing_id, session, wrapper_session, registered) \
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT(landing_id, session) DO UPDATE SET \
                     wrapper_session = excluded.wrapper_session, registered = excluded.registered",
                    &[
                        id.as_str().into(),
                        session.into(),
                        opt_text(wrapper),
                        now.into(),
                    ],
                )?;
            }
            let row = landing_rows(conn, "WHERE id = ?1", &[id.into()])?
                .pop()
                .ok_or("the registered landing is missing")?;
            Ok(Some((row, created)))
        })
    }

    /// The landings of `host` whose next poll is at or before `now`, the longest
    /// overdue first, at most `limit`.
    pub fn landing_due(
        &self,
        host: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<LandingRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        landing_rows(
            &guard.conn,
            "WHERE host = ?1 AND next_poll IS NOT NULL AND next_poll <= ?2 \
             ORDER BY next_poll, id LIMIT ?3",
            &[host.into(), now.into(), (limit as u64).into()],
        )
    }

    /// Stores what a step left. Returns `false` when the landing is gone.
    pub fn landing_save(&self, save: &LandingSave<'_>, now: u64) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = guard.conn.execute(
            "UPDATE landings SET phase = ?2, head_sha = ?3, merge_sha = ?4, state_json = ?5, \
             next_poll = ?6, updated = ?7 WHERE id = ?1",
            &[
                save.id.into(),
                save.phase.into(),
                opt_text(save.head_sha),
                opt_text(save.merge_sha),
                save.state_json.into(),
                opt(save.next_poll),
                now.into(),
            ],
        )?;
        Ok(changed > 0)
    }

    /// Records a cancel of a running landing for the daemon to carry out, and
    /// makes the landing due at `now`. Returns `false` for a landing that is over
    /// or gone. [`Self::landing_save`] leaves the record alone, so a step that is
    /// stored while the cancel waits does not lose it.
    pub fn landing_cancel(&self, id: &str, now: u64) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = guard.conn.execute(
            "UPDATE landings SET cancel_requested = COALESCE(cancel_requested, ?2), \
             next_poll = ?2 WHERE id = ?1 AND next_poll IS NOT NULL",
            &[id.into(), now.into()],
        )?;
        Ok(changed > 0)
    }

    /// Records the head commit a merge is about to be queued for, or was last
    /// queued for, apart from a step. Returns `false` when the landing is gone.
    pub fn landing_merge_sha(&self, id: &str, merge_sha: Option<&str>) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = guard.conn.execute(
            "UPDATE landings SET merge_sha = ?2 WHERE id = ?1",
            &[id.into(), opt_text(merge_sha)],
        )?;
        Ok(changed > 0)
    }

    /// When the next landing of `host` is due, or `None` when none is running.
    pub fn landing_next_due(&self, host: &str) -> Result<Option<u64>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT MIN(next_poll) FROM landings WHERE host = ?1 AND next_poll IS NOT NULL",
            &[host.into()],
        )?;
        Ok(rows.first().and_then(|row| opt_u64(row, 0)))
    }

    /// The landings of `host`, running or over, the newest first, at most `limit`.
    pub fn landings(&self, host: &str, limit: usize) -> Result<Vec<LandingRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        landing_rows(
            &guard.conn,
            "WHERE host = ?1 ORDER BY created DESC, id LIMIT ?2",
            &[host.into(), (limit as u64).into()],
        )
    }

    /// Deletes the landings of `host` that were over before `before`, with their
    /// registrations, and returns their ids. A running landing is never deleted.
    pub fn landing_prune(&self, host: &str, before: u64) -> Result<Vec<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let over: [SqlVal; 2] = [host.into(), before.into()];
            let ids: Vec<String> = conn
                .query(
                    "SELECT id FROM landings \
                     WHERE host = ?1 AND next_poll IS NULL AND updated < ?2 ORDER BY id",
                    &over,
                )?
                .iter()
                .map(|row| row.get_string(0))
                .collect();
            for id in &ids {
                conn.execute(
                    "DELETE FROM landing_sessions WHERE landing_id = ?1",
                    &[id.as_str().into()],
                )?;
                conn.execute("DELETE FROM landings WHERE id = ?1", &[id.as_str().into()])?;
            }
            Ok(ids)
        })
    }

    /// One landing by id.
    pub fn landing(&self, id: &str) -> Result<Option<LandingRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(landing_rows(&guard.conn, "WHERE id = ?1", &[id.into()])?.pop())
    }

    /// Deletes a landing and its registrations. Returns whether it was there.
    /// Messages already queued for its sessions stay.
    pub fn landing_remove(&self, id: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            conn.execute(
                "DELETE FROM landing_sessions WHERE landing_id = ?1",
                &[id.into()],
            )?;
            Ok(conn.execute("DELETE FROM landings WHERE id = ?1", &[id.into()])? > 0)
        })
    }

    /// Queues a message. Returns `false`, storing nothing, when a message was
    /// already stored under `put.id`, whatever became of it. Also deletes messages
    /// older than [`INBOX_KEEP_SECS`].
    pub fn inbox_put(&self, put: &InboxPut<'_>, now: u64) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            conn.execute(
                "DELETE FROM session_inbox WHERE created < ?1",
                &[now.saturating_sub(INBOX_KEEP_SECS).into()],
            )?;
            let added = conn.execute(
                "INSERT OR IGNORE INTO session_inbox (id, session, wrapper_session, text, source, \
                 state, created) VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)",
                &[
                    put.id.into(),
                    put.session.into(),
                    put.wrapper_session.into(),
                    put.text.into(),
                    put.source.into(),
                    now.into(),
                ],
            )?;
            Ok(added > 0)
        })
    }

    /// Claims the oldest queued message of a wrapper session and returns its id
    /// and text.
    ///
    /// A wrapper types one message at a time: while it holds a claim it gets
    /// nothing more. A claim not settled within [`INBOX_CLAIM_SECS`] returns to
    /// the queue first, so a wrapper that died mid-delivery is asked again.
    pub fn inbox_claim(
        &self,
        wrapper_session: &str,
        now: u64,
    ) -> Result<Option<(String, String)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            conn.execute(
                "UPDATE session_inbox SET state = 'queued', claimed_at = NULL \
                 WHERE wrapper_session = ?1 AND state = 'claimed' AND claimed_at <= ?2",
                &[
                    wrapper_session.into(),
                    SqlVal::Int(now as i64 - INBOX_CLAIM_SECS as i64),
                ],
            )?;
            let waiting = conn.query(
                "SELECT id, text, state FROM session_inbox \
                 WHERE wrapper_session = ?1 AND state IN ('queued', 'claimed') \
                 ORDER BY state = 'queued', created, rowid LIMIT 1",
                &[wrapper_session.into()],
            )?;
            let Some(row) = waiting.first().filter(|row| row.get_string(2) == "queued") else {
                return Ok(None);
            };
            let id = row.get_string(0);
            conn.execute(
                "UPDATE session_inbox SET state = 'claimed', claimed_at = ?2 WHERE id = ?1",
                &[id.as_str().into(), now.into()],
            )?;
            Ok(Some((id, row.get_string(1))))
        })
    }

    /// Records what became of a message its wrapper session claimed: `delivered`
    /// for [`InboxSettle::SENT`], the one outcome in which the session received it,
    /// and `failed` for any other, [`InboxSettle::LEFT_IN_EDITOR`] included: a
    /// message that sits unsent in the composer has reached nobody. The outcome is
    /// kept beside the state. Returns `false` when that session has no such message
    /// waiting. A claim that timed out can still be settled, so a slow wrapper
    /// does not type its message twice.
    pub fn inbox_settle(
        &self,
        wrapper_session: &str,
        id: &str,
        outcome: &str,
        now: u64,
    ) -> Result<bool, String> {
        let state = if outcome == InboxSettle::SENT {
            "delivered"
        } else {
            "failed"
        };
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = guard.conn.execute(
            "UPDATE session_inbox SET state = ?3, outcome = ?4, settled_at = ?5 \
             WHERE id = ?1 AND wrapper_session = ?2 AND state IN ('queued', 'claimed')",
            &[
                id.into(),
                wrapper_session.into(),
                state.into(),
                outcome.into(),
                now.into(),
            ],
        )?;
        Ok(changed > 0)
    }

    /// Records that a wrapper session asks for its messages, and forgets those
    /// last recorded more than [`INBOX_READER_KEEP_SECS`] ago.
    pub fn inbox_reader_put(&self, wrapper_session: &str, now: u64) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            conn.execute(
                "DELETE FROM session_inbox_readers WHERE seen < ?1",
                &[now.saturating_sub(INBOX_READER_KEEP_SECS).into()],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO session_inbox_readers (wrapper_session, seen) \
                 VALUES (?1, ?2)",
                &[wrapper_session.into(), now.into()],
            )?;
            Ok(())
        })
    }

    /// Whether a wrapper session was recorded as asking for its messages.
    pub fn inbox_reader(&self, wrapper_session: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT 1 FROM session_inbox_readers WHERE wrapper_session = ?1",
            &[wrapper_session.into()],
        )?;
        Ok(!rows.is_empty())
    }

    /// Every stored message for one session record, the oldest first.
    pub fn inbox(&self, session: &str) -> Result<Vec<InboxRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                &format!(
                    "SELECT {INBOX_COLUMNS} FROM session_inbox WHERE session = ?1 \
                     ORDER BY created, rowid"
                ),
                &[session.into()],
            )?
            .iter()
            .map(inbox_row)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "0123456789abcdef";

    fn new<'a>(id: &'a str, pr: u64, session: &'a str) -> NewLanding<'a> {
        NewLanding {
            id,
            host: HOST,
            repo: "o/r",
            pr,
            url: "https://github.com/o/r/pull/84",
            merge: true,
            phase: "checking",
            state_json: "{}",
            session: Some((session, Some("wrapper-1"))),
        }
    }

    fn save<'a>(id: &'a str, phase: &'a str, next_poll: Option<u64>) -> LandingSave<'a> {
        LandingSave {
            id,
            phase,
            head_sha: Some("aaa1"),
            merge_sha: None,
            state_json: r#"{"n":1}"#,
            next_poll,
        }
    }

    fn put<'a>(id: &'a str, text: &'a str) -> InboxPut<'a> {
        InboxPut {
            id,
            session: "record-1",
            wrapper_session: "wrapper-1",
            text,
            source: "landing",
        }
    }

    #[test]
    fn registering_creates_joins_and_replaces_a_finished_landing() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let (row, created) = store
            .landing_register(&new("l1", 84, "record-1"), 100)
            .unwrap();
        assert!(created);
        assert_eq!((row.id.as_str(), row.pr, row.merge), ("l1", 84, true));
        assert_eq!((row.created, row.next_poll), (100, Some(100)));
        assert_eq!(row.sessions.len(), 1);
        assert_eq!(
            row.sessions[0].wrapper_session.as_deref(),
            Some("wrapper-1")
        );

        // A second session joins the same landing, keeps its id and state, and its
        // watch-only choice applies.
        assert!(
            store
                .landing_save(&save("l1", "failed", Some(500)), 110)
                .unwrap()
        );
        let second = NewLanding {
            merge: false,
            session: Some(("record-2", None)),
            ..new("ignored", 84, "")
        };
        let (row, created) = store.landing_register(&second, 120).unwrap();
        assert!(!created);
        assert_eq!((row.id.as_str(), row.phase.as_str()), ("l1", "failed"));
        assert_eq!(row.state_json, r#"{"n":1}"#);
        assert_eq!(
            (row.merge, row.next_poll, row.created),
            (false, Some(120), 100)
        );
        let sessions: Vec<&str> = row.sessions.iter().map(|s| s.session.as_str()).collect();
        assert_eq!(sessions, ["record-1", "record-2"]);
        // The same session again moves to the end as the newest, once.
        let (row, _) = store
            .landing_register(&new("ignored", 84, "record-1"), 130)
            .unwrap();
        let sessions: Vec<&str> = row.sessions.iter().map(|s| s.session.as_str()).collect();
        assert_eq!(sessions, ["record-2", "record-1"]);
        // That registration asked to merge: a landing that only watches stays so.
        assert!(!row.merge);

        // Another pull request, and the same one on another host, are their own.
        assert!(
            store
                .landing_register(&new("l2", 85, "record-1"), 140)
                .unwrap()
                .1
        );
        let elsewhere = NewLanding {
            host: "other",
            ..new("l3", 84, "record-9")
        };
        assert!(store.landing_register(&elsewhere, 150).unwrap().1);
        assert_eq!(store.landings(HOST, 10).unwrap().len(), 2);
        assert_eq!(store.landings("other", 10).unwrap().len(), 1);

        // Once over, the next registration starts a new landing under a new id.
        assert!(
            store
                .landing_save(&save("l1", "merged", None), 160)
                .unwrap()
        );
        let (row, created) = store
            .landing_register(&new("l4", 84, "record-5"), 170)
            .unwrap();
        assert!(created);
        assert_eq!((row.id.as_str(), row.phase.as_str()), ("l4", "checking"));
        assert_eq!((row.head_sha, row.created), (None, 170));
        assert_eq!(row.sessions.len(), 1);
        assert_eq!(store.landing("l1").unwrap(), None);
        // A pull request number the forge cannot have is refused by the table.
        assert!(
            store
                .landing_register(&new("l5", 0, "record-1"), 180)
                .is_err()
        );
    }

    #[test]
    fn due_landings_come_longest_overdue_first_and_finished_ones_never() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        assert_eq!(store.landing_next_due(HOST).unwrap(), None);
        for (id, pr) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
            store
                .landing_register(&new(id, pr, "record-1"), 100)
                .unwrap();
        }
        store
            .landing_save(&save("a", "checking", Some(300)), 100)
            .unwrap();
        store
            .landing_save(&save("b", "checking", Some(200)), 100)
            .unwrap();
        store.landing_save(&save("c", "merged", None), 100).unwrap();
        store
            .landing_save(&save("d", "checking", Some(900)), 100)
            .unwrap();
        let ids = |now, limit| -> Vec<String> {
            let due = store.landing_due(HOST, now, limit).unwrap();
            due.into_iter().map(|row| row.id).collect()
        };
        assert!(ids(199, 10).is_empty());
        assert_eq!(ids(200, 10), ["b"]);
        assert_eq!(ids(5_000, 10), ["b", "a", "d"]);
        assert_eq!(ids(5_000, 2), ["b", "a"]);
        assert!(store.landing_due("other", 5_000, 10).unwrap().is_empty());
        assert_eq!(store.landing_next_due(HOST).unwrap(), Some(200));

        let stored = store.landing("a").unwrap().unwrap();
        assert_eq!(stored.head_sha.as_deref(), Some("aaa1"));
        assert_eq!((stored.updated, stored.merge_sha), (100, None));
        // Saving a landing that was removed changes nothing.
        assert!(store.landing_remove("b").unwrap());
        assert!(!store.landing_remove("b").unwrap());
        assert!(
            !store
                .landing_save(&save("b", "checking", Some(1)), 100)
                .unwrap()
        );
        assert_eq!(store.landing_next_due(HOST).unwrap(), Some(300));
        assert_eq!(store.landings(HOST, 10).unwrap().len(), 3);
        assert_eq!(store.landings(HOST, 2).unwrap().len(), 2);

        // Only landings that ended before the horizon are pruned, on their host.
        assert!(store.landing_prune(HOST, 100).unwrap().is_empty());
        assert!(store.landing_prune("other", 5_000).unwrap().is_empty());
        assert_eq!(store.landing_prune(HOST, 101).unwrap(), ["c"]);
        assert!(store.landing("c").unwrap().is_none());
        let left: Vec<String> = store
            .landings(HOST, 10)
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&"a".to_owned()) && left.contains(&"d".to_owned()));
    }

    #[test]
    fn a_message_is_stored_once_per_key_and_typed_one_at_a_time() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        assert_eq!(store.inbox_claim("wrapper-1", 100).unwrap(), None);
        assert!(store.inbox_put(&put("k/1", "first"), 100).unwrap());
        assert!(!store.inbox_put(&put("k/1", "again"), 101).unwrap());
        assert!(store.inbox_put(&put("k/2", "second"), 100).unwrap());
        // Another wrapper session sees none of it.
        assert_eq!(store.inbox_claim("wrapper-2", 105).unwrap(), None);

        let first = store.inbox_claim("wrapper-1", 105).unwrap();
        assert_eq!(first, Some(("k/1".to_owned(), "first".to_owned())));
        // While one is claimed, the next waits.
        assert_eq!(store.inbox_claim("wrapper-1", 110).unwrap(), None);
        // Only the claiming session settles it.
        assert!(!store.inbox_settle("wrapper-2", "k/1", "sent", 111).unwrap());
        assert!(store.inbox_settle("wrapper-1", "k/1", "sent", 112).unwrap());
        assert!(!store.inbox_settle("wrapper-1", "k/1", "sent", 113).unwrap());
        let second = store.inbox_claim("wrapper-1", 115).unwrap();
        assert_eq!(second, Some(("k/2".to_owned(), "second".to_owned())));
        assert!(
            store
                .inbox_settle("wrapper-1", "k/2", "session ended", 116)
                .unwrap()
        );
        assert_eq!(store.inbox_claim("wrapper-1", 120).unwrap(), None);

        let rows = store.inbox("record-1").unwrap();
        let seen: Vec<(&str, &str, Option<&str>)> = rows
            .iter()
            .map(|r| (r.id.as_str(), r.state.as_str(), r.outcome.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("k/1", "delivered", Some("sent")),
                ("k/2", "failed", Some("session ended")),
            ]
        );
        assert_eq!(
            (rows[0].claimed_at, rows[0].settled_at),
            (Some(105), Some(112))
        );
        // A settled key stays taken: the same event is never sent again.
        assert!(!store.inbox_put(&put("k/1", "first"), 200).unwrap());
        assert!(store.inbox_put(&put("k/3", "third"), 200).unwrap());
        assert!(
            store
                .inbox_settle("wrapper-1", "k/3", "left_in_editor", 201)
                .unwrap()
        );
        // Typed and never submitted is not a delivery, and neither is any outcome a
        // wrapper reports for a message it gave up.
        let third = &store.inbox("record-1").unwrap()[2];
        assert_eq!(
            (third.state.as_str(), third.outcome.as_deref()),
            ("failed", Some("left_in_editor"))
        );
        for (n, outcome) in ["session_ended", "write_failed", "empty", "unconfirmed"]
            .into_iter()
            .enumerate()
        {
            let key = format!("gave-up/{n}");
            assert!(store.inbox_put(&put(&key, "text"), 300).unwrap());
            let claimed = store.inbox_claim("wrapper-1", 301).unwrap().unwrap();
            assert_eq!(claimed.0, key);
            assert!(store.inbox_settle("wrapper-1", &key, outcome, 302).unwrap());
            let rows = store.inbox("record-1").unwrap();
            let row = rows.iter().find(|r| r.id == key).unwrap();
            assert_eq!(
                (row.state.as_str(), row.outcome.as_deref()),
                ("failed", Some(outcome))
            );
        }
    }

    #[test]
    fn an_unsettled_claim_returns_to_the_queue_after_two_minutes() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("k/1", "first"), 100).unwrap();
        store.inbox_put(&put("k/2", "second"), 101).unwrap();
        assert!(store.inbox_claim("wrapper-1", 200).unwrap().is_some());
        assert_eq!(
            store
                .inbox_claim("wrapper-1", 200 + INBOX_CLAIM_SECS - 1)
                .unwrap(),
            None
        );
        // The wrapper never settled: the same message, before the one behind it.
        let again = store
            .inbox_claim("wrapper-1", 200 + INBOX_CLAIM_SECS)
            .unwrap();
        assert_eq!(again.unwrap().0, "k/1");
        // A clock before the epoch's first two minutes never underflows.
        assert_eq!(store.inbox_claim("wrapper-1", 0).unwrap(), None);

        // Its claim timed out and nobody claimed it since: a late settle still counts.
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("k/1", "first"), 100).unwrap();
        store.inbox_claim("wrapper-1", 200).unwrap();
        store.inbox_put(&put("k/2", "second"), 400).unwrap();
        assert!(store.inbox_settle("wrapper-1", "k/1", "sent", 500).unwrap());
        assert_eq!(
            store.inbox_claim("wrapper-1", 500).unwrap().unwrap().0,
            "k/2"
        );
    }

    #[test]
    fn old_messages_are_deleted_when_a_new_one_arrives() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store.inbox_put(&put("old/settled", "a"), 100).unwrap();
        store.inbox_claim("wrapper-1", 100).unwrap();
        store
            .inbox_settle("wrapper-1", "old/settled", "sent", 100)
            .unwrap();
        store.inbox_put(&put("old/queued", "b"), 100).unwrap();
        store.inbox_put(&put("kept", "c"), 200).unwrap();
        assert_eq!(store.inbox("record-1").unwrap().len(), 3);
        store
            .inbox_put(&put("new", "d"), 199 + INBOX_KEEP_SECS)
            .unwrap();
        let ids: Vec<String> = store
            .inbox("record-1")
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["kept", "new"]);
    }

    #[test]
    fn a_cancel_is_stored_until_the_landing_ends_and_a_step_does_not_lose_it() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        store
            .landing_register(&new("l1", 84, "record-1"), 100)
            .unwrap();
        store
            .landing_save(&save("l1", "merging", Some(500)), 110)
            .unwrap();
        assert_eq!(store.landing("l1").unwrap().unwrap().cancel_requested, None);
        assert!(store.landing_cancel("l1", 200).unwrap());
        // Asked twice: the first time stands, and the landing is due again.
        assert!(store.landing_cancel("l1", 300).unwrap());
        let row = store.landing("l1").unwrap().unwrap();
        assert_eq!(
            (row.cancel_requested, row.next_poll),
            (Some(200), Some(300))
        );
        // A step stored meanwhile keeps the cancel, and the merge it recorded
        // apart from the step is the step's to keep or replace.
        assert!(store.landing_merge_sha("l1", Some("bbb2")).unwrap());
        store
            .landing_save(&save("l1", "merging", Some(900)), 310)
            .unwrap();
        let row = store.landing("l1").unwrap().unwrap();
        assert_eq!((row.cancel_requested, row.merge_sha), (Some(200), None));
        // The cancel wins over a registration: nothing joins, nothing changes.
        let before = store.landing("l1").unwrap();
        assert_eq!(
            store.landing_join(&new("l2", 84, "record-2"), 330).unwrap(),
            None
        );
        assert!(
            store
                .landing_register(&new("l2", 84, "record-2"), 330)
                .is_err()
        );
        assert_eq!(store.landing("l1").unwrap(), before);
        // Over: nothing is left to cancel, and the pull request has none running.
        store
            .landing_save(&save("l1", "abandoned", None), 320)
            .unwrap();
        assert!(!store.landing_cancel("l1", 400).unwrap());
        assert!(!store.landing_cancel("unknown", 400).unwrap());
        assert!(!store.landing_merge_sha("unknown", None).unwrap());
        // A landing that is over is replaced as before.
        let (row, created) = store
            .landing_join(&new("l2", 84, "record-2"), 410)
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.id.as_str(), created, row.cancel_requested),
            ("l2", true, None)
        );
        // The column is added once, however often the file is opened.
        let guard = store.inner.lock().unwrap();
        migrate(&guard.conn).unwrap();
        migrate(&guard.conn).unwrap();
    }

    #[test]
    fn a_wrapper_session_that_asked_for_messages_is_remembered() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        assert!(!store.inbox_reader("wrapper-1").unwrap());
        store.inbox_reader_put("wrapper-1", 100).unwrap();
        store.inbox_reader_put("wrapper-1", 200).unwrap();
        assert!(store.inbox_reader("wrapper-1").unwrap());
        assert!(!store.inbox_reader("wrapper-2").unwrap());
        // A later put forgets the ones last recorded long before it.
        store
            .inbox_reader_put("wrapper-2", 201 + INBOX_READER_KEEP_SECS)
            .unwrap();
        assert!(!store.inbox_reader("wrapper-1").unwrap());
        assert!(store.inbox_reader("wrapper-2").unwrap());
    }

    #[test]
    fn landings_and_messages_survive_reopening_the_file() {
        let dir = std::env::temp_dir().join(format!("vapor-store-landings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("vapor.db");
        {
            let store = VaporStore::open(&path, HOST).unwrap();
            store
                .landing_register(&new("l1", 84, "record-1"), 100)
                .unwrap();
            let mut step = save("l1", "merging", Some(160));
            step.merge_sha = Some("aaa1");
            assert!(store.landing_save(&step, 140).unwrap());
            store.inbox_put(&put("k/1", "first"), 100).unwrap();
            store.inbox_put(&put("k/2", "second"), 101).unwrap();
            assert!(store.inbox_claim("wrapper-1", 150).unwrap().is_some());
        }
        // Opening twice more runs the table script again and keeps every row.
        for _ in 0..2 {
            let store = VaporStore::open(&path, HOST).unwrap();
            let row = store.landing("l1").unwrap().unwrap();
            assert_eq!((row.phase.as_str(), row.next_poll), ("merging", Some(160)));
            assert_eq!(row.merge_sha.as_deref(), Some("aaa1"));
            assert_eq!(row.state_json, r#"{"n":1}"#);
            assert_eq!(row.sessions[0].session, "record-1");
            assert_eq!(store.landing_due(HOST, 160, 4).unwrap().len(), 1);
            // The claim made before the restart still holds, then times out.
            assert_eq!(store.inbox_claim("wrapper-1", 160).unwrap(), None);
            assert!(!store.inbox_put(&put("k/1", "first"), 160).unwrap());
        }
        let store = VaporStore::open(&path, HOST).unwrap();
        let again = store
            .inbox_claim("wrapper-1", 150 + INBOX_CLAIM_SECS)
            .unwrap();
        assert_eq!(again.unwrap().0, "k/1");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
