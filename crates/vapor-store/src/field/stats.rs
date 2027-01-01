// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Count outcomes locally, after a request finishes. A failed
//! measurement leaves the caller's result and the board's cursor untouched.

use super::{Author, SqlRow, SqliteConn, VaporStore};
use crate::{GateGuard, StoreGuard};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    hash::{BuildHasher, RandomState},
    sync::Mutex,
    time::{Duration, Instant},
};
use vapor_proto::field::{
    Action, Board, ConflictKind, Kind, MatchReason,
    stats::{Caller, Counts, LATENCY_US, MAX_DAYS, Operation, Row, Stats, Storage},
};

#[cfg(test)]
mod tests;

const DAY: u64 = 86_400;
const BATCH: u32 = 32;
const MAX_PENDING: usize = 128;
const MAX_DROPPED: usize = 32;

pub fn enabled() -> bool {
    let stats = std::env::var("VAPOR_FIELD_STATS").ok();
    let dnt = std::env::var("DO_NOT_TRACK").ok();
    enabled_for(stats.as_deref(), dnt.as_deref())
}

fn enabled_for(stats: Option<&str>, dnt: Option<&str>) -> bool {
    let off = |s: &str| s.trim() == "0" || s.trim().eq_ignore_ascii_case("false");
    !stats.is_some_and(off) && !dnt.is_some_and(|s| !s.trim().is_empty() && !off(s))
}

fn day(at: u64) -> u64 {
    at - at % DAY
}

fn first(through: u64, days: u32) -> u64 {
    through.saturating_sub(u64::from(days - 1) * DAY)
}

fn scope(project: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"vapor.field.stats\0")
        .chain_update(project)
        .finalize()
        .into()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    project: [u8; 32],
    day: u64,
    operation: Operation,
    caller: Caller,
}

impl Key {
    fn new(project: &str, author: Author<'_>, action: &Action, at: u64) -> Option<Self> {
        let caller = match author {
            Author::Person => Caller::Terminal,
            Author::Session(_) => Caller::Session,
            Author::Local(_) => Caller::Standalone,
        };
        let operation = match action {
            Action::Stats { .. } => return None,
            Action::Read(q) if q.suggest => Operation::Ask,
            Action::Read(q) if q.history => Operation::History,
            Action::Read(q) if !q.words.is_empty() => Operation::Search,
            Action::Read(q) if q.file.is_some() => Operation::File,
            Action::Read(q) if q.topic.is_some() => Operation::Topic,
            Action::Read(_) => Operation::Board,
            Action::Status(s) if s.next.is_some() => Operation::Next,
            Action::Status(s) if s.after.is_some() => Operation::Changes,
            Action::Status(_) => Operation::Status,
            Action::Write(draft) => match draft.kind {
                Kind::Work => Operation::Work,
                Kind::Note => Operation::Note,
                Kind::Decision => Operation::Decide,
            },
            Action::Reserve(_) => Operation::Reserve,
            Action::Renew(_) => Operation::Renew,
            Action::Done(_) => Operation::Done,
            Action::Finish(_) => Operation::Finish,
        };
        Some(Self {
            project: scope(project),
            day: day(at),
            operation,
            caller,
        })
    }
}

fn read_counts(c: &mut Counts, b: &Board, author: Author<'_>, at: u64) {
    let reader = author.identity().ok().flatten();
    for entry in &b.entries {
        match (&reader, &entry.session) {
            (Some(a), Some(b)) if a == b => c.own_records += 1,
            (Some(_), Some(_)) => {
                c.peer_records += 1;
                match entry.draft.kind {
                    Kind::Note => {
                        let age = at.saturating_sub(entry.at);
                        c.peer_notes += 1;
                        c.peer_notes_over_day += u64::from(age >= DAY);
                        c.peer_notes_over_week += u64::from(age >= 7 * DAY);
                    }
                    Kind::Decision => c.peer_decisions += 1,
                    Kind::Work => c.peer_active_work += u64::from(entry.ended.is_none()),
                }
            }
            _ => c.unattributed_records += 1,
        }
    }
    c.peer_hits = u64::from(c.peer_records > 0);
    c.chapter_lookups = u64::from(b.searched_chapters);
    c.chapters = b.chapters.len() as u64;
    c.chapter_hits = u64::from(c.chapters > 0);
    c.related_hits = u64::from(
        c.related_lookups > 0
            && b.matches
                .iter()
                .any(|m| m.reason == MatchReason::RelatedNote),
    );
    for i in &b.request_impact {
        // One request can cite several decisions, or surface on repeated reads.
        c.linked_requests = c.linked_requests.saturating_add(i.requests);
        c.stale_requests = c.stale_requests.saturating_add(i.stale);
        c.checked_requests = c.checked_requests.saturating_add(i.checks);
    }
    if let Some(s) = &b.status {
        c.removed = s.removed.len() as u64;
    }
    c.truncated = u64::from(
        b.more
            || b.status
                .as_ref()
                .is_some_and(|s| s.more_notes || s.next.is_some()),
    );
    c.hits = u64::from(
        !b.entries.is_empty() || c.chapters > 0 || c.linked_requests > 0 || c.removed > 0,
    );
    c.misses = 1 - c.hits;
}

