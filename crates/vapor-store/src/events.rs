// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon's event log in `vapor.db`: append, page by cursor, prune, and the
//! latest state per subject that reconciliation compares with.

use super::VaporStore;
use crate::locks::{Mutex, MutexGuard};
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};
use std::collections::BTreeMap;
use std::sync::{Arc, TryLockError};
use std::time::{Duration, Instant};
use vapor_events::{
    Append, Event, EventType, Page, Recorded, Refs, Retention, Subject, Timestamp, Trust, gap_after,
};

const PRUNED_KEY: &str = "events_pruned_through";
const LOG_ID_KEY: &str = "events_log_id";
/// How long the store waits for another connection's lock outside an append that
/// names its own limit.
const DEFAULT_BUSY: Duration = Duration::from_secs(5);
/// How many rows one retention transaction removes, so a writer waiting on the
/// store's lock never waits on one large delete. A delete touches every index, and
/// its commit can run SQLite's WAL checkpoint: at 2,000 rows a batch held the store
/// for about 36 ms on Apple silicon, at 200 a concurrent append waited at most 30 ms.
pub const PRUNE_BATCH: u64 = 200;
/// The state events reconciliation reads. Retention keeps the newest `updated` row
/// of each subject below its watermark, where pages never reach it, so an unchanged
/// harness or session is not "corrected" at the next start.
const KEPT_STATE: &str =
    "('harness.updated', 'harness.removed', 'session.updated', 'session.removed')";
const COLUMNS: &str = "seq, id, source, type, time, received, host, subject, session, mission, \
    harness, project, cause, depth, trust, verified, data";

/// A change of a harness, as the log has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessChange {
    pub event_type: String,
    pub at_secs: u64,
    /// The session that made it, or nothing when it was the person. Empty for a session
    /// without a record.
    pub session: Option<String>,
}

/// The time a bounded wait reads, and how it pauses between tries. The daemon
/// uses [`SystemClock`]; a test gives its own, so a deadline is checked without
/// reading the wall clock.
pub trait WaitClock: Send + Sync {
    fn now(&self) -> Instant;
    fn pause(&self, step: Duration);
}

/// The wall clock: [`Instant::now`] and a thread sleep.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl WaitClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn pause(&self, step: Duration) {
        std::thread::sleep(step);
    }
}

/// The moment a wait gives up, on a clock. One deadline can bound several waits
/// in a row: each gets what the ones before it left.
#[derive(Clone)]
pub struct Deadline {
    at: Instant,
    clock: Arc<dyn WaitClock>,
}

impl std::fmt::Debug for Deadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deadline").field("at", &self.at).finish()
    }
}

impl Deadline {
    /// `wait` from now on `clock`.
    pub fn after(clock: Arc<dyn WaitClock>, wait: Duration) -> Self {
        let at = clock.now() + wait;
        Self { at, clock }
    }

    /// `wait` from now on the wall clock.
    pub fn system(wait: Duration) -> Self {
        Self::after(Arc::new(SystemClock), wait)
    }

    /// What is left before the deadline; zero once it has passed.
    pub fn left(&self) -> Duration {
        self.at.saturating_duration_since(self.clock.now())
    }
}

/// Which events a page holds. Empty fields match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    /// An exact type, or a prefix when it ends with `.` (`session.`).
    pub event_type: Option<String>,
    pub subject: Option<String>,
}

fn int(value: u64) -> SqlVal {
    SqlVal::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

fn text(value: Option<&str>) -> SqlVal {
    value.map_or(SqlVal::Null, SqlVal::from)
}

pub(crate) fn head(conn: &SqliteConn) -> Result<u64, String> {
    Ok(conn
        .query("SELECT seq FROM sqlite_sequence WHERE name='events'", &[])?
        .first()
        .map_or(0, |row| row.get_u64(0)))
}

fn log_id(conn: &SqliteConn) -> Result<String, String> {
    Ok(conn
        .query(
            "SELECT value FROM _vapor_meta WHERE key=?1",
            &[LOG_ID_KEY.into()],
        )?
        .first()
        .and_then(|row| row.get_opt_string(0))
        .unwrap_or_default())
}

pub(crate) fn pruned_through(conn: &SqliteConn) -> Result<u64, String> {
    Ok(conn
        .query(
            "SELECT value FROM _vapor_meta WHERE key=?1",
            &[PRUNED_KEY.into()],
        )?
        .first()
        .and_then(|row| row.get_opt_string(0))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0))
}

fn decode(row: &SqlRow) -> Result<Event, String> {
    let opt = |idx| row.get_opt_string(idx);
    let trust = row.get_string(14);
    Ok(Event {
        seq: row.get_u64(0),
        id: row.get_string(1),
        source: row.get_string(2),
        event_type: EventType::parse(&row.get_string(3))?,
        time: Timestamp::from_millis(row.get_u64(4)),
        received: Timestamp::from_millis(row.get_u64(5)),
        host: row.get_string(6),
        subject: Subject::parse(&row.get_string(7))?,
        refs: Refs {
            session: opt(8),
            mission: opt(9),
            harness: opt(10),
            project: opt(11),
        },
        cause: match row.0.get(12) {
            Some(SqlVal::Int(seq)) => Some((*seq).max(0) as u64),
            _ => None,
        },
        depth: u32::try_from(row.get_i64(13)).unwrap_or(0),
        trust: Trust::parse(&trust).ok_or_else(|| format!("stored trust mark {trust:?}"))?,
        verified: opt(15),
        data: row
            .json(16)
            .map_err(|e| format!("stored event data: {e}"))?,
    })
}

