// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `~/.local/share/vapor/vapor.db`, the daemon's SQLite database: sessions, missions,
//! notifications, landings, the event log, and what each login has used. It never leaves this
//! computer.

mod chapter_segments;
pub mod disk_watch;
pub mod events;
pub mod field;
pub mod guidance;
pub mod harness_health;
pub mod harness_quota_history;
mod history;
pub mod landings;
pub mod locks;
pub mod missions;
pub mod monitors;
pub mod notifications;
pub mod peers;
pub mod reclaim;
pub mod replies;
mod schema;
pub mod scrub;
pub mod session_approval;
pub mod session_input;
pub mod session_limit_history;
pub mod shepherd;
#[cfg(target_env = "musl")]
pub mod sqlite_alloc;
pub mod sqlite_ffi;
pub mod summaries;
#[cfg(any(test, feature = "test-template"))]
mod template;
pub mod token_rates;
pub mod usage_readings;
pub mod used;
pub mod verification;
pub mod work;
mod wrappers;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, TryLockError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_proto::{HlcStamp, TaskRecord};

pub use events::{Deadline, EventFilter, HarnessChange, SystemClock, WaitClock};
pub use history::ChapterBinding;
use locks::{Mutex, MutexGuard};
pub use scrub::{scrub_secrets, scrub_text_secrets};
use sqlite_ffi::{SqlVal, SqliteConn};
pub use vapor_os::paths::default_vapor_db_path;

/// Consecutive urgent writer grants allowed before reserving one turn for a
/// waiting normal writer so background writes never starve.
const MAX_URGENT_STREAK: usize = 8;

/// Wal frame threshold above which `checkpoint_passive` also attempts a brief
/// `TRUNCATE` checkpoint when no reader pins older frames.
const WAL_TRUNCATE_MIN_FRAMES: i64 = 2000;

struct GateState {
    held: bool,
    urgent_waiting: usize,
    normal_waiting: usize,
    urgent_streak: usize,
    normal_turn: bool,
}

pub(crate) struct StoreGate {
    state: std::sync::Mutex<GateState>,
    urgent_cv: std::sync::Condvar,
    normal_cv: std::sync::Condvar,
    #[cfg(test)]
    waiter_cv: std::sync::Condvar,
}

