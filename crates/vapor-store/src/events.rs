// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The daemon's event log in `vapor.db`: append, page by cursor, prune, and the
//! latest state per subject that reconciliation compares with.

use super::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vapor_events::{
    Append, Event, EventType, Page, Recorded, Refs, Retention, Subject, Timestamp, Trust, gap_after,
};

/// Maximum number of concurrent callers combined into one group-commit
/// transaction by the append leader.
const MAX_GROUP_BATCH: usize = 64;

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
    /// Whether this clock is the real wall clock, allowing OS-level
    /// `Condvar::wait_timeout` instead of stepped polling.
    fn is_system(&self) -> bool {
        false
    }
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
    fn is_system(&self) -> bool {
        true
    }
}

/// The moment a wait gives up, on a clock. One deadline can bound several waits
/// in a row: each gets what the ones before it left.
#[derive(Clone)]
pub struct Deadline {
    at: Instant,
    pub(crate) clock: Arc<dyn WaitClock>,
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

enum TicketState {
    Queued,
    Promoted,
    Claimed,
    Cancelled,
    Done(Result<Vec<Option<Event>>, String>),
}

struct AppendTicket {
    appends: Vec<Append>,
    rows: Vec<String>,
    deadline: Option<Deadline>,
    state: std::sync::Mutex<TicketState>,
    cv: std::sync::Condvar,
}

impl AppendTicket {
    fn complete(&self, res: Result<Vec<Option<Event>>, String>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *state = TicketState::Done(res);
        self.cv.notify_one();
    }
}

struct QueueState {
    active: bool,
    pending: VecDeque<Arc<AppendTicket>>,
}

/// Leader-follower combining queue for concurrent `append_events_until` calls.
/// Uncontended callers bypass ticket allocation; contended bursts commit in one
/// FIFO transaction while preserving per-caller deadlines and error isolation.
pub(crate) struct AppendQueue {
    state: std::sync::Mutex<QueueState>,
    #[cfg(test)]
    enqueued_cv: std::sync::Condvar,
    #[cfg(test)]
    before_claim: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(test)]
    before_isolated: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl AppendQueue {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(QueueState {
                active: false,
                pending: VecDeque::new(),
            }),
            #[cfg(test)]
            enqueued_cv: std::sync::Condvar::new(),
            #[cfg(test)]
            before_claim: std::sync::Mutex::new(None),
            #[cfg(test)]
            before_isolated: std::sync::Mutex::new(None),
        }
    }

    fn try_become_leader_or_enqueue(
        &self,
        appends: &[Append],
        rows: &[String],
        deadline: Option<&Deadline>,
    ) -> Result<Option<Arc<AppendTicket>>, String> {
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !q.active && q.pending.is_empty() {
            q.active = true;
            return Ok(None);
        }
        if deadline.is_some_and(|d| d.left().is_zero()) {
            return Err("the store is busy with other work".into());
        }
        let ticket = Arc::new(AppendTicket {
            appends: appends.to_vec(),
            rows: rows.to_vec(),
            deadline: deadline.cloned(),
            state: std::sync::Mutex::new(TicketState::Queued),
            cv: std::sync::Condvar::new(),
        });
        q.pending.push_back(Arc::clone(&ticket));
        #[cfg(test)]
        self.enqueued_cv.notify_all();
        Ok(Some(ticket))
    }

    fn claim_pending(&self) -> Vec<Arc<AppendTicket>> {
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if q.pending.is_empty() {
            return Vec::new();
        }
        let mut claimed = Vec::with_capacity(q.pending.len().min(MAX_GROUP_BATCH - 1));
        while claimed.len() < MAX_GROUP_BATCH - 1 {
            let Some(ticket) = q.pending.pop_front() else {
                break;
            };
            let mut t = ticket.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(*t, TicketState::Queued) {
                continue;
            }
            if ticket.deadline.as_ref().is_some_and(|d| d.left().is_zero()) {
                *t = TicketState::Done(Err("the store is busy with other work".into()));
                ticket.cv.notify_one();
                continue;
            }
            *t = TicketState::Claimed;
            drop(t);
            claimed.push(ticket);
        }
        claimed
    }

    fn release_or_promote(&self) {
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(next) = q.pending.pop_front() {
            let mut t = next.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(*t, TicketState::Queued) {
                continue;
            }
            if next.deadline.as_ref().is_some_and(|d| d.left().is_zero()) {
                *t = TicketState::Done(Err("the store is busy with other work".into()));
                next.cv.notify_one();
                continue;
            }
            *t = TicketState::Promoted;
            next.cv.notify_one();
            return;
        }
        q.active = false;
    }

    #[cfg(test)]
    fn set_before_claim_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.before_claim.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(test)]
    fn run_before_claim_hook(&self) {
        let hook = self
            .before_claim
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    #[cfg(test)]
    fn set_before_isolated_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_isolated
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(test)]
    fn run_before_isolated_hook(&self) {
        let hook = self
            .before_isolated
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    #[cfg(test)]
    fn wait_for_pending(&self, count: usize) {
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while q.pending.len() < count {
            q = self.enqueued_cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct LeaderGuard<'a>(&'a AppendQueue);

impl Drop for LeaderGuard<'_> {
    fn drop(&mut self) {
        self.0.release_or_promote();
    }
}

struct FollowerGuard<'a> {
    queue: &'a AppendQueue,
    ticket: &'a AppendTicket,
    armed: bool,
}

impl Drop for FollowerGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let promoted = {
            let mut state = self.ticket.state.lock().unwrap_or_else(|e| e.into_inner());
            match *state {
                TicketState::Queued => {
                    *state = TicketState::Cancelled;
                    false
                }
                TicketState::Promoted => {
                    *state = TicketState::Cancelled;
                    true
                }
                TicketState::Claimed | TicketState::Cancelled | TicketState::Done(_) => false,
            }
        };
        if promoted {
            self.queue.release_or_promote();
        }
    }
}