fn measure(
    author: Author<'_>,
    action: &Action,
    reply: Option<(&Board, usize)>,
    at: u64,
    elapsed: Duration,
) -> Counts {
    let mut c = Counts {
        calls: 1,
        max_us: elapsed
            .as_nanos()
            .div_ceil(1_000)
            .try_into()
            .unwrap_or(u64::MAX),
        files_attempted: match action {
            Action::Reserve(r) => r.files.len() as u64,
            Action::Write(d) if d.kind == Kind::Work => 1,
            Action::Renew(r) | Action::Finish(r) => r.targets.len() as u64,
            Action::Done(_) => 1,
            _ => 0,
        },
        related_lookups: u64::from(matches!(action, Action::Read(q) if q.related)),
        ..Counts::default()
    };
    c.latency[LATENCY_US.partition_point(|&bound| bound < c.max_us)] = 1;
    let Some((board, bytes)) = reply else {
        c.errors = 1;
        return c;
    };
    c.response_bytes = bytes as u64;
    c.replays = u64::from(board.replayed || board.reused_note);
    for conflict in &board.conflicts {
        c.conflicts += 1;
        match conflict.kind {
            ConflictKind::Reserved | ConflictKind::WrongWriter => c.peer_conflicts += 1,
            ConflictKind::AlreadyYours => c.own_conflicts += 1,
            ConflictKind::Stale => c.stale += 1,
            ConflictKind::Ended => c.ended += 1,
            ConflictKind::Missing => c.missing += 1,
        }
    }
    if c.replays > 0 || c.conflicts > 0 {
        return c;
    }
    let files = board.entries.len() as u64;
    match action {
        Action::Read(_) | Action::Status(_) => read_counts(&mut c, board, author, at),
        Action::Reserve(_) => c.files_acquired = files,
        Action::Write(d) if d.kind == Kind::Work => c.files_acquired = files,
        Action::Renew(_) => {
            c.files_renewed = files;
            c.repeat_renewals = board
                .entries
                .iter()
                .filter(|e| e.revision.is_some_and(|r| r > 2))
                .count() as u64;
        }
        Action::Done(_) | Action::Finish(_) => c.files_finished = files,
        _ => {}
    }
    c
}

// [field.project] Store keyed tags only in process memory. Give colliding
// tags four places to land, newest first, within the same fixed capacity.
// A busy notes page cannot evict conflicts. No tag or key reaches SQLite.
const SLOTS: usize = 2048;
const WAYS: usize = 4;
const ACTIVE_LIMIT: usize = 128;

fn bucket(tag: u64) -> std::ops::Range<usize> {
    let start = (tag as usize % (SLOTS / WAYS)) * WAYS;
    start..start + WAYS
}

#[derive(Default)]
struct Slots<T>(Vec<Option<(u64, T)>>);

impl<T: Copy> Slots<T> {
    fn mark(&mut self, tag: u64, value: T) {
        if self.0.is_empty() {
            self.0.resize(SLOTS, None);
        }
        let slots = &mut self.0[bucket(tag)];
        let i = slots
            .iter()
            .position(|s| s.is_some_and(|(old, _)| old == tag))
            .or_else(|| slots.iter().position(Option::is_none))
            .unwrap_or(WAYS - 1);
        slots.copy_within(..i, 1);
        slots[0] = Some((tag, value));
    }