pub(crate) fn insert(
    conn: &SqliteConn,
    append: &Append,
    data: &str,
) -> Result<Option<Event>, String> {
    if let Some(id) = &append.id {
        let fresh = conn.execute_cached(
            "INSERT OR IGNORE INTO event_ids(source, id, seen) VALUES (?1, ?2, ?3)",
            &[
                append.source.as_str().into(),
                id.as_str().into(),
                int(append.received.millis()),
            ],
        )?;
        if fresh == 0 {
            return Ok(None);
        }
    }
    conn.execute_cached(
        "INSERT INTO events(id, source, type, class, time, received, host, subject, \
         session, mission, harness, project, cause, depth, trust, verified, data) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        &[
            text(append.id.as_deref()),
            append.source.as_str().into(),
            append.event_type.as_str().into(),
            append.class.as_str().into(),
            int(append.time.millis()),
            int(append.received.millis()),
            append.host.as_str().into(),
            append.subject.to_string().into(),
            text(append.refs.session.as_deref()),
            text(append.refs.mission.as_deref()),
            text(append.refs.harness.as_deref()),
            text(append.refs.project.as_deref()),
            append.cause.map_or(SqlVal::Null, int),
            SqlVal::Int(i64::from(append.depth)),
            append.trust.as_str().into(),
            SqlVal::Null,
            data.into(),
        ],
    )?;
    // An event the daemon records without a producer id is named by its
    // position, which AUTOINCREMENT never hands out twice.
    if append.id.is_none() {
        conn.execute_cached(
            "UPDATE events SET id = CAST(seq AS TEXT) WHERE seq = last_insert_rowid() AND id IS NULL",
            &[],
        )?;
    }
    let row = conn.query_cached(
        &format!("SELECT {COLUMNS} FROM events WHERE seq = last_insert_rowid()"),
        &[],
    )?;
    row.first().map(decode).transpose()
}

impl VaporStore {
    /// Appends one event and returns it with its position, or `None` when an event
    /// with the same source and id is already recorded (or was, before retention).
    ///
    /// Positions are assigned under the store's lock and committed in that order, so
    /// a reader that asks after any position never misses a later commit with a
    /// smaller position.
    pub fn append_event(&self, append: &Append) -> Result<Option<Event>, String> {
        let mut appended = self.append_events(std::slice::from_ref(append), None)?;
        Ok(appended.pop().flatten())
    }

    /// Appends events in one transaction, all or none, and returns each with its
    /// position (`None` for a repeated producer id).
    ///
    /// `busy_timeout` bounds how long the append waits, in all: for this store's own
    /// lock, which other work holds while it waits up to five seconds on another
    /// process, and then for the database's write lock. Past it the append fails and
    /// records nothing.
    pub fn append_events(
        &self,
        appends: &[Append],
        busy_timeout: Option<Duration>,
    ) -> Result<Vec<Option<Event>>, String> {
        self.append_events_until(appends, busy_timeout.map(Deadline::system).as_ref())
    }

    /// [`Self::append_events`], giving up at `deadline` when there is one.
    pub fn append_events_until(
        &self,
        appends: &[Append],
        deadline: Option<&Deadline>,
    ) -> Result<Vec<Option<Event>>, String> {
        let mut rows = Vec::with_capacity(appends.len());
        for append in appends {
            append.check()?;
            rows.push(serde_json::to_string(&append.data).map_err(|e| e.to_string())?);
        }
        let guard = match deadline {
            None => self.inner.lock().unwrap_or_else(|e| e.into_inner()),
            Some(deadline) => {
                let guard = lock_until(&self.inner, deadline)?;
                guard
                    .conn
                    .set_busy_timeout(deadline.left().max(Duration::from_millis(1)))?;
                guard
            }
        };
        let result = guard.conn.with_tx(|conn| {
            appends
                .iter()
                .zip(&rows)
                .map(|(append, data)| insert(conn, append, data))
                .collect()
        });
        if deadline.is_some() {
            guard.conn.set_busy_timeout(DEFAULT_BUSY)?;
        }
        result
    }

    /// Whether an event with this source and id was recorded, including one that
    /// retention has removed since.
    pub fn event_id_known(&self, source: &str, id: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(!guard
            .conn
            .query(
                "SELECT 1 FROM event_ids WHERE source = ?1 AND id = ?2",
                &[source.into(), id.into()],
            )?
            .is_empty())
    }