struct ClaimedBatch(Vec<Arc<AppendTicket>>);

impl Drop for ClaimedBatch {
    fn drop(&mut self) {
        for ticket in self.0.drain(..) {
            let mut state = ticket.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*state, TicketState::Claimed) {
                *state =
                    TicketState::Done(Err("event append leader stopped before completing".into()));
                ticket.cv.notify_one();
            }
        }
    }
}

fn insert_slice(
    conn: &SqliteConn,
    appends: &[Append],
    rows: &[String],
) -> Result<Vec<Option<Event>>, String> {
    appends
        .iter()
        .zip(rows)
        .map(|(append, data)| insert(conn, append, data))
        .collect()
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
    // Read the AUTOINCREMENT position directly via `sqlite3_last_insert_rowid`
    // (avoiding both a `SELECT` round-trip and `INSERT ... RETURNING`'s
    // ephemeral temp-table overhead on durable commits).
    let seq = u64::try_from(conn.last_insert_rowid())
        .map_err(|_| "event insert returned a negative sequence number")?;
    // An event the daemon records without a producer id is named by its
    // position, which AUTOINCREMENT never hands out twice.
    let id = match &append.id {
        Some(id) => id.clone(),
        None => {
            conn.execute_cached(
                "UPDATE events SET id = CAST(seq AS TEXT) WHERE seq = ?1 AND id IS NULL",
                &[int(seq)],
            )?;
            seq.to_string()
        }
    };
    Ok(Some(Event {
        seq,
        id,
        source: append.source.clone(),
        event_type: append.event_type.clone(),
        time: Timestamp::from_millis(append.time.millis().min(i64::MAX as u64)),
        received: Timestamp::from_millis(append.received.millis().min(i64::MAX as u64)),
        host: append.host.clone(),
        subject: append.subject.clone(),
        refs: append.refs.clone(),
        cause: append.cause.map(|c| c.min(i64::MAX as u64)),
        depth: append.depth,
        trust: append.trust,
        verified: None,
        data: append.data.clone(),
    }))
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
        let Some(ticket) = self
            .append_queue
            .try_become_leader_or_enqueue(appends, &rows, deadline)?
        else {
            let _leader = LeaderGuard(&self.append_queue);
            return self.lead_append(appends, &rows, deadline);
        };

        // Declare `guard` before `t` so any panic while `t` is locked releases
        // `ticket.state` first, then unwinds through `FollowerGuard::drop`.
        let mut guard = FollowerGuard {
            queue: &self.append_queue,
            ticket: &ticket,
            armed: true,
        };
        let mut t = ticket.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match std::mem::replace(&mut *t, TicketState::Queued) {
                TicketState::Done(res) => {
                    guard.armed = false;
                    return res;
                }
                TicketState::Promoted => {
                    guard.armed = false;
                    drop(t);
                    let _leader = LeaderGuard(&self.append_queue);
                    return self.lead_append(appends, &rows, deadline);
                }
                TicketState::Claimed => {
                    *t = TicketState::Claimed;
                    t = ticket.cv.wait(t).unwrap_or_else(|e| e.into_inner());
                }
                TicketState::Cancelled => {
                    guard.armed = false;
                    return Err("the store is busy with other work".into());
                }
                TicketState::Queued => {
                    *t = TicketState::Queued;
                    let Some(dl) = deadline else {
                        t = ticket.cv.wait(t).unwrap_or_else(|e| e.into_inner());
                        continue;
                    };
                    let left = dl.left();
                    if left.is_zero() {
                        *t = TicketState::Cancelled;
                        guard.armed = false;
                        return Err("the store is busy with other work".into());
                    }
                    if dl.clock.is_system() {
                        let (next, _) = ticket
                            .cv
                            .wait_timeout(t, left)
                            .unwrap_or_else(|e| e.into_inner());
                        t = next;
                    } else {
                        drop(t);
                        dl.clock.pause(Duration::from_micros(200));
                        t = ticket.state.lock().unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        }
    }

    fn lead_append(
        &self,
        appends: &[Append],
        rows: &[String],
        deadline: Option<&Deadline>,
    ) -> Result<Vec<Option<Event>>, String> {
        let guard = match deadline {
            None => self.lock_urgent(),
            Some(deadline) => self.lock_until(deadline)?,
        };

        #[cfg(test)]
        self.append_queue.run_before_claim_hook();

        let mut claimed = ClaimedBatch(self.append_queue.claim_pending());
        if claimed.0.is_empty() {
            if let Some(deadline) = deadline {
                guard
                    .conn
                    .set_busy_timeout(deadline.left().max(Duration::from_millis(1)))?;
            }
            let result = guard.conn.with_tx(|conn| insert_slice(conn, appends, rows));
            if deadline.is_some() {
                let _ = guard.conn.set_busy_timeout(DEFAULT_BUSY);
            }
            if result.is_ok() {
                self.record_commit();
            }
            return result;
        }

        let min_left = std::iter::once(deadline)
            .chain(claimed.0.iter().map(|t| t.deadline.as_ref()))
            .flatten()
            .map(Deadline::left)
            .min();
        let has_deadline = min_left.is_some();
        if let Some(left) = min_left {
            guard
                .conn
                .set_busy_timeout(left.max(Duration::from_millis(1)))?;
        }
        let combined = guard.conn.with_tx(|conn| {
            let leader_out = insert_slice(conn, appends, rows)?;
            let mut follower_outs = Vec::with_capacity(claimed.0.len());
            for ticket in &claimed.0 {
                follower_outs.push(insert_slice(conn, &ticket.appends, &ticket.rows)?);
            }
            Ok((leader_out, follower_outs))
        });
        if has_deadline {
            let _ = guard.conn.set_busy_timeout(DEFAULT_BUSY);
        }

        match combined {
            Ok((leader_out, follower_outs)) => {
                self.record_commit();
                for (ticket, out) in claimed.0.drain(..).zip(follower_outs) {
                    ticket.complete(Ok(out));
                }
                Ok(leader_out)
            }
            Err(_) => {
                #[cfg(test)]
                self.append_queue.run_before_isolated_hook();
                let leader_res = self.commit_isolated_locked(&guard.conn, appends, rows, deadline);
                for ticket in claimed.0.drain(..) {
                    let res = self.commit_isolated_locked(
                        &guard.conn,
                        &ticket.appends,
                        &ticket.rows,
                        ticket.deadline.as_ref(),
                    );
                    ticket.complete(res);
                }
                leader_res
            }
        }
    }

    fn commit_isolated_locked(
        &self,
        conn: &SqliteConn,
        appends: &[Append],
        rows: &[String],
        deadline: Option<&Deadline>,
    ) -> Result<Vec<Option<Event>>, String> {
        if let Some(deadline) = deadline {
            let left = deadline.left();
            if left.is_zero() {
                return Err("the store is busy with other work".into());
            }
            conn.set_busy_timeout(left.max(Duration::from_millis(1)))?;
        }
        let result = conn.with_tx(|conn| insert_slice(conn, appends, rows));
        if deadline.is_some() {
            let _ = conn.set_busy_timeout(DEFAULT_BUSY);
        }
        if result.is_ok() {
            self.record_commit();
        }
        result
    }

    /// Whether an event with this source and id was recorded, including one that
    /// retention has removed since.
    pub fn event_id_known(&self, source: &str, id: &str) -> Result<bool, String> {
        self.read(|conn| {
            Ok(!conn
                .query(
                    "SELECT 1 FROM event_ids WHERE source = ?1 AND id = ?2",
                    &[source.into(), id.into()],
                )?
                .is_empty())
        })
    }

    /// Whether this host retains an authenticated answer from the wrapper for this
    /// request. The subject index restricts the read to one approval's reports.
    pub fn has_approval_answer(
        &self,
        host: &str,
        wrapper: &str,
        approval: &str,
    ) -> Result<bool, String> {
        self.read(|conn| {
            Ok(!conn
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
        })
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
        self.read(|conn| {
            conn.with_snapshot(|conn| {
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
            })
        })
    }

    /// The type, subject, and cause of the event at `seq`, or `None` when retention
    /// removed it. The trigger evaluator walks cause chains with it.
    pub fn event_link(&self, seq: u64) -> Result<Option<(String, String, Option<u64>)>, String> {
        self.read(|conn| {
            let rows = conn.query(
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
        })
    }

    /// The latest position recorded.
    pub fn event_head(&self) -> Result<u64, String> {
        self.read(head)
    }

    /// The identity of this log, made when the database was created.
    pub fn event_log_id(&self) -> Result<String, String> {
        self.read(log_id)
    }

    /// For each subject, the latest retained event whose type is one of `types`.
    pub fn latest_events_by_subject(
        &self,
        types: &[&str],
    ) -> Result<BTreeMap<String, Recorded>, String> {
        self.read(|conn| {
            let marks = (1..=types.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let params: Vec<SqlVal> = types.iter().map(|t| (*t).into()).collect();
            let rows = conn.query(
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
        })
    }

    /// The newest event of these types about each harness, by the harness's ID.
    pub fn newest_harness_changes(
        &self,
        types: &[&str],
    ) -> Result<BTreeMap<String, HarnessChange>, String> {
        self.read(|conn| {
            let marks = vec!["?"; types.len()].join(",");
            let params: Vec<SqlVal> = types.iter().map(|t| (*t).into()).collect();
            let rows = conn.query(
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
        })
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
        let through = self.write_tx(|conn| {
            let head = head(conn)?;
            let previous = pruned_through(conn)?;
            // Without the index named, SQLite looks for MAX(seq) from the newest event
            // back, and reads every event that is too new to go.
            let aged = conn
                .query(
                    "SELECT MAX(seq) FROM events INDEXED BY events_received \
                     WHERE received < ?1",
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
        })?;
        // The newest state row of each subject below the watermark stays: an
        // `*.updated` row with no later state row for its subject. The test reads the
        // `events_state` index, so it costs one probe per row, whatever else the
        // subject recorded. Below an earlier watermark only kept rows remain, one per
        // subject; each is looked at again, since a newer state row frees it.
        let mut removed = 0;
        let mut batches = 0;
        let mut from = 0u64;
        loop {
            let (batch, next) = self.write_tx(|conn| {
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
            })?;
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
        // run, never again by each later batch. The start has to be a condition of its
        // own: SQLite can't seek to `?4 IS NULL OR id > ?4`, and steps over every
        // earlier id in each batch.
        let mut after: Option<String> = None;
        loop {
            let (start, from) = match after.as_deref() {
                Some(last) => ("id > ?2", last),
                None => ("id >= ?2", prefix),
            };
            let (gone, visited, last) = self.write_tx(|conn| {
                let rows = conn.query(
                    &format!(
                        "SELECT id FROM event_ids WHERE source = ?1 AND {start} AND id < ?3 \
                         ORDER BY id LIMIT ?4"
                    ),
                    &[
                        source.into(),
                        from.into(),
                        end.as_str().into(),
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
            })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite_ffi::QUERY_STEPS;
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
        QUERY_STEPS.set(0);
        let steps = std::cell::RefCell::new(Vec::new());
        let removed = store
            .prune_event_ids_until("daemon", "report/", 500, &|| {
                steps.borrow_mut().push(QUERY_STEPS.replace(0));
                assert!(steps.borrow().len() <= 6, "a batch read the kept ids again");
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
        // The returned rows hide the ids SQLite steps over on its way to them.
        let steps = steps.into_inner();
        assert!(steps.len() == 5 && steps[0] > PRUNE_BATCH, "{steps:?}");
        assert!(
            steps[0] < PRUNE_BATCH * 10,
            "the first batch read the ids after it: {steps:?}"
        );
        assert!(
            steps.iter().all(|n| *n <= steps[0] * 11 / 10),
            "a later batch stepped over the ids before it: {steps:?}"
        );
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

    #[test]
    fn retention_looks_for_old_events_without_reading_the_ones_it_keeps() {
        // Every event is too new to go, so a longer log takes no more steps.
        let steps = |events: u64| {
            let store = VaporStore::open_in_memory("h").unwrap();
            let appends: Vec<Append> = (0..events)
                .map(|n| {
                    Append::built_in(
                        draft("harness.usage.observed", "a", n),
                        "h",
                        Origin::INTERNAL,
                        Timestamp::from_millis(1_000),
                    )
                    .unwrap()
                })
                .collect();
            store.append_events(&appends, None).unwrap();
            let policy = Retention {
                max_age_ms: 500,
                max_rows: events,
            };
            QUERY_STEPS.set(0);
            assert_eq!(store.prune_events(policy, 1_500).unwrap(), 0);
            QUERY_STEPS.replace(0)
        };
        let (short, long) = (steps(50), steps(500));
        assert!(short > 0);
        assert_eq!(short, long, "retention read the events it keeps");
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

    #[derive(Default)]
    struct SteppingClock {
        moved: std::sync::Mutex<Duration>,
        base: std::sync::OnceLock<Instant>,
    }

    impl SteppingClock {
        fn moved(&self) -> Duration {
            *self.moved.lock().unwrap()
        }

        fn advance(&self, by: Duration) {
            *self.moved.lock().unwrap() += by;
        }
    }

    impl WaitClock for SteppingClock {
        fn now(&self) -> Instant {
            *self.base.get_or_init(Instant::now) + self.moved()
        }

        fn pause(&self, step: Duration) {
            self.advance(step);
            std::thread::yield_now();
        }
    }

    #[test]
    fn readers_do_not_block_event_appends_on_file_store() {
        let dir = crate::TestDir::new("vapor-rw-split");
        let path = dir.join("vapor.db");
        let store = VaporStore::open(&path, "h").unwrap();
        append(&store, 1, 10);

        // Direction 1: holding the writer lock does not block pure reads.
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = {
            let store = store.clone();
            std::thread::spawn(move || {
                let _writer = store.lock();
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        held_rx.recv().unwrap();

        let (read_done_tx, read_done_rx) = std::sync::mpsc::channel();
        let reader = {
            let store = store.clone();
            std::thread::spawn(move || {
                let page = store
                    .events_after("h", 0, 10, &EventFilter::default())
                    .unwrap();
                assert_eq!(page.head, 1);
                assert_eq!(store.event_head().unwrap(), 1);
                assert!(!store.event_id_known("daemon", "missing").unwrap());
                assert!(store.needs_you().unwrap().is_empty());
                assert!(store.list_tasks().unwrap().is_empty());
                assert!(store.view_cards().unwrap().is_empty());
                let _ = read_done_tx.send(());
            })
        };

        let completed = read_done_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        let _ = release_tx.send(());
        holder.join().unwrap();
        reader.join().unwrap();
        assert!(
            completed,
            "pure reads must run on the reader connection while the writer lock is held"
        );

        // Direction 2: holding an active WAL read snapshot on the reader connection
        // does not block or delay event appends.
        let (snap_held_tx, snap_held_rx) = std::sync::mpsc::channel();
        let (snap_release_tx, snap_release_rx) = std::sync::mpsc::channel();
        let reader_holder = {
            let store = store.clone();
            std::thread::spawn(move || {
                store
                    .read(|conn| {
                        conn.with_snapshot(|conn| {
                            assert_eq!(head(conn)?, 1);
                            snap_held_tx.send(()).unwrap();
                            snap_release_rx.recv().unwrap();
                            Ok(())
                        })
                    })
                    .unwrap();
                store
                    .events_after("h", 0, 10, &EventFilter::default())
                    .unwrap()
            })
        };
        snap_held_rx.recv().unwrap();

        let clock = Arc::new(SteppingClock::default());
        let deadline = Deadline::after(clock.clone(), Duration::from_millis(1));
        let ev = Append::built_in(
            draft("harness.updated", "claude:work", 2),
            "h",
            Origin::INTERNAL,
            Timestamp::from_millis(20),
        )
        .unwrap();
        let committed = store
            .append_events_until(std::slice::from_ref(&ev), Some(&deadline))
            .unwrap();
        assert_eq!(
            clock.moved(),
            Duration::ZERO,
            "append should not wait while the reader connection holds a snapshot"
        );
        assert_eq!(committed[0].as_ref().unwrap().seq, 2);

        snap_release_tx.send(()).unwrap();
        let page = reader_holder.join().unwrap();
        assert_eq!(page.head, 2);
        assert_eq!(page.events.len(), 2);
        assert_eq!(page.events[1].seq, 2);
    }

    #[test]
    fn urgent_append_is_not_starved_by_queued_normal_writers() {
        let store = VaporStore::open_in_memory("host").unwrap();
        {
            let guard = store.lock();
            guard
                .conn
                .exec_batch(
                    "CREATE TEMP TABLE lock_order(id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL);
                     CREATE TEMP TRIGGER log_task AFTER INSERT ON core_tasks BEGIN
                         INSERT INTO lock_order(kind) VALUES('normal');
                     END;
                     CREATE TEMP TRIGGER log_event AFTER INSERT ON events BEGIN
                         INSERT INTO lock_order(kind) VALUES('urgent');
                     END;",
                )
                .unwrap();
        }

        let held = store.lock();
        let mut normals = Vec::new();
        for i in 0..4 {
            let store = store.clone();
            let task = crate::tests::sample_task(&format!("normal-{i}"), "Normal", 10 + i);
            normals.push(std::thread::spawn(move || {
                store.upsert_task(&task).unwrap()
            }));
        }
        store.gate.wait_for_waiters(4, 0);

        let urgent = {
            let store = store.clone();
            let ev = Append::built_in(
                draft("harness.updated", "claude:work", 1),
                "host",
                Origin::INTERNAL,
                Timestamp::from_millis(100),
            )
            .unwrap();
            std::thread::spawn(move || {
                store
                    .append_events(std::slice::from_ref(&ev), Some(Duration::from_secs(5)))
                    .unwrap()
            })
        };
        store.gate.wait_for_waiters(4, 1);

        drop(held);
        let committed = urgent.join().unwrap();
        assert_eq!(committed[0].as_ref().unwrap().seq, 1);
        for handle in normals {
            handle.join().unwrap();
        }

        let order: Vec<String> = store
            .lock()
            .conn
            .query("SELECT kind FROM lock_order ORDER BY id", &[])
            .unwrap()
            .iter()
            .map(|row| row.get_string(0))
            .collect();
        assert_eq!(
            order,
            vec!["urgent", "normal", "normal", "normal", "normal"],
            "urgent append must run ahead of queued normal writers"
        );
    }

    #[test]
    fn concurrent_appends_group_commit_in_order_and_isolate_errors() {
        let dir = crate::TestDir::new("vapor-group-commit");
        let store = VaporStore::open(&dir.join("vapor.db"), "h").unwrap();

        // Part 1: 8 concurrent callers combine into ONE batched transaction in FIFO order.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        store
            .append_queue
            .set_before_claim_hook(Some(Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    tx.send(()).unwrap();
                }
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    rx.recv().unwrap();
                }
            })));

        let before_commits = store.commit_count();
        let make_ev = |id: &str, n: u64| {
            Append::built_in(
                draft("harness.updated", id, n),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(100 + n),
            )
            .unwrap()
        };

        let mut handles = Vec::new();
        {
            let store = store.clone();
            let ev = make_ev("ok", 0);
            handles.push(std::thread::spawn(move || {
                store.append_events(&[ev], Some(Duration::from_secs(5)))
            }));
        }
        entered_rx.recv().unwrap();

        for i in 1..8u64 {
            let worker = store.clone();
            let ev = make_ev("ok", i);
            handles.push(std::thread::spawn(move || {
                worker.append_events(&[ev], Some(Duration::from_secs(5)))
            }));
            store.append_queue.wait_for_pending(i as usize);
        }

        release_tx.send(()).unwrap();
        store.append_queue.set_before_claim_hook(None);

        let mut seqs = Vec::new();
        for (i, handle) in handles.into_iter().enumerate() {
            let events = handle.join().unwrap().unwrap();
            let ev = events[0].as_ref().expect("appended");
            assert_eq!(ev.data["n"], i as u64);
            seqs.push(ev.seq);
        }
        assert_eq!(seqs, (1..=8).collect::<Vec<_>>());
        assert_eq!(
            store.commit_count() - before_commits,
            1,
            "all 8 concurrent callers must share one combined transaction"
        );

        // Part 2: a trigger-rejected caller in a combined batch fails without rolling
        // back the 8 valid callers in the same batch.
        store
            .lock()
            .conn
            .exec_batch(
                "CREATE TEMP TRIGGER reject_bad_subject BEFORE INSERT ON events
                 WHEN NEW.subject = 'harness/bad'
                 BEGIN SELECT RAISE(ABORT, 'reject bad'); END;",
            )
            .unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        store
            .append_queue
            .set_before_claim_hook(Some(Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    tx.send(()).unwrap();
                }
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    rx.recv().unwrap();
                }
            })));

        let mut handles = Vec::new();
        {
            let store = store.clone();
            let ev = make_ev("ok", 10);
            handles.push((
                true,
                10u64,
                std::thread::spawn(move || {
                    store.append_events(&[ev], Some(Duration::from_secs(5)))
                }),
            ));
        }
        entered_rx.recv().unwrap();

        let follower_specs = [
            (true, "ok", 11u64),
            (true, "ok", 12),
            (true, "ok", 13),
            (false, "bad", 99),
            (true, "ok", 14),
            (true, "ok", 15),
            (true, "ok", 16),
            (true, "ok", 17),
        ];
        for (idx, (expect_ok, subject, n)) in follower_specs.into_iter().enumerate() {
            let worker = store.clone();
            let ev = make_ev(subject, n);
            handles.push((
                expect_ok,
                n,
                std::thread::spawn(move || {
                    worker.append_events(&[ev], Some(Duration::from_secs(5)))
                }),
            ));
            store.append_queue.wait_for_pending(idx + 1);
        }

        release_tx.send(()).unwrap();
        store.append_queue.set_before_claim_hook(None);

        let mut prev_seq = 8u64;
        for (expect_ok, n, handle) in handles {
            let res = handle.join().unwrap();
            if expect_ok {
                let ev = res.expect("valid caller must succeed")[0]
                    .clone()
                    .expect("committed");
                assert_eq!(ev.data["n"], n);
                assert!(ev.seq > prev_seq, "seqs must strictly increase");
                prev_seq = ev.seq;
            } else {
                let err = res.expect_err("trigger-rejected caller must fail");
                assert!(err.contains("reject bad"), "{err}");
            }
        }
        let page = store
            .events_after("h", 8, 20, &EventFilter::default())
            .unwrap();
        assert_eq!(page.events.len(), 8);
        assert!(
            page.events
                .iter()
                .all(|ev| ev.subject.to_string() != "harness/bad")
        );
    }

    #[test]
    fn expired_follower_in_group_commit_records_nothing() {
        let dir = crate::TestDir::new("vapor-expired-follower");
        let store = VaporStore::open(&dir.join("vapor.db"), "h").unwrap();

        let make_ev = |n: u64| {
            Append::built_in(
                draft("harness.updated", "claude:work", n),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(100 + n),
            )
            .unwrap()
        };

        // Hold the writer lock so the leader waits on StoreGate while followers arrive.
        let held = store.lock();

        let leader = {
            let store = store.clone();
            let ev = make_ev(1);
            std::thread::spawn(move || store.append_events_until(&[ev], None))
        };
        store.gate.wait_for_waiters(0, 1);

        // Follower 1 cancels itself when its SteppingClock expires before the leader commits.
        let clock1 = Arc::new(SteppingClock::default());
        let deadline1 = Deadline::after(clock1.clone(), Duration::from_millis(1));
        let expired1 = store
            .append_events_until(&[make_ev(2)], Some(&deadline1))
            .expect_err("expired follower must fail");
        assert_eq!(expired1, "the store is busy with other work");
        assert_eq!(clock1.moved(), Duration::from_millis(1));

        // Follower 2 stays queued until its clock is externally advanced past its
        // deadline just before the leader claims pending entries.
        struct BlockingClock {
            base: Instant,
            elapsed: std::sync::Mutex<Duration>,
            pause_cv: std::sync::Condvar,
        }
        impl WaitClock for BlockingClock {
            fn now(&self) -> Instant {
                self.base + *self.elapsed.lock().unwrap()
            }
            fn pause(&self, _step: Duration) {
                let mut elapsed = self.elapsed.lock().unwrap();
                while elapsed.is_zero() {
                    elapsed = self.pause_cv.wait(elapsed).unwrap();
                }
            }
        }
        let clock2 = Arc::new(BlockingClock {
            base: Instant::now(),
            elapsed: std::sync::Mutex::new(Duration::ZERO),
            pause_cv: std::sync::Condvar::new(),
        });
        let deadline2 = Deadline::after(clock2.clone(), Duration::from_millis(1));
        let follower2 = {
            let store = store.clone();
            let ev = make_ev(3);
            std::thread::spawn(move || store.append_events_until(&[ev], Some(&deadline2)))
        };
        // Wait until follower 2 is enqueued behind the cancelled follower 1 entry.
        store.append_queue.wait_for_pending(2);
        // Advance clock 2 past deadline while follower 2 is still paused and before
        // releasing the writer lock so the leader sees an expired queued ticket.
        *clock2.elapsed.lock().unwrap() = Duration::from_millis(2);
        clock2.pause_cv.notify_all();

        drop(held);

        let leader_events = leader.join().unwrap().unwrap();
        assert_eq!(leader_events[0].as_ref().unwrap().seq, 1);
        let err2 = follower2
            .join()
            .unwrap()
            .expect_err("follower expired before claim must fail");
        assert_eq!(err2, "the store is busy with other work");

        assert_eq!(
            store.event_head().unwrap(),
            1,
            "expired followers must record nothing"
        );
    }

    #[test]
    fn leader_timeout_promotes_waiting_follower() {
        let dir = crate::TestDir::new("vapor-leader-handoff");
        let store = VaporStore::open(&dir.join("vapor.db"), "h").unwrap();

        let make_ev = |n: u64| {
            Append::built_in(
                draft("harness.updated", "claude:work", n),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(200 + n),
            )
            .unwrap()
        };

        struct ControlledClock {
            base: Instant,
            elapsed: std::sync::Mutex<Duration>,
            cv: std::sync::Condvar,
        }
        impl WaitClock for ControlledClock {
            fn now(&self) -> Instant {
                self.base + *self.elapsed.lock().unwrap()
            }
            fn pause(&self, _step: Duration) {
                let mut elapsed = self.elapsed.lock().unwrap();
                while elapsed.is_zero() {
                    elapsed = self.cv.wait(elapsed).unwrap();
                }
            }
        }

        let held = store.lock();
        let leader_clock = Arc::new(ControlledClock {
            base: Instant::now(),
            elapsed: std::sync::Mutex::new(Duration::ZERO),
            cv: std::sync::Condvar::new(),
        });
        let leader_deadline = Deadline::after(leader_clock.clone(), Duration::from_millis(1));
        let leader = {
            let store = store.clone();
            let ev = make_ev(1);
            std::thread::spawn(move || store.append_events_until(&[ev], Some(&leader_deadline)))
        };
        store.gate.wait_for_waiters(0, 1);

        let follower = {
            let store = store.clone();
            let ev = make_ev(2);
            std::thread::spawn(move || store.append_events(&[ev], Some(Duration::from_secs(5))))
        };
        store.append_queue.wait_for_pending(1);

        // Expire the leader while the store lock is still held, forcing promotion of
        // the waiting follower once the leader exits.
        *leader_clock.elapsed.lock().unwrap() = Duration::from_millis(2);
        leader_clock.cv.notify_all();
        let err = leader
            .join()
            .unwrap()
            .expect_err("expired leader must fail");
        assert_eq!(err, "the store is busy with other work");

        // Wait until the promoted follower is queued on StoreGate before releasing.
        store.gate.wait_for_waiters(0, 1);
        drop(held);

        let events = follower
            .join()
            .unwrap()
            .expect("promoted follower must commit");
        let ev = events[0].as_ref().expect("appended");
        assert_eq!(ev.seq, 1);
        assert_eq!(ev.data["n"], 2);
        assert_eq!(store.event_head().unwrap(), 1);
    }

    #[test]
    fn normal_writer_runs_after_max_urgent_streak() {
        let store = VaporStore::open_in_memory("host").unwrap();
        {
            let guard = store.lock();
            guard
                .conn
                .exec_batch(
                    "CREATE TEMP TABLE lock_order(id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL);
                     CREATE TEMP TRIGGER log_task AFTER INSERT ON core_tasks BEGIN
                         INSERT INTO lock_order(kind) VALUES('normal');
                     END;",
                )
                .unwrap();
        }

        let held = store.lock();
        let normal = {
            let store = store.clone();
            let task = crate::tests::sample_task("fair-normal", "Fair", 1);
            std::thread::spawn(move || store.upsert_task(&task).unwrap())
        };
        store.gate.wait_for_waiters(1, 0);

        // Chain MAX_URGENT_STREAK urgent holds while `normal` waits so `normal`
        // cannot wake early, leaving `urgent_waiting == 0` when the last urgent
        // turn releases, then immediately barge with urgent turn MAX_URGENT_STREAK + 1.
        let spawn_urgent = |store: VaporStore, barge_after: bool| {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                let deadline = Deadline::system(Duration::from_secs(5));
                let guard = store.lock_until(&deadline).unwrap();
                guard
                    .conn
                    .execute("INSERT INTO lock_order(kind) VALUES('urgent')", &[])
                    .unwrap();
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                drop(guard);
                if barge_after {
                    let barged = store.lock_until(&deadline).unwrap();
                    barged
                        .conn
                        .execute("INSERT INTO lock_order(kind) VALUES('urgent')", &[])
                        .unwrap();
                }
            });
            (handle, entered_rx, release_tx)
        };

        let (mut prev_handle, prev_entered, mut prev_release) =
            spawn_urgent(store.clone(), crate::MAX_URGENT_STREAK == 1);
        store.gate.wait_for_waiters(1, 1);
        drop(held);
        prev_entered.recv().unwrap();

        for turn in 2..=crate::MAX_URGENT_STREAK {
            let (next_handle, next_entered, next_release) =
                spawn_urgent(store.clone(), turn == crate::MAX_URGENT_STREAK);
            store.gate.wait_for_waiters(1, 1);
            prev_release.send(()).unwrap();
            prev_handle.join().unwrap();
            next_entered.recv().unwrap();
            prev_handle = next_handle;
            prev_release = next_release;
        }

        // Release urgent turn MAX_URGENT_STREAK with no queued urgent waiters;
        // its immediate sequential barging acquire must execute after `normal`.
        prev_release.send(()).unwrap();
        prev_handle.join().unwrap();
        normal.join().unwrap();

        let order: Vec<String> = store
            .lock()
            .conn
            .query("SELECT kind FROM lock_order ORDER BY id", &[])
            .unwrap()
            .iter()
            .map(|row| row.get_string(0))
            .collect();
        let mut expected = vec!["urgent".to_string(); crate::MAX_URGENT_STREAK];
        expected.push("normal".to_string());
        expected.push("urgent".to_string());
        assert_eq!(
            order, expected,
            "sequential barging urgent acquire after MAX_URGENT_STREAK must run after waiting normal writer"
        );
        assert!(store.get_task("fair-normal").unwrap().is_some());
    }

    #[test]
    fn unbounded_append_leader_preempts_queued_normal_writers() {
        let store = VaporStore::open_in_memory("host").unwrap();
        {
            let guard = store.lock();
            guard
                .conn
                .exec_batch(
                    "CREATE TEMP TABLE lock_order(id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL);
                     CREATE TEMP TRIGGER log_task AFTER INSERT ON core_tasks BEGIN
                         INSERT INTO lock_order(kind) VALUES('normal');
                     END;
                     CREATE TEMP TRIGGER log_event AFTER INSERT ON events BEGIN
                         INSERT INTO lock_order(kind) VALUES('urgent');
                     END;",
                )
                .unwrap();
        }

        let make_ev = |n: u64| {
            Append::built_in(
                draft("harness.updated", "claude:work", n),
                "host",
                Origin::INTERNAL,
                Timestamp::from_millis(100 + n),
            )
            .unwrap()
        };

        let held = store.lock();
        let mut normals = Vec::new();
        for i in 0..4 {
            let store = store.clone();
            let task = crate::tests::sample_task(&format!("normal-{i}"), "Normal", 10 + i);
            normals.push(std::thread::spawn(move || {
                store.upsert_task(&task).unwrap()
            }));
        }
        store.gate.wait_for_waiters(4, 0);

        let commits_before = store.commit_count();
        let leader = {
            let store = store.clone();
            let ev = make_ev(1);
            std::thread::spawn(move || store.append_events_until(&[ev], None).unwrap())
        };
        store.gate.wait_for_total_waiters(5);

        let follower = {
            let store = store.clone();
            let ev = make_ev(2);
            std::thread::spawn(move || {
                store
                    .append_events(&[ev], Some(Duration::from_secs(5)))
                    .unwrap()
            })
        };
        store.append_queue.wait_for_pending(1);

        let counts = store.gate.waiter_counts();
        drop(held);

        let leader_events = leader.join().unwrap();
        let follower_events = follower.join().unwrap();
        for handle in normals {
            handle.join().unwrap();
        }

        assert_eq!(
            counts,
            (4, 1),
            "unbounded append leader must wait in the urgent queue, not behind normal writers"
        );
        assert_eq!(leader_events[0].as_ref().unwrap().seq, 1);
        assert_eq!(follower_events[0].as_ref().unwrap().seq, 2);
        assert_eq!(
            store.commit_count() - commits_before,
            5,
            "leader and follower must combine into 1 commit alongside 4 normal commits"
        );

        let order: Vec<String> = store
            .lock()
            .conn
            .query("SELECT kind FROM lock_order ORDER BY id", &[])
            .unwrap()
            .iter()
            .map(|row| row.get_string(0))
            .collect();
        assert_eq!(
            order,
            vec!["urgent", "urgent", "normal", "normal", "normal", "normal"],
            "unbounded append leader and its follower must commit ahead of queued normal writers"
        );
    }

    #[test]
    fn isolated_fallback_after_non_busy_error_never_commits_expired_follower() {
        let dir = crate::TestDir::new("vapor-isolated-expired");
        let store = VaporStore::open(&dir.join("vapor.db"), "h").unwrap();
        store
            .lock()
            .conn
            .exec_batch(
                "CREATE TEMP TRIGGER reject_bad_subject BEFORE INSERT ON events
                 WHEN NEW.subject = 'harness/bad'
                 BEGIN SELECT RAISE(ABORT, 'reject bad'); END;",
            )
            .unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        store
            .append_queue
            .set_before_claim_hook(Some(Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    tx.send(()).unwrap();
                }
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    rx.recv().unwrap();
                }
            })));

        let clock2 = Arc::new(SteppingClock::default());
        {
            let clock2 = clock2.clone();
            store
                .append_queue
                .set_before_isolated_hook(Some(Arc::new(move || {
                    clock2.advance(Duration::from_secs(120));
                })));
        }

        let make_ev = |subject: &str, n: u64| {
            Append::built_in(
                draft("harness.updated", subject, n),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(100 + n),
            )
            .unwrap()
        };

        let leader = {
            let store = store.clone();
            let ev = make_ev("ok", 1);
            std::thread::spawn(move || store.append_events_until(&[ev], None))
        };
        entered_rx.recv().unwrap();

        let follower1 = {
            let store = store.clone();
            let ev = make_ev("bad", 2);
            std::thread::spawn(move || store.append_events_until(&[ev], None))
        };
        store.append_queue.wait_for_pending(1);

        let deadline2 = Deadline::after(clock2.clone(), Duration::from_secs(60));
        let follower2 = {
            let store = store.clone();
            let ev = make_ev("ok", 3);
            std::thread::spawn(move || store.append_events_until(&[ev], Some(&deadline2)))
        };
        store.append_queue.wait_for_pending(2);

        release_tx.send(()).unwrap();
        store.append_queue.set_before_claim_hook(None);

        let leader_res = leader.join().unwrap().expect("leader must commit");
        let follower1_err = follower1
            .join()
            .unwrap()
            .expect_err("trigger-rejected follower must fail");
        let follower2_res = follower2.join().unwrap();
        store.append_queue.set_before_isolated_hook(None);

        assert_eq!(leader_res[0].as_ref().unwrap().seq, 1);
        assert!(follower1_err.contains("reject bad"), "{follower1_err}");
        assert_eq!(
            follower2_res,
            Err("the store is busy with other work".into()),
            "expired follower must return busy instead of committing during isolated retry"
        );
        assert_eq!(
            store.event_head().unwrap(),
            1,
            "expired follower must write nothing to SQLite"
        );
    }

    #[test]
    fn panicking_follower_clock_does_not_wedge_append_queue() {
        let dir = crate::TestDir::new("vapor-follower-panic");
        let store = VaporStore::open(&dir.join("vapor.db"), "h").unwrap();

        let make_ev = |n: u64| {
            Append::built_in(
                draft("harness.updated", "claude:work", n),
                "h",
                Origin::INTERNAL,
                Timestamp::from_millis(300 + n),
            )
            .unwrap()
        };

        struct ControlledClock {
            base: Instant,
            elapsed: std::sync::Mutex<Duration>,
            cv: std::sync::Condvar,
        }
        impl WaitClock for ControlledClock {
            fn now(&self) -> Instant {
                self.base + *self.elapsed.lock().unwrap()
            }
            fn pause(&self, _step: Duration) {
                let mut elapsed = self.elapsed.lock().unwrap();
                while elapsed.is_zero() {
                    elapsed = self.cv.wait(elapsed).unwrap();
                }
            }
        }

        struct PanicClock {
            base: Instant,
            paused_tx: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
            go_rx: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl WaitClock for PanicClock {
            fn now(&self) -> Instant {
                self.base
            }
            fn pause(&self, _step: Duration) {
                if let Some(tx) = self.paused_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.go_rx.lock().unwrap().take() {
                    let _ = rx.recv();
                }
                panic!("custom WaitClock::pause panicked");
            }
        }

        let held = store.lock();
        let leader_clock = Arc::new(ControlledClock {
            base: Instant::now(),
            elapsed: std::sync::Mutex::new(Duration::ZERO),
            cv: std::sync::Condvar::new(),
        });
        let leader_deadline = Deadline::after(leader_clock.clone(), Duration::from_millis(1));
        let leader = {
            let store = store.clone();
            let ev = make_ev(1);
            std::thread::spawn(move || store.append_events_until(&[ev], Some(&leader_deadline)))
        };
        store.gate.wait_for_waiters(0, 1);

        let (paused_tx, paused_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        let follower_clock = Arc::new(PanicClock {
            base: Instant::now(),
            paused_tx: std::sync::Mutex::new(Some(paused_tx)),
            go_rx: std::sync::Mutex::new(Some(go_rx)),
        });
        let follower_deadline = Deadline::after(follower_clock, Duration::from_secs(5));
        let follower = {
            let store = store.clone();
            let ev = make_ev(2);
            std::thread::spawn(move || store.append_events_until(&[ev], Some(&follower_deadline)))
        };
        store.append_queue.wait_for_pending(1);
        paused_rx.recv().unwrap();

        // Expire the leader so it promotes the paused follower while setting q.active = true.
        *leader_clock.elapsed.lock().unwrap() = Duration::from_millis(2);
        leader_clock.cv.notify_all();
        assert_eq!(
            leader.join().unwrap(),
            Err("the store is busy with other work".into())
        );

        // Unblock the promoted follower so its custom clock panics on unwind.
        go_tx.send(()).unwrap();
        assert!(
            follower.join().is_err(),
            "follower must unwind on panicking clock"
        );
        drop(held);

        // A subsequent append must not wedge behind q.active == true.
        let after = store
            .append_events(&[make_ev(3)], Some(Duration::from_millis(200)))
            .expect("append queue must recover after panicking follower");
        assert_eq!(after[0].as_ref().unwrap().seq, 1);
        assert_eq!(store.event_head().unwrap(), 1);
    }
}