impl StoreGate {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(GateState {
                held: false,
                urgent_waiting: 0,
                normal_waiting: 0,
                urgent_streak: 0,
                normal_turn: false,
            }),
            urgent_cv: std::sync::Condvar::new(),
            normal_cv: std::sync::Condvar::new(),
            #[cfg(test)]
            waiter_cv: std::sync::Condvar::new(),
        }
    }

    fn acquire_normal(&self) -> GateGuard<'_> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.normal_waiting += 1;
        #[cfg(test)]
        self.waiter_cv.notify_all();
        while state.held || (state.urgent_waiting > 0 && !state.normal_turn) {
            state = self
                .normal_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        state.normal_waiting -= 1;
        state.held = true;
        state.urgent_streak = 0;
        state.normal_turn = false;
        GateGuard(self)
    }

    fn try_take_urgent(state: &mut GateState) -> bool {
        if !state.held && !(state.normal_turn && state.normal_waiting > 0) {
            state.held = true;
            if state.normal_waiting > 0 {
                state.urgent_streak += 1;
            } else {
                state.urgent_streak = 0;
            }
            true
        } else {
            false
        }
    }

    fn acquire_urgent(&self) -> GateGuard<'_> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if Self::try_take_urgent(&mut state) {
            return GateGuard(self);
        }
        state.urgent_waiting += 1;
        #[cfg(test)]
        self.waiter_cv.notify_all();
        while !Self::try_take_urgent(&mut state) {
            state = self
                .urgent_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        state.urgent_waiting -= 1;
        GateGuard(self)
    }

    fn acquire_urgent_until(&self, deadline: &events::Deadline) -> Result<GateGuard<'_>, String> {
        if deadline.clock.is_system() {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if Self::try_take_urgent(&mut state) {
                return Ok(GateGuard(self));
            }
            state.urgent_waiting += 1;
            #[cfg(test)]
            self.waiter_cv.notify_all();
            loop {
                if Self::try_take_urgent(&mut state) {
                    state.urgent_waiting -= 1;
                    return Ok(GateGuard(self));
                }
                let left = deadline.left();
                if left.is_zero() {
                    state.urgent_waiting -= 1;
                    self.notify_next(&state);
                    return Err("the store is busy with other work".into());
                }
                let (next, _) = self
                    .urgent_cv
                    .wait_timeout(state, left)
                    .unwrap_or_else(|e| e.into_inner());
                state = next;
            }
        }

        // Custom WaitClock path (deterministic tests): keep urgent priority in
        // StoreGate while stepping time through `deadline.clock.pause`.
        struct UrgentWaiter<'a> {
            gate: &'a StoreGate,
            armed: bool,
        }
        impl Drop for UrgentWaiter<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.urgent_waiting -= 1;
                    self.gate.notify_next(&state);
                }
            }
        }

        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if Self::try_take_urgent(&mut state) {
                return Ok(GateGuard(self));
            }
            state.urgent_waiting += 1;
            #[cfg(test)]
            self.waiter_cv.notify_all();
        }
        let mut waiter = UrgentWaiter {
            gate: self,
            armed: true,
        };
        loop {
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if Self::try_take_urgent(&mut state) {
                    state.urgent_waiting -= 1;
                    waiter.armed = false;
                    return Ok(GateGuard(self));
                }
            }
            if deadline.left().is_zero() {
                return Err("the store is busy with other work".into());
            }
            deadline.clock.pause(Duration::from_micros(200));
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.held = false;
        if state.normal_waiting > 0 && state.urgent_streak >= MAX_URGENT_STREAK {
            state.normal_turn = true;
        } else if state.normal_waiting == 0 {
            state.normal_turn = false;
            state.urgent_streak = 0;
        }
        self.notify_next(&state);
    }

    fn notify_next(&self, state: &GateState) {
        if state.held {
            return;
        }
        if state.normal_waiting > 0 && (state.urgent_waiting == 0 || state.normal_turn) {
            self.normal_cv.notify_one();
        } else if state.urgent_waiting > 0 {
            self.urgent_cv.notify_one();
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_waiters(&self, normal: usize, urgent: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.normal_waiting < normal || state.urgent_waiting < urgent {
            state = self
                .waiter_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_total_waiters(&self, total: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.normal_waiting + state.urgent_waiting < total {
            state = self
                .waiter_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    pub(crate) fn waiter_counts(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.normal_waiting, state.urgent_waiting)
    }
}

struct GateGuard<'a>(&'a StoreGate);

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

pub(crate) struct StoreGuard<'a> {
    // Field drop order is declaration order: drop `inner` BEFORE `_gate` so a
    // waiter woken by `StoreGate` immediately sees `self.inner` unlocked.
    inner: MutexGuard<'a, StoreInner>,
    _gate: GateGuard<'a>,
}

impl std::ops::Deref for StoreGuard<'_> {
    type Target = StoreInner;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for StoreGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The 16 hex digits that stand for a host in a session's row.
pub(crate) fn normalize_device_hex16(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 16 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return trimmed.to_ascii_lowercase();
    }
    hex_encode(&Sha256::digest(trimmed.as_bytes())[..8])
}

// The WAL reader and writer need the same two forms of the device ID.
// Landings use the host ID verbatim. The session clock uses 16 hex digits.
struct StoreDevice {
    host: String,
    hex16: String,
}

struct StoreInner {
    conn: SqliteConn,
    landing_lookups: Vec<std::sync::Weak<landings::LandingRecipient>>,
}

/// The daemon's database. Every clone shares the writer connection and, on
/// file-backed stores, a dedicated read-only WAL connection.
#[derive(Clone)]
pub struct VaporStore {
    // Field drop order is declaration order: drop `reader` and `checkpointer`
    // BEFORE `inner` so the read-write connection closes last and finalizes
    // and checkpoints the WAL on drop.
    reader: Option<Arc<Mutex<SqliteConn>>>,
    // A literal scan must not hold the reader used by a file lookup. Open
    // one extra read-only connection on demand, shared across all clones.
    field_scans: Arc<Mutex<Option<SqliteConn>>>,
    checkpointer: Arc<std::sync::Mutex<Option<SqliteConn>>>,
    inner: Arc<Mutex<StoreInner>>,
    gate: Arc<StoreGate>,
    device: Arc<StoreDevice>,
    path: Option<Arc<PathBuf>>,
    commits: Arc<AtomicU64>,
    append_queue: Arc<events::AppendQueue>,
    field_stats: Arc<field::stats::Buffer>,
}

impl std::fmt::Debug for VaporStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaporStore").finish_non_exhaustive()
    }
}

impl VaporStore {
    pub fn open_in_memory(device_id: &str) -> Result<Self, String> {
        #[cfg(any(test, feature = "test-template"))]
        {
            template::in_memory(device_id)
        }
        #[cfg(not(any(test, feature = "test-template")))]
        {
            Self::from_conn(SqliteConn::open_in_memory()?, device_id)
        }
    }

    /// Opens the database at `path`. Makes it when there is none, and brings an older one to
    /// this version's tables.
    pub fn open(path: &Path, device_id: &str) -> Result<Self, String> {
        #[cfg(any(test, feature = "test-template"))]
        if std::fs::symlink_metadata(path).is_err() {
            return template::file(path, device_id);
        }
        Self::from_file(path, device_id)
    }

    fn from_file(path: &Path, device_id: &str) -> Result<Self, String> {
        let conn = SqliteConn::open_durable(path)?;
        schema::migrate(&conn)?;
        Self::with_file_conn(conn, path, device_id)
    }

    #[cfg(any(test, not(feature = "test-template")))]
    fn from_conn(conn: SqliteConn, device_id: &str) -> Result<Self, String> {
        schema::migrate(&conn)?;
        Ok(Self::with_conn(conn, device_id))
    }

    fn with_file_conn(conn: SqliteConn, path: &Path, device_id: &str) -> Result<Self, String> {
        let reader = SqliteConn::open_read_only(path)?;
        Ok(Self::build(
            conn,
            Some(reader),
            Some(path.to_path_buf()),
            device_id,
        ))
    }

    fn with_conn(conn: SqliteConn, device_id: &str) -> Self {
        Self::build(conn, None, None, device_id)
    }

