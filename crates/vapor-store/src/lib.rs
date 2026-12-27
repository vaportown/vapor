// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `~/.local/share/vapor/vapor.db`, the daemon's SQLite database: sessions, missions,
//! notifications, landings, the event log, and what each login has used. It never leaves this
//! computer.

mod chapter_segments;
pub mod disk_watch;
pub mod events;
pub mod field;
pub mod harness_health;
pub mod harness_quota_history;
mod history;
pub mod landings;
pub mod locks;
pub mod missions;
pub mod monitors;
pub mod notifications;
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
pub mod usage_readings;
pub mod used;
pub mod verification;
pub mod views;
pub mod work;
mod wrappers;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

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

/// This host, as the rows that it writes name it.
struct Device(String);

impl Device {
    fn device_hex16(&self) -> &str {
        &self.0
    }
}

struct StoreInner {
    conn: SqliteConn,
    // Landings use the host ID verbatim. The session clock uses 16 hex digits.
    host: String,
    clock: Device,
    landing_lookups: Vec<std::sync::Weak<landings::LandingRecipient>>,
}

/// The daemon's database. Every clone uses the same connection.
#[derive(Clone)]
pub struct VaporStore {
    inner: Arc<Mutex<StoreInner>>,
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
        Self::from_conn(SqliteConn::open_durable(path)?, device_id)
    }

    fn from_conn(conn: SqliteConn, device_id: &str) -> Result<Self, String> {
        schema::migrate(&conn)?;
        Ok(Self::with_conn(conn, device_id))
    }

    fn with_conn(conn: SqliteConn, device_id: &str) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StoreInner {
                conn,
                host: device_id.into(),
                clock: Device(normalize_device_hex16(device_id)),
                landing_lookups: Vec::new(),
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, StoreInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Brings over the sessions from the `tasks.json` of an old version, once. A session that
    /// the database has already, removed or not, stays as it is.
    pub fn import_legacy_tasks_json_once(&self, tasks_json_path: &Path) -> Result<usize, String> {
        let raw = match std::fs::read(tasks_json_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.to_string()),
        };
        let guard = self.lock();
        guard.conn.with_tx(|conn| {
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
                    write_task(conn, guard.clock.device_hex16(), &record)?;
                    count += 1;
                }
            }
            conn.execute(
                "INSERT INTO _vapor_meta(key,value) VALUES(?1,'1')",
                &[done.into()],
            )?;
            Ok(count)
        })
    }

    /// Stores a session. Nothing removes old ones.
    pub fn upsert_task(&self, task: &TaskRecord) -> Result<(), String> {
        let guard = self.lock();
        guard
            .conn
            .with_tx(|conn| write_task(conn, guard.clock.device_hex16(), task))
    }

    /// Stores a session that is about to start. Its ID must be new: that of a session that was
    /// removed counts too.
    pub fn add_task(&self, task: &TaskRecord) -> Result<(), String> {
        let guard = self.lock();
        guard.conn.with_tx(|conn| {
            let known = "SELECT 1 FROM core_tasks WHERE id=?1";
            if !conn.query(known, &[task.id.as_str().into()])?.is_empty() {
                return Err("a session with this ID already exists".into());
            }
            write_task(conn, guard.clock.device_hex16(), task)
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Option<TaskRecord>, String> {
        get_task_locked(&self.lock().conn, id)
    }

    /// [`Self::get_task`], giving up at `deadline` when other work holds the store.
    pub fn get_task_until(
        &self,
        id: &str,
        deadline: &events::Deadline,
    ) -> Result<Option<TaskRecord>, String> {
        let guard = events::lock_until(&self.inner, deadline)?;
        get_task_locked(&guard.conn, id)
    }

    /// Every session that wasn't removed, the latest change first.
    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>, String> {
        let rows = self.lock().conn.query(
            "SELECT record_json, facets_json FROM core_tasks WHERE deleted = 0",
            &[],
        )?;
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
        let stamp = HlcStamp::format(now_ms(), 0, guard.clock.device_hex16());
        let changed = guard.conn.execute(
            "UPDATE core_tasks SET deleted=1, hlc=?2, updated_at_secs=?3
             WHERE id=?1 AND deleted=0",
            &[id.into(), stamp.as_str().into(), now_secs.into()],
        )?;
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
}