    fn take(&mut self, tag: u64) -> Option<T> {
        self.0
            .get_mut(bucket(tag))?
            .iter_mut()
            .find(|s| s.is_some_and(|(old, _)| old == tag))?
            .take()
            .map(|(_, value)| value)
    }
}

type Recent = Slots<u64>;

impl Recent {
    fn consume(&mut self, tag: u64, at: u64, window: u64) -> u64 {
        u64::from(
            self.take(tag)
                .and_then(|then| at.checked_sub(then))
                .is_some_and(|age| age <= window),
        )
    }

    fn get(&self, tag: u64) -> Option<u64> {
        self.0
            .get(bucket(tag))?
            .iter()
            .flatten()
            .find(|(old, _)| *old == tag)
            .map(|(_, value)| *value)
    }
}

#[derive(Default)]
struct Signals {
    salt: RandomState,
    // Project tag, session tag, and last successful call.
    active: std::collections::VecDeque<(u64, u64, u64)>,
    // Track the reservation that blocked a session separately from the path.
    conflicts: Slots<(u64, u64)>,
    released: Recent,
    notes: Recent,
    seen: Recent,
    finishes: Recent,
}

impl Signals {
    fn activity(&mut self, key: &Key, session: &str, at: u64, c: &mut Counts) {
        let project = self.salt.hash_one(key.project);
        let caller = self.salt.hash_one((project, session));
        self.active.retain(|&(_, who, then)| {
            caller != who && at.checked_sub(then).is_some_and(|age| age <= 60)
        });
        if self.active.len() == ACTIVE_LIMIT {
            self.active.pop_front();
        }
        self.active.push_back((project, caller, at));
        let n = self
            .active
            .iter()
            .filter(|&&(p, _, _)| p == project)
            .count();
        c.activity_samples = 1;
        c.active_sessions_sum_60s = n as u64;
        c.calls_with_four_sessions_60s = u64::from(n >= 4);
    }

    fn grant(&mut self, tag: u64, at: u64, c: &mut Counts) {
        c.files_after_peer_note_30m += self.notes.consume(tag, at, 1800);
        c.files_after_own_finish_60s += self.finishes.consume(tag, at, 60);
        if let Some((then, blocker)) = self.conflicts.take(tag)
            && at.checked_sub(then).is_some_and(|age| age <= 3600)
        {
            c.files_after_peer_conflict_1h += 1;
            if let Some(end) = self.released.get(blocker)
                && (then..=at).contains(&end)
            {
                c.observed_handoffs += 1;
                c.handoff_seconds += at - end;
            }
        }
    }
}

fn follow_through(
    buffer: &Buffer,
    key: Key,
    author: Author<'_>,
    board: &Board,
    at: u64,
    c: &mut Counts,
) {
    let Author::Session(session) = author else {
        return;
    };
    let Ok(mut signals) = buffer.signals.lock() else {
        return;
    };
    let signals = signals.get_or_insert_with(Signals::default);
    signals.activity(&key, session, at, c);
    if board.replayed
        || (c.peer_notes == 0
            && c.peer_conflicts == 0
            && c.files_finished == 0
            && c.files_acquired == 0)
    {
        return;
    }
    let scope = signals.salt.hash_one((key.project, session));
    for conflict in &board.conflicts {
        if conflict.kind == ConflictKind::Reserved
            && let Some(holder) = &conflict.entry
            && holder
                .session
                .as_deref()
                .is_some_and(|writer| writer != session)
            && let Some(file) = &holder.draft.file
        {
            let tag = signals.salt.hash_one((scope, file));
            let blocker = signals.salt.hash_one((key.project, holder.id));
            signals.conflicts.mark(tag, (at, blocker));
        }
    }
    for entry in &board.entries {
        let Some(writer) = entry.session.as_deref() else {
            continue;
        };
        if entry.draft.kind == Kind::Note && c.peer_notes > 0 && writer != session {
            let note = signals.salt.hash_one((scope, entry.id));
            c.repeat_peer_notes_30m += signals.seen.consume(note, at, 1800);
            signals.seen.mark(note, at);
            if let Some(file) = &entry.draft.file {
                signals.notes.mark(signals.salt.hash_one((scope, file)), at);
            }
        } else if entry.draft.kind == Kind::Work
            && writer == session
            && let Some(file) = &entry.draft.file
        {
            let tag = signals.salt.hash_one((scope, file));
            if c.files_finished > 0 {
                signals.finishes.mark(tag, at);
                signals
                    .released
                    .mark(signals.salt.hash_one((key.project, entry.id)), at);
            } else if c.files_acquired > 0 {
                signals.grant(tag, at, c);
            }
        }
    }
}

