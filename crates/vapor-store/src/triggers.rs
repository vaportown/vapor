// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Triggers in `vapor.db`: the stored records with their revisions and owners, the
//! idempotent commands that write them, the firings, and the evaluator's cursor.
//!
//! Every change to a trigger and every firing records its event in the same
//! transaction, so the log and the tables never disagree.

use serde::Serialize;
use serde_json::{Value, json};
use vapor_events::{Append, Draft, Origin, Refs, Subject, Timestamp, Trust};

use super::VaporStore;
use crate::events::{head, insert};
use crate::sqlite_ffi::{SqlRow, SqlVal, SqliteConn};

/// The cursor name the trigger evaluator keeps in `event_cursors`.
pub const EVALUATOR: &str = "triggers";
/// The owner of a trigger the person wrote, with the local token.
pub const PERSON: &str = "user";
/// The owner of a built-in trigger.
pub const CORE: &str = "core";
const GENERATION_KEY: &str = "triggers_generation";
const TRIGGER_COLUMNS: &str = "id, name, owner, spec, enabled, revision, since, created, updated";
const FIRING_COLUMNS: &str = "id, trigger_id, firing_key, source, revision, state, reason, count, \
    first_event, last_event, first_at, last_at, recorded, trust, depth, result, created, updated, phase";

/// The `phase` of a stored `starting` firing whose command runs.
const RUNNING: &str = "running";
/// The `phase` of a stored `failed` firing whose command's result is unknown.
const UNKNOWN: &str = "unknown";

/// Adds what this build keeps beside the tables `triggers.sql` makes, to a database
/// any build wrote. Additive and idempotent: an older build ignores the column, and
/// its states stay within the table's `CHECK`, so that build opens the file.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    let has_phase = !conn
        .query(
            "SELECT 1 FROM pragma_table_info('trigger_firings') WHERE name = 'phase'",
            &[],
        )?
        .is_empty();
    if !has_phase {
        add_phase(conn)?;
    }
    Ok(())
}

/// Adds the `phase` column. Another process opening the same file may add it first,
/// between the check and this: the column is there either way.
fn add_phase(conn: &SqliteConn) -> Result<(), String> {
    // A running command is stored `starting` with phase `running`; an unknown
    // result is stored `failed` with phase `unknown`.
    match conn.exec_batch("ALTER TABLE trigger_firings ADD COLUMN phase TEXT") {
        Err(err) if err.contains("duplicate column") => Ok(()),
        other => other,
    }
}

/// What claiming a waiting firing for its commands found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// It was waiting and is this caller's to run.
    Claimed,
    /// Its trigger changed or went since it was recorded.
    Changed,
    /// It is claimed already, or finished.
    Taken,
}

/// The reason a firing gives when its trigger changed after one of its commands ran.
pub const CHANGED_WHILE_RAN: &str =
    "the trigger changed while its command ran; the actions after it did not run";

/// What recording a command's end left.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEnd {
    /// The chain goes on to the next action.
    Next,
    /// The firing finished: the command failed, or its trigger changed.
    Finished(Box<FiringRow>),
}

/// What recording a `start` action's session found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartClaim {
    /// The session record was written with its key, and the firing says so.
    Recorded(Option<u64>),
    /// A session record already holds the key: a session was started for it.
    Exists,
    /// A session record holds the key and names another firing, or none: it is
    /// not this firing's, and nothing was written.
    Foreign,
    /// The firing is not claimed, or its trigger changed; nothing was written.
    NotClaimed,
}

/// The facet a session record a `start` wrote carries, naming its firing.
const START_FACET: &str = "vapor.trigger";

/// One stored trigger.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TriggerRow {
    pub id: String,
    pub name: String,
    /// `user`, `mission/<id>`, `plugin/<id>`, or `core`.
    pub owner: String,
    pub definition: Value,
    pub enabled: bool,
    pub revision: u64,
    /// The log position it matches events after.
    pub since: u64,
    pub created: Timestamp,
    pub updated: Timestamp,
}

/// One firing: a trigger fired once, or would have and was suppressed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FiringRow {
    pub id: String,
    pub trigger: String,
    pub key: String,
    /// The source that matched, or `manual`.
    pub source: String,
    pub revision: u64,
    /// `starting` (recorded, its actions not started), `running` (its command
    /// runs), `done`, `suppressed`, `failed`, or `unknown` (the daemon stopped while
    /// its command ran, so whether it finished is not known).
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Events merged into this firing, itself included.
    pub count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_event: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event: Option<u64>,
    pub first: Timestamp,
    pub last: Timestamp,
    /// The position of the event that records it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<u64>,
    #[serde(skip)]
    pub trust: Trust,
    #[serde(skip)]
    pub depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    pub created: Timestamp,
    pub updated: Timestamp,
}

/// What a trigger command changes.
#[derive(Debug, Clone, PartialEq)]
pub enum TriggerChange {
    Create {
        name: String,
        spec: Value,
        enabled: bool,
    },
    Remove,
    Enable,
    Disable,
    Update {
        name: String,
        spec: Value,
    },
}

/// One idempotent write.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerCommand {
    pub request_id: String,
    /// Taken from the token that sent the command.
    pub owner: String,
    /// The trigger's id or name; `None` for a create.
    pub target: Option<String>,
    /// Refuse the write when the trigger's revision differs.
    pub expected_revision: Option<u64>,
    pub change: TriggerChange,
    /// The command as sent, so a request id reused for another command is refused.
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerError {
    NotFound(String),
    Conflict(String),
    /// The writer may not change this trigger: it belongs to someone else, or it is
    /// built in and cannot be removed.
    Forbidden(String),
    Store(String),
}

impl From<String> for TriggerError {
    fn from(err: String) -> Self {
        Self::Store(err)
    }
}

/// The answer to a command, and the latest position it recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    pub response: Value,
    pub head: Option<u64>,
}

/// A firing the evaluator or a firing by hand records.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFiring {
    pub id: String,
    pub trigger: String,
    pub trigger_name: String,
    pub revision: u64,
    pub key: String,
    pub source: String,
    /// `Some(reason)` records a suppressed firing.
    pub suppressed: Option<String>,
    pub count: u64,
    pub first_event: Option<u64>,
    pub last_event: Option<u64>,
    pub first: Timestamp,
    pub last: Timestamp,
    /// Trust mark and depth of the event that caused it.
    pub trust: Trust,
    pub depth: u32,
    pub refs: Refs,
    /// The position of the earliest event in its cause chain, or `None` for a
    /// firing by hand. Firings are counted per root against [`MAX_ROOT_FIRINGS`].
    pub root: Option<u64>,
    /// Folds the event into the trigger's oldest firing left `starting` whose
    /// command has not started, raising its count, in the same transaction as the
    /// cursor. When there is none, the firing is recorded as a new one, which waits
    /// for the running ones, so a matched event always leaves a record.
    pub merge: bool,
    /// For a trigger that starts a session: a new firing past this many of the
    /// trigger's firings recorded in the [`RATE_WINDOW_MS`] before it, suppressed
    /// ones aside, is recorded suppressed with the reason.
    pub hourly: Option<u64>,
}

/// The window [`NewFiring::hourly`] counts a trigger's firings over: an hour.
pub const RATE_WINDOW_MS: u64 = 60 * 60 * 1000;
/// How the reason of a firing suppressed by [`NewFiring::hourly`] begins.
const RATE_REASON: &str = "the trigger fired";

/// The most triggers one host holds.
pub const MAX_TRIGGERS: u64 = 1000;

/// The most firings one root event may cause, across every trigger and pass. The
/// one after is recorded suppressed with the reason; the rest are not recorded.
pub const MAX_ROOT_FIRINGS: u64 = 256;

/// Why recording firings was refused without recording anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordError {
    /// Triggers changed since the caller read them; read them again and decide again.
    Stale,
    /// Another writer moved the cursor.
    CursorMoved,
    Store(String),
}