    /// Whether this host retains an authenticated answer from the wrapper for this
    /// request. The subject index restricts the read to one approval's reports.
    pub fn has_approval_answer(
        &self,
        host: &str,
        wrapper: &str,
        approval: &str,
    ) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(!guard
            .conn
            .query(
                "SELECT 1 FROM events WHERE subject=?1 AND host=?2 AND type='approval.decided'
             AND source='daemon' AND trust='internal'
             AND json_extract(data,'$.wrapper_session')=?3 AND json_extract(data,'$.approval_id')=?4
             AND json_extract(data,'$.state') IN ('answered','approved') LIMIT 1",
                &[
                    format!("approval/{approval}").into(),
                    host.into(),
                    wrapper.into(),
                    approval.into(),
                ],
            )?
            .is_empty())
    }

    /// Returns retained events after `after`, in position order, at most `limit`.
    ///
    /// When retention removed positions after `after`, the page names that gap and
    /// starts after it.
    pub fn events_after(
        &self,
        host: &str,
        after: u64,
        limit: usize,
        filter: &EventFilter,
    ) -> Result<Page, String> {
        let limit = limit.clamp(1, vapor_events::MAX_PAGE);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let conn = &guard.conn;
        let head = head(conn)?;
        let gap = gap_after(after, pruned_through(conn)?);
        let start = gap.map_or(after, |gap| gap.to);
        let mut sql = format!("SELECT {COLUMNS} FROM events WHERE seq > ?1");
        let mut params = vec![int(start)];
        if let Some(event_type) = filter.event_type.as_deref() {
            if let Some(prefix) = event_type.strip_suffix('.') {
                // A prefix match on dotted names: `session.` matches `session.ended`.
                params.push(format!("{prefix}.").into());
                params.push(format!("{prefix}/").into());
                sql.push_str(&format!(
                    " AND type >= ?{} AND type < ?{}",
                    params.len() - 1,
                    params.len()
                ));
            } else {
                params.push(event_type.into());
                sql.push_str(&format!(" AND type = ?{}", params.len()));
            }
        }
        if let Some(subject) = filter.subject.as_deref() {
            params.push(subject.into());
            sql.push_str(&format!(" AND subject = ?{}", params.len()));
        }
        params.push(SqlVal::Int(limit as i64));
        sql.push_str(&format!(" ORDER BY seq LIMIT ?{}", params.len()));
        let events = conn
            .query(&sql, &params)?
            .iter()
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        let next = if events.len() == limit {
            events.last().map_or(start, |event| event.seq)
        } else {
            head.max(start)
        };
        Ok(Page {
            host: host.to_owned(),
            log: log_id(conn)?,
            events,
            next,
            head,
            gap,
        })
    }

    /// The type, subject, and cause of the event at `seq`, or `None` when retention
    /// removed it. The trigger evaluator walks cause chains with it.
    pub fn event_link(&self, seq: u64) -> Result<Option<(String, String, Option<u64>)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT type, subject, cause FROM events WHERE seq = ?1",
            &[int(seq)],
        )?;
        Ok(rows.first().map(|row| {
            let cause = row
                .0
                .get(2)
                .and_then(SqlVal::as_i64)
                .map(|c| c.max(0) as u64);
            (row.get_string(0), row.get_string(1), cause)
        }))
    }

    /// The latest position recorded.
    pub fn event_head(&self) -> Result<u64, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        head(&guard.conn)
    }

    /// The identity of this log, made when the database was created.
    pub fn event_log_id(&self) -> Result<String, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        log_id(&guard.conn)
    }

    /// For each subject, the latest retained event whose type is one of `types`.
    pub fn latest_events_by_subject(
        &self,
        types: &[&str],
    ) -> Result<BTreeMap<String, Recorded>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let marks = (1..=types.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let params: Vec<SqlVal> = types.iter().map(|t| (*t).into()).collect();
        let rows = guard.conn.query(
            &format!(
                "SELECT subject, type, data FROM events WHERE seq IN \
                 (SELECT MAX(seq) FROM events WHERE type IN ({marks}) GROUP BY subject)"
            ),
            &params,
        )?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.get_string(0),
                    Recorded {
                        event_type: row.get_string(1),
                        data: row.json(2).map_err(|e| format!("stored event data: {e}"))?,
                    },
                ))
            })
            .collect()
    }

    /// The newest event of these types about each harness, by the harness's ID.
    pub fn newest_harness_changes(
        &self,
        types: &[&str],
    ) -> Result<BTreeMap<String, HarnessChange>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let marks = vec!["?"; types.len()].join(",");
        let params: Vec<SqlVal> = types.iter().map(|t| (*t).into()).collect();
        let rows = guard.conn.query(
            &format!(
                "SELECT harness, type, time / 1000,
                        CASE json_extract(data, '$.by') WHEN 'session'
                        THEN COALESCE(session, '') END
                 FROM events WHERE harness IS NOT NULL AND seq IN
                 (SELECT MAX(seq) FROM events WHERE type IN ({marks}) GROUP BY harness)"
            ),
            &params,
        )?;
        let change = |row: &SqlRow| HarnessChange {
            event_type: row.get_string(1),
            at_secs: row.get_u64(2),
            session: row.get_opt_string(3),
        };
        Ok(rows.iter().map(|r| (r.get_string(0), change(r))).collect())
    }

    /// Removes the oldest events beyond `policy` and returns how many it removed.
    ///
    /// Retention moves a watermark first and records it, so a reader whose position
    /// is older learns of the removal as one gap, and pages never read below it. Rows
    /// below the watermark are then deleted in transactions of at most
    /// [`PRUNE_BATCH`] rows, releasing the store between them. The newest
    /// `harness.updated` or `session.updated` of each subject stays below the
    /// watermark for reconciliation at start.
    pub fn prune_events(&self, policy: Retention, now_ms: u64) -> Result<u64, String> {
        self.prune(policy, now_ms, &|| false)
            .map(|(removed, _)| removed)
    }

    /// [`Self::prune_events`] that stops between batches once `stop` says so, as when
    /// the daemon shuts down. The watermark has moved already, so readers see the same
    /// gap; the rows left below it go at the next run.
    pub fn prune_events_until(
        &self,
        policy: Retention,
        now_ms: u64,
        stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        self.prune(policy, now_ms, stop).map(|(removed, _)| removed)
    }

    /// Prunes and returns how many rows went and in how many transactions.
    fn prune(
        &self,
        policy: Retention,
        now_ms: u64,
        stop: &dyn Fn() -> bool,
    ) -> Result<(u64, u64), String> {
        let through = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.conn.with_tx(|conn| {
                let head = head(conn)?;
                let previous = pruned_through(conn)?;
                let aged = conn
                    .query(
                        "SELECT MAX(seq) FROM events WHERE received < ?1",
                        &[int(now_ms.saturating_sub(policy.max_age_ms))],
                    )?
                    .first()
                    .and_then(|row| row.0.first().and_then(SqlVal::as_i64))
                    .map(|seq| seq.max(0) as u64);
                let through = policy.prune_through(aged, head, previous);
                if through > previous {
                    conn.execute(
                        "INSERT INTO _vapor_meta(key, value) VALUES (?1, ?2) \
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        &[PRUNED_KEY.into(), through.to_string().into()],
                    )?;
                }
                Ok(through)
            })?
        };
        // The newest state row of each subject below the watermark stays: an
        // `*.updated` row with no later state row for its subject. The test reads the
        // `events_state` index, so it costs one probe per row, whatever else the
        // subject recorded. Below an earlier watermark only kept rows remain, one per
        // subject; each is looked at again, since a newer state row frees it.
        let mut removed = 0;
        let mut batches = 0;
        let mut from = 0u64;
        loop {
            let (batch, next) = {
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.conn.with_tx(|conn| {
                    let last = conn
                        .query(
                            "SELECT MAX(seq) FROM (SELECT seq FROM events \
                             WHERE seq > ?1 AND seq <= ?2 ORDER BY seq LIMIT ?3)",
                            &[int(from), int(through), int(PRUNE_BATCH)],
                        )?
                        .first()
                        .and_then(seq_of);
                    let Some(last) = last else {
                        return Ok((0, None));
                    };
                    let gone = conn.execute(&prune_batch_sql(), &[int(from), int(last)])? as u64;
                    Ok((gone, (last < through).then_some(last)))
                })?
            };
            removed += batch;
            batches += 1;
            let Some(next) = next else {
                return Ok((removed, batches));
            };
            if stop() {
                return Ok((removed, batches));
            }
            from = next;
            // The store's lock is not fair: leave a gap a waiting append can use.
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Removes the producer ids of `source` that start with `prefix` and were first
    /// seen before `before_ms`, in transactions of at most [`PRUNE_BATCH`] rows with a
    /// gap between them, and returns how many went. `stop` ends the run between
    /// batches. Other producers' ids, other ids of `source`, and the id of an event the
    /// log still holds stay.
    ///
    /// The daemon prunes its wrapper reports' ids this way once they are older than
    /// the log keeps events: a wrapper repeats a report within seconds, never weeks.
    pub fn prune_event_ids_until(
        &self,
        source: &str,
        prefix: &str,
        before_ms: u64,
        stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        // Every id with the prefix sorts in [prefix, end): `end` is the prefix with its
        // last byte raised by one.
        let Some(last) = prefix.chars().last() else {
            return Err("a producer id prefix is never empty".into());
        };
        let end = char::from_u32(last as u32 + 1)
            .map(|next| format!("{}{next}", &prefix[..prefix.len() - last.len_utf8()]))
            .ok_or("a producer id prefix ends in a character with no successor")?;
        let mut removed = 0;
        // Each batch visits the next PRUNE_BATCH ids after the last one it visited,
        // so ids it keeps (fresh ones, or ones the log holds) are read once per
        // run, never again by each later batch.
        let mut after: Option<String> = None;
        loop {
            let (gone, visited, last) = {
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.conn.with_tx(|conn| {
                    let rows = conn.query(
                        "SELECT id FROM event_ids WHERE source = ?1 AND id >= ?2 AND id < ?3 \
                         AND (?4 IS NULL OR id > ?4) ORDER BY id LIMIT ?5",
                        &[
                            source.into(),
                            prefix.into(),
                            end.as_str().into(),
                            after.as_deref().map_or(SqlVal::Null, SqlVal::from),
                            int(PRUNE_BATCH),
                        ],
                    )?;
                    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
                        return Ok((0, 0, None));
                    };
                    let (first, last) = (first.get_string(0), last.get_string(0));
                    let gone = conn.execute(
                        "DELETE FROM event_ids WHERE source = ?1 AND id >= ?2 AND id <= ?3 \
                         AND seen < ?4 AND NOT EXISTS (SELECT 1 FROM events \
                           WHERE events.source = ?1 AND events.id = event_ids.id)",
                        &[
                            source.into(),
                            first.as_str().into(),
                            last.as_str().into(),
                            int(before_ms),
                        ],
                    )? as u64;
                    Ok::<_, String>((gone, rows.len() as u64, Some(last)))
                })?
            };
            #[cfg(test)]
            VISITED.with(|v| v.borrow_mut().push(visited));
            removed += gone;
            after = last;
            if visited < PRUNE_BATCH || stop() {
                return Ok(removed);
            }
            // The store's lock is not fair: leave a gap a waiting append can use.
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many ids each batch of `prune_event_ids_until` read, for tests.
    static VISITED: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// One retention batch: removes the rows in `(?1, ?2]` except the newest state row of
/// each subject.
fn prune_batch_sql() -> String {
    format!(
        "DELETE FROM events WHERE seq > ?1 AND seq <= ?2 AND NOT \
         (type IN {KEPT_STATE} AND type LIKE '%.updated' AND NOT EXISTS \
         (SELECT 1 FROM events AS later INDEXED BY events_state \
         WHERE later.subject = events.subject AND later.seq > events.seq \
         AND later.type IN {KEPT_STATE}))"
    )
}

fn seq_of(row: &SqlRow) -> Option<u64> {
    row.0
        .first()
        .and_then(SqlVal::as_i64)
        .map(|seq| seq.max(0) as u64)
}

/// Takes the store's lock, giving up at `deadline`.
pub(crate) fn lock_until<'a, T>(
    lock: &'a Mutex<T>,
    deadline: &Deadline,
) -> Result<MutexGuard<'a, T>, String> {
    loop {
        match lock.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if !deadline.left().is_zero() => {
                deadline.clock.pause(Duration::from_micros(200));
            }
            Err(TryLockError::WouldBlock) => {
                return Err("the store is busy with other work".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use vapor_events::{Draft, Origin, Retention};

    fn draft(event_type: &'static str, id: &str, n: u64) -> Draft {
        Draft {
            event_type,
            subject: Subject::new("harness", id).unwrap(),
            refs: Refs {
                harness: Some(id.into()),
                ..Refs::default()
            },
            time: None,
            data: json!({ "n": n }),
        }
    }

    fn append(store: &VaporStore, n: u64, at_ms: u64) -> Event {
        let append = Append::built_in(
            draft("harness.updated", "claude:work", n),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(at_ms),
        )
        .unwrap();
        store.append_event(&append).unwrap().expect("appended")
    }

    fn temp_db(label: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vapor-events-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("vapor.db")
    }

    #[test]
    fn appends_take_increasing_positions_and_read_back_in_order() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let first = append(&store, 1, 10);
        let second = append(&store, 2, 20);
        assert_eq!((first.seq, second.seq), (1, 2));
        assert_eq!(first.id, "1", "a daemon event is named by its position");
        assert_eq!(first.trust, Trust::Internal);
        let page = store
            .events_after("h", 0, 10, &EventFilter::default())
            .unwrap();
        assert_eq!(page.events, vec![first.clone(), second.clone()]);
        assert_eq!((page.next, page.head, page.gap), (2, 2, None));
        page.check(0, 10).unwrap();
        let page = store
            .events_after("h", 1, 10, &EventFilter::default())
            .unwrap();
        assert_eq!(page.events, vec![second]);
    }

    #[test]
    fn a_repeated_producer_id_is_recorded_once_even_after_pruning() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let mut keyed = Append::built_in(
            draft("harness.usage.observed", "a", 1),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(1),
        )
        .unwrap();
        keyed.id = Some("change-7".into());
        keyed.source = "trail/t1".into();
        let first = store
            .append_event(&keyed)
            .unwrap()
            .expect("first is recorded");
        assert_eq!(first.id, "change-7");
        assert_eq!(store.append_event(&keyed).unwrap(), None);
        keyed.source = "trail/t2".into();
        assert!(
            store.append_event(&keyed).unwrap().is_some(),
            "ids are unique within a source"
        );
        keyed.source = "trail/t1".into();
        let removed = store
            .prune_events(
                Retention {
                    max_age_ms: 0,
                    max_rows: 0,
                },
                10,
            )
            .unwrap();
        assert_eq!(removed, 2);
        assert_eq!(store.append_event(&keyed).unwrap(), None);
    }

    // Report ids older than the cut go, in batches, and nothing else does: a recent
    // report id, another id of the daemon's, and another producer's id with the same
    // prefix stay. A pruned id no longer stops its producer id from being recorded.
    #[test]
    fn old_report_ids_are_pruned_and_other_ids_are_kept() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let keyed = |source: &str, id: &str, at_ms: u64| {
            let mut append = Append::built_in(
                draft("harness.usage.observed", "a", 1),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(at_ms),
            )
            .unwrap();
            append.id = Some(id.into());
            append.source = source.into();
            append
        };
        let old: Vec<Append> = (0..PRUNE_BATCH + 5)
            .map(|n| keyed("daemon", &format!("report/s1/r{n}"), 10))
            .collect();
        store.append_events(&old, None).unwrap();
        for append in [
            keyed("daemon", "report/s1/new", 1_000),
            keyed("daemon", "reporter-7", 10),
            keyed("daemon", "change-7", 10),
            keyed("trail/t1", "report/s1/r0", 10),
            keyed("daemon", "report/s1/held", 10),
        ] {
            store.append_event(&append).unwrap().expect("recorded");
        }
        // The log keeps only the newest event, whose id is old but stays with it.
        let newest = Retention {
            max_age_ms: u64::MAX,
            max_rows: 1,
        };
        store.prune_events(newest, 20).unwrap();
        let ids = || -> Vec<(String, String)> {
            let guard = store.inner.lock().unwrap();
            guard
                .conn
                .query("SELECT source, id FROM event_ids ORDER BY source, id", &[])
                .unwrap()
                .iter()
                .map(|row| (row.get_string(0), row.get_string(1)))
                .filter(|(_, id)| !id.starts_with("report/s1/r") || id == "report/s1/r0")
                .collect()
        };
        let stops = std::cell::Cell::new(0);
        let first = store
            .prune_event_ids_until("daemon", "report/", 500, &|| {
                stops.set(stops.get() + 1);
                true
            })
            .unwrap();
        // The first batch visits the kept `held` and `new` and 198 old ids.
        assert_eq!(
            (first, stops.get()),
            (PRUNE_BATCH - 2, 1),
            "stops between batches"
        );
        let rest = store
            .prune_event_ids_until("daemon", "report/", 500, &|| false)
            .unwrap();
        assert_eq!(rest, 7);
        assert_eq!(
            ids(),
            [
                ("daemon", "change-7"),
                ("daemon", "report/s1/held"),
                ("daemon", "report/s1/new"),
                ("daemon", "reporter-7"),
                ("trail/t1", "report/s1/r0"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        assert!(
            store
                .append_event(&keyed("daemon", "report/s1/r3", 600))
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .append_event(&keyed("daemon", "report/s1/new", 600))
                .unwrap()
                .is_none()
        );
    }

    // Fresh ids that sort before old ones are read once per run, not once per
    // batch: each batch visits at most PRUNE_BATCH ids after the last one the batch
    // before visited, so a batch costs the same however many fresh ids there are.
    #[test]
    fn a_batch_of_report_id_pruning_never_rereads_the_ids_it_keeps() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let keyed = |id: String, at_ms: u64| {
            let mut append = Append::built_in(
                draft("harness.usage.observed", "a", 1),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(at_ms),
            )
            .unwrap();
            append.id = Some(id);
            append
        };
        let fresh = PRUNE_BATCH * 5;
        let mut all: Vec<Append> = (0..fresh)
            .map(|n| keyed(format!("report/a/{n:05}"), 1_000))
            .collect();
        all.extend((0..5).map(|n| keyed(format!("report/b/{n}"), 10)));
        store.append_events(&all, None).unwrap();
        let newest = Retention {
            max_age_ms: u64::MAX,
            max_rows: 1,
        };
        store.prune_events(newest, 20).unwrap();
        VISITED.with(|v| v.borrow_mut().clear());
        let batches = std::cell::Cell::new(0);
        let removed = store
            .prune_event_ids_until("daemon", "report/", 500, &|| {
                batches.set(batches.get() + 1);
                assert!(batches.get() <= 6, "a batch read the kept ids again");
                false
            })
            .unwrap();
        assert_eq!(
            removed, 4,
            "the newest event, kept in the log, keeps its id"
        );
        let visited = VISITED.with(|v| v.borrow().clone());
        assert!(visited.iter().all(|n| *n <= PRUNE_BATCH), "{visited:?}");
        assert_eq!(visited.iter().sum::<u64>(), fresh + 5, "each id read once");
    }

    #[test]
    fn filters_select_by_exact_type_prefix_and_subject_and_still_advance() {
        let store = VaporStore::open_in_memory("h").unwrap();
        append(&store, 1, 1);
        let usage = Append::built_in(
            draft("harness.usage.observed", "claude:work", 2),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(2),
        )
        .unwrap();
        store.append_event(&usage).unwrap();
        let session = Append::built_in(
            Draft {
                event_type: "session.removed",
                subject: Subject::new("session", "t1").unwrap(),
                refs: Refs::default(),
                time: None,
                data: json!({}),
            },
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(3),
        )
        .unwrap();
        store.append_event(&session).unwrap();
        let seqs = |filter: EventFilter| {
            let page = store.events_after("h", 0, 10, &filter).unwrap();
            assert_eq!(page.next, 3, "a filtered page still advances to the head");
            page.events.iter().map(|e| e.seq).collect::<Vec<_>>()
        };
        let by_type = |t: &str| EventFilter {
            event_type: Some(t.into()),
            subject: None,
        };
        assert_eq!(seqs(by_type("harness.updated")), vec![1]);
        assert_eq!(seqs(by_type("harness.")), vec![1, 2]);
        assert_eq!(seqs(by_type("session.")), vec![3]);
        assert_eq!(seqs(by_type("harnes.")), Vec::<u64>::new());
        assert_eq!(
            seqs(EventFilter {
                event_type: None,
                subject: Some("session/t1".into()),
            }),
            vec![3]
        );
    }

    #[test]
    fn retention_removes_old_events_and_readers_behind_it_see_one_gap() {
        let store = VaporStore::open_in_memory("h").unwrap();
        for n in 1..=5 {
            append(&store, n, n * 1000);
        }
        let policy = Retention {
            max_age_ms: 2500,
            max_rows: 100,
        };
        // At 5,000 ms the events received before 2,500 ms are older than the limit.
        assert_eq!(store.prune_events(policy, 5000).unwrap(), 2);
        assert_eq!(store.prune_events(policy, 5000).unwrap(), 0);
        let page = store
            .events_after("h", 0, 10, &EventFilter::default())
            .unwrap();
        assert_eq!(page.gap, Some(vapor_events::Gap { from: 1, to: 2 }));
        assert_eq!(
            page.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        page.check(0, 10).unwrap();
        let caught_up = store
            .events_after("h", 2, 10, &EventFilter::default())
            .unwrap();
        assert_eq!(caught_up.gap, None);
        // The row limit prunes too, and positions are never reused.
        let rows = Retention {
            max_age_ms: u64::MAX,
            max_rows: 1,
        };
        assert_eq!(store.prune_events(rows, 5000).unwrap(), 2);
        assert_eq!(append(&store, 6, 6000).seq, 6);
    }

    #[test]
    fn the_latest_state_per_subject_is_what_reconciliation_reads() {
        let store = VaporStore::open_in_memory("h").unwrap();
        append(&store, 1, 1);
        append(&store, 2, 2);
        let latest = store
            .latest_events_by_subject(&["harness.updated", "harness.removed"])
            .unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest["harness/claude:work"].data, json!({ "n": 2 }));
    }

    #[test]
    fn the_newest_change_of_a_harness_says_who_made_it() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let change = |event_type, id: &str, by: &str, session: Option<&str>| {
            let mut draft = Draft {
                event_type,
                data: json!({ "by": by }),
                ..draft(event_type, id, 0)
            };
            draft.refs.session = session.map(Into::into);
            let at = Timestamp::from_millis(5_000);
            let event = Append::built_in(draft, "h", Origin::INTERNAL, at).unwrap();
            store.append_event(&event).unwrap();
        };
        change("harness.held", "claude:a", "person", None);
        change("harness.held", "claude:b", "session", Some("s-1"));
        change("harness.released", "claude:c", "session", None);
        change("harness.released", "claude:a", "person", None);
        append(&store, 1, 9);
        let newest = store.newest_harness_changes(&["harness.held", "harness.released"]);
        let is = |event_type: &str, session: Option<&str>| HarnessChange {
            event_type: event_type.into(),
            at_secs: 5,
            session: session.map(Into::into),
        };
        let expected = BTreeMap::from([
            ("claude:a".to_owned(), is("harness.released", None)),
            ("claude:b".to_owned(), is("harness.held", Some("s-1"))),
            ("claude:c".to_owned(), is("harness.released", Some(""))),
        ]);
        assert_eq!(newest.unwrap(), expected);
    }

    // Retention keeps the newest `updated` row of each subject below its watermark,
    // where no page reaches it, so reconciliation still sees an unchanged harness.
    #[test]
    fn retention_keeps_the_newest_state_of_each_subject_out_of_sight() {
        let store = VaporStore::open_in_memory("h").unwrap();
        append(&store, 1, 1);
        append(&store, 2, 2);
        let removed_harness = Append::built_in(
            Draft {
                event_type: "harness.removed",
                ..draft("harness.removed", "gone", 0)
            },
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(3),
        )
        .unwrap();
        store.append_event(&removed_harness).unwrap();
        for n in 4..=6 {
            let usage = Append::built_in(
                draft("harness.usage.observed", "claude:work", n),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(n),
            )
            .unwrap();
            store.append_event(&usage).unwrap();
        }
        let all = Retention {
            max_age_ms: 0,
            max_rows: 0,
        };
        assert_eq!(store.prune_events(all, 100).unwrap(), 5, "all but seq 2");
        let page = store
            .events_after("h", 0, 10, &EventFilter::default())
            .unwrap();
        assert!(
            page.events.is_empty(),
            "pages never read below the watermark"
        );
        assert_eq!(page.gap, Some(vapor_events::Gap { from: 1, to: 6 }));
        let latest = store
            .latest_events_by_subject(&["harness.updated", "harness.removed"])
            .unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest["harness/claude:work"].data, json!({ "n": 2 }));
        assert_eq!(store.prune_events(all, 100).unwrap(), 0);
    }

    // A batch is one transaction: an event the log refuses takes the batch with it.
    #[test]
    fn a_batch_of_appends_is_recorded_whole_or_not_at_all() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let good = Append::built_in(
            draft("harness.updated", "a", 1),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(1),
        )
        .unwrap();
        let mut repeated = good.clone();
        repeated.id = Some("x".into());
        let mut bad = good.clone();
        bad.event_type = EventType::parse("harness.updated").unwrap();
        bad.data = json!([1]);
        assert!(store.append_events(&[good.clone(), bad], None).is_err());
        assert_eq!(store.event_head().unwrap(), 0);
        let both = store
            .append_events(&[good, repeated.clone(), repeated], None)
            .unwrap();
        assert_eq!(both.len(), 3);
        assert!(
            both[2].is_none(),
            "the second copy of a producer id is skipped"
        );
        assert_eq!(store.event_head().unwrap(), 2);
    }

    // With another process holding the write lock, an append with its own limit
    // fails within that limit instead of the store's five seconds.
    #[test]
    fn an_append_gives_up_within_its_own_busy_timeout() {
        let path = temp_db("busy");
        let store = VaporStore::open(&path, "h").unwrap();
        let other = crate::sqlite_ffi::open_raw_for_tests(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let one = Append::built_in(
            draft("harness.updated", "a", 1),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(1),
        )
        .unwrap();
        let started = std::time::Instant::now();
        assert!(
            store
                .append_events(std::slice::from_ref(&one), Some(Duration::from_millis(50)))
                .is_err()
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        other.execute_batch("ROLLBACK").unwrap();
        assert!(store.append_event(&one).unwrap().is_some());
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    // Other store work holds the store's own lock while it waits up to five seconds
    // on another process. An append with its own limit does not wait behind it.
    #[test]
    fn an_append_gives_up_within_its_own_limit_while_other_work_holds_the_store() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let one = Append::built_in(
            draft("harness.updated", "a", 1),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(1),
        )
        .unwrap();
        // Other work holds the store's lock until the append is done, or two seconds.
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let store = store.clone();
            std::thread::spawn(move || {
                let _held = store.inner.lock().unwrap();
                held_tx.send(()).unwrap();
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            })
        };
        held_rx.recv().unwrap();
        let started = std::time::Instant::now();
        let refused =
            store.append_events(std::slice::from_ref(&one), Some(Duration::from_millis(50)));
        let took = started.elapsed();
        let _ = done_tx.send(());
        holder.join().unwrap();
        assert!(refused.is_err());
        assert!(took < Duration::from_millis(500), "{took:?}");
        assert_eq!(store.event_head().unwrap(), 0);
        assert!(
            store
                .append_events(std::slice::from_ref(&one), Some(Duration::from_millis(50)))
                .unwrap()[0]
                .is_some()
        );
    }

    // Retention over a log shaped like a busy host's: each subject has one state row
    // and many other rows after it. Every batch removes at most PRUNE_BATCH rows by
    // position and tests each row on the state index, so its hold on the store does not
    // grow with what else a subject recorded; and a stop request ends it between
    // batches.
    #[test]
    fn retention_works_in_bounded_batches_on_the_state_index_and_stops_between_them() {
        let store = VaporStore::open_in_memory("h").unwrap();
        let subjects = 10u64;
        let per_subject = 60u64;
        let mut appends = Vec::new();
        for s in 0..subjects {
            let id = format!("h{s}");
            appends.push(draft("harness.updated", &id, 0));
            appends.extend((1..=per_subject).map(|n| draft("harness.usage.observed", &id, n)));
        }
        let appends: Vec<Append> = appends
            .into_iter()
            .enumerate()
            .map(|(n, draft)| {
                Append::built_in(
                    draft,
                    "h",
                    Origin::INTERNAL,
                    Timestamp::from_millis(n as u64 + 1),
                )
                .unwrap()
            })
            .collect();
        let rows = appends.len() as u64;
        store.append_events(&appends, None).unwrap();

        {
            let guard = store.inner.lock().unwrap();
            let plan: Vec<String> = guard
                .conn
                .query(
                    &format!("EXPLAIN QUERY PLAN {}", prune_batch_sql()),
                    &[int(0), int(1)],
                )
                .unwrap()
                .iter()
                .map(|row| row.get_string(3))
                .collect();
            assert!(
                plan.iter()
                    .any(|step| step.contains("USING INTEGER PRIMARY KEY")),
                "{plan:?}"
            );
            assert!(
                plan.iter().any(|step| step.contains("events_state")),
                "{plan:?}"
            );
        }

        let all = Retention {
            max_age_ms: u64::MAX,
            max_rows: 0,
        };
        let (first, batches) = store.prune(all, 0, &|| true).unwrap();
        assert_eq!(batches, 1);
        assert!(first > 0 && first <= PRUNE_BATCH, "{first}");
        let (removed, batches) = store.prune(all, 0, &|| false).unwrap();
        assert_eq!(first + removed, rows - subjects);
        assert_eq!(batches, (rows - first).div_ceil(PRUNE_BATCH));
        let kept = store
            .latest_events_by_subject(&["harness.updated"])
            .unwrap();
        assert_eq!(kept.len() as u64, subjects);
    }

    #[test]
    fn the_log_has_one_identity_until_its_database_is_made_again() {
        let path = temp_db("identity");
        let first = VaporStore::open(&path, "h")
            .unwrap()
            .event_log_id()
            .unwrap();
        assert_eq!(first.len(), 32);
        let again = VaporStore::open(&path, "h").unwrap();
        assert_eq!(again.event_log_id().unwrap(), first);
        let page = again
            .events_after("h", 0, 1, &EventFilter::default())
            .unwrap();
        assert_eq!(page.log, first);
        drop(again);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let made_again = VaporStore::open(&path, "h")
            .unwrap()
            .event_log_id()
            .unwrap();
        assert_ne!(made_again, first);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[derive(Debug, Clone)]
    enum Step {
        Read(usize),
        Restart,
        Append,
        Prune(u64),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            4 => Just(Step::Append),
            1 => Just(Step::Restart),
            3 => (1usize..4).prop_map(Step::Read),
            1 => (0u64..4).prop_map(Step::Prune),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        // A reader that holds only its cursor, across daemon restarts (the store is
        // closed and reopened from the file) and retention, receives every retained
        // event once and in order, and learns of each removed one through a gap.
        #[test]
        fn a_cursor_reader_survives_restarts_and_retention(steps in prop::collection::vec(step(), 1..40)) {
            let path = temp_db("cursor");
            let mut store = VaporStore::open(&path, "h").unwrap();
            let mut appended = 0u64;
            let mut cursor = 0u64;
            let mut seen = Vec::new();
            let mut skipped = Vec::new();
            for step in steps {
                match step {
                    Step::Append => {
                        appended += 1;
                        prop_assert_eq!(append(&store, appended, appended * 10).seq, appended);
                    }
                    Step::Restart => {
                        drop(store);
                        store = VaporStore::open(&path, "h").unwrap();
                    }
                    Step::Read(limit) => {
                        let page = store.events_after("h", cursor, limit, &EventFilter::default()).unwrap();
                        prop_assert!(page.check(cursor, limit).is_ok());
                        if let Some(gap) = page.gap {
                            skipped.extend(gap.from..=gap.to);
                        }
                        seen.extend(page.events.iter().map(|e| e.seq));
                        cursor = page.next;
                    }
                    Step::Prune(keep) => {
                        store.prune_events(Retention { max_age_ms: u64::MAX, max_rows: keep }, 0).unwrap();
                    }
                }
            }
            loop {
                let page = store.events_after("h", cursor, 3, &EventFilter::default()).unwrap();
                if let Some(gap) = page.gap {
                    skipped.extend(gap.from..=gap.to);
                }
                seen.extend(page.events.iter().map(|e| e.seq));
                if page.next == cursor {
                    break;
                }
                cursor = page.next;
            }
            let mut all: Vec<u64> = seen.iter().chain(skipped.iter()).copied().collect();
            all.sort_unstable();
            prop_assert!(seen.windows(2).all(|p| p[0] < p[1]), "in order, no repeats");
            prop_assert_eq!(all, (1..=appended).collect::<Vec<_>>());
            drop(store);
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }
}