#[derive(Default)]
struct Pending {
    rows: BTreeMap<Key, Counts>,
    // Preserve a lower bound on lost calls without allocating a histogram
    // per overflowing key. This buffer has a separate fixed capacity.
    dropped: BTreeMap<Key, u64>,
    samples: u32,
    last: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Buffer {
    // A report must see either the in-flight batch or its SQL commit, once.
    flush: Mutex<()>,
    pending: Mutex<Pending>,
    signals: Mutex<Option<Signals>>,
}

impl Pending {
    fn add(&mut self, key: Key, counts: &Counts) {
        if self.rows.len() < MAX_PENDING || self.rows.contains_key(&key) {
            self.rows.entry(key).or_default().add(counts);
            self.samples = self
                .samples
                .saturating_add(counts.calls.min(BATCH.into()) as u32);
        } else if self.dropped.len() < MAX_DROPPED || self.dropped.contains_key(&key) {
            let dropped = self.dropped.entry(key).or_default();
            *dropped = dropped
                .saturating_add(counts.calls)
                .saturating_add(counts.dropped);
        }
    }
}

/// [field.project] One local monotonic clock per daemon read. Only the six
/// elapsed durations and their common sample count reach the stored row.
#[derive(Clone, Copy)]
pub struct ReadTiming {
    last: Instant,
    micros: [u64; 6],
}

pub enum Phase {
    Caller,
    Project,
    Store,
    Reader,
    Records,
    Chapters,
}

impl ReadTiming {
    pub fn new(start: Instant) -> Self {
        Self {
            last: start,
            micros: [0; 6],
        }
    }

    pub fn mark(&mut self, phase: Phase) {
        self.mark_at(phase, Instant::now());
    }

    fn mark_at(&mut self, phase: Phase, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last);
        self.micros[phase as usize] = elapsed.as_micros().try_into().unwrap_or(u64::MAX);
        self.last = now;
    }

    fn add_to(self, sample: &mut Counts) {
        sample.timed_reads = 1;
        [
            sample.caller_us,
            sample.project_us,
            sample.store_us,
            sample.reader_us,
            sample.records_us,
            sample.chapters_us,
        ] = self.micros;
    }
}