fn int(value: u64) -> SqlVal {
    SqlVal::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

fn opt_int(value: Option<u64>) -> SqlVal {
    value.map_or(SqlVal::Null, int)
}

fn opt_u64(row: &SqlRow, idx: usize) -> Option<u64> {
    row.0
        .get(idx)
        .and_then(SqlVal::as_i64)
        .map(|v| v.max(0) as u64)
}

fn ts(row: &SqlRow, idx: usize) -> Timestamp {
    Timestamp::from_millis(row.get_u64(idx))
}

fn decode_trigger(row: &SqlRow) -> Result<TriggerRow, String> {
    Ok(TriggerRow {
        id: row.get_string(0),
        name: row.get_string(1),
        owner: row.get_string(2),
        definition: row.json(3).map_err(|e| format!("stored trigger: {e}"))?,
        enabled: row.get_i64(4) != 0,
        revision: row.get_u64(5),
        since: row.get_u64(6),
        created: ts(row, 7),
        updated: ts(row, 8),
    })
}

fn decode_firing(row: &SqlRow) -> Result<FiringRow, String> {
    let trust = row.get_string(13);
    let stored = row.get_string(5);
    let state = match (stored.as_str(), row.get_opt_string(18).as_deref()) {
        ("starting", Some(RUNNING)) => RUNNING.to_owned(),
        ("failed", Some(UNKNOWN)) => UNKNOWN.to_owned(),
        _ => stored,
    };
    Ok(FiringRow {
        id: row.get_string(0),
        trigger: row.get_string(1),
        key: row.get_string(2),
        source: row.get_string(3),
        revision: row.get_u64(4),
        state,
        reason: row.get_opt_string(6),
        count: row.get_u64(7),
        first_event: opt_u64(row, 8),
        last_event: opt_u64(row, 9),
        first: ts(row, 10),
        last: ts(row, 11),
        recorded: opt_u64(row, 12),
        trust: Trust::parse(&trust).ok_or_else(|| format!("stored trust mark {trust:?}"))?,
        depth: u32::try_from(row.get_i64(14)).unwrap_or(0),
        result: row
            .get_opt_string(15)
            .map(|text| serde_json::from_str(&text))
            .transpose()
            .map_err(|e| format!("stored firing result: {e}"))?,
        created: ts(row, 16),
        updated: ts(row, 17),
    })
}

fn find_trigger(conn: &SqliteConn, target: &str) -> Result<Option<TriggerRow>, String> {
    // An id wins over a name, so a trigger named like another's id cannot hide it.
    let rows = conn.query(
        &format!(
            "SELECT {TRIGGER_COLUMNS} FROM trigger_records WHERE id = ?1 \
             UNION ALL SELECT {TRIGGER_COLUMNS} FROM trigger_records WHERE name = ?1 AND id <> ?1"
        ),
        &[target.into()],
    )?;
    rows.first().map(decode_trigger).transpose()
}

fn read_cursor(conn: &SqliteConn, consumer: &str) -> Result<Option<u64>, String> {
    Ok(conn
        .query_cached(
            "SELECT seq FROM event_cursors WHERE consumer = ?1",
            &[consumer.into()],
        )?
        .first()
        .map(|row| row.get_u64(0)))
}

fn generation(conn: &SqliteConn) -> Result<u64, String> {
    Ok(conn
        .query_cached(
            "SELECT value FROM _vapor_meta WHERE key = ?1",
            &[GENERATION_KEY.into()],
        )?
        .first()
        .and_then(|row| row.get_string(0).parse().ok())
        .unwrap_or(0))
}

fn bump_generation(conn: &SqliteConn) -> Result<(), String> {
    conn.execute(
        "INSERT INTO _vapor_meta(key, value) VALUES (?1, '1') \
         ON CONFLICT(key) DO UPDATE SET value = CAST(value AS INTEGER) + 1",
        &[GENERATION_KEY.into()],
    )?;
    Ok(())
}

/// Appends a built-in trigger-family event inside the caller's transaction.
fn record(
    conn: &SqliteConn,
    host: &str,
    draft: Draft,
    origin: Origin,
    id: Option<String>,
    source: Option<&str>,
    now: Timestamp,
) -> Result<Option<u64>, String> {
    let mut append = Append::built_in(draft, host, origin, now)?;
    append.id = id;
    if let Some(source) = source {
        append.source = source.to_owned();
    }
    append.check()?;
    let data = serde_json::to_string(&append.data).map_err(|e| e.to_string())?;
    Ok(insert(conn, &append, &data)?.map(|event| event.seq))
}

/// Runs `apply` in one transaction that commits only on `Ok(Ok(..))`. A refusal,
/// `Ok(Err(..))`, rolls back whatever `apply` wrote before it, as an error does.
fn tx_or_refuse<T, E>(
    conn: &SqliteConn,
    apply: impl FnOnce(&SqliteConn) -> Result<Result<T, E>, String>,
) -> Result<Result<T, E>, String> {
    let mut refused = None;
    let done = conn.with_tx(|conn| match apply(conn)? {
        Ok(value) => Ok(value),
        Err(refusal) => {
            refused = Some(refusal);
            Err(String::new())
        }
    });
    match (done, refused) {
        (_, Some(refusal)) => Ok(Err(refusal)),
        (Ok(value), None) => Ok(Ok(value)),
        (Err(err), None) => Err(err),
    }
}

fn trigger_subject(id: &str) -> Result<Subject, String> {
    Subject::new("trigger", id)
}

impl VaporStore {
    /// Applies one trigger command and records its event in the same transaction.
    /// A request id already used answers as it did the first time; used for another
    /// command, it is refused.
    // spec[impl event.log.atomic]
    // spec[ref trigger.owner.required+2]
    pub fn trigger_command(
        &self,
        host: &str,
        cmd: &TriggerCommand,
        now: Timestamp,
    ) -> Result<Written, TriggerError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = tx_or_refuse(&guard.conn, |conn| {
            let previous = conn.query(
                "SELECT command, response, owner FROM trigger_commands WHERE request_id = ?1",
                &[cmd.request_id.as_str().into()],
            )?;
            if let Some(row) = previous.first() {
                // A replay answers only the writer that sent the command first: another
                // writer never receives its answer, and never has it applied again.
                if row.get_string(2) != cmd.owner {
                    return Ok(Err(TriggerError::Conflict(
                        "this request id was used by another writer; send a new one".into(),
                    )));
                }
                if row.get_string(0) != cmd.body {
                    return Ok(Err(TriggerError::Conflict(
                        "this request id was used for another command; send a new one".into(),
                    )));
                }
                let response = row.json(1).map_err(|e| format!("stored response: {e}"))?;
                return Ok(Ok(Written {
                    response,
                    head: None,
                }));
            }
            let applied = match apply(conn, host, cmd, now)? {
                Ok(applied) => applied,
                Err(err) => return Ok(Err(err)),
            };
            bump_generation(conn)?;
            conn.execute(
                "INSERT INTO trigger_commands(request_id, owner, command, response, created) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                &[
                    cmd.request_id.as_str().into(),
                    cmd.owner.as_str().into(),
                    cmd.body.as_str().into(),
                    applied.response.to_string().into(),
                    int(now.millis()),
                ],
            )?;
            Ok(Ok(applied))
        });
        // A refusal rolls the transaction back, so nothing written before it stays.
        match outcome {
            Ok(result) => result,
            Err(err) => Err(TriggerError::Store(err)),
        }
    }

    /// Every stored trigger, by name, and the generation they were read at.
    pub fn triggers(&self) -> Result<(u64, Vec<TriggerRow>), String> {
        self.trigger_snapshot(|| {})
    }

    fn trigger_snapshot(
        &self,
        after_rows: impl FnOnce(),
    ) -> Result<(u64, Vec<TriggerRow>), String> {
        // Another connection can commit a new definition between these reads.
        // Never let an older list pass the generation check in record_firings.
        let (version, rows) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let conn = &guard.conn;
            let _snapshot = conn.read_snapshot()?;
            let rows = conn.query(
                &format!("SELECT {TRIGGER_COLUMNS} FROM trigger_records ORDER BY name"),
                &[],
            )?;
            after_rows();
            (generation(conn)?, rows)
        };
        Ok((
            version,
            rows.iter().map(decode_trigger).collect::<Result<_, _>>()?,
        ))
    }

    /// The generation of the stored triggers: it changes with every trigger write.
    pub fn trigger_generation(&self) -> Result<u64, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        generation(&guard.conn)
    }

    /// One trigger by id or name.
    pub fn trigger(&self, target: &str) -> Result<Option<TriggerRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        find_trigger(&guard.conn, target)
    }

    /// Where a named reader of the log stands. A reader the store has not seen
    /// starts at the latest position, so a new evaluator does not fire on history.
    pub fn event_cursor(&self, consumer: &str, now: Timestamp) -> Result<u64, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // A committed cursor is readable while another connection writes.
        // record_firings checks it again when advancing it.
        if let Some(seq) = read_cursor(&guard.conn, consumer)? {
            return Ok(seq);
        }
        // Another evaluator can register this reader before we get the write
        // lock. Read back the winning position in the same transaction.
        guard.conn.with_tx(|conn| {
            let head = head(conn)?;
            conn.execute(
                "INSERT OR IGNORE INTO event_cursors(consumer, seq, updated) VALUES (?1, ?2, ?3)",
                &[consumer.into(), int(head), int(now.millis())],
            )?;
            Ok(read_cursor(conn, consumer)?.unwrap_or(head))
        })
    }

    /// Records firings, each with its `trigger.fired` or `trigger.suppressed` event,
    /// and moves the evaluator's cursor from `cursor.0` to `cursor.1`, all in one
    /// transaction. A firing whose key its trigger already has is skipped, so
    /// handling the same events again after a restart records nothing twice.
    ///
    /// `generation` is the trigger generation the caller decided with; when
    /// triggers changed since, nothing is recorded and the caller decides again.
    /// Returns the firings recorded and the latest position written.
    // spec[impl trigger.fire.once]
    // spec[impl event.log.atomic]
    pub fn record_firings(
        &self,
        host: &str,
        generation_seen: Option<u64>,
        cursor: Option<(u64, u64)>,
        firings: &[NewFiring],
        now: Timestamp,
    ) -> Result<(Vec<FiringRow>, Option<u64>), RecordError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let result = tx_or_refuse(&guard.conn, |conn| {
            if let Some(seen) = generation_seen
                && generation(conn)? != seen
            {
                return Ok(Err(RecordError::Stale));
            }
            if let Some((from, to)) = cursor {
                let moved = conn.execute(
                    "UPDATE event_cursors SET seq = ?1, updated = ?2 WHERE consumer = ?3 AND seq = ?4",
                    &[int(to), int(now.millis()), EVALUATOR.into(), int(from)],
                )?;
                if moved == 0 {
                    return Ok(Err(RecordError::CursorMoved));
                }
            }
            let mut recorded = Vec::new();
            let mut last = None;
            for firing in firings {
                let (fresh, seq) = insert_firing(conn, host, firing, now)?;
                if !fresh {
                    continue;
                }
                last = seq.or(last);
                if let Some(row) = read_firing(conn, &firing.id)? {
                    recorded.push(row);
                }
            }
            Ok(Ok((recorded, last)))
        });
        match result {
            Ok(inner) => inner,
            Err(err) => Err(RecordError::Store(err)),
        }
    }

    /// Firings whose actions have not finished: recorded and waiting (`starting`),
    /// or running a command (`running`), in the order they were recorded.
    pub fn starting_firings(&self) -> Result<Vec<FiringRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .conn
            .query_cached(
                &format!(
                    "SELECT {FIRING_COLUMNS} FROM trigger_firings \
                     WHERE state = 'starting' ORDER BY recorded"
                ),
                &[],
            )?
            .iter()
            .map(decode_firing)
            .collect()
    }

    /// One firing by id.
    pub fn firing(&self, id: &str) -> Result<Option<FiringRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        read_firing(&guard.conn, id)
    }

    /// A trigger's firings, newest first, at most `limit`.
    pub fn firings(&self, trigger: &str, limit: usize) -> Result<Vec<FiringRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .conn
            .query(
                &format!(
                    "SELECT {FIRING_COLUMNS} FROM trigger_firings WHERE trigger_id = ?1 \
                     ORDER BY created DESC, rowid DESC LIMIT ?2"
                ),
                &[trigger.into(), int(limit as u64)],
            )?
            .iter()
            .map(decode_firing)
            .collect()
    }

    /// Claims a waiting firing for the caller that runs its commands: only a firing
    /// that is `starting`, not claimed, and of its trigger's current revision is
    /// claimed, by one conditional write, so two callers never both claim it. The
    /// result it holds (what an earlier attempt finished) is kept.
    pub fn claim_firing(&self, id: &str, now: Timestamp) -> Result<Claim, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let claimed = conn.execute_cached(
                "UPDATE trigger_firings SET phase = ?1, updated = ?2 \
                 WHERE id = ?3 AND state = 'starting' AND phase IS NULL AND revision = \
                   (SELECT revision FROM trigger_records t WHERE t.id = trigger_firings.trigger_id)",
                &[RUNNING.into(), int(now.millis()), id.into()],
            )?;
            if claimed > 0 {
                return Ok(Claim::Claimed);
            }
            let open = conn.query(
                "SELECT 1 FROM trigger_firings f JOIN trigger_records t ON t.id = f.trigger_id \
                 WHERE f.id = ?1 AND f.state = 'starting' AND t.revision = f.revision",
                &[id.into()],
            )?;
            let waiting = conn.query(
                "SELECT 1 FROM trigger_firings WHERE id = ?1 AND state = 'starting' AND phase IS NULL",
                &[id.into()],
            )?;
            Ok(if open.is_empty() && !waiting.is_empty() {
                Claim::Changed
            } else {
                Claim::Taken
            })
        })
    }

    /// Starts a claimed firing's command: appends the events of the actions before it
    /// and records `result` so far, in one transaction. Returns `None`, writing
    /// nothing, when the firing is not claimed or its trigger changed since it was
    /// recorded; [`Self::finish_firing`] then says why.
    pub fn begin_run(
        &self,
        id: &str,
        effects: &[Append],
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(FiringRow, Option<u64>)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let current = conn.query(
                "SELECT 1 FROM trigger_firings f JOIN trigger_records t ON t.id = f.trigger_id \
                 WHERE f.id = ?1 AND f.state = 'starting' AND f.phase = ?2 \
                 AND t.revision = f.revision",
                &[id.into(), RUNNING.into()],
            )?;
            if current.is_empty() {
                return Ok(None);
            }
            let last = append_effects(conn, effects)?;
            conn.execute(
                "UPDATE trigger_firings SET result = ?1, updated = ?2 WHERE id = ?3",
                &[result.to_string().into(), int(now.millis()), id.into()],
            )?;
            Ok(read_firing(conn, id)?.map(|row| (row, last)))
        })
    }

    /// Records the session a claimed firing's `start` action starts, before it is
    /// launched: writes `task`, whose id is the key derived from the firing and the
    /// action, appends the events of the actions before it, and records `result`
    /// (which names the session), all in one transaction. A record that already
    /// holds the key, removed ones included, is never written over, so one key
    /// starts at most one session however often this runs. Writes nothing unless
    /// the firing is claimed and its trigger unchanged.
    // spec[impl trigger.fire.effect-once]
    pub fn begin_start(
        &self,
        id: &str,
        effects: &[Append],
        result: &Value,
        task: &vapor_proto::TaskRecord,
        now: Timestamp,
    ) -> Result<StartClaim, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let current = conn.query(
                "SELECT 1 FROM trigger_firings f JOIN trigger_records t ON t.id = f.trigger_id \
                 WHERE f.id = ?1 AND f.state = 'starting' AND f.phase = ?2 \
                 AND t.revision = f.revision",
                &[id.into(), RUNNING.into()],
            )?;
            if current.is_empty() {
                return Ok(StartClaim::NotClaimed);
            }
            let held = conn.query(
                "SELECT facets_json FROM core_tasks WHERE id = ?1",
                &[task.id.as_str().into()],
            )?;
            if let Some(row) = held.first() {
                let firing = row
                    .json::<Value>(0)
                    .ok()
                    .and_then(|f| f[START_FACET]["firing"].as_str().map(str::to_owned));
                return Ok(if firing.as_deref() == Some(id) {
                    StartClaim::Exists
                } else {
                    StartClaim::Foreign
                });
            }
            let stamp = guard.stamp(task.updated_at_secs.saturating_mul(1000))?;
            super::write_task(
                conn,
                guard.fts5_enabled,
                stamp,
                task,
                0,
                guard.mission_shadow_host.as_deref(),
            )?;
            let last = append_effects(conn, effects)?;
            conn.execute(
                "UPDATE trigger_firings SET result = ?1, updated = ?2 WHERE id = ?3",
                &[result.to_string().into(), int(now.millis()), id.into()],
            )?;
            Ok(StartClaim::Recorded(last))
        })
    }

    /// Records a claimed firing's command's end: appends `effects` (the event that
    /// reports it) and writes `result`, in one transaction. A failed command finishes
    /// the firing as failed with `failed`; a trigger changed while the command ran
    /// finishes it with [`CHANGED_WHILE_RAN`], keeping the end and its event. Returns
    /// `None`, writing nothing, when the firing is not claimed.
    pub fn end_run(
        &self,
        id: &str,
        effects: &[Append],
        failed: Option<&str>,
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(RunEnd, Option<u64>)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let claimed = conn.query(
                "SELECT 1 FROM trigger_firings WHERE id = ?1 AND state = 'starting' AND phase = ?2",
                &[id.into(), RUNNING.into()],
            )?;
            if claimed.is_empty() {
                return Ok(None);
            }
            let current = !conn
                .query(
                    "SELECT 1 FROM trigger_firings f JOIN trigger_records t \
                     ON t.id = f.trigger_id WHERE f.id = ?1 AND t.revision = f.revision",
                    &[id.into()],
                )?
                .is_empty();
            let last = append_effects(conn, effects)?;
            let failed = failed.or((!current).then_some(CHANGED_WHILE_RAN));
            let Some(reason) = failed else {
                conn.execute(
                    "UPDATE trigger_firings SET result = ?1, updated = ?2 WHERE id = ?3",
                    &[result.to_string().into(), int(now.millis()), id.into()],
                )?;
                return Ok(Some((RunEnd::Next, last)));
            };
            conn.execute(
                "UPDATE trigger_firings SET state = 'failed', reason = ?1, result = ?2, \
                 updated = ?3, phase = NULL WHERE id = ?4",
                &[
                    reason.into(),
                    result.to_string().into(),
                    int(now.millis()),
                    id.into(),
                ],
            )?;
            Ok(read_firing(conn, id)?.map(|row| (RunEnd::Finished(Box::new(row)), last)))
        })
    }

    /// Firings whose command this or an earlier daemon process started and has not
    /// recorded the end of.
    pub fn running_firings(&self) -> Result<Vec<FiringRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .conn
            .query(
                &format!(
                    "SELECT {FIRING_COLUMNS} FROM trigger_firings \
                     WHERE state = 'starting' AND phase = ?1 ORDER BY recorded"
                ),
                &[RUNNING.into()],
            )?
            .iter()
            .map(decode_firing)
            .collect()
    }

    /// Puts a claimed firing back to waiting, so it resumes at the action its
    /// `result` has not finished, with `result` (or, when `None`, what the store
    /// holds) as what the earlier attempt finished. Returns whether it was claimed.
    pub fn requeue_firing(
        &self,
        id: &str,
        result: Option<&Value>,
        now: Timestamp,
    ) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard.conn.execute(
            "UPDATE trigger_firings SET phase = NULL, result = coalesce(?1, result), \
             updated = ?2 WHERE id = ?3 AND state = 'starting' AND phase = ?4",
            &[
                result.map_or(SqlVal::Null, |r| r.to_string().into()),
                int(now.millis()),
                id.into(),
                RUNNING.into(),
            ],
        )? > 0)
    }

    /// Finishes a firing that is `starting` or `running`: appends its actions'
    /// events and writes its state and result, in one transaction. Each event carries
    /// an id derived from the firing, so it is recorded at most once whatever happens
    /// around it. `unknown` records a failure whose command may or may not have
    /// finished. Returns `None` when the firing is not open (another caller
    /// finished it, or its trigger was removed).
    // spec[impl trigger.fire.effect-once]
    pub fn finish_firing(
        &self,
        id: &str,
        effects: &[Append],
        failed: Option<&str>,
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(FiringRow, Option<u64>)>, String> {
        self.end_firing(id, effects, failed, false, result, now)
    }

    /// Finishes a firing whose command's result is unknown: it is stored `failed`,
    /// shown `unknown`, and never run again. `effects` report it.
    // spec[impl trigger.fire.unknown-no-repeat]
    pub fn finish_unknown(
        &self,
        id: &str,
        effects: &[Append],
        reason: &str,
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(FiringRow, Option<u64>)>, String> {
        self.end_firing(id, effects, Some(reason), true, result, now)
    }

    /// Fails a firing with `reason`, keeping `effects` and `result` even when its
    /// trigger changed since it was recorded: what they report happened.
    pub fn finish_kept(
        &self,
        id: &str,
        effects: &[Append],
        reason: &str,
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(FiringRow, Option<u64>)>, String> {
        self.end_firing_with(id, effects, Some(reason), false, true, result, now)
    }

    fn end_firing(
        &self,
        id: &str,
        effects: &[Append],
        failed: Option<&str>,
        unknown: bool,
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(FiringRow, Option<u64>)>, String> {
        self.end_firing_with(id, effects, failed, unknown, unknown, result, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn end_firing_with(
        &self,
        id: &str,
        effects: &[Append],
        failed: Option<&str>,
        unknown: bool,
        keep: bool,
        result: &Value,
        now: Timestamp,
    ) -> Result<Option<(FiringRow, Option<u64>)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let open = conn.query_cached(
                "SELECT result FROM trigger_firings WHERE id = ?1 AND state = 'starting'",
                &[id.into()],
            )?;
            let Some(open) = open.first() else {
                return Ok(None);
            };
            // A command started: a firing keeps an empty result until its first
            // command starts, and what its commands did after.
            let stored = open
                .get_opt_string(0)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .filter(|r| r.as_array().is_some_and(|a| !a.is_empty()));
            // A change to the trigger after its firing was recorded (an update, an
            // enable or disable) commits before this or waits for it: either way the
            // replaced actions never run. A command that already ran keeps its result.
            let current = conn.query_cached(
                "SELECT 1 FROM trigger_firings f JOIN trigger_records t ON t.id = f.trigger_id \
                 WHERE f.id = ?1 AND t.revision = f.revision",
                &[id.into()],
            )?;
            let nothing = json!([]);
            let (effects, failed, result) = if !current.is_empty() || keep {
                (effects, failed, result)
            } else if let Some(stored) = &stored {
                // What the commands did stays; the actions after them never run.
                (&[][..], Some(CHANGED_WHILE_RAN), stored)
            } else {
                (
                    &[][..],
                    Some("the trigger changed before its actions ran"),
                    &nothing,
                )
            };
            let last = append_effects(conn, effects)?;
            conn.execute_cached(
                "UPDATE trigger_firings SET state = ?1, reason = ?2, result = ?3, updated = ?4, \
                 phase = ?5 WHERE id = ?6",
                &[
                    if failed.is_some() { "failed" } else { "done" }.into(),
                    failed.map_or(SqlVal::Null, SqlVal::from),
                    result.to_string().into(),
                    int(now.millis()),
                    if unknown {
                        SqlVal::from(UNKNOWN)
                    } else {
                        SqlVal::Null
                    },
                    id.into(),
                ],
            )?;
            Ok(read_firing(conn, id)?.map(|row| (row, last)))
        })
    }

    /// Removes finished firings and stored commands beyond `policy`, in transactions
    /// of at most [`PRUNE_BATCH`] rows with a gap between them, and returns how many
    /// rows went. `stop` ends the run between batches, as at shutdown. A failure in one
    /// trigger's batch skips the rest of that trigger, never the other triggers or the
    /// commands; the run then answers with every failure and the count it removed.
    ///
    /// A firing is never removed while its key could be recorded again: a firing of
    /// an event is removed only once the evaluator's cursor has passed that event, and
    /// the cursor never moves back, so the event is never decided again. A firing by
    /// hand is keyed by its caller's request id and goes only by age, as commands do,
    /// so a request id is answered from its record for the whole replay window.
    // spec[impl trigger.fire.once]
    pub fn prune_triggers_until(
        &self,
        policy: TriggerRetention,
        now_ms: u64,
        stop: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        let aged = now_ms.saturating_sub(policy.max_age_ms);
        let settled = now_ms.saturating_sub(policy.min_age_ms);
        let mut failures = Vec::new();
        let triggers: Vec<String> = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match guard
                .conn
                .query("SELECT id FROM trigger_records ORDER BY id", &[])
            {
                Ok(rows) => rows.iter().map(|row| row.get_string(0)).collect(),
                Err(err) => {
                    failures.push(format!("listing triggers: {err}"));
                    Vec::new()
                }
            }
        };
        let mut removed = 0;
        let mut first = true;
        let pause = |first: &mut bool| {
            if !std::mem::take(first) {
                // The store's lock is not fair: leave a gap a waiting append can use.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let answer = |removed: u64, failures: Vec<String>| {
            if failures.is_empty() {
                Ok(removed)
            } else {
                Err(format!("removed {removed} rows; {}", failures.join("; ")))
            }
        };
        for trigger in &triggers {
            loop {
                if stop() {
                    return answer(removed, failures);
                }
                pause(&mut first);
                let batch = {
                    let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.conn.with_tx(|conn| {
                        #[cfg(test)]
                        if FAIL_PRUNE
                            .with(|fail| fail.borrow().as_deref() == Some(trigger.as_str()))
                        {
                            return Err("failed for the test".to_string());
                        }
                        prune_firings(conn, trigger, policy, aged, settled)
                    })
                };
                match batch {
                    Ok(gone) => {
                        removed += gone;
                        if gone < PRUNE_BATCH {
                            break;
                        }
                    }
                    Err(err) => {
                        failures.push(format!("firings of {trigger}: {err}"));
                        break;
                    }
                }
            }
        }
        loop {
            if stop() {
                return answer(removed, failures);
            }
            pause(&mut first);
            let batch = {
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.conn.execute(
                    "DELETE FROM trigger_commands WHERE request_id IN \
                     (SELECT request_id FROM trigger_commands WHERE created < ?1 \
                      ORDER BY created LIMIT ?2)",
                    &[int(aged), int(PRUNE_BATCH)],
                )
            };
            match batch {
                Ok(gone) => {
                    removed += gone as u64;
                    if (gone as u64) < PRUNE_BATCH {
                        return answer(removed, failures);
                    }
                }
                Err(err) => {
                    failures.push(format!("commands: {err}"));
                    return answer(removed, failures);
                }
            }
        }
    }
}

/// Appends a firing's action events inside the caller's transaction and returns the
/// latest position written. An event already recorded, by its derived id, is skipped.
fn append_effects(conn: &SqliteConn, effects: &[Append]) -> Result<Option<u64>, String> {
    let mut last = None;
    for effect in effects {
        effect.check()?;
        let data = serde_json::to_string(&effect.data).map_err(|e| e.to_string())?;
        if let Some(event) = insert(conn, effect, &data)? {
            last = Some(event.seq);
        }
    }
    Ok(last)
}

fn read_firing(conn: &SqliteConn, id: &str) -> Result<Option<FiringRow>, String> {
    conn.query_cached(
        &format!("SELECT {FIRING_COLUMNS} FROM trigger_firings WHERE id = ?1"),
        &[id.into()],
    )?
    .first()
    .map(decode_firing)
    .transpose()
}

/// How long finished firings and stored commands are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerRetention {
    /// Firings and commands older than this go. It is also how long a request id
    /// answers from its record: a request repeated after it is a new request.
    pub max_age_ms: u64,
    /// Past this many firings of one trigger, older ones go sooner than the age.
    pub kept_per_trigger: u64,
    /// No firing goes by count before it is this old.
    pub min_age_ms: u64,
}

impl TriggerRetention {
    /// Thirty days, as the event log keeps events, and 1,000 firings per trigger
    /// once they are an hour old.
    pub const DEFAULT: Self = Self {
        max_age_ms: 30 * 24 * 60 * 60 * 1000,
        kept_per_trigger: 1000,
        min_age_ms: 60 * 60 * 1000,
    };
}

/// How many rows one retention transaction removes from the trigger tables.
pub const PRUNE_BATCH: u64 = 200;

#[cfg(test)]
thread_local! {
    /// A trigger whose retention batch fails, for tests.
    static FAIL_PRUNE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// One retention batch for one trigger's firings: finished ones only, of an event the
/// evaluator has passed, past the age or the count; or by hand, past the age.
fn prune_firings(
    conn: &SqliteConn,
    trigger: &str,
    policy: TriggerRetention,
    aged: u64,
    settled: u64,
) -> Result<u64, String> {
    // Without a cursor the evaluator has decided nothing, so no event firing goes.
    let cursor = read_cursor(conn, EVALUATOR)?.unwrap_or(0);
    // The newest firing past the count, by the order `firings` lists them.
    let cut = conn.query(
        "SELECT created, rowid FROM trigger_firings WHERE trigger_id = ?1 \
         ORDER BY created DESC, rowid DESC LIMIT 1 OFFSET ?2",
        &[trigger.into(), int(policy.kept_per_trigger)],
    )?;
    let (cut_at, cut_row) = cut.first().map_or((SqlVal::Null, SqlVal::Null), |row| {
        (int(row.get_u64(0)), SqlVal::Int(row.get_i64(1)))
    });
    let gone = conn.execute(
        "DELETE FROM trigger_firings WHERE rowid IN (SELECT rowid FROM trigger_firings \
         WHERE trigger_id = ?1 AND state IN ('done', 'suppressed', 'failed') AND ( \
           (first_event IS NOT NULL AND COALESCE(last_event, first_event) <= ?2 AND \
            (created < ?3 OR (created < ?4 AND \
             (created < ?5 OR (created = ?5 AND rowid <= ?6))))) \
           OR (first_event IS NULL AND created < ?3)) \
         LIMIT ?7)",
        &[
            trigger.into(),
            int(cursor),
            int(aged),
            int(settled),
            cut_at,
            cut_row,
            int(PRUNE_BATCH),
        ],
    )?;
    Ok(gone as u64)
}

/// Inserts one firing and its event, and returns whether it was new and the event's
/// position. Nothing is written when the key was already recorded or the trigger is gone.
fn insert_firing(
    conn: &SqliteConn,
    host: &str,
    firing: &NewFiring,
    now: Timestamp,
) -> Result<(bool, Option<u64>), String> {
    let exists = conn.query_cached(
        "SELECT 1 FROM trigger_records WHERE id = ?1",
        &[firing.trigger.as_str().into()],
    )?;
    if exists.is_empty() {
        return Ok((false, None));
    }
    if firing.merge {
        // A firing whose command runs has read its event already, and one that ran
        // any action (it waits to resume) has done part of its work for the events it
        // holds: the event waits in a firing that has not started, or becomes one.
        let folded = conn.execute(
            "UPDATE trigger_firings SET count = count + 1, last_event = ?2, last_at = ?3, updated = ?4 \
             WHERE rowid = (SELECT rowid FROM trigger_firings WHERE trigger_id = ?1 \
                            AND state = 'starting' AND phase IS NULL \
                            AND (result IS NULL OR result = '[]') ORDER BY rowid LIMIT 1)",
            &[
                firing.trigger.as_str().into(),
                opt_int(firing.last_event),
                int(firing.last.millis()),
                int(now.millis()),
            ],
        )?;
        if folded > 0 {
            return Ok((false, None));
        }
    }
    // spec[impl trigger.loop.depth]
    // One root event causes at most MAX_ROOT_FIRINGS firings, whatever the overlap
    // policy, across pages and restarts: the next is recorded suppressed, once, with
    // the reason, and any after it are not recorded at all.
    let mut suppressed = firing.suppressed.clone();
    if let (None, Some(limit)) = (&suppressed, firing.hourly) {
        let since = now.millis().saturating_sub(RATE_WINDOW_MS);
        let recent = conn
            .query(
                "SELECT count(*) FROM trigger_firings WHERE trigger_id = ?1 AND created > ?2 \
                 AND state != 'suppressed'",
                &[firing.trigger.as_str().into(), int(since)],
            )?
            .first()
            .map_or(0, |row| row.get_u64(0));
        if recent >= limit {
            // An event past the bound folds into the window's one suppressed firing,
            // so a frequent event does not record a firing and an event each time.
            // A firing by hand keeps its own record, which answers its caller.
            if firing.first_event.is_some() {
                let folded = conn.execute(
                    "UPDATE trigger_firings SET count = count + 1, last_event = ?2, last_at = ?3, \
                     updated = ?4 WHERE rowid = (SELECT rowid FROM trigger_firings \
                     WHERE trigger_id = ?1 AND created > ?5 AND state = 'suppressed' \
                     AND first_event IS NOT NULL AND reason LIKE ?6 ORDER BY rowid DESC LIMIT 1)",
                    &[
                        firing.trigger.as_str().into(),
                        opt_int(firing.last_event),
                        int(firing.last.millis()),
                        int(now.millis()),
                        int(since),
                        format!("{RATE_REASON}%").into(),
                    ],
                )?;
                if folded > 0 {
                    return Ok((false, None));
                }
            }
            suppressed = Some(format!(
                "{RATE_REASON} {limit} times in the last hour, its most for a trigger that starts a session"
            ));
        }
    }
    if let Some(root) = firing.root {
        let caused = conn
            .query_cached(
                "SELECT count(*) FROM trigger_firings WHERE root = ?1",
                &[int(root)],
            )?
            .first()
            .map_or(0, |row| row.get_u64(0));
        if caused > MAX_ROOT_FIRINGS {
            return Ok((false, None));
        }
        if caused == MAX_ROOT_FIRINGS {
            suppressed = Some(format!(
                "the event at position {root} already caused {MAX_ROOT_FIRINGS} firings"
            ));
        }
    }
    let state = if suppressed.is_some() {
        "suppressed"
    } else {
        "starting"
    };
    let fresh = conn.execute_cached(
        "INSERT OR IGNORE INTO trigger_firings(id, trigger_id, firing_key, source, revision, state, \
         reason, count, first_event, last_event, first_at, last_at, trust, depth, root, created, updated) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?16, ?15, ?15)",
        &[
            firing.id.as_str().into(),
            firing.trigger.as_str().into(),
            firing.key.as_str().into(),
            firing.source.as_str().into(),
            int(firing.revision),
            state.into(),
            suppressed.as_deref().map_or(SqlVal::Null, SqlVal::from),
            int(firing.count),
            opt_int(firing.first_event),
            opt_int(firing.last_event),
            int(firing.first.millis()),
            int(firing.last.millis()),
            firing.trust.as_str().into(),
            SqlVal::Int(i64::from(firing.depth)),
            int(now.millis()),
            opt_int(firing.root),
        ],
    )?;
    if fresh == 0 {
        return Ok((false, None));
    }
    let mut data = json!({
        "trigger": firing.trigger,
        "name": firing.trigger_name,
        "firing": firing.id,
        "key": firing.key,
        "source": firing.source,
        "count": firing.count,
        "revision": firing.revision,
    });
    if let Some(reason) = &suppressed {
        data["reason"] = json!(reason);
    }
    let draft = Draft {
        event_type: if suppressed.is_some() {
            "trigger.suppressed"
        } else {
            "trigger.fired"
        },
        subject: trigger_subject(&firing.trigger)?,
        refs: firing.refs.clone(),
        time: None,
        data,
    };
    let origin = match firing.first_event {
        Some(seq) => Origin {
            trust: firing.trust,
            cause: None,
            depth: firing.depth,
        }
        .caused_by(seq),
        None => Origin::INTERNAL,
    };
    let seq = record(conn, host, draft, origin, None, None, now)?;
    conn.execute_cached(
        "UPDATE trigger_firings SET recorded = ?1 WHERE id = ?2",
        &[opt_int(seq), firing.id.as_str().into()],
    )?;
    Ok((true, seq))
}

fn apply(
    conn: &SqliteConn,
    host: &str,
    cmd: &TriggerCommand,
    now: Timestamp,
) -> Result<Result<Written, TriggerError>, String> {
    let current = match &cmd.target {
        Some(target) => match find_trigger(conn, target)? {
            Some(row) => Some(row),
            None => {
                return Ok(Err(TriggerError::NotFound(format!(
                    "no trigger is named {target}"
                ))));
            }
        },
        None => None,
    };
    // spec[impl trigger.owner.person-controls]
    // The person changes any trigger; any other writer only its own. A built-in
    // trigger can be disabled and never removed.
    if let Some(row) = &current {
        if cmd.owner != PERSON && row.owner != cmd.owner {
            return Ok(Err(TriggerError::Forbidden(format!(
                "trigger {} belongs to {}; only it or the person can change it",
                row.name, row.owner
            ))));
        }
        if row.owner == CORE && cmd.change == TriggerChange::Remove {
            return Ok(Err(TriggerError::Forbidden(format!(
                "trigger {} is built in; disable it instead",
                row.name
            ))));
        }
    }
    if let (Some(row), Some(expected)) = (&current, cmd.expected_revision)
        && row.revision != expected
    {
        return Ok(Err(TriggerError::Conflict(format!(
            "trigger {} is at revision {}, not {expected}; read it again",
            row.name, row.revision
        ))));
    }
    let name_taken = |name: &str, except: &str| -> Result<bool, String> {
        Ok(!conn
            .query(
                "SELECT 1 FROM trigger_records WHERE name = ?1 AND id <> ?2",
                &[name.into(), except.into()],
            )?
            .is_empty())
    };
    let ms = int(now.millis());
    let (event_type, id) = match (&cmd.change, &current) {
        (
            TriggerChange::Create {
                name,
                spec,
                enabled,
            },
            None,
        ) => {
            let held = conn
                .query("SELECT count(*) FROM trigger_records", &[])?
                .first()
                .map_or(0, |row| row.get_u64(0));
            if held >= MAX_TRIGGERS {
                return Ok(Err(TriggerError::Conflict(format!(
                    "this host holds at most {MAX_TRIGGERS} triggers; remove one first"
                ))));
            }
            if name_taken(name, "")? {
                return Ok(Err(TriggerError::Conflict(format!(
                    "a trigger named {name} exists"
                ))));
            }
            let id = conn
                .query("SELECT 't-' || lower(hex(randomblob(8)))", &[])?
                .first()
                .map(|row| row.get_string(0))
                .unwrap_or_default();
            conn.execute(
                "INSERT INTO trigger_records(id, name, owner, spec, enabled, revision, since, created, updated) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, 0, ?6, ?6)",
                &[
                    id.as_str().into(),
                    name.as_str().into(),
                    cmd.owner.as_str().into(),
                    spec.to_string().into(),
                    SqlVal::Int(i64::from(*enabled)),
                    ms.clone(),
                ],
            )?;
            ("trigger.created", id)
        }
        (TriggerChange::Update { name, spec }, Some(row)) => {
            if name_taken(name, &row.id)? {
                return Ok(Err(TriggerError::Conflict(format!(
                    "a trigger named {name} exists"
                ))));
            }
            conn.execute(
                "UPDATE trigger_records SET name = ?1, spec = ?2, revision = revision + 1, updated = ?3 WHERE id = ?4",
                &[name.as_str().into(), spec.to_string().into(), ms.clone(), row.id.as_str().into()],
            )?;
            ("trigger.updated", row.id.clone())
        }
        (TriggerChange::Enable | TriggerChange::Disable, Some(row)) => {
            let enable = cmd.change == TriggerChange::Enable;
            conn.execute(
                "UPDATE trigger_records SET enabled = ?1, revision = revision + 1, updated = ?2 WHERE id = ?3",
                &[SqlVal::Int(i64::from(enable)), ms.clone(), row.id.as_str().into()],
            )?;
            ("trigger.updated", row.id.clone())
        }
        (TriggerChange::Remove, Some(row)) => {
            conn.execute(
                "DELETE FROM trigger_firings WHERE trigger_id = ?1",
                &[row.id.as_str().into()],
            )?;
            conn.execute(
                "DELETE FROM trigger_records WHERE id = ?1",
                &[row.id.as_str().into()],
            )?;
            ("trigger.removed", row.id.clone())
        }
        (TriggerChange::Create { .. }, Some(_)) | (_, None) => {
            return Ok(Err(TriggerError::NotFound(
                "name the trigger to change".into(),
            )));
        }
    };
    let after = find_trigger(conn, &id)?;
    let data = match &after {
        Some(row) => json!({
            "trigger": row.id, "name": row.name, "owner": row.owner,
            "revision": row.revision, "enabled": row.enabled,
        }),
        None => json!({ "trigger": id, "name": current.as_ref().map(|r| r.name.clone()) }),
    };
    let draft = Draft {
        event_type,
        subject: trigger_subject(&id)?,
        refs: Refs::default(),
        time: None,
        data,
    };
    let seq = record(conn, host, draft, Origin::INTERNAL, None, None, now)?;
    // A new trigger, or one switched from disabled to enabled, matches only what
    // happens after this write. Enabling one already enabled leaves `since` alone,
    // so events the evaluator has not reached yet are still matched. An update does
    // not move it either: those events are matched with the new definition.
    let starts = match cmd.change {
        TriggerChange::Create { .. } => true,
        TriggerChange::Enable => current.as_ref().is_some_and(|row| !row.enabled),
        _ => false,
    };
    if starts && let Some(seq) = seq {
        conn.execute(
            "UPDATE trigger_records SET since = ?1 WHERE id = ?2",
            &[int(seq), id.as_str().into()],
        )?;
    }
    let response = match find_trigger(conn, &id)? {
        Some(row) => serde_json::to_value(row).map_err(|e| e.to_string())?,
        None => json!({ "removed": id }),
    };
    Ok(Ok(Written {
        response,
        head: seq,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventFilter;

    const HOST: &str = "h";

    fn now(ms: u64) -> Timestamp {
        Timestamp::from_millis(ms)
    }

    fn create(store: &VaporStore, request: &str, name: &str) -> TriggerRow {
        let cmd = TriggerCommand {
            request_id: request.into(),
            owner: "user".into(),
            target: None,
            expected_revision: None,
            change: TriggerChange::Create {
                name: name.into(),
                spec: json!({"name": name}),
                enabled: true,
            },
            body: format!("create {name}"),
        };
        let written = store.trigger_command(HOST, &cmd, now(10)).unwrap();
        serde_json::from_value::<Value>(written.response.clone()).unwrap();
        store.trigger(name).unwrap().unwrap()
    }

    fn firing(trigger: &TriggerRow, key: &str, first_event: Option<u64>) -> NewFiring {
        NewFiring {
            id: format!("{}:{key}", trigger.id),
            trigger: trigger.id.clone(),
            trigger_name: trigger.name.clone(),
            revision: trigger.revision,
            key: key.into(),
            source: "end".into(),
            suppressed: None,
            count: 1,
            first_event,
            last_event: first_event,
            first: now(1),
            last: now(1),
            trust: Trust::Internal,
            depth: 0,
            refs: Refs::default(),
            root: first_event,
            merge: false,
            hourly: None,
        }
    }

    // A trigger that starts a session records at most its hourly number of
    // firings in any hour: the next is recorded suppressed, once each, with the
    // reason, and suppressed ones do not count. An hour later it fires again.
    #[test]
    fn a_trigger_with_an_hourly_bound_records_the_rest_suppressed() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let at = |key: u64| NewFiring {
            hourly: Some(12),
            ..firing(&row, &format!("event/{key}"), Some(key))
        };
        let first: Vec<NewFiring> = (1..=15).map(at).collect();
        let (rows, _) = store
            .record_firings(HOST, None, None, &first, now(RATE_WINDOW_MS))
            .unwrap();
        let states: Vec<&str> = rows.iter().map(|r| r.state.as_str()).collect();
        assert_eq!(states[..12], ["starting"; 12]);
        assert_eq!(states[12..], ["suppressed"], "one record for the rest");
        let held = store.firing(&rows[12].id).unwrap().unwrap();
        assert_eq!((held.count, held.last_event), (3, Some(15)));
        // A firing by hand past the bound has its own record to answer with.
        let by_hand = NewFiring {
            first_event: None,
            last_event: None,
            ..at(99)
        };
        let manual = store
            .record_firings(HOST, None, None, &[by_hand], now(RATE_WINDOW_MS))
            .unwrap()
            .0;
        assert_eq!(manual[0].state, "suppressed");
        assert!(
            rows[12]
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("fired 12 times in the last hour")),
            "{:?}",
            rows[12].reason
        );
        let later = store
            .record_firings(HOST, None, None, &[at(15)], now(2 * RATE_WINDOW_MS + 1))
            .unwrap()
            .0;
        assert_eq!(later[0].state, "starting");
    }

    #[test]
    fn one_root_event_causes_at_most_the_bound_of_firings() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let many: Vec<NewFiring> = (0..MAX_ROOT_FIRINGS + 10)
            .map(|n| {
                let mut f = firing(&row, &format!("event/{}", 100 + n), Some(100 + n));
                f.root = Some(7);
                f
            })
            .collect();
        let (rows, _) = store
            .record_firings(HOST, None, None, &many, now(2))
            .unwrap();
        assert_eq!(rows.len() as u64, MAX_ROOT_FIRINGS + 1);
        let last = rows.last().unwrap();
        assert_eq!(last.state, "suppressed");
        assert!(last.reason.as_deref().unwrap().contains("position 7"));
        // A later pass adds nothing for the same root.
        let more = firing(&row, "event/999", Some(999));
        let more = NewFiring {
            root: Some(7),
            ..more
        };
        let (rows, _) = store
            .record_firings(HOST, None, None, &[more], now(3))
            .unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn a_refusal_rolls_back_what_its_transaction_wrote() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let guard = store.inner.lock().unwrap();
        let refused: Result<Result<(), &str>, String> = tx_or_refuse(&guard.conn, |conn| {
            conn.execute(
                "INSERT INTO event_cursors(consumer, seq, updated) VALUES ('x', 1, 1)",
                &[],
            )?;
            Ok(Err("refused"))
        });
        assert_eq!(refused, Ok(Err("refused")));
        let rows = guard
            .conn
            .query("SELECT 1 FROM event_cursors WHERE consumer = 'x'", &[])
            .unwrap();
        assert!(rows.is_empty(), "the refused write stayed");
    }

    #[test]
    fn enabling_an_enabled_trigger_keeps_its_since() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let change = |request: &str, change: TriggerChange| TriggerCommand {
            request_id: request.into(),
            owner: "user".into(),
            target: Some(row.id.clone()),
            expected_revision: None,
            change,
            body: request.into(),
        };
        store
            .trigger_command(HOST, &change("e1", TriggerChange::Enable), now(20))
            .unwrap();
        assert_eq!(store.trigger("on-end").unwrap().unwrap().since, row.since);
        store
            .trigger_command(HOST, &change("d1", TriggerChange::Disable), now(21))
            .unwrap();
        store
            .trigger_command(HOST, &change("e2", TriggerChange::Enable), now(22))
            .unwrap();
        assert!(store.trigger("on-end").unwrap().unwrap().since > row.since);
    }

    // spec[verify event.log.atomic]
    #[test]
    fn a_trigger_write_and_its_event_are_one_transaction_and_requests_are_idempotent() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        assert_eq!(
            (row.owner.as_str(), row.revision, row.enabled),
            ("user", 1, true)
        );
        let page = store
            .events_after(HOST, 0, 10, &EventFilter::default())
            .unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].event_type.as_str(), "trigger.created");
        assert_eq!(
            row.since, page.events[0].seq,
            "it matches only what follows its creation"
        );
        // The same request again answers the same and records nothing.
        let again = TriggerCommand {
            request_id: "r1".into(),
            owner: "user".into(),
            target: None,
            expected_revision: None,
            change: TriggerChange::Create {
                name: "on-end".into(),
                spec: json!({"name": "on-end"}),
                enabled: true,
            },
            body: "create on-end".into(),
        };
        let replay = store.trigger_command(HOST, &again, now(11)).unwrap();
        assert_eq!(replay.response["id"], json!(row.id));
        assert_eq!(store.event_head().unwrap(), 1);
        // Reused for another command, it is refused.
        let other = TriggerCommand {
            body: "other".into(),
            ..again.clone()
        };
        assert!(matches!(
            store.trigger_command(HOST, &other, now(11)),
            Err(TriggerError::Conflict(_))
        ));
        // A refused write leaves no event: a second trigger with the same name.
        let dup = TriggerCommand {
            request_id: "r2".into(),
            ..again.clone()
        };
        assert!(matches!(
            store.trigger_command(HOST, &dup, now(12)),
            Err(TriggerError::Conflict(_))
        ));
        assert_eq!(store.event_head().unwrap(), 1);
        // Revisions guard changes.
        let disable = TriggerCommand {
            request_id: "r3".into(),
            owner: "user".into(),
            target: Some("on-end".into()),
            expected_revision: Some(7),
            change: TriggerChange::Disable,
            body: "disable".into(),
        };
        assert!(matches!(
            store.trigger_command(HOST, &disable, now(13)),
            Err(TriggerError::Conflict(_))
        ));
        let disable = TriggerCommand {
            expected_revision: Some(1),
            ..disable
        };
        store.trigger_command(HOST, &disable, now(13)).unwrap();
        let row = store.trigger(&row.id).unwrap().unwrap();
        assert_eq!((row.enabled, row.revision), (false, 2));
    }

    // spec[verify trigger.fire.once]
    #[test]
    fn a_definition_change_during_reload_cannot_stamp_old_triggers_as_current() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-store-definition-{}",
            crate::mission_shadow::mint_id(1).unwrap()
        ));
        let path = dir.join("vapor.db");
        let reader = VaporStore::open(&path, HOST).unwrap();
        let writer = VaporStore::open(&path, HOST).unwrap();
        create(&writer, "r1", "first");
        let before = reader.trigger_generation().unwrap();
        let cursor = reader.event_cursor(EVALUATOR, now(11)).unwrap();

        // The other connection commits a trigger after the evaluator fetched
        // the definitions and before it labels the cache with their generation.
        let (seen, definitions) = reader
            .trigger_snapshot(|| {
                create(&writer, "r2", "second");
            })
            .unwrap();
        assert_eq!(definitions.len(), 1);
        assert_eq!(
            reader.record_firings(HOST, Some(seen), Some((cursor, cursor + 1)), &[], now(12)),
            Err(RecordError::Stale)
        );
        assert_eq!(seen, before);
        assert_eq!(reader.event_cursor(EVALUATOR, now(13)).unwrap(), cursor);
        let (next, definitions) = reader.triggers().unwrap();
        assert_eq!(next, before + 1);
        assert_eq!(definitions.len(), 2);
        drop(writer);
        drop(reader);
        let _ = std::fs::remove_dir_all(dir);
    }

    // spec[verify trigger.fire.once]
    #[test]
    fn a_cursor_read_during_a_write_sees_the_committed_position() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-store-cursor-{}",
            crate::mission_shadow::mint_id(1).unwrap()
        ));
        let path = dir.join("vapor.db");
        let store = VaporStore::open(&path, HOST).unwrap();
        create(&store, "r1", "first");
        assert_eq!(store.event_cursor(EVALUATOR, now(11)).unwrap(), 1);
        create(&store, "r2", "second");
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .set_busy_timeout(std::time::Duration::ZERO)
            .unwrap();

        let writer = crate::sqlite_ffi::open_raw_for_tests(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(
            writer
                .execute(
                    "UPDATE event_cursors SET seq = 2 WHERE consumer = ?1",
                    [EVALUATOR]
                )
                .unwrap(),
            1
        );
        assert_eq!(store.event_cursor(EVALUATOR, now(12)).unwrap(), 1);
        assert!(store.event_cursor("new", now(12)).is_err());
        writer.execute_batch("COMMIT").unwrap();
        assert_eq!(
            store.record_firings(HOST, None, Some((1, 2)), &[], now(13)),
            Err(RecordError::CursorMoved)
        );
        assert_eq!(store.event_cursor(EVALUATOR, now(14)).unwrap(), 2);
        assert_eq!(store.event_cursor("new", now(14)).unwrap(), 2);
        drop(writer);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    // spec[verify trigger.fire.once]
    #[test]
    fn a_key_fires_once_and_the_cursor_moves_with_the_firings() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let start = store.event_cursor(EVALUATOR, now(1)).unwrap();
        assert_eq!(start, 0);
        let row = create(&store, "r1", "on-end");
        let generation = store.trigger_generation().unwrap();
        let f = firing(&row, "event/1", Some(1));
        let (recorded, last) = store
            .record_firings(
                HOST,
                Some(generation),
                Some((0, 1)),
                std::slice::from_ref(&f),
                now(2),
            )
            .unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].state, "starting");
        assert_eq!(recorded[0].recorded, last);
        assert_eq!(store.event_cursor(EVALUATOR, now(3)).unwrap(), 1);
        // The same key again records nothing, and a stale cursor is refused.
        let (again, last) = store
            .record_firings(HOST, None, None, std::slice::from_ref(&f), now(3))
            .unwrap();
        assert!(again.is_empty() && last.is_none());
        assert_eq!(
            store.record_firings(HOST, None, Some((0, 1)), &[], now(3)),
            Err(RecordError::CursorMoved)
        );
        // Triggers that changed since the decision refuse it.
        create(&store, "r2", "other");
        assert_eq!(
            store.record_firings(HOST, Some(generation), Some((1, 2)), &[], now(3)),
            Err(RecordError::Stale)
        );
        let fired = store
            .events_after(
                HOST,
                0,
                10,
                &EventFilter {
                    event_type: Some("trigger.fired".into()),
                    subject: None,
                },
            )
            .unwrap();
        assert_eq!(fired.events.len(), 1);
        assert_eq!(fired.events[0].cause, Some(1));
        assert_eq!(fired.events[0].data["firing"], json!(f.id));
    }

    // spec[ref trigger.fire.effect-once]
    #[test]
    fn finishing_a_firing_applies_its_effects_once() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let f = firing(&row, "manual/a", None);
        store
            .record_firings(HOST, None, None, std::slice::from_ref(&f), now(2))
            .unwrap();
        let effect = |n: u64| {
            let mut append = Append::built_in(
                Draft {
                    event_type: "user.done",
                    subject: trigger_subject(&row.id).unwrap(),
                    refs: Refs::default(),
                    time: None,
                    data: json!({ "name": "done", "n": n }),
                },
                HOST,
                Origin::INTERNAL,
                now(3),
            )
            .unwrap();
            append.id = Some(format!("{}/0", f.id));
            append.source = "trigger".into();
            append
        };
        let (done, last) = store
            .finish_firing(&f.id, &[effect(1)], None, &json!([]), now(3))
            .unwrap()
            .unwrap();
        assert_eq!(done.state, "done");
        assert!(last.is_some());
        assert_eq!(
            store
                .finish_firing(&f.id, &[effect(2)], None, &json!([]), now(4))
                .unwrap(),
            None
        );
        let emitted = store
            .events_after(
                HOST,
                0,
                10,
                &EventFilter {
                    event_type: Some("user.done".into()),
                    subject: None,
                },
            )
            .unwrap();
        assert_eq!(emitted.events.len(), 1);
        assert_eq!(emitted.events[0].data["n"], json!(1));
    }

    fn command(
        request: &str,
        owner: &str,
        target: Option<&str>,
        change: TriggerChange,
    ) -> TriggerCommand {
        TriggerCommand {
            request_id: request.into(),
            owner: owner.into(),
            target: target.map(str::to_owned),
            expected_revision: None,
            change,
            body: format!("{request} {owner}"),
        }
    }

    fn create_as(store: &VaporStore, owner: &str, name: &str) {
        let cmd = TriggerCommand {
            body: format!("create {name}"),
            ..command(
                &format!("create-{name}"),
                owner,
                None,
                TriggerChange::Create {
                    name: name.into(),
                    spec: json!({"name": name}),
                    enabled: true,
                },
            )
        };
        store.trigger_command(HOST, &cmd, now(10)).unwrap();
    }

    // A request id answers only the writer that used it first, and a writer other
    // than the person changes only its own triggers; a built-in one is never removed.
    // spec[verify trigger.owner.person-controls]
    #[test]
    fn replays_and_changes_are_scoped_to_the_writer() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        create_as(&store, "mission/m", "theirs");
        create_as(&store, CORE, "built-in");
        // The same request id and body from another writer is refused, not replayed.
        let mine = command("d1", "mission/m", Some("theirs"), TriggerChange::Disable);
        store.trigger_command(HOST, &mine, now(11)).unwrap();
        let stolen = TriggerCommand {
            owner: "session/s1".into(),
            ..mine.clone()
        };
        assert!(matches!(
            store.trigger_command(HOST, &stolen, now(12)),
            Err(TriggerError::Conflict(m)) if m.contains("another writer")
        ));
        assert_eq!(
            store.trigger_command(HOST, &mine, now(12)).unwrap().head,
            None,
            "a replay"
        );
        for change in [
            TriggerChange::Enable,
            TriggerChange::Disable,
            TriggerChange::Remove,
        ] {
            let other = command("x", "session/s1", Some("theirs"), change);
            assert!(matches!(
                store.trigger_command(HOST, &other, now(13)),
                Err(TriggerError::Forbidden(_))
            ));
        }
        let update = command(
            "u1",
            "plugin/p",
            Some("theirs"),
            TriggerChange::Update {
                name: "theirs".into(),
                spec: json!({"name": "theirs"}),
            },
        );
        assert!(matches!(
            store.trigger_command(HOST, &update, now(13)),
            Err(TriggerError::Forbidden(_))
        ));
        let person = command("e1", PERSON, Some("theirs"), TriggerChange::Enable);
        store.trigger_command(HOST, &person, now(14)).unwrap();
        assert!(store.trigger("theirs").unwrap().unwrap().enabled);
        let remove = command("r1", PERSON, Some("built-in"), TriggerChange::Remove);
        assert!(matches!(
            store.trigger_command(HOST, &remove, now(15)),
            Err(TriggerError::Forbidden(m)) if m.contains("disable it instead")
        ));
        let disable = command("r2", PERSON, Some("built-in"), TriggerChange::Disable);
        store.trigger_command(HOST, &disable, now(15)).unwrap();
        assert!(!store.trigger("built-in").unwrap().unwrap().enabled);
    }

    fn states(store: &VaporStore, trigger: &TriggerRow) -> Vec<String> {
        let mut keys: Vec<String> = store
            .firings(&trigger.id, 500)
            .unwrap()
            .into_iter()
            .map(|f| format!("{}:{}", f.key, f.state))
            .collect();
        keys.sort();
        keys
    }

    fn finish(store: &VaporStore, id: &str) {
        store
            .finish_firing(id, &[], None, &json!([]), now(3))
            .unwrap()
            .unwrap();
    }

    // Retention removes finished firings of events the evaluator has passed, and
    // firings by hand, once they are past the age; past the count it removes older
    // ones sooner. A firing still starting, or of an event after the cursor, stays,
    // and the cursor refuses any pass that would decide a passed event again.
    // spec[verify trigger.fire.once]
    #[test]
    fn retention_keeps_every_firing_whose_key_could_be_recorded_again() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let cursor = store.event_cursor(EVALUATOR, now(1)).unwrap();
        let fresh = |key: &str, event: Option<u64>| firing(&row, key, event);
        let all = [
            fresh("event/2", Some(2)),
            fresh("event/3", Some(3)),
            fresh("event/9", Some(9)),
            fresh("manual/a", None),
        ];
        store
            .record_firings(HOST, None, None, &all, now(2))
            .unwrap();
        for f in &all[..3] {
            finish(&store, &f.id);
        }
        store
            .record_firings(HOST, None, Some((cursor, 5)), &[], now(2))
            .unwrap();
        let starting = fresh("event/4", Some(4));
        store
            .record_firings(HOST, None, None, std::slice::from_ref(&starting), now(2))
            .unwrap();
        let policy = TriggerRetention {
            max_age_ms: 100,
            kept_per_trigger: 1000,
            min_age_ms: 50,
        };
        let removed = store
            .prune_triggers_until(policy, 1_000, &|| false)
            .unwrap();
        // The two passed events go, and the old command; the firing by hand stays
        // because it is still starting, as is event 4, and event 9 is after the cursor.
        assert_eq!(removed, 3);
        assert_eq!(
            states(&store, &row),
            vec!["event/4:starting", "event/9:done", "manual/a:starting"]
        );
        // A pass that read the cursor before it moved cannot record event 2 again.
        assert_eq!(
            store.record_firings(
                HOST,
                None,
                Some((cursor, 5)),
                &[fresh("event/2", Some(2))],
                now(3)
            ),
            Err(RecordError::CursorMoved)
        );
        finish(&store, &all[3].id);
        finish(&store, &starting.id);
        store
            .record_firings(HOST, None, Some((5, 10)), &[], now(3))
            .unwrap();
        // By count: one kept per trigger, and only firings past the minimum age.
        let by_count = TriggerRetention {
            max_age_ms: u64::MAX,
            kept_per_trigger: 1,
            min_age_ms: 50,
        };
        assert_eq!(
            store.prune_triggers_until(by_count, 40, &|| false).unwrap(),
            0
        );
        store
            .prune_triggers_until(by_count, 1_000, &|| false)
            .unwrap();
        // The newest firing stays, and the firing by hand goes only by age, so a
        // request id answers from its record for the whole window.
        assert_eq!(states(&store, &row), vec!["event/4:done", "manual/a:done"]);
    }

    // Retention works in batches and stops between them when asked.
    #[test]
    fn retention_removes_in_batches_and_stops_between_them() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let many: Vec<NewFiring> = (0..PRUNE_BATCH + 5)
            .map(|n| firing(&row, &format!("manual/{n}"), None))
            .collect();
        store
            .record_firings(HOST, None, None, &many, now(2))
            .unwrap();
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .execute("UPDATE trigger_firings SET state = 'done'", &[])
            .unwrap();
        let calls = std::cell::Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let policy = TriggerRetention {
            max_age_ms: 100,
            ..TriggerRetention::DEFAULT
        };
        assert_eq!(
            store.prune_triggers_until(policy, 1_000, &stop).unwrap(),
            PRUNE_BATCH
        );
        assert_eq!(
            store
                .prune_triggers_until(policy, 1_000, &|| false)
                .unwrap(),
            6
        );
        assert!(store.firings(&row.id, 10).unwrap().is_empty());
    }

    // A failure in one trigger's batch is reported, and the other triggers' firings
    // and the stored commands are pruned all the same.
    #[test]
    fn a_failed_batch_of_one_trigger_does_not_stop_the_others() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let first = create(&store, "r1", "a-first");
        let second = create(&store, "r2", "b-second");
        for row in [&first, &second] {
            store
                .record_firings(HOST, None, None, &[firing(row, "manual/x", None)], now(2))
                .unwrap();
        }
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .execute("UPDATE trigger_firings SET state = 'done'", &[])
            .unwrap();
        let policy = TriggerRetention {
            max_age_ms: 100,
            ..TriggerRetention::DEFAULT
        };
        let failing = if first.id < second.id {
            &first
        } else {
            &second
        };
        let other = if failing.id == first.id {
            &second
        } else {
            &first
        };
        FAIL_PRUNE.with(|fail| *fail.borrow_mut() = Some(failing.id.clone()));
        let err = store
            .prune_triggers_until(policy, 1_000, &|| false)
            .unwrap_err();
        FAIL_PRUNE.with(|fail| *fail.borrow_mut() = None);
        assert!(
            err.contains("failed for the test") && err.contains(&failing.id),
            "{err}"
        );
        assert_eq!(store.firings(&failing.id, 10).unwrap().len(), 1);
        assert!(store.firings(&other.id, 10).unwrap().is_empty());
        let commands = store
            .inner
            .lock()
            .unwrap()
            .conn
            .query("SELECT count(*) FROM trigger_commands", &[])
            .unwrap()[0]
            .get_u64(0);
        assert_eq!(commands, 0, "the commands were pruned too");
    }

    #[test]
    fn removing_a_trigger_removes_its_firings_and_records_the_removal() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        store
            .record_firings(HOST, None, None, &[firing(&row, "manual/a", None)], now(2))
            .unwrap();
        let remove = TriggerCommand {
            request_id: "r2".into(),
            owner: "user".into(),
            target: Some(row.id.clone()),
            expected_revision: None,
            change: TriggerChange::Remove,
            body: "remove".into(),
        };
        let written = store.trigger_command(HOST, &remove, now(3)).unwrap();
        assert_eq!(written.response, json!({"removed": row.id}));
        assert!(store.trigger(&row.id).unwrap().is_none());
        assert!(store.firings(&row.id, 10).unwrap().is_empty());
        assert!(store.starting_firings().unwrap().is_empty());
        // A firing for a removed trigger is not recorded.
        let (recorded, _) = store
            .record_firings(HOST, None, None, &[firing(&row, "manual/b", None)], now(4))
            .unwrap();
        assert!(recorded.is_empty());
    }

    fn record(store: &VaporStore, f: &NewFiring) {
        store
            .record_firings(HOST, None, None, std::slice::from_ref(f), now(2))
            .unwrap();
    }

    // A firing whose command runs has read its event, so a merged event never folds
    // into it: it waits in the one firing that has not started, or becomes it.
    // spec[verify trigger.overlap.policy]
    #[test]
    fn a_merge_never_folds_into_a_running_firing() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let first = firing(&row, "event/1", Some(1));
        record(&store, &first);
        assert_eq!(
            store.claim_firing(&first.id, now(3)).unwrap(),
            Claim::Claimed
        );
        assert_eq!(store.firing(&first.id).unwrap().unwrap().state, "running");
        let merged = |seq: u64| NewFiring {
            merge: true,
            ..firing(&row, &format!("event/{seq}"), Some(seq))
        };
        record(&store, &merged(2));
        record(&store, &merged(3));
        let firings = store.firings(&row.id, 10).unwrap();
        let states: Vec<(&str, u64)> = firings
            .iter()
            .map(|f| (f.state.as_str(), f.count))
            .collect();
        assert_eq!(states, vec![("starting", 2), ("running", 1)]);
        assert_eq!(firings[0].first_event, Some(2));
        assert_eq!(firings[0].last_event, Some(3));
        assert_eq!(store.running_firings().unwrap().len(), 1);
        assert_eq!(
            store.starting_firings().unwrap().len(),
            2,
            "both are unfinished"
        );
    }

    // A firing waiting to resume has run some of its actions for the events it
    // holds, so a merged event never folds into it: it waits in a new firing.
    #[test]
    fn a_merge_never_folds_into_a_firing_waiting_to_resume() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let first = firing(&row, "event/1", Some(1));
        record(&store, &first);
        store.claim_firing(&first.id, now(3)).unwrap();
        store
            .begin_run(&first.id, &[], &json!([{"run": "running"}]), now(3))
            .unwrap()
            .unwrap();
        store
            .end_run(&first.id, &[], None, &json!([{"run": "exited"}]), now(4))
            .unwrap()
            .unwrap();
        assert!(store.requeue_firing(&first.id, None, now(5)).unwrap());
        let merged = |seq: u64| NewFiring {
            merge: true,
            ..firing(&row, &format!("event/{seq}"), Some(seq))
        };
        record(&store, &merged(2));
        record(&store, &merged(3));
        let states: Vec<(String, u64)> = store
            .firings(&row.id, 10)
            .unwrap()
            .iter()
            .map(|f| (f.state.clone(), f.count))
            .collect();
        assert_eq!(
            states,
            vec![("starting".into(), 2), ("starting".into(), 1)],
            "the resuming firing keeps its one event"
        );
    }

    // A result that cannot be known is recorded as unknown, never run again, and
    // kept by retention like any finished firing; a command safe to repeat goes
    // back to waiting instead.
    // spec[verify trigger.fire.unknown-no-repeat]
    #[test]
    fn an_unknown_result_finishes_the_firing_and_a_safe_one_waits_again() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let (lost, safe) = (
            firing(&row, "manual/a", None),
            firing(&row, "manual/b", None),
        );
        record(&store, &lost);
        record(&store, &safe);
        for f in [&lost, &safe] {
            store.claim_firing(&f.id, now(3)).unwrap();
            store
                .begin_run(&f.id, &[], &json!([{"run": "running"}]), now(3))
                .unwrap()
                .unwrap();
        }
        let (row_lost, _) = store
            .finish_unknown(&lost.id, &[], "the daemon stopped", &json!([]), now(4))
            .unwrap()
            .unwrap();
        assert_eq!(row_lost.state, "unknown");
        assert_eq!(row_lost.reason.as_deref(), Some("the daemon stopped"));
        assert_eq!(store.claim_firing(&lost.id, now(5)).unwrap(), Claim::Taken);
        assert!(
            store
                .begin_run(&lost.id, &[], &json!([]), now(5))
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .requeue_firing(&safe.id, Some(&json!(["kept"])), now(4))
                .unwrap()
        );
        let waiting = store.firing(&safe.id).unwrap().unwrap();
        assert_eq!(
            (waiting.state.as_str(), waiting.result),
            ("starting", Some(json!(["kept"])))
        );
        assert!(
            !store.requeue_firing(&safe.id, None, now(4)).unwrap(),
            "only a running one"
        );
        assert!(store.running_firings().unwrap().is_empty());
    }

    // A trigger changed while its command ran keeps the command's end, its event,
    // and the results before it; the actions after it never run. A finish after
    // such a change keeps what the store holds, never an empty result.
    #[test]
    fn a_change_while_a_command_runs_keeps_its_end_and_stops_the_actions_after_it() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let disable = |request: &str, at| {
            let cmd = TriggerCommand {
                request_id: request.into(),
                owner: "user".into(),
                target: Some(row.id.clone()),
                expected_revision: None,
                change: TriggerChange::Disable,
                body: request.into(),
            };
            store.trigger_command(HOST, &cmd, now(at)).unwrap();
        };
        let f = firing(&row, "manual/a", None);
        record(&store, &f);
        store.claim_firing(&f.id, now(3)).unwrap();
        store
            .begin_run(&f.id, &[], &json!([{"run": "running"}]), now(3))
            .unwrap()
            .unwrap();
        disable("off", 4);
        let ran = json!([{"run": "exited", "exit_code": 0}]);
        let end = Append::built_in(
            Draft {
                event_type: "trigger.action.finished",
                subject: Subject::new("trigger", &row.id).unwrap(),
                refs: Refs::default(),
                time: None,
                data: json!({"action": 0}),
            },
            HOST,
            Origin::INTERNAL,
            now(5),
        )
        .map(|mut a| {
            a.id = Some(format!("{}/action/0", f.id));
            a
        })
        .unwrap();
        let (ended, last) = store
            .end_run(&f.id, std::slice::from_ref(&end), None, &ran, now(5))
            .unwrap()
            .unwrap();
        let RunEnd::Finished(done) = ended else {
            panic!("{ended:?}")
        };
        assert_eq!(done.state, "failed");
        assert_eq!(done.reason.as_deref(), Some(CHANGED_WHILE_RAN));
        assert_eq!(done.result, Some(ran.clone()));
        assert!(last.is_some(), "the command's end is recorded");
        // A second firing: its first command ended and was recorded, then the
        // trigger changed before the next began; the finish keeps the first's end.
        let g = firing(&row, "manual/b", None);
        let row = store.trigger(&row.id).unwrap().unwrap();
        let g = NewFiring {
            revision: row.revision,
            ..g
        };
        record(&store, &g);
        assert_eq!(store.claim_firing(&g.id, now(6)).unwrap(), Claim::Claimed);
        store
            .begin_run(&g.id, &[], &json!([{"run": "running"}]), now(6))
            .unwrap()
            .unwrap();
        let (next, _) = store
            .end_run(&g.id, &[], None, &ran, now(7))
            .unwrap()
            .unwrap();
        assert_eq!(next, RunEnd::Next);
        disable("off-again", 8);
        assert!(
            store
                .begin_run(&g.id, &[], &json!([1, 2]), now(9))
                .unwrap()
                .is_none()
        );
        let (done, _) = store
            .finish_firing(&g.id, &[], None, &json!([]), now(9))
            .unwrap()
            .unwrap();
        assert_eq!(
            (done.state.as_str(), done.reason.as_deref(), done.result),
            ("failed", Some(CHANGED_WHILE_RAN), Some(ran))
        );
    }

    // A claim is one conditional write: a second claim of a claimed firing fails in
    // the store whoever asks, a firing whose trigger changed is not claimed, and a
    // firing put back to waiting is claimed again with what it had finished.
    #[test]
    fn a_firing_is_claimed_once() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let f = firing(&row, "manual/a", None);
        record(&store, &f);
        assert!(
            store
                .begin_run(&f.id, &[], &json!([]), now(3))
                .unwrap()
                .is_none(),
            "a command starts only in a claimed firing"
        );
        assert_eq!(store.claim_firing(&f.id, now(3)).unwrap(), Claim::Claimed);
        assert_eq!(store.claim_firing(&f.id, now(3)).unwrap(), Claim::Taken);
        store
            .begin_run(&f.id, &[], &json!([{"run": "running"}]), now(3))
            .unwrap()
            .unwrap();
        assert!(store.requeue_firing(&f.id, None, now(4)).unwrap());
        assert_eq!(store.claim_firing(&f.id, now(5)).unwrap(), Claim::Claimed);
        assert_eq!(
            store.firing(&f.id).unwrap().unwrap().result,
            Some(json!([{"run": "running"}]))
        );
        let g = firing(&row, "manual/b", None);
        record(&store, &g);
        let cmd = TriggerCommand {
            request_id: "off".into(),
            owner: "user".into(),
            target: Some(row.id.clone()),
            expected_revision: None,
            change: TriggerChange::Disable,
            body: "off".into(),
        };
        store.trigger_command(HOST, &cmd, now(6)).unwrap();
        assert_eq!(store.claim_firing(&g.id, now(7)).unwrap(), Claim::Changed);
        assert_eq!(store.claim_firing("no-such", now(7)).unwrap(), Claim::Taken);
    }

    // A start writes its session record with the key only in a claimed firing, and
    // a key that already has a record, removed or not, is never written again: one
    // key starts at most one session.
    // spec[verify trigger.fire.effect-once]
    #[test]
    fn a_start_key_records_at_most_one_session() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let row = create(&store, "r1", "on-end");
        let f = firing(&row, "manual/a", None);
        record(&store, &f);
        let mut task = crate::tests::sample_task("trigger-k1", "t", 3);
        task.facets.insert(
            START_FACET.into(),
            json!({"trigger": row.id, "firing": f.id}),
        );
        let entry = json!([{"start": "starting", "session": "trigger-k1"}]);
        assert_eq!(
            store
                .begin_start(&f.id, &[], &entry, &task, now(3))
                .unwrap(),
            StartClaim::NotClaimed
        );
        assert!(store.get_task("trigger-k1").unwrap().is_none());
        assert_eq!(store.claim_firing(&f.id, now(3)).unwrap(), Claim::Claimed);
        assert_eq!(
            store
                .begin_start(&f.id, &[], &entry, &task, now(3))
                .unwrap(),
            StartClaim::Recorded(None)
        );
        assert_eq!(
            store.firing(&f.id).unwrap().unwrap().result,
            Some(entry.clone())
        );
        let mut other = task.clone();
        other.title = "replaced".into();
        assert_eq!(
            store
                .begin_start(&f.id, &[], &json!([]), &other, now(4))
                .unwrap(),
            StartClaim::Exists
        );
        assert_eq!(store.get_task("trigger-k1").unwrap().unwrap().title, "t");
        assert_eq!(store.firing(&f.id).unwrap().unwrap().result, Some(entry));
        store.remove_task("trigger-k1", 5).unwrap();
        assert_eq!(
            store
                .begin_start(&f.id, &[], &json!([]), &task, now(5))
                .unwrap(),
            StartClaim::Exists,
            "a removed record still holds its key"
        );
        // A record holding a key that names another firing, or none, is not this
        // firing's: it is never taken for the session this firing started.
        let g = firing(&row, "manual/b", None);
        record(&store, &g);
        assert_eq!(store.claim_firing(&g.id, now(6)).unwrap(), Claim::Claimed);
        assert_eq!(
            store
                .begin_start(&g.id, &[], &json!([]), &task, now(6))
                .unwrap(),
            StartClaim::Foreign
        );
        let plain = crate::tests::sample_task("trigger-k2", "t", 6);
        store.upsert_task(&plain).unwrap();
        let mut keyed = plain.clone();
        keyed.facets.insert(
            START_FACET.into(),
            json!({"trigger": row.id, "firing": g.id}),
        );
        assert_eq!(
            store
                .begin_start(&g.id, &[], &json!([]), &keyed, now(6))
                .unwrap(),
            StartClaim::Foreign
        );
        assert_eq!(
            store.firing(&g.id).unwrap().unwrap().result,
            None,
            "nothing written"
        );
    }

    // Two processes opening an earlier build's file at once both see no column and
    // both add it: the second finds it there and opens the file.
    #[test]
    fn adding_the_phase_column_twice_is_not_an_error() {
        let store = VaporStore::open_in_memory(HOST).unwrap();
        let guard = store.inner.lock().unwrap();
        add_phase(&guard.conn).unwrap();
        add_phase(&guard.conn).unwrap();
    }

    // The firing table as an earlier build made it has no phase column: opening the
    // file adds it, once, and keeps every row; and what this build stores stays
    // within that build's states, so the earlier build opens the file.
    #[test]
    fn a_database_an_earlier_build_wrote_gains_the_phase_column_and_stays_readable() {
        let dir = std::env::temp_dir().join(format!("vapor-store-phase-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("vapor.db");
        let id = {
            let store = VaporStore::open(&path, HOST).unwrap();
            let row = create(&store, "r1", "on-end");
            record(&store, &firing(&row, "manual/old", None));
            row.id
        };
        let earlier = crate::sqlite_ffi::open_raw_for_tests(&path).unwrap();
        earlier
            .execute_batch("ALTER TABLE trigger_firings DROP COLUMN phase")
            .unwrap();
        drop(earlier);
        for _ in 0..2 {
            let store = VaporStore::open(&path, HOST).unwrap();
            let firings = store.firings(&id, 10).unwrap();
            assert_eq!(firings.len(), 1);
            assert_eq!(firings[0].state, "starting");
        }
        let store = VaporStore::open(&path, HOST).unwrap();
        let row = store.trigger(&id).unwrap().unwrap();
        let (running, lost) = (
            firing(&row, "manual/r", None),
            firing(&row, "manual/u", None),
        );
        record(&store, &running);
        record(&store, &lost);
        assert_eq!(
            store.claim_firing(&running.id, now(3)).unwrap(),
            Claim::Claimed
        );
        assert_eq!(
            store.claim_firing(&lost.id, now(3)).unwrap(),
            Claim::Claimed
        );
        store
            .finish_unknown(&lost.id, &[], "unknown", &json!([]), now(4))
            .unwrap()
            .unwrap();
        drop(store);
        let earlier = crate::sqlite_ffi::open_raw_for_tests(&path).unwrap();
        earlier.execute_batch(include_str!("triggers.sql")).unwrap();
        let mut states: Vec<String> = earlier
            .prepare("SELECT state FROM trigger_firings ORDER BY rowid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        states.sort();
        assert_eq!(states, vec!["failed", "starting", "starting"]);
        drop(earlier);
        let _ = std::fs::remove_dir_all(dir);
    }
}