    fn build(
        conn: SqliteConn,
        reader: Option<SqliteConn>,
        path: Option<PathBuf>,
        device_id: &str,
    ) -> Self {
        let device = Arc::new(StoreDevice {
            host: device_id.into(),
            hex16: normalize_device_hex16(device_id),
        });
        Self {
            reader: reader.map(|r| Arc::new(Mutex::new(r))),
            field_scans: Arc::default(),
            checkpointer: Arc::new(std::sync::Mutex::new(None)),
            inner: Arc::new(Mutex::new(StoreInner {
                conn,
                landing_lookups: Vec::new(),
            })),
            gate: Arc::new(StoreGate::new()),
            device,
            path: path.map(Arc::new),
            commits: Arc::new(AtomicU64::new(0)),
            append_queue: Arc::new(events::AppendQueue::new()),
            field_stats: Arc::default(),
        }
    }

    pub(crate) fn device_hex16(&self) -> &str {
        &self.device.hex16
    }

    pub(crate) fn record_commit(&self) {
        self.commits.fetch_add(1, Ordering::Relaxed);
    }

    /// Number of committed write transactions recorded through this store
    /// handle since it was opened.
    pub fn commit_count(&self) -> u64 {
        self.commits.load(Ordering::Relaxed)
    }

    pub(crate) fn lock(&self) -> StoreGuard<'_> {
        let gate = self.gate.acquire_normal();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        StoreGuard { inner, _gate: gate }
    }

    pub(crate) fn lock_urgent(&self) -> StoreGuard<'_> {
        let gate = self.gate.acquire_urgent();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        StoreGuard { inner, _gate: gate }
    }

    pub(crate) fn lock_until(&self, deadline: &events::Deadline) -> Result<StoreGuard<'_>, String> {
        loop {
            let gate = self.gate.acquire_urgent_until(deadline)?;
            match self.inner.try_lock() {
                Ok(inner) => return Ok(StoreGuard { inner, _gate: gate }),
                Err(TryLockError::Poisoned(poisoned)) => {
                    return Ok(StoreGuard {
                        inner: poisoned.into_inner(),
                        _gate: gate,
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    // A test locked `self.inner` directly, bypassing `StoreGate`.
                    drop(gate);
                    let left = deadline.left();
                    if left.is_zero() {
                        return Err("the store is busy with other work".into());
                    }
                    let step = if deadline.clock.is_system() {
                        Duration::from_micros(200).min(left)
                    } else {
                        Duration::from_micros(200)
                    };
                    deadline.clock.pause(step);
                }
            }
        }
    }

    /// Runs a pure read on the dedicated WAL reader connection when file-backed,
    /// falling back to the writer connection for in-memory and local field stores.
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        if let Some(reader) = &self.reader {
            let conn = reader.lock().unwrap_or_else(|e| e.into_inner());
            f(&conn)
        } else {
            let guard = self.lock();
            f(&guard.conn)
        }
    }

    pub(crate) fn write_tx<T>(
        &self,
        apply: impl FnOnce(&SqliteConn) -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self.lock();
        let res = guard.conn.with_tx(apply)?;
        self.record_commit();
        Ok(res)
    }

    /// Disables synchronous WAL autocheckpoints on the writer connection so a
    /// background checkpointer can run `checkpoint_passive` off the writer lock.
    pub fn enable_background_checkpoint(&self) -> Result<(), String> {
        self.lock().conn.exec_batch("PRAGMA wal_autocheckpoint=0;")
    }

    /// Runs a `PASSIVE` WAL checkpoint on a dedicated connection without
    /// acquiring the writer mutex. Returns `(busy, log, checkpointed)`.
    pub fn checkpoint_passive(&self) -> Result<(i64, i64, i64), String> {
        let Some(path) = &self.path else {
            return Ok((0, 0, 0));
        };
        let mut slot = self.checkpointer.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(SqliteConn::open_checkpointer(path)?);
        }
        let conn = slot.as_ref().expect("checkpointer connection initialized");
        let result = conn.checkpoint_passive()?;
        if result.1 >= WAL_TRUNCATE_MIN_FRAMES && result.2 == result.1 {
            let _ = conn.set_busy_timeout(Duration::from_millis(10));
            let _ = conn.checkpoint_truncate();
            let _ = conn.set_busy_timeout(Duration::from_millis(50));
        }
        Ok(result)
    }

    /// Brings over the sessions from the `tasks.json` of an old version, once. A session that
    /// the database has already, removed or not, stays as it is.
    pub fn import_legacy_tasks_json_once(&self, tasks_json_path: &Path) -> Result<usize, String> {
        let raw = match std::fs::read(tasks_json_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.to_string()),
        };
        let count = self.write_tx(|conn| {
            let known = |sql: &str, key: &str| -> Result<bool, String> {
                Ok(!conn.query(sql, &[key.into()])?.is_empty())
            };
            let done = "legacy_tasks_imported";
            if known("SELECT 1 FROM _vapor_meta WHERE key=?1", done)? {
                return Ok(0);
            }
            let records: Vec<TaskRecord> = if raw.trim_ascii().is_empty() {
                Vec::new()
            } else {
                serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid legacy tasks.json: {e}"))?
            };
            let mut count = 0;
            for record in records {
                if !known("SELECT 1 FROM core_tasks WHERE id=?1", &record.id)? {
                    write_task(conn, self.device_hex16(), &record)?;
                    count += 1;
                }
            }
            conn.execute(
                "INSERT INTO _vapor_meta(key,value) VALUES(?1,'1')",
                &[done.into()],
            )?;
            Ok(count)
        })?;
        Ok(count)
    }

    /// Stores a session. Nothing removes old ones.
    pub fn upsert_task(&self, task: &TaskRecord) -> Result<(), String> {
        self.write_tx(|conn| write_task(conn, self.device_hex16(), task))
    }

    /// Applies task upserts (`Some`) and soft removals (`None`) in a single
    /// transaction.
    pub fn apply_task_batch(
        &self,
        ops: &[(String, Option<TaskRecord>)],
        now_secs: u64,
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        self.write_tx(|conn| {
            for (id, op) in ops {
                match op {
                    Some(task) => write_task(conn, self.device_hex16(), task)?,
                    None => {
                        let stamp = HlcStamp::format(now_ms(), 0, self.device_hex16());
                        conn.execute_cached(
                            "UPDATE core_tasks SET deleted=1, hlc=?2, updated_at_secs=?3
                             WHERE id=?1 AND deleted=0",
                            &[id.as_str().into(), stamp.as_str().into(), now_secs.into()],
                        )?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Stores a session that is about to start. Its ID must be new: that of a session that was
    /// removed counts too.
    pub fn add_task(&self, task: &TaskRecord) -> Result<(), String> {
        self.write_tx(|conn| {
            let known = "SELECT 1 FROM core_tasks WHERE id=?1";
            if !conn.query(known, &[task.id.as_str().into()])?.is_empty() {
                return Err("a session with this ID already exists".into());
            }
            write_task(conn, self.device_hex16(), task)
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Option<TaskRecord>, String> {
        self.read(|conn| get_task_locked(conn, id))
    }

    /// [`Self::get_task`], giving up at `deadline` when other work holds the store.
    /// Deliberately uses the writer lock so callers can probe writer contention.
    pub fn get_task_until(
        &self,
        id: &str,
        deadline: &events::Deadline,
    ) -> Result<Option<TaskRecord>, String> {
        let guard = self.lock_until(deadline)?;
        get_task_locked(&guard.conn, id)
    }

    /// Every session that wasn't removed, the latest change first.
    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>, String> {
        let rows = self.read(|conn| {
            conn.query(
                "SELECT record_json, facets_json FROM core_tasks WHERE deleted = 0",
                &[],
            )
        })?;
        // One row that can't be read doesn't hide the others.
        let mut tasks: Vec<_> = rows
            .iter()
            .filter_map(|row| decode_task(row).ok())
            .collect();
        tasks.sort_by(|a, b| {
            b.updated_at_secs
                .cmp(&a.updated_at_secs)
                .then_with(|| b.created_at_secs.cmp(&a.created_at_secs))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(tasks)
    }

    /// Takes a session out of the list. Its row stays, marked as removed.
    pub fn remove_task(&self, id: &str, now_secs: u64) -> Result<bool, String> {
        let guard = self.lock();
        let stamp = HlcStamp::format(now_ms(), 0, self.device_hex16());
        let changed = guard.conn.execute(
            "UPDATE core_tasks SET deleted=1, hlc=?2, updated_at_secs=?3
             WHERE id=?1 AND deleted=0",
            &[id.into(), stamp.as_str().into(), now_secs.into()],
        )?;
        self.record_commit();
        Ok(changed == 1)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn get_task_locked(conn: &SqliteConn, id: &str) -> Result<Option<TaskRecord>, String> {
    let rows = conn.query(
        "SELECT record_json, facets_json FROM core_tasks WHERE id = ?1 AND deleted = 0",
        &[id.into()],
    )?;
    rows.first().map(decode_task).transpose()
}

fn decode_task(row: &sqlite_ffi::SqlRow) -> Result<TaskRecord, String> {
    let mut task: TaskRecord = row
        .json(0)
        .map_err(|e| format!("corrupt TaskRecord: {e}"))?;
    if let Ok(facets) = row.json::<BTreeMap<String, Value>>(1)
        && !facets.is_empty()
    {
        task.facets = facets;
    }
    Ok(task)
}

/// Writes a session's row. The columns that aren't named here belong to the version before
/// this one. It decides by the stamp of `id` which host started a session, so a row keeps the
/// first one.
fn write_task(conn: &SqliteConn, device: &str, task: &TaskRecord) -> Result<(), String> {
    let mut record = serde_json::to_value(task).map_err(|e| e.to_string())?;
    let stored = conn.query(
        "SELECT record_json, deleted FROM core_tasks WHERE id = ?1",
        &[task.id.as_str().into()],
    )?;
    if let Some(row) = stored.first()
        && let Ok(before) = row.json::<Value>(0)
    {
        keep_unknown_fields(&before, &mut record);
        if record == before && row.get_i64(1) == 0 {
            return Ok(());
        }
    }
    let facets = serde_json::to_string(&task.facets).map_err(|e| e.to_string())?;
    let stamp = HlcStamp::format(now_ms(), 0, device);
    conn.execute_cached(
        "INSERT INTO core_tasks(id,record_json,facets_json,field_hlcs_json,hlc,updated_at_secs)
         VALUES(?1,?2,?3,json_object('id',?4),?4,?5)
         ON CONFLICT(id) DO UPDATE SET
             record_json=excluded.record_json, facets_json=excluded.facets_json,
             hlc=excluded.hlc, updated_at_secs=excluded.updated_at_secs, deleted=0",
        &[
            task.id.as_str().into(),
            record.to_string().into(),
            facets.into(),
            stamp.as_str().into(),
            task.updated_at_secs.into(),
        ],
    )
    .map(drop)
}

/// A field that this version doesn't know came from another version, and that version may
/// need it again.
fn keep_unknown_fields(before: &Value, record: &mut Value) {
    let known = TaskRecord::deserialize(before).and_then(serde_json::to_value);
    if let (Ok(Value::Object(known)), Value::Object(before), Value::Object(record)) =
        (known, before, record)
    {
        for (key, value) in before {
            if !known.contains_key(key) && !key.starts_with('_') {
                record.entry(key).or_insert_with(|| value.clone());
            }
        }
    }
}

#[cfg(test)]
#[must_use]
pub(crate) struct TestDir(std::path::PathBuf);

#[cfg(test)]
impl TestDir {
    pub(crate) fn new(prefix: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

#[cfg(test)]
impl std::ops::Deref for TestDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TestDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod local_durability;

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{ProviderKind, TaskOrigin, TaskState};

    // [missions.recover] A worker uses another connection. Make the normal
    // writer finish only once the worker has joined the store's queue.
    #[test]
    fn a_worker_check_gets_the_writer_as_the_background_write_finishes() {
        use std::sync::{Mutex, mpsc};
        use std::time::Instant;

        struct Handoff {
            now: Instant,
            release: mpsc::Sender<()>,
            finished: Mutex<mpsc::Receiver<()>>,
        }
        impl WaitClock for Handoff {
            fn now(&self) -> Instant {
                self.now
            }

            fn pause(&self, _: Duration) {
                self.release.send(()).unwrap();
                self.finished.lock().unwrap().recv().unwrap();
            }
        }

        let dir = TestDir::new("worker-turn");
        let path = dir.join("store.db");
        let store = VaporStore::open(&path, "host").unwrap();
        let worker = SqliteConn::open_file(&path).unwrap();
        worker.set_busy_timeout(Duration::ZERO).unwrap();
        let (started, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        std::thread::scope(|scope| {
            let background = &store;
            scope.spawn(move || {
                background
                    .write_tx(|_| {
                        started.send(()).unwrap();
                        let _ = resume.recv();
                        Ok(())
                    })
                    .unwrap();
                let _ = done.send(());
            });
            ready.recv().unwrap();
            let clock = Arc::new(Handoff {
                now: Instant::now(),
                release,
                finished: Mutex::new(finished),
            });
            let deadline = Deadline::after(clock, Duration::from_secs(5));
            let result = worker.with_worker_check_until(&store, &deadline, |_| {
                // The store is available for reads, but a concurrent pause
                // cannot commit between checking permission and sending.
                let _turn = store
                    .gate
                    .acquire_urgent_until(&Deadline::system(Duration::ZERO))?;
                let other = store.inner.try_lock().unwrap();
                assert!(other.conn.try_immediate().is_err());
                Ok(1)
            });
            assert_eq!(result, Ok(1));
        });
        assert_eq!(store.gate.waiter_counts(), (0, 0));
    }

    // [missions.start-once] An expired turn must not reach the callback.
    #[test]
    fn a_worker_check_that_cannot_get_a_turn_does_not_send() {
        let dir = TestDir::new("worker-busy");
        let path = dir.join("store.db");
        let store = VaporStore::open(&path, "host").unwrap();
        let worker = SqliteConn::open_file(&path).unwrap();
        let held = store.gate.acquire_normal();
        let deadline = Deadline::system(Duration::ZERO);
        let result = worker.with_worker_check_until(&store, &deadline, |_| Ok(()));
        assert!(result.is_err());
        assert_eq!(store.gate.waiter_counts(), (0, 0));
        drop(held);
        assert!(worker.try_immediate().is_ok());
    }

    // [missions.start-once] A separate process can hold the writer without
    // using the gate. Keep the connection's timeout and roll back a failed
    // check without calling it a second time.
    #[test]
    fn a_worker_check_restores_the_timeout_after_contention_and_rollback() {
        let dir = TestDir::new("worker-rollback");
        let path = dir.join("store.db");
        let store = VaporStore::open(&path, "host").unwrap();
        let worker = SqliteConn::open_file(&path).unwrap();
        worker.set_busy_timeout(Duration::from_millis(19)).unwrap();
        let other = SqliteConn::open_file(&path).unwrap();
        let writer = other.try_immediate().unwrap();
        let deadline = Deadline::system(Duration::ZERO);
        let mut calls = 0;
        let mut check = || {
            worker.with_worker_check_until(&store, &deadline, |_| {
                calls += 1;
                Err::<(), _>("interrupted".into())
            })
        };
        assert!(check().is_err());
        drop(writer);
        assert_eq!(check(), Err("interrupted".into()));
        assert_eq!(calls, 1);
        assert!(other.try_immediate().is_ok());
        assert_eq!(
            worker.query_cached("PRAGMA busy_timeout", &[]).unwrap()[0].get_u64(0),
            19
        );
    }

    pub(super) fn sample_task(id: &str, title: &str, updated_at: u64) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            prompt: format!("implement {title}"),
            title: title.to_string(),
            provider: ProviderKind::Claude,
            cwd: "/Users/dev/src/vapor".to_string(),
            project: "vapor".to_string(),
            rex_session: "vapor".to_string(),
            rex_window: Some("main".to_string()),
            rex_block: Some("blk-1".to_string()),
            account_id: None,
            session_id: None,
            pid: None,
            state: TaskState::Working,
            headline: "Working".to_string(),
            created_at_secs: 1_765_000_000,
            updated_at_secs: updated_at,
            host_id: None,
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: BTreeMap::new(),
        }
    }

    #[test]
    fn chapter_binding_requires_the_origin_and_a_matching_native_provider() {
        let store = VaporStore::open_in_memory("local-host").unwrap();
        let mut task = sample_task("task", "private instructions", 10);
        task.host_id = Some(vapor_proto::HostId("local-host".into()));
        task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
        let native = "00000000-0000-4000-8000-000000000001";
        task.facets.insert(
            vapor_proto::NATIVE_SESSION_FACET.into(),
            serde_json::json!({"provider":"claude","id":native}),
        );
        store.upsert_task(&task).unwrap();
        assert!(
            store
                .task_chapter_binding("elsewhere", "task")
                .unwrap()
                .is_none()
        );
        let selected = store
            .task_chapter_binding("local-host", "task")
            .unwrap()
            .unwrap();
        assert_eq!(selected.native.as_deref(), Some(native));
        assert_eq!(selected.wrapper.as_deref(), Some("wrapper"));
        task.facets.insert(
            vapor_proto::NATIVE_SESSION_FACET.into(),
            serde_json::json!({"provider":"codex","id":native}),
        );
        store.upsert_task(&task).unwrap();
        assert!(
            store
                .task_chapter_binding("local-host", "task")
                .unwrap()
                .unwrap()
                .native
                .is_none()
        );
    }

    // [sessions.by-hand] A valid indexed conversation does not authorize summaries.
    #[test]
    fn chapter_binding_excludes_even_partial_connection_sessions() {
        use vapor_proto::connection::{CONNECTION_FACET, FOLDER_FACET, SPACE_FACET};
        use vapor_proto::{AccountId, NATIVE_SESSION_FACET, RESUME_FACET};
        let db = VaporStore::open_in_memory("local-host").unwrap();
        let native = "00000000-0000-4000-8000-000000000001";
        let account = "connection/work/revision";
        for marker in [
            CONNECTION_FACET,
            FOLDER_FACET,
            SPACE_FACET,
            NATIVE_SESSION_FACET,
            RESUME_FACET,
            "account",
        ] {
            let mut task = sample_task(marker, "private instructions", 10);
            task.host_id = Some(vapor_proto::HostId("local-host".into()));
            task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
            task.facets.insert(
                NATIVE_SESSION_FACET.into(),
                serde_json::json!({"provider":"claude","id":native}),
            );
            match marker {
                "account" => task.account_id = Some(AccountId(account.into())),
                NATIVE_SESSION_FACET | RESUME_FACET => {
                    task.facets
                        .entry(marker.to_owned())
                        .or_insert_with(|| serde_json::json!({}))["account_id"] = account.into();
                }
                _ => {
                    task.facets.insert(marker.into(), serde_json::json!({}));
                }
            }
            assert!(task.uses_connection());
            db.upsert_task(&task).unwrap();
            assert!(
                db.task_chapter_binding("local-host", marker)
                    .unwrap()
                    .is_none(),
                "{marker}"
            );
        }
    }

    #[test]
    fn every_session_is_kept_and_an_update_replaces_its_row() {
        let store = VaporStore::open_in_memory("host").unwrap();
        for i in 0..150 {
            let t = sample_task(&format!("task-{i:03}"), &format!("Task {i}"), 1000 + i);
            store.upsert_task(&t).unwrap();
        }
        for step in 0..50 {
            let t = sample_task("task-000", &format!("Refined {step}"), 2000 + step);
            store.upsert_task(&t).unwrap();
        }
        assert_eq!(store.list_tasks().unwrap().len(), 150);
        let task = store.get_task("task-000").unwrap().unwrap();
        assert_eq!(task.title, "Refined 49");
        assert_eq!(store.list_tasks().unwrap()[0], task);
        assert!(store.remove_task("task-000", 3000).unwrap());
        assert!(!store.remove_task("task-000", 3001).unwrap());
        assert_eq!(store.get_task("task-000").unwrap(), None);
        assert_eq!(store.list_tasks().unwrap().len(), 149);
    }

    #[test]
    fn a_new_session_never_takes_the_id_of_another_one() {
        let store = VaporStore::open_in_memory("host").unwrap();
        let first = sample_task("task", "First", 1);
        store.add_task(&first).unwrap();
        assert!(store.add_task(&sample_task("task", "Second", 2)).is_err());
        assert_eq!(store.get_task("task").unwrap(), Some(first));
        store.remove_task("task", 3).unwrap();
        assert!(store.add_task(&sample_task("task", "Third", 4)).is_err());
        assert_eq!(store.get_task("task").unwrap(), None);
    }

    #[test]
    fn a_session_keeps_the_fields_of_another_version() {
        let store = VaporStore::open_in_memory("host").unwrap();
        let mut task = sample_task("task", "First", 1);
        store.upsert_task(&task).unwrap();
        let conn = |sql: &str| store.lock().conn.query(sql, &[]).unwrap();
        conn("UPDATE core_tasks SET record_json=json_set(record_json,'$.later',7,'$._own',1)");
        task.title = "Second".into();
        store.upsert_task(&task).unwrap();
        let rows = conn(
            "SELECT json_extract(record_json,'$.later'), json_extract(record_json,'$._own'),
                    json_extract(record_json,'$.title') FROM core_tasks",
        );
        assert_eq!(rows[0].get_i64(0), 7);
        assert_eq!(rows[0].get_opt_string(1), None);
        assert_eq!(rows[0].get_string(2), "Second");
    }

    #[test]
    fn a_database_of_the_version_before_keeps_its_rows_and_gets_no_new_ones() {
        let dir = TestDir::new("vapor-version-before");
        let path = dir.join("vapor.db");
        let store = VaporStore::open(&path, "host").unwrap();
        store
            .lock()
            .conn
            .exec_batch(concat!(
                include_str!("old_tables.sql"),
                "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc)
                     VALUES('core','core_tasks','waiting','upsert','');
                 INSERT INTO plugin_forum__threads VALUES('t','p','A','open','a','','{}',1,1);
                 INSERT INTO mission_records VALUES('m','host','p','{}',NULL,NULL,NULL);
                 UPDATE _vapor_meta SET value='on' WHERE key='sync.session_facets';"
            ))
            .unwrap();
        drop(store);

        let store = VaporStore::open(&path, "host").unwrap();
        store.upsert_task(&sample_task("task", "New", 1)).unwrap();
        store.upsert_task(&sample_task("task", "Newer", 2)).unwrap();
        let read = |sql: &str| -> Vec<String> {
            let rows = store.lock().conn.query(sql, &[]).unwrap();
            rows.iter().map(|row| row.get_string(0)).collect()
        };
        assert_eq!(read("SELECT pk FROM _vapor_outbox"), ["waiting"]);
        assert_eq!(read("SELECT title FROM plugin_forum__threads"), ["A"]);
        let facets = "SELECT value FROM _vapor_meta WHERE key='sync.session_facets'";
        assert_eq!(read(facets), ["off"]);

        // SQLite refuses to work with a trigger whose table is gone, and these go next.
        let drops = "DROP TABLE plugin_forum__questions; DROP TABLE mission_question_receipts;
                     DROP TABLE mission_runs; DROP TABLE mission_records;";
        store.lock().conn.exec_batch(drops).unwrap();
        store
            .upsert_task(&sample_task("task", "Newest", 3))
            .unwrap();
        let row = "UPDATE notifications SET state=state";
        store.lock().conn.exec_batch(row).unwrap();
    }

    fn searches_by_creation_time(step: &str, table: &str) -> bool {
        let Some(access) = step.strip_prefix(&format!("SEARCH {table} USING ")) else {
            return false;
        };
        // SQLite can report a covering search on either table, including
        // when it looks up peer receipts for a cascading delete.
        let access = access.strip_prefix("COVERING ").unwrap_or(access);
        let index = format!("{table}_created");
        access
            .split_whitespace()
            .take(2)
            .eq(["INDEX", index.as_str()])
    }

    #[test]
    fn inbox_pruning_accepts_a_covering_search_but_rejects_scans_and_other_indexes() {
        for table in ["session_inbox", "session_inbox_meta"] {
            let uses = |step: &str| searches_by_creation_time(step, table);
            let index = format!("INDEX {table}_created");
            assert!(uses(&format!("SEARCH {table} USING {index} (created<?)")));
            assert!(uses(&format!(
                "SEARCH {table} USING COVERING {index} (created<?)"
            )));
            assert!(!uses(&format!("SCAN {table} USING COVERING {index}")));
            assert!(!uses(&format!(
                "SEARCH {table} USING {index}_old (created<?)"
            )));
        }
    }

    #[test]
    fn query_plans_use_indexes_for_hot_tables() {
        let store = VaporStore::open_in_memory("host").unwrap();
        let guard = store.lock();
        let plan = |sql: &str, params: &[SqlVal]| -> Vec<String> {
            guard
                .conn
                .query(&format!("EXPLAIN QUERY PLAN {sql}"), params)
                .unwrap()
                .iter()
                .map(|row| row.get_string(3))
                .collect()
        };

        let newest = plan(
            "SELECT id FROM notifications WHERE key = ?1 ORDER BY opened DESC, rowid DESC LIMIT 1",
            &["session/s1/ask/1".into()],
        );
        assert!(
            newest
                .iter()
                .any(|step| step
                    .contains("SEARCH notifications USING INDEX notifications_key_opened")),
            "newest_notification plan: {newest:?}"
        );
        assert!(
            !newest
                .iter()
                .any(|step| step.contains("SCAN notifications")),
            "newest_notification must not scan notifications: {newest:?}"
        );

        let usage_prune = plan(
            "DELETE FROM usage_readings WHERE to_secs < ?1",
            &[1_000u64.into()],
        );
        assert!(
            usage_prune
                .iter()
                .any(|step| step.contains("SEARCH usage_readings USING INDEX usage_readings_to")),
            "usage_readings prune plan: {usage_prune:?}"
        );
        assert!(
            !usage_prune
                .iter()
                .any(|step| step.contains("SCAN usage_readings")),
            "usage_readings prune must not scan: {usage_prune:?}"
        );

        let used_prune = plan("DELETE FROM used_answers WHERE day < ?1", &[100i64.into()]);
        assert!(
            used_prune
                .iter()
                .any(|step| step.contains("SEARCH used_answers USING INDEX used_answers_day")),
            "used_answers prune plan: {used_prune:?}"
        );
        assert!(
            !used_prune
                .iter()
                .any(|step| step.contains("SCAN used_answers")),
            "used_answers prune must not scan: {used_prune:?}"
        );

        let inbox_prune = plan(
            "DELETE FROM session_inbox WHERE created < ?1",
            &[1_000u64.into()],
        );
        assert!(
            inbox_prune
                .iter()
                .any(|step| searches_by_creation_time(step, "session_inbox")),
            "session_inbox prune plan: {inbox_prune:?}"
        );
        assert!(
            !inbox_prune.iter().any(|step| step.contains("SCAN ")),
            "session_inbox prune must not scan: {inbox_prune:?}"
        );

        let meta_prune = plan(
            "DELETE FROM session_inbox_meta WHERE created < ?1",
            &[1_000u64.into()],
        );
        assert!(
            meta_prune
                .iter()
                .any(|step| searches_by_creation_time(step, "session_inbox_meta")),
            "session_inbox_meta prune plan: {meta_prune:?}"
        );
        assert!(
            !meta_prune
                .iter()
                .any(|step| step.contains("SCAN session_inbox_meta")),
            "session_inbox_meta prune must not scan: {meta_prune:?}"
        );

        let session_inbox = plan(
            "SELECT id FROM session_inbox AS i WHERE session=?1 ORDER BY created, rowid",
            &["s1".into()],
        );
        assert!(
            session_inbox
                .iter()
                .any(|step| step.contains("SEARCH i USING INDEX session_inbox_session")),
            "inbox(session) plan: {session_inbox:?}"
        );
        assert!(
            !session_inbox.iter().any(|step| step.contains("SCAN")),
            "inbox(session) must not scan: {session_inbox:?}"
        );
        assert!(
            !session_inbox
                .iter()
                .any(|step| step.contains("TEMP B-TREE")),
            "inbox(session) should avoid temp sort: {session_inbox:?}"
        );
    }

    #[test]
    fn apply_task_batch_commits_all_dirty_tasks_atomically() {
        let store = VaporStore::open_in_memory("host").unwrap();
        let keep = sample_task("keep", "Before", 10);
        let gone = sample_task("gone", "Remove me", 11);
        store.upsert_task(&keep).unwrap();
        store.upsert_task(&gone).unwrap();

        let before = store.commit_count();
        let updated = sample_task("keep", "After", 20);
        let added = sample_task("added", "Fresh", 21);
        store
            .apply_task_batch(
                &[
                    ("keep".into(), Some(updated.clone())),
                    ("added".into(), Some(added.clone())),
                    ("gone".into(), None),
                ],
                30,
            )
            .unwrap();
        assert_eq!(
            store.commit_count(),
            before + 1,
            "apply_task_batch must commit all ops in one transaction"
        );
        assert_eq!(store.get_task("keep").unwrap(), Some(updated));
        assert_eq!(store.get_task("added").unwrap(), Some(added));
        assert_eq!(store.get_task("gone").unwrap(), None);

        // Atomicity: a failure mid-batch rolls back earlier ops in the same batch.
        store
            .lock()
            .conn
            .exec_batch(
                "CREATE TEMP TRIGGER abort_bad_task BEFORE INSERT ON core_tasks
                 WHEN NEW.id = 'bad-task'
                 BEGIN SELECT RAISE(ABORT, 'abort bad task'); END;",
            )
            .unwrap();
        let err = store
            .apply_task_batch(
                &[
                    (
                        "rolled-back".into(),
                        Some(sample_task("rolled-back", "No", 40)),
                    ),
                    ("bad-task".into(), Some(sample_task("bad-task", "Bad", 41))),
                ],
                42,
            )
            .expect_err("trigger failure must fail the batch");
        assert!(err.contains("abort bad task"), "{err}");
        assert_eq!(
            store.get_task("rolled-back").unwrap(),
            None,
            "failed batch must roll back earlier writes"
        );
    }

    #[test]
    fn off_mutex_passive_checkpoint_does_not_block_writer() {
        let dir = TestDir::new("vapor-off-mutex-ckpt");
        let path = dir.join("vapor.db");
        let store = VaporStore::open(&path, "host").unwrap();
        store.enable_background_checkpoint().unwrap();

        {
            let guard = store.lock();
            let pragma = |name: &str| {
                guard.conn.query(&format!("PRAGMA {name}"), &[]).unwrap()[0].get_i64(0)
            };
            assert_eq!(pragma("wal_autocheckpoint"), 0);
            assert_eq!(pragma("journal_size_limit"), 8_388_608);
            assert_eq!(pragma("synchronous"), 2);
        }

        for i in 0..10u64 {
            let task = sample_task(&format!("t-{i}"), "Checkpoint test", 100 + i);
            store.upsert_task(&task).unwrap();
        }
        assert!(store.commit_count() >= 10);

        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = {
            let store = store.clone();
            std::thread::spawn(move || {
                let _guard = store.inner.lock().unwrap();
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        held_rx.recv().unwrap();

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let checkpointer = {
            let store = store.clone();
            std::thread::spawn(move || {
                let res = store.checkpoint_passive();
                let _ = done_tx.send(res);
            })
        };

        let result = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("checkpoint_passive must not block on store.inner");
        let _ = release_tx.send(());
        holder.join().unwrap();
        checkpointer.join().unwrap();

        let (busy, log, checkpointed) = result.unwrap();
        assert_eq!(busy, 0, "expected unblocked passive checkpoint");
        assert!(log > 0, "expected WAL frames before checkpoint");
        assert_eq!(
            checkpointed, log,
            "expected all committed frames checkpointed"
        );

        let mem = VaporStore::open_in_memory("host").unwrap();
        assert_eq!(mem.checkpoint_passive().unwrap(), (0, 0, 0));
    }
}