/// [field.project] Skip stats reads, opt-outs, and times outside SQLite's range.
/// An unnamed standalone reader and a terminal reader have the same board
/// permissions, but only the terminal can ask the daemon to search chapters.
pub enum Client<'a> {
    Standalone(Author<'a>),
    Vapor(Author<'a>),
    TimedRead(Author<'a>, ReadTiming),
}

/// A standalone process writes before it exits. Daemon calls share a batch.
/// Only a board reply has an encoded length. Count other failures as errors
/// without passing their messages to the recorder.
pub fn record(
    db: &VaporStore,
    project: &str,
    client: Client<'_>,
    action: &Action,
    reply: Option<(&Board, usize)>,
    at: u64,
    elapsed: Duration,
) {
    if !enabled() || at > i64::MAX as u64 {
        return;
    }
    let (Client::Standalone(author) | Client::Vapor(author) | Client::TimedRead(author, _)) =
        client;
    let Some(mut key) = Key::new(project, author, action, at) else {
        return;
    };
    if matches!(client, Client::Standalone(_)) {
        key.caller = Caller::Standalone;
    }
    let mut counts = measure(author, action, reply, at, elapsed);
    if let Some((board, _)) = reply {
        if let (Client::TimedRead(_, timing), Action::Read(_)) = (client, action) {
            timing.add_to(&mut counts);
        }
        follow_through(&db.field_stats, key, author, board, at, &mut counts);
    }
    enqueue(db, key, counts);
}

fn enqueue(db: &VaporStore, key: Key, counts: Counts) {
    let Ok(mut p) = db.field_stats.pending.lock() else {
        return;
    };
    p.add(key, &counts);
    if db.path.is_none()
        || p.samples >= BATCH
        || p.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
    {
        drop(p);
        flush(db);
    }
}

// Yield to every waiting writer on this store.
fn try_writer(db: &VaporStore) -> Option<StoreGuard<'_>> {
    let mut state = db.gate.state.try_lock().ok()?;
    if state.held || state.urgent_waiting != 0 || state.normal_waiting != 0 {
        return None;
    }
    state.held = true;
    drop(state);
    let gate = GateGuard(&db.gate);
    Some(StoreGuard {
        inner: db.inner.try_lock().ok()?,
        _gate: gate,
    })
}

/// Test for a partial batch without waiting on a request. A busy buffer
/// gets another chance at the next checkpoint.
pub fn pending(db: &VaporStore) -> bool {
    db.field_stats
        .pending
        .try_lock()
        .is_ok_and(|p| !p.rows.is_empty() || !p.dropped.is_empty())
}

/// [field.project] Retry a partial batch on the daemon's blocking pool,
/// including when idle or closing. Yield if a board change needs the writer.
pub fn flush(db: &VaporStore) {
    if !pending(db) {
        return;
    }
    let buffer = &db.field_stats;
    let Ok(_flush) = buffer.flush.try_lock() else {
        return;
    };
    let Some(writer) = try_writer(db) else { return };
    let Ok(mut p) = buffer.pending.lock() else {
        return;
    };
    let mut rows = std::mem::take(&mut p.rows);
    let dropped = std::mem::take(&mut p.dropped);
    p.samples = 0;
    p.last = Some(Instant::now());
    drop(p);
    for (key, lost) in dropped {
        let counts = rows.entry(key).or_default();
        counts.dropped = counts.dropped.saturating_add(lost);
    }
    let Some(latest) = rows.keys().map(|key| key.day).max() else {
        return;
    };
    // The daemon can retry later. A standalone process exits after this
    // request, so give a competing commit a short chance to finish.
    let wait = if db.path.is_none() && rows.keys().all(|k| k.caller == Caller::Standalone) {
        Duration::from_millis(2)
    } else {
        Duration::ZERO
    };
    let result = writer.conn.with_tx_for(wait, |conn| {
        let first_day = first(latest, MAX_DAYS);
        // Other projects can have a backlog after a long pause. Bound
        // the work this request does while it holds the shared writer.
        conn.execute_cached(
            "DELETE FROM field_stats WHERE (project_hash,day,dimensions) IN (
                 SELECT project_hash,day,dimensions FROM field_stats INDEXED BY field_stats_age
                 WHERE day < ?1 ORDER BY day LIMIT 64
             )",
            &[first_day.into()],
        )?;
        for (key, counts) in &rows {
            if key.day >= first_day {
                persist(conn, key, counts)?;
            }
        }
        Ok(())
    });
    drop(writer);
    if result.is_ok() {
        db.record_commit();
    } else if let Ok(mut p) = buffer.pending.lock() {
        for (key, counts) in rows {
            p.add(key, &counts);
        }
    }
}

fn persist(conn: &SqliteConn, key: &Key, counts: &Counts) -> Result<(), String> {
    let dimensions =
        serde_json::to_string(&(key.operation, key.caller)).map_err(|e| e.to_string())?;
    let mut args = vec![
        key.project.to_vec().into(),
        key.day.into(),
        dimensions.into(),
    ];
    let found = conn.query_cached(
        "SELECT counts FROM field_stats WHERE project_hash=?1 AND day=?2 AND dimensions=?3",
        &args,
    )?;
    let Ok(saved) = found.first().map(|r| r.json::<Counts>(0)).transpose() else {
        // Keep the unreadable row for the report to flag. Retrying this
        // sample would prevent every other project in the batch from saving.
        return Ok(());
    };
    let mut total = saved.unwrap_or_default();
    total.add(counts);
    args.push(
        serde_json::to_string(&total)
            .map_err(|e| e.to_string())?
            .into(),
    );
    conn.execute_cached(
        "INSERT INTO field_stats(project_hash,day,dimensions,counts) VALUES(?1,?2,?3,?4)
         ON CONFLICT(project_hash,day,dimensions) DO UPDATE SET counts=excluded.counts",
        &args,
    )?;
    Ok(())
}

fn decode(project: [u8; 32], row: SqlRow) -> Result<(Key, Counts), String> {
    let failed = "Cannot read local Field statistics. Check the Field database.";
    let (operation, caller) = row.json(1).map_err(|_| failed)?;
    let counts = row.json(2).map_err(|_| failed)?;
    Ok((
        Key {
            project,
            day: row.get_u64(0),
            operation,
            caller,
        },
        counts,
    ))
}

// Scan only on explicit request, outside the flush lock. The separate
// snapshot holds the clock, the saved reservations, and renewal count fixed.
fn census(db: &VaporStore, project: &str, now: u64) -> Result<Storage, String> {
    db.field_reader(true, |conn| {
        conn.with_snapshot(|conn| {
            let at = super::project_time(conn, project, now)?;
            let rows = conn.query_cached(
                "SELECT count(*) FILTER (WHERE kind='note'),
                    count(*) FILTER (WHERE kind='decision' AND ended IS NULL),
                    count(*) FILTER (WHERE kind='decision' AND ended IS NOT NULL),
                    count(*) FILTER (WHERE kind='work' AND ended IS NULL AND expires>?2),
                    count(*) FILTER (WHERE kind='work' AND ended IS NOT NULL),
                    count(*) FILTER (WHERE kind='work' AND ended IS NULL AND expires<=?2),
                    (SELECT count(*) FROM field_renewals WHERE project=?1),
                    sum(length(CAST(body AS BLOB))),
                    sum(length(CAST(body AS BLOB))) FILTER
                        (WHERE kind='work' AND (ended IS NOT NULL OR expires<=?2))
             FROM field_entries INDEXED BY field_recent WHERE project=?1",
                &[project.into(), at.into()],
            )?;
            let r = &rows[0];
            Ok(Storage {
                notes: r.get_u64(0),
                decisions: r.get_u64(1),
                replaced: r.get_u64(2),
                active: r.get_u64(3),
                finished: r.get_u64(4),
                expired: r.get_u64(5),
                renewals: r.get_u64(6),
                body_bytes: r.get_u64(7),
                past_work_body_bytes: r.get_u64(8),
            })
        })
    })
}

/// [field.project] Read the selected UTC days and include this process's
/// uncommitted counters. Never include another project's totals.
pub(super) fn report(
    db: &VaporStore,
    project: &str,
    days: u32,
    storage: bool,
    now: u64,
) -> Result<Board, String> {
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(format!("Use --days with a number from 1 to {MAX_DAYS}."));
    }
    let through_day = day(now.min(i64::MAX as u64));
    let first_day = first(through_day, days);
    let storage = storage.then(|| census(db, project, now)).transpose()?;
    let project = scope(project);
    let buffer = &db.field_stats;
    let failed = "Cannot read local Field statistics. Try the request again.";
    let _flush = buffer.flush.lock().map_err(|_| failed)?;
    let mut rows = db.read(|conn| {
        conn.query_cached(
            "SELECT day,dimensions,counts FROM field_stats
             WHERE project_hash=?1 AND day BETWEEN ?2 AND ?3",
            &[
                project.to_vec().into(),
                first_day.into(),
                through_day.into(),
            ],
        )?
        .into_iter()
        .map(|row| decode(project, row))
        .collect::<Result<BTreeMap<_, _>, _>>()
    })?;
    let p = buffer.pending.lock().map_err(|_| failed)?;
    let mut pending = 0_u64;
    for (&key, counts) in &p.rows {
        if key.project == project && (first_day..=through_day).contains(&key.day) {
            pending = pending.saturating_add(counts.calls);
            rows.entry(key).or_default().add(counts);
        }
    }
    for (&key, &lost) in &p.dropped {
        if key.project == project && (first_day..=through_day).contains(&key.day) {
            let counts = rows.entry(key).or_default();
            counts.dropped = counts.dropped.saturating_add(lost);
        }
    }
    drop(p);
    drop(_flush);
    let mut total = Counts::default();
    let rows = rows
        .into_iter()
        .map(|(k, counts)| {
            total.add(&counts);
            Row {
                day: k.day,
                operation: k.operation,
                caller: k.caller,
                counts,
            }
        })
        .collect();
    let stats = Stats {
        days,
        storage,
        through_day,
        recording: enabled(),
        pending,
        latency_bounds_us: LATENCY_US,
        total,
        rows,
    };
    Ok(Board {
        stats: Some(stats),
        ..Board::default()
    })
}
