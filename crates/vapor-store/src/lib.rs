// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Unified `~/.local/share/vapor/vapor.db` WAL SQLite store for Vapor:
//! - Unlimited `core_tasks` + seamless `~/.config/vapor/tasks.json` migration,
//! - Trigger-deduplicated `_vapor_outbox`, `HlcClock`, `scrub_secrets`, field-level HLC LWW + `max(fence)`,
//! - Stepped `20ms` watermark garbage collection,
//! - Content-addressed `_vapor_blobs`,
//! - Local search documents in `_vapor_vec_index`, logged for the derived `search.db` that `vapor-search` builds,
//! - First-party `@vapor/forum` (`plugin_forum__*`) engine & `prime(project, max_tokens)`,
//! - `_vapor_plugins` registry with Ed25519 verification & permission-diff gating.

pub mod connections;
pub mod definitions;
pub mod events;
pub mod facets;
pub mod field_memory;
pub mod forum_answers;
mod forum_claims;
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
mod forum_clocks;
pub mod forum_events;
mod forum_merge;
mod forum_prime;
mod forum_publication;
pub mod forum_quotes;
pub mod harness_health;
pub mod harness_quota_history;
pub mod hlc;
pub mod landings;
pub mod local_apps;
pub mod local_health;
pub mod meeting_notes;
pub mod mission_effects;
pub mod mission_shadow;
pub mod missions;
pub mod notifications;
mod offers;
pub mod portable_app;
pub mod reading;
mod registry_store;
pub mod replication;
#[cfg(feature = "sealed-sync")]
pub mod sealed;
pub mod shepherd;
#[cfg(target_env = "musl")]
pub mod sqlite_alloc;
pub use events::{Deadline, EventFilter, SystemClock, WaitClock};
pub use forum_publication::confirmed_forum_post;
pub use offers::{MAX_PACKAGE_BYTES, SignedPackage, SignedPluginOffer, verify_package_publisher};
pub use plugins::{FIRST_PARTY_PUBLISHER, RegistryPreview};
pub mod fuel_field;
pub mod fuel_views;
pub mod panel;
pub mod plugins;
mod schema;
pub mod scrub;
mod search_source;
pub mod selection_effects;
pub mod session_approval;
pub mod session_input;
pub mod session_views;
pub use search_source::{
    SEARCH_LOG_CAP, SearchLogBounds, SearchSource, SearchSourceChange, SearchSourceChanges,
    StoreSearchDoc,
};
pub mod sqlite_ffi;
pub mod sync_blobs;
pub mod sync_clock;
pub mod sync_merge;
pub mod triggers;
pub mod vectors;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_proto::{
    ForumDecision, ForumDecisionStatus, ForumPost, ForumPrimeContext, ForumQuestion,
    ForumQuestionAudience, ForumSnapshot, ForumTask, ForumThread, HlcStamp, PluginPermissions,
    SyncChange, SyncOp, TaskRecord,
};

mod chapter_segments;
mod history;
pub use history::ChapterBinding;
pub use history::{HistoryCursor, HistoryPage};

pub use hlc::{HlcClock, normalize_device_hex16};
pub use plugins::{
    PermissionDiff, RegisteredPluginRecord, diff_plugin_permissions, generate_ed25519_keypair,
    hex_decode, hex_encode, personal_lens_parent, publisher_from_key, sign_plugin_bundle,
    verify_plugin_bundle_ed25519,
};
pub use scrub::{
    blank_sent_envelope, blank_session_facet, blank_session_facets, blank_task_envelope,
    scrub_secrets, scrub_text_secrets,
};
use sqlite_ffi::{SqlVal, SqliteConn};
pub use vectors::embed_text_256d;

pub use vapor_os::paths::default_vapor_db_path;

/// Content-addressed binary blob loaded from `_vapor_blobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    pub ref_count: i64,
    pub sha256: String,
    pub data: Vec<u8>,
    pub mime: String,
    pub bytes: usize,
    pub created_at_secs: u64,
}

/// Summary of applying remote D1 `SyncChange` records.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ApplySyncReport {
    pub applied_rows: usize,
    pub skipped_stale_fields: usize,
    pub head_watermark_seq: i64,
    /// This host's session records whose facet bag was rebuilt from arriving rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rebuilt: Vec<String>,
    /// This host's session records whose bag rebuild failed; they stay queued and are
    /// tried again after the next applied page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rebuild_failed: Vec<String>,
}

/// Summary of a stepped `20ms` watermark garbage-collection pass.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GcStepReport {
    pub pruned_outbox: usize,
    pub pruned_tombstones: usize,
    pub pruned_blobs: usize,
    pub completed: bool,
}

/// Claim outcome returned by `forum_claim_task`, including any advisory path overlap notices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumClaimOutcome {
    pub task: ForumTask,
    pub overlapping_tasks: Vec<String>,
}

struct StoreInner {
    conn: SqliteConn,
    clock: HlcClock,
    fts5_enabled: bool,
    /// The host a Forum question's `forum.post.changed` event names, when this store
    /// records them (the daemon's, with `forum.wake_by_event` on); `None` records none.
    forum_events: Option<String>,
    mission_shadow_host: Option<String>,
    mission_effects_enabled: bool,
    mission_limit_edits_enabled: bool,
    fuel_previews: fuel_field::Previews,
    landing_lookups: Vec<std::sync::Weak<landings::LandingRecipient>>,
}

/// The refusal for a store pinned to another relay or account. A caller can
/// tell it from a storage failure, which says nothing about the account.
pub const OTHER_SYNC_ACCOUNT: &str = "this database belongs to a different sync account or relay";

// Replace the trigger atomically. Keep the v2 marker so an older installation
// reuses these triggers without installing a second, conflicting one.
fn migrate_forum_clocks(conn: &SqliteConn) -> Result<(), String> {
    let [_, clocks, ..] = schema::scripts()?;
    if conn
        .query(
            "SELECT 1 FROM _vapor_meta WHERE key='forum_clock_append_v3'",
            &[],
        )?
        .is_empty()
    {
        conn.exec_batch(
            "DROP TRIGGER IF EXISTS trg_forum_change_clocks;
             DROP TRIGGER IF EXISTS trg_forum_append_clocks;",
        )?;
        conn.exec_batch(clocks)?;
        conn.execute(
            "INSERT OR IGNORE INTO _vapor_meta(key,value)
             VALUES('forum_clock_json_v2','1'),('forum_clock_append_v3','1')",
            &[],
        )?;
        return Ok(());
    }
    conn.exec_batch(clocks)
}

// Commit the tables, indexes and replacement triggers together. On a fresh
// host this pays for one durable flush instead of one per schema statement.
fn migrate_schema(conn: &SqliteConn) -> Result<(), String> {
    let [
        initial,
        _,
        quotes,
        queue,
        answers,
        before_price_basis,
        before_landings,
        after_triggers,
        _,
    ] = schema::scripts()?;
    let fresh = conn
        .query("SELECT 1 FROM sqlite_schema WHERE name='_vapor_meta'", &[])?
        .is_empty();
    conn.exec_batch(initial)?;
    migrate_forum_clocks(conn)?;
    for stage in [quotes, queue, answers, before_price_basis] {
        for sql in stage.split('\0') {
            conn.exec_batch(sql)?;
        }
    }
    replication::uploads::migrate(conn, fresh)?;
    missions::migrate_price_basis(conn)?;
    replication::prepare_icon_recovery(conn)?;
    for sql in before_landings.split('\0') {
        conn.exec_batch(sql)?;
    }
    landings::migrate(conn)?;
    selection_effects::migrate(conn)?;
    session_input::migrate(conn)?;
    triggers::migrate(conn)?;
    for sql in after_triggers.split('\0') {
        conn.exec_batch(sql)?;
    }
    Ok(())
}

/// Names the crate sources this build was made from (see `build.rs`).
const SCHEMA_BUILD: &str = include_str!(concat!(env!("OUT_DIR"), "/schema.build"));

/// The `_vapor_meta` value an open records once it has migrated a store: this build's
/// sources and SQLite's schema cookie, which every schema change advances. A later
/// open that reads the same value knows the schema scripts would change nothing.
fn schema_mark(conn: &SqliteConn) -> Result<String, String> {
    let rows = conn.query("PRAGMA main.schema_version", &[])?;
    let cookie = rows.first().ok_or("SQLite reported no schema version")?;
    Ok(format!("{SCHEMA_BUILD}:{}", cookie.get_i64(0)))
}

/// Whether this build migrated the store and nothing has changed its schema since:
/// not an older or newer build, a restored file, or a person's own SQL.
fn schema_is_current(conn: &SqliteConn) -> bool {
    // A new database has no `_vapor_meta` yet, so the read fails and it is migrated.
    let Ok(rows) = conn.query(
        "SELECT value FROM _vapor_meta WHERE key='schema_build'",
        &[],
    ) else {
        return false;
    };
    rows.first()
        .is_some_and(|row| schema_mark(conn).is_ok_and(|mark| row.get_string(0) == mark))
}

/// Records, inside the migration's own transaction, that this build's scripts made this
/// schema. Recorded any later, it could name another build's change as this one's.
fn record_schema_mark(conn: &SqliteConn) -> Result<(), String> {
    // The cookie read inside the write transaction counts its own uncommitted DDL.
    let mark = schema_mark(conn)?;
    conn.execute(
        "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('schema_build',?1)",
        &[mark.into()],
    )
    .map(drop)
}

#[cfg(test)]
thread_local! {
    /// How many times this thread ran the schema scripts, for the tests that skip them.
    static SCHEMA_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// SQL another build runs on the same file right after this thread's migration commits.
    static AFTER_MIGRATION: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Runs every migration, for the test template and tests that migrate a bare connection.
#[cfg(any(test, feature = "test-template"))]
fn migrate(conn: &SqliteConn) -> Result<bool, String> {
    migrate_unless_current(conn, false)
}

/// Brings a database to the current schema, skipping the schema scripts when `current`
/// says this build already ran them on this schema, and reports whether FTS5 search is
/// available. The steps after the scripts run on every open.
fn migrate_unless_current(conn: &SqliteConn, current: bool) -> Result<bool, String> {
    if current {
        // A journal an older build filled after this one migrated needs its guards. Take
        // the write lock only when there is a selection to guard.
        if selection_effects::journal_has_rows(conn)? {
            conn.with_tx(selection_effects::guard_filled_journal)?;
        }
    } else {
        #[cfg(test)]
        SCHEMA_RUNS.with(|runs| runs.set(runs.get() + 1));
        conn.with_tx(|tx| {
            migrate_schema(tx)?;
            record_schema_mark(tx)
        })?;
        #[cfg(test)]
        if let Some(sql) = AFTER_MIGRATION.with(std::cell::Cell::take) {
            conn.exec_batch(sql)?;
        }
    }
    shepherd::migrate(conn)?;
    facets::restore_older_client_records(conn)?;
    forum_answers::replay_parked(conn)?;
    rewrite_queued_sent_forms(conn)?;
    let fts5_enabled = conn.exec_batch(FTS5_SQL).is_ok();
    search_source::repair(conn);
    Ok(fts5_enabled)
}

/// Test builds migrate one empty database per process and copy it into every new store,
/// instead of running every migration for every test. The copy is the migrations' own
/// result, and a database that already exists is still migrated in place.
#[cfg(any(test, feature = "test-template"))]
mod template {
    use super::{SqliteConn, VaporStore, migrate};
    use std::sync::{Mutex, OnceLock};

    struct SeededFiles {
        main: Vec<u8>,
        witness: Vec<u8>,
        fts5_enabled: bool,
    }

    static TEMPLATE: OnceLock<Result<Mutex<(SqliteConn, bool)>, String>> = OnceLock::new();
    static DAEMON_TEMPLATE: OnceLock<Result<Mutex<(SqliteConn, bool)>, String>> = OnceLock::new();
    static FILE_TEMPLATE: OnceLock<Result<SeededFiles, String>> = OnceLock::new();
    static DAEMON_FILE_TEMPLATE: OnceLock<Result<SeededFiles, String>> = OnceLock::new();

    pub(super) fn fill(
        conn: SqliteConn,
        device_id: &str,
        path: Option<&std::path::Path>,
        with_search_log: bool,
    ) -> Result<VaporStore, String> {
        if let Some(path) = path {
            return fill_file(path, device_id, with_search_log);
        }
        let slot = if with_search_log {
            &DAEMON_TEMPLATE
        } else {
            &TEMPLATE
        };
        let template = slot
            .get_or_init(|| {
                let empty = SqliteConn::open_in_memory()?;
                let fts5_enabled = migrate(&empty)?;
                // Paired-view tables live in the primary database. Each restored copy
                // still opens its own witness and initializes a distinct authority.
                empty.exec_batch(&crate::schema::shared()?.views)?;
                empty.exec_batch(&crate::schema::shared()?.notifications)?;
                if with_search_log {
                    let seeded =
                        VaporStore::with_attached_conn(empty, "0000000000000000", fts5_enabled);
                    seeded.enable_search_log()?;
                    let guard = seeded.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let cloned = SqliteConn::open_in_memory()?.copy_from(&guard.conn)?;
                    return Ok(Mutex::new((cloned, fts5_enabled)));
                }
                Ok(Mutex::new((empty, fts5_enabled)))
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let template = template
            .lock()
            .map_err(|_| "store template lock poisoned")?;
        let conn = conn.copy_from(&template.0)?;
        let fts5_enabled = template.1;
        drop(template);
        finish_memory(conn, device_id, fts5_enabled, with_search_log)
    }

    pub(super) fn finish_memory(
        conn: SqliteConn,
        device_id: &str,
        fts5_enabled: bool,
        with_search_log: bool,
    ) -> Result<VaporStore, String> {
        // Each new database gets its own event identity. The copied store already
        // contains the tables and indexes created by the production migration.
        let updated = conn.execute(
            "UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='events_log_id'",
            &[],
        )?;
        if updated != 1 {
            return Err("New store template is missing its event log identity".into());
        }
        if with_search_log {
            conn.execute(
                "UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='search_log_token'",
                &[],
            )?;
        }
        super::session_views::fresh_template_witness(&conn)?;
        Ok(VaporStore::with_attached_conn(
            conn,
            device_id,
            fts5_enabled,
        ))
    }

    pub(super) fn fill_file(
        path: &std::path::Path,
        device_id: &str,
        with_search_log: bool,
    ) -> Result<VaporStore, String> {
        if path.to_str().is_none() {
            return VaporStore::from_conn(SqliteConn::open_durable(path)?, device_id);
        }
        let slot = if with_search_log {
            &DAEMON_FILE_TEMPLATE
        } else {
            &FILE_TEMPLATE
        };
        let seeded = slot
            .get_or_init(|| {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let dir = std::env::temp_dir().join(format!(
                    "vapor-store-seed-{}-{nanos}-{seq}",
                    std::process::id()
                ));
                let db_path = dir.join("vapor.db");
                let witness_path =
                    std::path::PathBuf::from(format!("{}.session-views", db_path.display()));
                let result = (|| {
                    let conn = SqliteConn::open_file(&db_path)?;
                    conn.exec_batch("PRAGMA synchronous=OFF;")?;
                    let store = VaporStore::from_conn(conn, "0000000000000000")?;
                    if with_search_log {
                        store.enable_search_log()?;
                    }
                    store.record_template_schema()?;
                    let fts5_enabled = {
                        let guard = store.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .conn
                            .exec_batch("PRAGMA main.wal_checkpoint(TRUNCATE);")?;
                        guard.fts5_enabled
                    };
                    drop(store);
                    let main = std::fs::read(&db_path).map_err(|e| e.to_string())?;
                    let witness = std::fs::read(&witness_path).map_err(|e| e.to_string())?;
                    Ok(SeededFiles {
                        main,
                        witness,
                        fts5_enabled,
                    })
                })();
                let _ = std::fs::remove_dir_all(&dir);
                result
            })
            .as_ref()
            .map_err(Clone::clone)?;
        // A competing opener may have committed data while we prepared the template.
        // Migrate the winner in place when hard-linking loses the race.
        if !SqliteConn::seed_bytes_to_file(path, &seeded.main)? {
            return VaporStore::from_conn(SqliteConn::open_durable(path)?, device_id);
        }
        let conn = SqliteConn::open_existing_unsynced(path)?;
        let database = conn
            .query("PRAGMA database_list", &[])?
            .into_iter()
            .find(|r| r.get_string(1) == "main")
            .ok_or_else(|| String::from("main database missing"))?
            .get_string(2);
        let witness_target = format!("{database}.session-views");
        let witness_path = std::path::Path::new(&witness_target);
        if std::fs::symlink_metadata(witness_path).is_ok()
            || !SqliteConn::seed_bytes_to_file(witness_path, &seeded.witness)?
        {
            let updated = conn.execute(
                "UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='events_log_id'",
                &[],
            )?;
            if updated != 1 {
                return Err("New store template is missing its event log identity".into());
            }
            if with_search_log {
                conn.execute(
                    "UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='search_log_token'",
                    &[],
                )?;
            }
            let store = VaporStore::with_conn(conn, device_id, seeded.fts5_enabled);
            let guard = store.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.conn.exec_batch("PRAGMA main.synchronous=FULL;")?;
            let _ = guard
                .conn
                .exec_batch("PRAGMA view_witness.synchronous=FULL;");
            drop(guard);
            return Ok(store);
        }
        conn.execute(
            "ATTACH DATABASE ?1 AS view_witness",
            &[witness_target.into()],
        )?;
        conn.exec_batch(if with_search_log {
            "PRAGMA view_witness.synchronous=OFF;
             BEGIN IMMEDIATE;
             UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='events_log_id';
             UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='search_log_token';
             INSERT OR REPLACE INTO _vapor_view_epoch VALUES(1,lower(hex(randomblob(16))));
             INSERT OR REPLACE INTO view_witness.session_view_witness_v1 SELECT * FROM _vapor_view_epoch;
             COMMIT;
             CREATE TEMP TRIGGER vapor_session_view_witness AFTER UPDATE OF stamp ON main._vapor_view_epoch BEGIN
             UPDATE session_view_witness_v1 SET stamp=NEW.stamp WHERE slot=1 AND stamp=OLD.stamp;
          END;
             PRAGMA main.synchronous=FULL;
             PRAGMA view_witness.synchronous=FULL;"
        } else {
            "PRAGMA view_witness.synchronous=OFF;
             BEGIN IMMEDIATE;
             UPDATE _vapor_meta SET value=lower(hex(randomblob(16))) WHERE key='events_log_id';
             INSERT OR REPLACE INTO _vapor_view_epoch VALUES(1,lower(hex(randomblob(16))));
             INSERT OR REPLACE INTO view_witness.session_view_witness_v1 SELECT * FROM _vapor_view_epoch;
             COMMIT;
             CREATE TEMP TRIGGER vapor_session_view_witness AFTER UPDATE OF stamp ON main._vapor_view_epoch BEGIN
             UPDATE session_view_witness_v1 SET stamp=NEW.stamp WHERE slot=1 AND stamp=OLD.stamp;
          END;
             PRAGMA main.synchronous=FULL;
             PRAGMA view_witness.synchronous=FULL;"
        })?;
        Ok(VaporStore::with_attached_conn(
            conn,
            device_id,
            seeded.fts5_enabled,
        ))
    }

    #[test]
    fn opening_a_fresh_witness_needs_no_primary_schema_writes() {
        drop(VaporStore::open_in_memory("seed").unwrap());
        let template = TEMPLATE.get().unwrap().as_ref().unwrap().lock().unwrap();
        let copy = SqliteConn::open_in_memory()
            .unwrap()
            .copy_from(&template.0)
            .unwrap();
        drop(template);
        let version = || copy.query("PRAGMA main.schema_version", &[]).unwrap()[0].get_i64(0);
        let before = version();
        super::session_views::open_authority(&copy).unwrap();
        assert_eq!(version(), before);
    }

    #[test]
    fn a_delayed_template_fill_preserves_the_first_openers_data_and_identity() {
        // Both callers observed a missing path. Let the first commit before the second copies.
        let dir = std::env::temp_dir().join(format!("vapor-template-race-{}", std::process::id()));
        let path = dir.join("winner.db");
        let first = VaporStore::open(&path, "host").unwrap();
        let id = first.event_log_id().unwrap();
        first
            .inner
            .lock()
            .unwrap()
            .conn
            .exec_batch("CREATE TABLE winner(value INTEGER); INSERT INTO winner VALUES (42);")
            .unwrap();
        drop(first);

        let second = fill(
            SqliteConn::open_in_memory().unwrap(),
            "host",
            Some(&path),
            false,
        )
        .unwrap();
        assert_eq!(second.event_log_id().unwrap(), id);
        {
            let db = second.inner.lock().unwrap();
            assert_eq!(
                db.conn.query("SELECT value FROM winner", &[]).unwrap()[0].get_i64(0),
                42
            );
            assert_eq!(
                db.conn.query("PRAGMA main.synchronous", &[]).unwrap()[0].get_i64(0),
                2
            );
        }
        drop(second);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Migrates an empty database without the template, for the test that compares them.
    #[cfg(test)]
    pub(super) fn from_empty(device_id: &str) -> Result<VaporStore, String> {
        VaporStore::from_conn(SqliteConn::open_in_memory()?, device_id)
    }
}

fn reserve_stamp(conn: &SqliteConn, device: &str, floor: u64) -> Result<HlcStamp, String> {
    // SQLite arbitrates between simultaneous writers and survives process restarts and wall-clock rollback.
    let rows = conn.query(
        "INSERT INTO _vapor_meta(key,value) VALUES('clock',?1)
        ON CONFLICT(key) DO UPDATE SET value=MAX(CAST(_vapor_meta.value AS INTEGER)+1,?1)
        RETURNING CAST(value AS INTEGER)",
        &[SqlVal::from(floor)],
    )?;
    let packed = rows.first().ok_or("clock allocation failed")?.get_u64(0);
    if packed >= 100_000_000_000_000_000 {
        return Err("HLC overflow".into());
    }
    Ok(HlcStamp::format(
        packed / 10_000,
        (packed % 10_000) as u16,
        device,
    ))
}
impl StoreInner {
    fn stamp(&self, ms: u64) -> Result<HlcStamp, String> {
        reserve_stamp(
            &self.conn,
            self.clock.device_hex16(),
            ms.min(9_999_999_999_999) * 10_000,
        )
    }
}

/// Roll back a multi-table Forum mutation if any projection, index or outbox write fails.
struct ForumMutation<'a> {
    inner: &'a mut StoreInner,
    committed: bool,
}

impl Drop for ForumMutation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.inner.conn.exec_batch("ROLLBACK");
        }
    }
}

fn forum_mutation<T>(
    inner: &mut StoreInner,
    write: impl FnOnce(&mut StoreInner) -> Result<T, String>,
) -> Result<T, String> {
    inner.conn.exec_batch("BEGIN IMMEDIATE")?;
    let mut transaction = ForumMutation {
        inner,
        committed: false,
    };
    let result = write(transaction.inner)?;
    transaction.inner.conn.exec_batch("COMMIT")?;
    transaction.committed = true;
    Ok(result)
}

/// Thread-safe handle to `~/.local/share/vapor/vapor.db` (or an `:memory:` instance).
#[derive(Clone)]
pub struct VaporStore {
    inner: Arc<Mutex<StoreInner>>,
}

impl std::fmt::Debug for VaporStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaporStore").finish_non_exhaustive()
    }
}

#[cfg(test)]
const SCHEMA_SQL: &str = include_str!("schema.sql");

const FTS5_SQL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS _vapor_search_fts USING fts5(
    doc_id UNINDEXED,
    kind UNINDEXED,
    project,
    title,
    body
);
"#;

fn now_ms_system() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn forum_thread_from_row(r: sqlite_ffi::SqlRow) -> ForumThread {
    ForumThread {
        id: r.get_string(0),
        project: r.get_string(1),
        title: r.get_string(2),
        status: r.get_string(3),
        created_by: r.get_string(4),
        created_at_secs: r.get_u64(5),
        updated_at_secs: r.get_u64(6),
    }
}

fn forum_post_from_row(r: sqlite_ffi::SqlRow) -> ForumPost {
    ForumPost {
        facets: Default::default(),
        id: r.get_string(0),
        thread_id: r.get_string(1),
        project: r.get_string(2),
        author: r.get_string(3),
        body: r.get_string(4),
        created_at_secs: r.get_u64(5),
    }
}

fn forum_question_from_row(r: sqlite_ffi::SqlRow) -> ForumQuestion {
    ForumQuestion {
        id: r.get_string(0),
        project: r.get_string(1),
        audience: if r.get_string(2) == "owner" {
            ForumQuestionAudience::Owner
        } else {
            ForumQuestionAudience::Agent
        },
        author: r.get_string(3),
        question: r.get_string(4),
        answer: r.get_opt_string(5),
        answered_by: r.get_opt_string(6),
        promoted_decision_id: r.get_opt_string(7),
        created_at_secs: r.get_u64(8),
        updated_at_secs: r.get_u64(9),
    }
}

impl VaporStore {
    /// Opens an in-memory WAL-compatible SQLite store (`:memory:`).
    pub fn open_in_memory(device_id: &str) -> Result<Self, String> {
        let conn = SqliteConn::open_in_memory()?;
        #[cfg(any(test, feature = "test-template"))]
        return template::fill(conn, device_id, None, false);
        #[allow(unreachable_code)]
        Self::from_conn(conn, device_id)
    }

    #[doc(hidden)]
    pub fn open_in_memory_with_search_log(device_id: &str) -> Result<Self, String> {
        #[cfg(any(test, feature = "test-template"))]
        return template::fill(SqliteConn::open_in_memory()?, device_id, None, true);
        #[allow(unreachable_code)]
        Self::open_in_memory(device_id)
    }

    /// Opens `~/.local/share/vapor/vapor.db` (or a custom path) and runs schema + FTS5 migrations.
    pub fn open(path: &Path, device_id: &str) -> Result<Self, String> {
        #[cfg(any(test, feature = "test-template"))]
        if std::fs::symlink_metadata(path).is_err() {
            return template::fill_file(path, device_id, false);
        }
        let conn = SqliteConn::open_durable(path)?;
        Self::from_conn(conn, device_id)
    }

    #[doc(hidden)]
    pub fn open_with_search_log(path: &Path, device_id: &str) -> Result<Self, String> {
        #[cfg(any(test, feature = "test-template"))]
        if std::fs::symlink_metadata(path).is_err() {
            return template::fill_file(path, device_id, true);
        }
        Self::open(path, device_id)
    }

    /// Opens `<home>/.local/share/vapor/vapor.db` and seamlessly imports legacy
    /// `<home>/.config/vapor/tasks.json` on first open if present.
    pub fn open_for_home(home_dir: &Path, device_id: &str) -> Result<Self, String> {
        let db_path = default_vapor_db_path(home_dir);
        let store = Self::open(&db_path, device_id)?;
        let legacy_tasks = home_dir.join(".config").join("vapor").join("tasks.json");
        let _ = store.import_legacy_tasks_json_once(&legacy_tasks)?;
        Ok(store)
    }

    fn from_conn(conn: SqliteConn, device_id: &str) -> Result<Self, String> {
        let current = schema_is_current(&conn);
        let fts5_enabled = migrate_unless_current(&conn, current)?;
        Ok(Self::with_conn(conn, device_id, fts5_enabled))
    }

    /// Records the schema mark again after the test template's own schema changes, so
    /// stores copied from it skip the scripts on their first reopen. No other process
    /// can open the template while it is made.
    #[cfg(any(test, feature = "test-template"))]
    fn record_template_schema(&self) -> Result<(), String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        record_schema_mark(&db.conn)
    }

    fn with_conn(conn: SqliteConn, device_id: &str, fts5_enabled: bool) -> Self {
        // A missing/unusable view witness cannot grant access. The primary store still
        // serves unrelated features if this optional local authority cannot open.
        if session_views::open_authority(&conn).is_err() {
            let _ = conn.exec_batch("DETACH DATABASE view_witness");
        }
        Self::with_attached_conn(conn, device_id, fts5_enabled)
    }

    fn with_attached_conn(conn: SqliteConn, device_id: &str, fts5_enabled: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StoreInner {
                conn,
                clock: HlcClock::new(device_id),
                fts5_enabled,
                forum_events: None,
                mission_shadow_host: None,
                mission_effects_enabled: false,
                mission_limit_edits_enabled: false,
                fuel_previews: Default::default(),
                landing_lookups: Vec::new(),
            })),
        }
    }

    /// Returns the normalized 16-hex device ID used by this store's [`HlcClock`].
    pub fn device_id(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clock
            .device_hex16()
            .to_string()
    }

    /// Generates a new monotonic [`HlcStamp`] at `now_ms`.
    pub fn next_hlc(&self, now_ms: u64) -> Result<HlcStamp, String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stamp(now_ms)
    }

    /// Imports legacy `tasks.json` once (idempotent via `_vapor_meta['legacy_tasks_imported']`).
    /// Preserves every task without any 100-task eviction cap.
    pub fn import_legacy_tasks_json_once(&self, tasks_json_path: &Path) -> Result<usize, String> {
        let raw = match std::fs::read(tasks_json_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.to_string()),
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let StoreInner {
            conn,
            clock,
            fts5_enabled,
            mission_shadow_host,
            ..
        } = &mut *guard;
        conn.with_tx(|conn| {
            if !conn
                .query(
                    "SELECT 1 FROM _vapor_meta WHERE key = 'legacy_tasks_imported'",
                    &[],
                )?
                .is_empty()
            {
                return Ok(0);
            }
            let records: Vec<TaskRecord> = if raw.trim_ascii().is_empty() {
                Vec::new()
            } else {
                serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid legacy tasks.json: {e}"))?
            };
            let mut count = 0;
            let now = now_ms_system();
            for record in records {
                // Preserve pre-existing rows, including tombstones from a more recent device.
                if conn
                    .query(
                        "SELECT 1 FROM core_tasks WHERE id=?1",
                        &[SqlVal::from(record.id.as_str())],
                    )?
                    .is_empty()
                {
                    write_task(
                        conn,
                        *fts5_enabled,
                        reserve_stamp(
                            conn,
                            clock.device_hex16(),
                            now.min(9_999_999_999_999) * 10_000,
                        )?,
                        &record,
                        0,
                        mission_shadow_host.as_deref(),
                    )?;
                    count += 1;
                }
            }
            conn.execute(
                "INSERT INTO _vapor_meta (key,value) VALUES ('legacy_tasks_imported','1')",
                &[],
            )?;
            Ok(count)
        })
    }

    // -------------------------------------------------------------------------
    // Core Tasks (Unlimited Retention + Facets + Trigger-Deduplicated Outbox)
    // -------------------------------------------------------------------------

    /// Inserts or updates a [`TaskRecord`] in `core_tasks` (retaining unlimited task history).
    pub fn upsert_task(&self, task: &TaskRecord) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        upsert_task_locked(&mut guard, task, 0, now_ms_system())
    }

    /// Inserts or updates a [`TaskRecord`] with an explicit fencing token and wall-clock `now_ms`.
    pub fn upsert_task_fenced(
        &self,
        task: &TaskRecord,
        fence: i64,
        now_ms: u64,
    ) -> Result<HlcStamp, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        upsert_task_locked(&mut guard, task, fence, now_ms)?;
        let rows = guard.conn.query(
            "SELECT hlc FROM core_tasks WHERE id = ?1",
            &[SqlVal::from(task.id.as_str())],
        )?;
        Ok(HlcStamp(
            rows.first().map(|r| r.get_string(0)).unwrap_or_default(),
        ))
    }

    /// Merges plugin-generated facets into an existing task's `facets` bag.
    pub fn merge_task_facets(
        &self,
        task_id: &str,
        facets: &BTreeMap<String, Value>,
        now_secs: u64,
    ) -> Result<Option<TaskRecord>, String> {
        if facets.is_empty() {
            return self.get_task(task_id);
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut current) = get_task_locked(&guard.conn, task_id)? else {
            return Ok(None);
        };
        for (ns, val) in facets {
            current.facets.insert(ns.clone(), val.clone());
        }
        current.updated_at_secs = current.updated_at_secs.max(now_secs);
        upsert_task_locked(&mut guard, &current, 0, now_ms_system())?;
        Ok(Some(current))
    }

    /// Looks up an active (non-deleted) [`TaskRecord`] by ID.
    pub fn get_task(&self, id: &str) -> Result<Option<TaskRecord>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        get_task_locked(&guard.conn, id)
    }

    /// Fingerprint the precise stored inputs used for this task, including
    /// independent facet updates that need not change the task timestamp.
    pub fn get_task_with_revision(
        &self,
        id: &str,
    ) -> Result<Option<(TaskRecord, [u8; 32])>, String> {
        let row = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            task_row(&guard.conn, id)?
        };
        let Some(row) = row else { return Ok(None) };
        let record = decode_task(&row)?;
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        for field in [id, row.text(0), row.text(1)] {
            hash.update(&field.len().to_le_bytes());
            hash.update(field.as_bytes());
        }
        let mut digest = [0; 32];
        digest.copy_from_slice(hash.finish().as_ref());
        Ok(Some((record, digest)))
    }

    /// The facet `namespace` of session record `id`, removed or not: a removed
    /// record keeps its facets for as long as its row exists.
    pub fn task_facet_any(&self, id: &str, namespace: &str) -> Result<Option<Value>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT facets_json FROM core_tasks WHERE id = ?1",
            &[SqlVal::from(id)],
        )?;
        Ok(rows
            .first()
            .and_then(|row| row.json::<BTreeMap<String, Value>>(0).ok())
            .and_then(|mut facets| facets.remove(namespace)))
    }

    /// The facet `namespace` of the trigger-started session record, removed or not,
    /// that wrapper session `session` attached to. One lookup on
    /// `idx_core_tasks_started_session`.
    pub fn started_facet_by_session(
        &self,
        session: &str,
        namespace: &str,
    ) -> Result<Option<Value>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT facets_json FROM core_tasks INDEXED BY idx_core_tasks_started_session \
             WHERE substr(id,1,8)='trigger-' AND json_extract(record_json,'$.session_id') = ?1 \
             LIMIT 1",
            &[SqlVal::from(session)],
        )?;
        Ok(rows
            .first()
            .and_then(|row| row.json::<BTreeMap<String, Value>>(0).ok())
            .and_then(|mut facets| facets.remove(namespace)))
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

    /// Lists all non-deleted [`TaskRecord`]s ordered by `updated_at_secs DESC` (no 100-task cap!).
    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT record_json, facets_json FROM core_tasks WHERE deleted = 0 ORDER BY updated_at_secs DESC, id ASC",
            &[],
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(mut rec) = row.json::<TaskRecord>(0) {
                if let Ok(facets) = row.json::<BTreeMap<String, Value>>(1)
                    && !facets.is_empty()
                {
                    rec.facets = facets;
                }
                out.push(rec);
            }
        }
        out.sort_by(|a, b| {
            b.updated_at_secs
                .cmp(&a.updated_at_secs)
                .then_with(|| b.created_at_secs.cmp(&a.created_at_secs))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    /// Marks a task deleted (tombstoned for D1 sync and removed from `list_tasks`).
    pub fn remove_task(&self, id: &str, now_secs: u64) -> Result<bool, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        forum_mutation(&mut guard, |guard| {
            let existing = guard.conn.query(
                "SELECT deleted, fence FROM core_tasks WHERE id = ?1",
                &[SqlVal::from(id)],
            )?;
            let Some(row) = existing.first() else {
                return Ok(false);
            };
            if row.get_i64(0) == 1 {
                return Ok(false);
            }
            let fence = row.get_i64(1);
            let hlc = guard.stamp(now_ms_system())?;
            guard.conn.execute(
                "UPDATE core_tasks
             SET deleted = 1, hlc = ?2, fence = ?3, changed_cols_json = '[\"deleted\"]',
                 envelope_json = '{}', updated_at_secs = ?4
             WHERE id = ?1",
                &[
                    SqlVal::from(id),
                    SqlVal::from(hlc.as_str()),
                    SqlVal::from(fence),
                    SqlVal::from(now_secs),
                ],
            )?;
            if guard.mission_shadow_host.is_some() {
                mission_shadow::remove_record(&guard.conn, id)?;
            }
            remove_doc_index_locked(&guard.conn, guard.fts5_enabled, &format!("task:{id}"))?;
            Ok(true)
        })
    }

    // -------------------------------------------------------------------------
    // Outbox, Field-Level HLC LWW + max(fence) Sync, and Stepped 20ms GC
    // -------------------------------------------------------------------------

    /// Reads up to `limit` pending deduplicated [`SyncOp`]s from `_vapor_outbox` ordered by `local_seq ASC`.
    pub fn pending_outbox_ops(&self, limit: usize) -> Result<Vec<SyncOp>, String> {
        self.pending_ops(limit, false)
    }

    fn pending_ops(&self, limit: usize, approved_only: bool) -> Result<Vec<SyncOp>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let query = if approved_only {
            "SELECT q.local_seq, q.namespace, q.table_name, q.pk, q.op, q.hlc, q.fence,
                    q.changed_cols_json, q.envelope_json
             FROM _vapor_upload_dispatch r CROSS JOIN _vapor_outbox q ON r.local_seq=q.local_seq
             WHERE r.local_seq>?2 ORDER BY r.local_seq LIMIT ?1"
        } else {
            "SELECT local_seq, namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json
             FROM _vapor_outbox WHERE local_seq > ?2 AND local_seq NOT IN (SELECT local_seq FROM _vapor_sync_deferred)
             ORDER BY local_seq LIMIT ?1"
        };
        let mut ops = Vec::new();
        let mut after = 0_i64;
        while ops.len() < limit {
            let remaining = i64::try_from(limit - ops.len()).unwrap_or(i64::MAX);
            let rows = guard
                .conn
                .query_cached(query, &[remaining.into(), after.into()])?;
            let Some(last) = rows.last() else { break };
            after = last.get_i64(0);
            let mut deferred = false;
            for row in rows {
                let op = match replication::queued_op(&row) {
                    Ok(op) => op,
                    Err(reason) => {
                        guard.conn.execute("INSERT OR IGNORE INTO _vapor_sync_deferred SELECT local_seq,?2 FROM _vapor_outbox WHERE local_seq=?1",
                            &[row.get_i64(0).into(), reason.into()])?;
                        deferred = true;
                        continue;
                    }
                };
                ops.push(op);
            }
            if !deferred {
                break;
            }
        }
        Ok(ops)
    }

    /// Preserve a mutation that exceeds the upstream wire limits. Editing the row
    /// replaces its sequence and makes it eligible to sync again.
    pub fn defer_oversize_op(&self, seq: i64) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.execute("INSERT OR IGNORE INTO _vapor_sync_deferred SELECT local_seq,'exceeds relay limit' FROM _vapor_outbox WHERE local_seq=?1",&[SqlVal::from(seq)])?;
        Ok(())
    }

    /// Returns the total number of rows currently buffered in `_vapor_outbox`.
    pub fn outbox_len(&self) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard
            .conn
            .query("SELECT COUNT(*) FROM _vapor_outbox", &[])?;
        Ok(rows.first().map(|r| r.get_u64(0) as usize).unwrap_or(0))
    }

    /// Pins this local store to its relay origin and subscription account before sending any bytes.
    pub fn bind_sync_account(&self, origin: &str, account: &str) -> Result<(), String> {
        let key = serde_json::to_string(&(origin, account)).map_err(|e| e.to_string())?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        {
            // The usual cycle finds its own pin and takes no write lock. A pin
            // from an earlier release stays valid whatever its shape.
            let _snapshot = guard.conn.read_snapshot()?;
            let pin = guard.conn.query_cached(
                "SELECT value=?1 FROM _vapor_meta WHERE key='sync_account'",
                &[SqlVal::from(key.as_str())],
            )?;
            match pin.first().map(|r| r.get_i64(0)) {
                Some(1) => return Ok(()),
                Some(_) => return Err(OTHER_SYNC_ACCOUNT.into()),
                None => {}
            }
        }
        if !replication::uploads::account_id(account) {
            return Err("The relay returned an account ID that Vapor cannot use.".into());
        }
        guard.conn.with_tx(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO _vapor_meta(key,value) VALUES('sync_account',?1)",
                &[SqlVal::from(key.as_str())],
            )?;
            if conn
                .query(
                    "SELECT value FROM _vapor_meta WHERE key='sync_account'",
                    &[],
                )?
                .first()
                .is_none_or(|r| r.get_string(0) != key)
            {
                return Err(OTHER_SYNC_ACCOUNT.into());
            }
            Ok(())
        })
    }

    /// Returns the last pulled D1 `server_seq` watermark stored in `_vapor_meta`.
    pub fn sync_watermark_seq(&self) -> Result<i64, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT value FROM _vapor_meta WHERE key = 'sync_watermark_seq'",
            &[],
        )?;
        Ok(rows
            .first()
            .and_then(|r| r.get_string(0).parse::<i64>().ok())
            .unwrap_or(0))
    }

    /// Acknowledges pushed outbox entries up to `max_local_seq` (removing only rows that were not
    /// superseded by a newer `local_seq` mutation while the push was in flight).
    /// Reviewed stores require an exact receipt because a batch can skip rows.
    pub fn ack_pushed_ops(&self, max_local_seq: i64) -> Result<usize, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.execute(
            "DELETE FROM _vapor_outbox WHERE local_seq <= ?1 AND local_seq NOT IN (SELECT local_seq FROM _vapor_sync_deferred)
             AND NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='sync_review_required')",
            &[SqlVal::from(max_local_seq)],
        )
    }

    /// Applies remote D1 `SyncChange` records with field-level HLC LWW and `max(fence)` task claim
    /// resolution while suppressing local outbox re-emission.
    pub fn apply_remote_changes(
        &self,
        changes: &[SyncChange],
        now_ms: u64,
    ) -> Result<ApplySyncReport, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut report = ApplySyncReport::default();
        for ch in changes {
            let (ms, c, _) = ch.hlc.parse_parts().ok_or("invalid HLC")?;
            reserve_stamp(
                &guard.conn,
                guard.clock.device_hex16(),
                (ms * 10_000 + u64::from(c)).max(now_ms.min(9_999_999_999_999) * 10_000),
            )?;
        }

        let fts5_enabled = guard.fts5_enabled;
        let device = guard.clock.device_hex16();
        guard.conn.with_tx(|conn| {
            conn.execute("UPDATE _vapor_sync_suppress SET suppress = 1 WHERE id = 1", &[])?;
            report.head_watermark_seq=conn.query("SELECT value FROM _vapor_meta WHERE key='sync_watermark_seq'",&[])?.first().and_then(|r|r.get_string(0).parse().ok()).unwrap_or(0);
            let apply_res = (|| -> Result<(), String> {
                for ch in changes {
                    if ch.server_seq<=report.head_watermark_seq {continue;}
                    report.head_watermark_seq=ch.server_seq;
                    let question = match &guard.forum_events {
                        Some(host) if ch.namespace == "plugin:forum" && ch.table == "questions" => {
                            Some((host, forum_events::Before::read(conn, &ch.pk)?))
                        }
                        _ => None,
                    };
                    apply_change(conn,fts5_enabled,device,ch,&mut report)?;
                    if let Some((host, before)) = question {
                        before.record_if_answered(conn, host, &ch.pk, now_ms)?;
                    }
                }
                conn.execute(
                    "INSERT OR REPLACE INTO _vapor_meta (key, value) VALUES ('sync_watermark_seq', ?1)",
                    &[SqlVal::from(report.head_watermark_seq.to_string())],
                )?;
                Ok(())
            })();
            let _ = conn.execute("UPDATE _vapor_sync_suppress SET suppress = 0 WHERE id = 1", &[]);
            apply_res?;
            let rebuilds = facets::rebuild_queued(conn, fts5_enabled, device, now_ms)?;
            report.rebuilt = rebuilds.rebuilt;
            report.rebuild_failed = rebuilds.failed;
            Ok(())
        })?;

        Ok(report)
    }

    /// Stepped watermark garbage collection bounded by `budget` (default `20ms`) so SQLite write
    /// locks never stall UI frames or daemon dispatches.
    pub fn gc_step(
        &self,
        acked_local_seq: i64,
        tombstone_before_secs: u64,
        budget: Duration,
    ) -> Result<GcStepReport, String> {
        let start = Instant::now();
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut report = GcStepReport::default();

        // Batch 1: Acked outbox rows.
        loop {
            let n = guard.conn.execute(
                "DELETE FROM _vapor_outbox WHERE local_seq IN (
                    SELECT local_seq FROM _vapor_outbox WHERE local_seq <= ?1 AND local_seq NOT IN (SELECT local_seq FROM _vapor_sync_deferred)
                    AND NOT EXISTS (SELECT 1 FROM _vapor_meta WHERE key='sync_review_required') LIMIT 128
                 )",
                &[SqlVal::from(acked_local_seq)],
            )?;
            report.pruned_outbox += n;
            if n < 128 || start.elapsed() >= budget {
                break;
            }
        }

        if start.elapsed() >= budget {
            return Ok(report);
        }

        // Batch 2: Tombstoned core_tasks older than watermark.
        loop {
            let n = guard.conn.execute(
                "DELETE FROM core_tasks WHERE id IN (
                    SELECT id FROM core_tasks WHERE deleted = 1 AND updated_at_secs <= ?1
                      AND NOT EXISTS (SELECT 1 FROM _vapor_outbox q WHERE q.namespace='core' AND q.table_name='core_tasks' AND q.pk=core_tasks.id) LIMIT 128
                 )",
                &[SqlVal::from(tombstone_before_secs)],
            )?;
            report.pruned_tombstones += n;
            if n < 128 || start.elapsed() >= budget {
                break;
            }
        }

        if start.elapsed() >= budget {
            return Ok(report);
        }

        // Batch 3: Unreferenced blobs.
        let n = guard.conn.execute(
            "DELETE FROM _vapor_blobs WHERE sha256 IN (
                SELECT sha256 FROM _vapor_blobs WHERE ref_count <= 0 LIMIT 64
             )",
            &[],
        )?;
        report.pruned_blobs += n;
        report.completed = n < 64;
        Ok(report)
    }

    // -------------------------------------------------------------------------
    // Content-Addressed Blobs (_vapor_blobs)
    // -------------------------------------------------------------------------

    /// Stores a content-addressed blob (`sha256` hex key), deduplicating identical bytes.
    pub fn put_blob(&self, mime: &str, data: &[u8], now_secs: u64) -> Result<String, String> {
        let digest = Sha256::digest(data);
        let sha256 = hex_encode(&digest);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.execute(
            "INSERT INTO _vapor_blobs (sha256, bytes, mime, data, ref_count, created_at_secs)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(sha256) DO UPDATE SET ref_count = _vapor_blobs.ref_count + 1",
            &[
                SqlVal::from(sha256.as_str()),
                SqlVal::from(data.len() as i64),
                SqlVal::from(mime),
                SqlVal::from(data.to_vec()),
                SqlVal::from(now_secs),
            ],
        )?;
        Ok(sha256)
    }

    /// Retrieves a content-addressed blob by its 64-hex `sha256` digest.
    pub fn get_blob(&self, sha256: &str) -> Result<Option<StoredBlob>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT sha256, bytes, mime, data, ref_count, created_at_secs
             FROM _vapor_blobs WHERE sha256 = ?1",
            &[SqlVal::from(sha256)],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        Ok(Some(StoredBlob {
            sha256: row.get_string(0),
            bytes: row.get_u64(1) as usize,
            mime: row.get_string(2),
            data: row.get_blob(3),
            ref_count: row.get_i64(4),
            created_at_secs: row.get_u64(5),
        }))
    }

    /// Decrements a blob's reference count so stepped GC can reclaim unreferenced blobs.
    pub fn release_blob(&self, sha256: &str) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = guard.conn.execute(
            "UPDATE _vapor_blobs SET ref_count = MAX(0, ref_count - 1) WHERE sha256 = ?1",
            &[SqlVal::from(sha256)],
        )?;
        Ok(changed > 0)
    }

    // -------------------------------------------------------------------------
    // Search documents (`vapor-search` reads them into `search.db`)
    // -------------------------------------------------------------------------

    /// Indexes or updates a document in `_vapor_vec_index`, which logs the change for
    /// `search.db`. `_vapor_search_fts` is written for daemons older than `search.db`
    /// that open the same file; nothing in this version reads it.
    pub fn index_document(
        &self,
        doc_id: &str,
        kind: &str,
        project: &str,
        title: &str,
        body: &str,
        is_kept_decision: bool,
    ) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        index_doc_locked(
            &guard.conn,
            guard.fts5_enabled,
            doc_id,
            kind,
            project,
            title,
            body,
            is_kept_decision,
        )
    }

    /// Store a media document in the local search index, including its actual model vector, atomically.
    /// The source pixels and audio never enter SQLite or the sync outbox.
    pub fn index_local_media(
        &self,
        id: &str,
        kind: &str,
        project: &str,
        title: &str,
        vector: &[i8; 256],
        bits: &[u8; 32],
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = format!("media:{id}");
        forum_mutation(&mut guard, |inner| {
            index_doc_locked(
                &inner.conn,
                inner.fts5_enabled,
                &id,
                kind,
                project,
                title,
                "",
                false,
            )?;
            inner.conn.execute(
                "UPDATE _vapor_vec_index SET model_id = 'embeddinggemma-2', vec_int8 = ?1, vec_bits = ?2 WHERE doc_id = ?3",
                &[SqlVal::from(vector.iter().map(|&v| v as u8).collect::<Vec<_>>()), SqlVal::from(bits.to_vec()), SqlVal::from(id.as_str())],
            )?;
            Ok(())
        })
    }

    /// Returns a bounded batch for the local embedding service. Only the content hash may authorize
    /// applying the result, since the document can change while inference is in flight.
    pub fn pending_embeddings(
        &self,
        project: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, String)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT content_sha256, substr(title || char(10) || body, 1, 4096)
             FROM _vapor_vec_index WHERE model_id = 'vapor-hash-256d-v1'
             AND (?1 IS NULL OR project = ?1) ORDER BY doc_id LIMIT ?2",
            &[
                project.map(SqlVal::from).unwrap_or(SqlVal::Null),
                SqlVal::from(limit.min(32) as i64),
            ],
        )?;
        Ok(rows
            .iter()
            .map(|row| (row.get_string(0), row.get_string(1)))
            .collect())
    }

    pub fn store_local_embedding(
        &self,
        hash: &str,
        vector: &[i8; 256],
        bits: &[u8; 32],
    ) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let bytes: Vec<u8> = vector.iter().map(|v| *v as u8).collect();
        guard.conn.execute("UPDATE _vapor_vec_index SET model_id = 'embeddinggemma-2', vec_int8 = ?1, vec_bits = ?2
                WHERE content_sha256 = ?3 AND model_id = 'vapor-hash-256d-v1'",
            &[SqlVal::from(bytes),SqlVal::from(bits.to_vec()),SqlVal::from(hash)])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // First-Party Vapor Forum Engine (plugin_forum__*)
    // -------------------------------------------------------------------------

    /// Creates a new Forum thread + initial post (or appends a post to an existing `thread_id`).
    pub fn forum_post(
        &self,
        project: &str,
        thread_id: Option<&str>,
        title: &str,
        author: &str,
        body: &str,
        now_secs: u64,
    ) -> Result<(ForumThread, ForumPost), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        forum_mutation(&mut guard, |guard| {
            Self::append_forum_post(guard, project, thread_id, title, author, body, now_secs)
        })
    }

    fn append_forum_post(
        guard: &mut StoreInner,
        project: &str,
        thread_id: Option<&str>,
        title: &str,
        author: &str,
        body: &str,
        now_secs: u64,
    ) -> Result<(ForumThread, ForumPost), String> {
        let now_ms = now_secs.saturating_mul(1000).max(now_ms_system());
        let hlc_thread = guard.stamp(now_ms)?;
        let tid = match thread_id.filter(|s| !s.trim().is_empty()) {
            Some(existing) => existing.to_string(),
            None => format!("thr-{}", hlc_thread.as_str()),
        };

        // spec[impl forum.compat.v1-routes]
        // Older clients send only the thread ID. Bind a supplied project
        // to that ID inside the same write transaction as the reply.
        let existing_thread = guard.conn.query(
            "SELECT id, project, title, status, created_by, created_at_secs
             FROM plugin_forum__threads WHERE id = ?1 AND (?2 = '' OR project = ?2)",
            &[SqlVal::from(tid.as_str()), SqlVal::from(project)],
        )?;

        let thread = if let Some(row) = existing_thread.first() {
            let t = ForumThread {
                id: row.get_string(0),
                project: row.get_string(1),
                title: row.get_string(2),
                status: row.get_string(3),
                created_by: row.get_string(4),
                created_at_secs: row.get_u64(5),
                updated_at_secs: now_secs,
            };
            // A reply carries its own activity time. Replacing the reviewed
            // thread solely for that time would strand its earlier posts.
            if replication::uploads::keep_thread(&guard.conn, &t.id)? {
                guard
                    .conn
                    .execute("UPDATE _vapor_sync_suppress SET suppress=1 WHERE id=1", &[])?;
                record_reply_time(&guard.conn, &t.id, &t.project, now_secs)?;
                guard
                    .conn
                    .execute("UPDATE _vapor_sync_suppress SET suppress=0 WHERE id=1", &[])?;
            } else {
                let mut env = serde_json::to_value(&t).unwrap_or_default();
                scrub_secrets(&mut env);
                guard.conn.execute_cached(
                    "UPDATE plugin_forum__threads SET updated_at_secs=?2, hlc=?3, envelope_json=?4 WHERE id=?1",
                    &[t.id.as_str().into(), now_secs.into(), hlc_thread.as_str().into(), env.to_string().into()],
                )?;
            }
            t
        } else {
            if thread_id.is_some() {
                return Err("thread not found".into());
            }
            let clean_title = if title.trim().is_empty() {
                body.lines()
                    .next()
                    .unwrap_or("Discussion")
                    .chars()
                    .take(64)
                    .collect()
            } else {
                title.trim().to_string()
            };
            let t = ForumThread {
                id: tid.clone(),
                project: project.to_string(),
                title: clean_title,
                status: "open".to_string(),
                created_by: author.to_string(),
                created_at_secs: now_secs,
                updated_at_secs: now_secs,
            };
            let mut env = serde_json::to_value(&t).unwrap_or_default();
            scrub_secrets(&mut env);
            guard.conn.execute(
            "INSERT INTO plugin_forum__threads (id, project, title, status, created_by, hlc, envelope_json, created_at_secs, updated_at_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            &[
                SqlVal::from(t.id.as_str()),
                SqlVal::from(t.project.as_str()),
                SqlVal::from(t.title.as_str()),
                SqlVal::from(t.status.as_str()),
                SqlVal::from(t.created_by.as_str()),
                SqlVal::from(hlc_thread.as_str()),
                SqlVal::from(env.to_string()),
                SqlVal::from(t.created_at_secs),
                SqlVal::from(t.updated_at_secs),
            ],
        )?;
            t
        };

        let hlc_post = guard.stamp(now_ms)?;
        let post_id = format!("post-{}", hlc_post.as_str());
        let (clean_body, _) = scrub_text_secrets(body);
        let post = ForumPost {
            facets: Default::default(),
            id: post_id,
            thread_id: thread.id.clone(),
            project: thread.project.clone(),
            author: author.to_string(),
            body: clean_body,
            created_at_secs: now_secs,
        };
        let mut post_env = serde_json::to_value(&post).unwrap_or_default();
        scrub_secrets(&mut post_env);
        guard.conn.execute(
        "INSERT INTO plugin_forum__posts (id, thread_id, project, author, body, hlc, envelope_json, created_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        &[
            SqlVal::from(post.id.as_str()),
            SqlVal::from(post.thread_id.as_str()),
            SqlVal::from(post.project.as_str()),
            SqlVal::from(post.author.as_str()),
            SqlVal::from(post.body.as_str()),
            SqlVal::from(hlc_post.as_str()),
            SqlVal::from(post_env.to_string()),
            SqlVal::from(post.created_at_secs),
        ],
    )?;

        index_doc_locked(
            &guard.conn,
            guard.fts5_enabled,
            &format!("forum_post:{}", post.id),
            "forum_post",
            &post.project,
            &thread.title,
            &post.body,
            false,
        )?;
        Ok((thread, post))
    }

    /// Asks a peer `agent` or `owner` question in `@vapor/forum`.
    pub fn forum_ask_question(
        &self,
        project: &str,
        audience: ForumQuestionAudience,
        author: &str,
        question: &str,
        now_secs: u64,
    ) -> Result<ForumQuestion, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let hlc = guard.stamp(now_secs.saturating_mul(1000).max(now_ms_system()))?;
        let fts5_enabled = guard.fts5_enabled;
        guard.conn.with_tx(|conn| {
            let qid = format!("q-{}", hlc.as_str());
            let (clean_q, _) = scrub_text_secrets(question);
            let rec = ForumQuestion {
                id: qid,
                project: project.to_string(),
                audience,
                author: author.to_string(),
                question: clean_q,
                answer: None,
                answered_by: None,
                promoted_decision_id: None,
                created_at_secs: now_secs,
                updated_at_secs: now_secs,
            };
            insert_forum_question_locked(conn, fts5_enabled, &hlc, &rec)?;
            Ok(rec)
        })
    }

    /// Answers a Forum question, optionally promoting the Q&A into a `kept` architectural decision
    /// in a single atomic action!
    pub fn forum_answer_question(
        &self,
        question_id: &str,
        answered_by: &str,
        answer: &str,
        promote_to_kept_decision: bool,
        now_secs: u64,
    ) -> Result<(ForumQuestion, Option<ForumDecision>), String> {
        self.forum_answer_question_in_project(
            None,
            question_id,
            answered_by,
            answer,
            promote_to_kept_decision,
            now_secs,
        )
    }

    pub fn forum_answer_question_in_project(
        &self,
        project: Option<&str>,
        question_id: &str,
        answered_by: &str,
        answer: &str,
        promote_to_kept_decision: bool,
        now_secs: u64,
    ) -> Result<(ForumQuestion, Option<ForumDecision>), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        forum_mutation(&mut guard, |guard| {
            let rows = guard.conn.query(
                "SELECT project, audience, author, question, created_at_secs, answer FROM plugin_forum__questions WHERE id=?1 AND (?2 IS NULL OR project=?2)",
                &[question_id.into(), project.map_or(SqlVal::Null,Into::into)],
            )?;
            let Some(row) = rows.first() else {
                return Err("question not found".to_string());
            };
            if !row.get_string(5).is_empty() {
                return Err("question already answered".into());
            }
            let project = row.get_string(0);
            let audience = if row.get_string(1) == "owner" {
                ForumQuestionAudience::Owner
            } else {
                ForumQuestionAudience::Agent
            };
            let author = row.get_string(2);
            let question_text = row.get_string(3);
            let created_at_secs = row.get_u64(4);

            let now_ms = now_secs.saturating_mul(1000).max(now_ms_system());
            let (clean_ans, _) = scrub_text_secrets(answer);

            let decision_stamp = promote_to_kept_decision
                .then(|| guard.stamp(now_ms))
                .transpose()?;
            let hlc = guard.stamp(now_ms)?;
            let updated = ForumQuestion {
                id: question_id.to_string(),
                project: project.clone(),
                audience,
                author,
                question: question_text.clone(),
                answer: Some(clean_ans.clone()),
                answered_by: Some(answered_by.to_string()),
                promoted_decision_id: decision_stamp
                    .as_ref()
                    .map(|stamp| format!("dec-{}", stamp.as_str())),
                created_at_secs,
                updated_at_secs: now_secs,
            };
            let mut env = serde_json::to_value(&updated).unwrap_or_default();
            scrub_secrets(&mut env);
            let revision = forum_answers::publish(&guard.conn, &mut env, &hlc)?;
            let promoted = decision_stamp
                .map(|stamp| {
                    insert_decision_locked(
                        guard,
                        &project,
                        &question_text,
                        &clean_ans,
                        ForumDecisionStatus::Kept,
                        answered_by,
                        now_secs,
                        stamp,
                        Some(&revision),
                    )
                })
                .transpose()?;
            guard.conn.execute(
            "UPDATE plugin_forum__questions
             SET answer = ?2, answered_by = ?3, promoted_decision_id = ?4, hlc = ?5, envelope_json = ?6, updated_at_secs = ?7
             WHERE id = ?1",
            &[
                SqlVal::from(question_id),
                SqlVal::from(clean_ans.as_str()),
                SqlVal::from(answered_by),
                SqlVal::from(updated.promoted_decision_id.clone()),
                SqlVal::from(hlc.as_str()),
                SqlVal::from(env.to_string()),
                SqlVal::from(now_secs),
            ],
        )?;

            index_doc_locked(
                &guard.conn,
                guard.fts5_enabled,
                &format!("forum_question:{question_id}"),
                "forum_question",
                &project,
                &question_text,
                &format!("{question_text}\n{clean_ans}"),
                false,
            )?;
            if let Some(host) = &guard.forum_events {
                forum_events::record_change(
                    &guard.conn,
                    host,
                    &updated,
                    Some("open"),
                    false,
                    now_ms,
                )?;
            }

            Ok((updated, promoted))
        })
    }

    /// Records a `@vapor/forum` architectural decision (`proposed` | `kept` | `retired`).
    pub fn forum_decide(
        &self,
        project: &str,
        title: &str,
        summary: &str,
        status: ForumDecisionStatus,
        author: &str,
        now_secs: u64,
    ) -> Result<ForumDecision, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = (now_secs.saturating_mul(1000)).max(now_ms_system());
        let stamp = guard.stamp(now_ms)?;
        insert_decision_locked(
            &mut guard, project, title, summary, status, author, now_secs, stamp, None,
        )
    }
    /// Lookup by identity also finds questions older than the snapshot window.
    pub fn forum_question(&self, project: &str, id: &str) -> Result<Option<ForumQuestion>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard.conn.query(
            "SELECT id, project, audience, author, question, answer, answered_by, promoted_decision_id, created_at_secs, updated_at_secs
             FROM _vapor_forum_questions WHERE id=?1 AND project=?2", &[id.into(), project.into()]
        )?.pop().map(forum_question_from_row))
    }

    /// Reads one stored post with the project of its existing parent thread.
    /// Independent of the snapshot's page limit and of optional plugin facets.
    pub fn forum_post_by_id(&self, id: &str) -> Result<Option<ForumPost>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query_cached(
            "SELECT p.id, p.thread_id, t.project, p.author, p.body, p.created_at_secs
             FROM plugin_forum__posts p JOIN plugin_forum__threads t
             ON t.id = p.thread_id AND t.project = p.project WHERE p.id = ?1",
            &[id.into()],
        )?;
        Ok(rows.into_iter().next().map(|row| {
            let mut post = forum_post_from_row(row);
            // Imported posts may predate the local writer's text scrubber.
            post.body = scrub_text_secrets(&post.body).0;
            post
        }))
    }

    /// Match the project snapshot's post count, with one extra ID for continuation.
    pub const FORUM_PAGE_POSTS: usize = 200;

    /// Reads post IDs in display order without applying the project snapshot limit.
    /// The inclusive anchor belongs to the requested project and thread.
    pub fn forum_thread_post_ids(
        &self,
        project: &str,
        thread: &str,
        first_post: Option<&str>,
    ) -> Result<Option<(ForumThread, Vec<String>)>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(thread) = guard
            .conn
            .query_cached(
                "SELECT id,project,title,status,created_by,created_at_secs,updated_at_secs
             FROM plugin_forum__threads WHERE id=?1",
                &[thread.into()],
            )?
            .into_iter()
            .map(forum_thread_from_row)
            .next()
            .filter(|t| project.trim().is_empty() || project == "*" || t.project == project)
        else {
            return Ok(None);
        };
        let id = first_post.unwrap_or("");
        let time = if first_post.is_some() {
            guard.conn.query_cached(
                "SELECT created_at_secs FROM plugin_forum__posts WHERE id=?1 AND thread_id=?2 AND project=?3",
                &[id.into(), thread.id.as_str().into(), thread.project.as_str().into()],
            )?.first().ok_or("post not found")?.get_i64(0)
        } else {
            i64::MIN
        };
        let ids = guard
            .conn
            .query_cached(
                "SELECT id FROM plugin_forum__posts WHERE thread_id=?1 AND project=?2
             AND (created_at_secs,id)>=(?3,?4) ORDER BY created_at_secs,id LIMIT ?5",
                &[
                    thread.id.as_str().into(),
                    thread.project.as_str().into(),
                    time.into(),
                    id.into(),
                    ((Self::FORUM_PAGE_POSTS + 1) as i64).into(),
                ],
            )?
            .into_iter()
            .map(|r| r.get_string(0))
            .collect();
        Ok(Some((thread, ids)))
    }

    /// The thread list needs no post bodies. A project can have hundreds of large posts.
    pub fn forum_index(&self, project: &str) -> Result<ForumSnapshot, String> {
        self.forum_snapshot_rows(project, false)
    }

    /// Loads the [`ForumSnapshot`] for `project` (or all projects when `project` is empty).
    pub fn forum_snapshot(&self, project: &str) -> Result<ForumSnapshot, String> {
        self.forum_snapshot_rows(project, true)
    }

    fn forum_snapshot_rows(
        &self,
        project: &str,
        include_posts: bool,
    ) -> Result<ForumSnapshot, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let filter_all = project.trim().is_empty() || project == "*";

        let thread_rows = if filter_all {
            guard.conn.query(
                "SELECT id, project, title, status, created_by, created_at_secs, updated_at_secs
                 FROM plugin_forum__threads ORDER BY updated_at_secs DESC LIMIT 100",
                &[],
            )?
        } else {
            guard.conn.query(
                "SELECT id, project, title, status, created_by, created_at_secs, updated_at_secs
                 FROM plugin_forum__threads WHERE project = ?1 ORDER BY updated_at_secs DESC LIMIT 100",
                &[SqlVal::from(project)],
            )?
        };
        let threads: Vec<ForumThread> =
            thread_rows.into_iter().map(forum_thread_from_row).collect();

        let post_rows = if !include_posts {
            Vec::new()
        } else if filter_all {
            guard.conn.query(
                "SELECT id, thread_id, project, author, body, created_at_secs
                 FROM plugin_forum__posts ORDER BY created_at_secs ASC LIMIT 200",
                &[],
            )?
        } else {
            guard.conn.query(
                "SELECT id, thread_id, project, author, body, created_at_secs
                 FROM plugin_forum__posts WHERE project = ?1 ORDER BY created_at_secs ASC LIMIT 200",
                &[SqlVal::from(project)],
            )?
        };
        let mut posts: Vec<ForumPost> = post_rows.into_iter().map(forum_post_from_row).collect();

        let mut facets = facets::read_many(&guard.conn, "forum_post", posts.iter().map(|p| &p.id))?;
        for post in &mut posts {
            post.facets = facets.remove(&post.id).unwrap_or_default();
        }

        let task_rows = if filter_all {
            guard.conn.query(
                "SELECT id, project, title, status, assignee, fence, advisory_paths_json, updated_at_secs, json_extract(envelope_json,'$.depends_on'), json_extract(envelope_json,'$.expires_at_secs')
                 FROM _vapor_forum_tasks ORDER BY updated_at_secs DESC LIMIT 100",
                &[],
            )?
        } else {
            guard.conn.query(
                "SELECT id, project, title, status, assignee, fence, advisory_paths_json, updated_at_secs, json_extract(envelope_json,'$.depends_on'), json_extract(envelope_json,'$.expires_at_secs')
                 FROM _vapor_forum_tasks WHERE project = ?1 ORDER BY updated_at_secs DESC LIMIT 100",
                &[SqlVal::from(project)],
            )?
        };
        let now = now_ms_system() / 1000;
        let mut tasks = Vec::with_capacity(task_rows.len());
        for r in task_rows {
            let tid = r.get_string(0);
            // Older replicas received the dependency array in the task envelope
            // before they learned to rebuild the auxiliary dependency table.
            let mut deps: Vec<String> = if let Some(raw) = r.get_opt_string(8) {
                serde_json::from_str(&raw).map_err(|e| e.to_string())?
            } else {
                guard.conn.query(
                    "SELECT depends_on_id FROM plugin_forum__task_deps WHERE task_id=?1 ORDER BY depends_on_id",
                    &[tid.as_str().into()],
                )?.into_iter().map(|row| row.get_string(0)).collect()
            };
            deps.sort_unstable();
            deps.dedup();
            let advisory_paths: Vec<String> = r.json(6).unwrap_or_default();
            let expires_at_secs = r.0[9].as_i64().and_then(|n| n.try_into().ok());
            tasks.push(ForumTask {
                id: tid,
                project: r.get_string(1),
                title: r.get_string(2),
                status: forum_claims::display_status(&r.get_string(3), expires_at_secs, now).into(),
                assignee: r.get_opt_string(4),
                fence: r.get_i64(5),
                advisory_paths,
                depends_on: deps,
                expires_at_secs,
                updated_at_secs: r.get_u64(7),
            });
        }

        let q_rows = if filter_all {
            guard.conn.query(
                "SELECT id, project, audience, author, question, answer, answered_by, promoted_decision_id, created_at_secs, updated_at_secs
                 FROM _vapor_forum_questions ORDER BY updated_at_secs DESC LIMIT 100",
                &[],
            )?
        } else {
            guard.conn.query(
                "SELECT id, project, audience, author, question, answer, answered_by, promoted_decision_id, created_at_secs, updated_at_secs
                 FROM _vapor_forum_questions WHERE project = ?1 ORDER BY updated_at_secs DESC LIMIT 100",
                &[SqlVal::from(project)],
            )?
        };
        let questions: Vec<ForumQuestion> =
            q_rows.into_iter().map(forum_question_from_row).collect();

        let unanswered_owner_questions = questions
            .iter()
            .filter(|q| q.audience == ForumQuestionAudience::Owner && q.answer.is_none())
            .count();

        let d_rows = if filter_all {
            guard.conn.query(
                "SELECT id, project, title, summary, status, author, created_at_secs, updated_at_secs
                 FROM plugin_forum__decisions ORDER BY updated_at_secs DESC LIMIT 100",
                &[],
            )?
        } else {
            guard.conn.query(
                "SELECT id, project, title, summary, status, author, created_at_secs, updated_at_secs
                 FROM plugin_forum__decisions WHERE project = ?1 ORDER BY updated_at_secs DESC LIMIT 100",
                &[SqlVal::from(project)],
            )?
        };
        let decisions: Vec<ForumDecision> = d_rows
            .into_iter()
            .map(|r| ForumDecision {
                id: r.get_string(0),
                project: r.get_string(1),
                title: r.get_string(2),
                summary: r.get_string(3),
                status: match r.get_string(4).as_str() {
                    "kept" => ForumDecisionStatus::Kept,
                    "retired" => ForumDecisionStatus::Retired,
                    _ => ForumDecisionStatus::Proposed,
                },
                author: r.get_string(5),
                created_at_secs: r.get_u64(6),
                updated_at_secs: r.get_u64(7),
            })
            .collect();

        Ok(ForumSnapshot {
            project: project.to_string(),
            threads,
            posts,
            tasks,
            questions,
            decisions,
            unanswered_owner_questions,
        })
    }

    /// Builds a token-budgeted `prime(project, max_tokens)` Markdown briefing prioritizing
    /// `kept` decisions, open questions, active fenced tasks, and recent discussion threads.
    pub fn forum_prime(
        &self,
        project: &str,
        max_tokens: usize,
    ) -> Result<ForumPrimeContext, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        forum_prime::build(&guard.conn, project, max_tokens, now_ms_system() / 1000)
    }

    // -------------------------------------------------------------------------
    // Signed Plugin Registry (_vapor_plugins)
    // -------------------------------------------------------------------------

    /// Verifies an Ed25519-signed `.vpkg` plugin bundle, checks permission scope diffs against any
    /// previously approved installation, and persists it in `_vapor_plugins` once approved.
    #[allow(clippy::too_many_arguments)]
    pub fn install_signed_plugin(
        &self,
        plugin_id: &str,
        version: &str,
        signer_pubkey_hex: &str,
        signature_hex: &str,
        source_ts: &str,
        requested_permissions: &PluginPermissions,
        approve_new_permissions: bool,
        now_secs: u64,
    ) -> Result<(RegisteredPluginRecord, PermissionDiff), String> {
        let package = SignedPackage {
            id: plugin_id.into(),
            version: version.into(),
            permissions: requested_permissions.clone(),
            source: source_ts.into(),
            signature: signature_hex.into(),
        };
        let bytes = serde_json::to_vec(&package).map_err(|e| e.to_string())?;
        self.install_signed_package(&bytes, signer_pubkey_hex, approve_new_permissions, now_secs)
    }

    /// Lists all registered `.vpkg` / TS plugins persisted in `_vapor_plugins`.
    pub fn list_registered_plugins(&self) -> Result<Vec<RegisteredPluginRecord>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT plugin_id, version, signer_pubkey_hex, signature_hex, permissions_json, approved_permissions_json, source_ts, enabled, installed_at_secs
             FROM _vapor_plugins ORDER BY plugin_id ASC",
            &[],
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(RegisteredPluginRecord {
                plugin_id: r.get_string(0),
                version: r.get_string(1),
                signer_pubkey_hex: r.get_string(2),
                signature_hex: r.get_string(3),
                permissions: r.json(4).unwrap_or_default(),
                approved_permissions: r.json(5).unwrap_or_default(),
                source_ts: r.get_opt_string(6),
                enabled: r.get_i64(7) != 0,
                installed_at_secs: r.get_u64(8),
            });
        }
        Ok(out)
    }
}

// =============================================================================
// Internal Helpers
// =============================================================================

fn get_task_locked(conn: &SqliteConn, id: &str) -> Result<Option<TaskRecord>, String> {
    task_row(conn, id)?.as_ref().map(decode_task).transpose()
}

fn task_row(conn: &SqliteConn, id: &str) -> Result<Option<sqlite_ffi::SqlRow>, String> {
    let rows = conn.query(
        "SELECT record_json, facets_json FROM core_tasks WHERE id = ?1 AND deleted = 0",
        &[SqlVal::from(id)],
    )?;
    Ok(rows.into_iter().next())
}

fn decode_task(row: &sqlite_ffi::SqlRow) -> Result<TaskRecord, String> {
    let mut rec: TaskRecord = row
        .json(0)
        .map_err(|e| format!("corrupt TaskRecord: {e}"))?;
    if let Ok(facets) = row.json::<BTreeMap<String, Value>>(1)
        && !facets.is_empty()
    {
        rec.facets = facets;
    }
    Ok(rec)
}

fn upsert_task_locked(
    guard: &mut StoreInner,
    task: &TaskRecord,
    requested_fence: i64,
    now_ms: u64,
) -> Result<(), String> {
    guard.conn.with_tx(|conn| {
        let stamp = guard.stamp(now_ms)?;
        write_task(
            conn,
            guard.fts5_enabled,
            stamp,
            task,
            requested_fence,
            guard.mission_shadow_host.as_deref(),
        )
    })
}

fn write_task(
    conn: &SqliteConn,
    fts_enabled: bool,
    hlc: HlcStamp,
    task: &TaskRecord,
    requested_fence: i64,
    shadow_host: Option<&str>,
) -> Result<(), String> {
    write_task_with(
        conn,
        fts_enabled,
        hlc,
        task,
        requested_fence,
        false,
        shadow_host,
    )
}

const TASK_UPSERT: &str = "INSERT INTO core_tasks
         (id, record_json, facets_json, field_hlcs_json, hlc, fence, changed_cols_json, envelope_json, updated_at_secs, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)
         ON CONFLICT(id) DO UPDATE SET
           record_json = excluded.record_json,
           facets_json = excluded.facets_json,
           field_hlcs_json = excluded.field_hlcs_json,
           hlc = excluded.hlc,
           fence = excluded.fence,
           changed_cols_json = excluded.changed_cols_json,
           envelope_json = excluded.envelope_json,
           updated_at_secs = excluded.updated_at_secs,
           deleted = 0";

/// [`write_task`]; `restamp_facets` stamps and sends the facet bag even when it is unchanged.
fn write_task_with(
    conn: &SqliteConn,
    fts_enabled: bool,
    hlc: HlcStamp,
    task: &TaskRecord,
    requested_fence: i64,
    restamp_facets: bool,
    shadow_host: Option<&str>,
) -> Result<(), String> {
    let existing = conn.query(
        "SELECT record_json, field_hlcs_json, fence, deleted FROM core_tasks WHERE id = ?1",
        &[SqlVal::from(task.id.as_str())],
    )?;

    let mut field_hlcs: BTreeMap<String, HlcStamp> = existing
        .first()
        .and_then(|r| r.json(1).ok())
        .unwrap_or_default();
    // On the host that ran the session, facets travel as `session` rows and the bag is
    // rebuilt from them.
    let stored = existing
        .first()
        .filter(|r| r.get_i64(3) == 0)
        .and_then(|r| r.json::<Value>(0).ok());
    let rebuilt;
    let task = match facets::origin_bag(
        conn,
        &hlc,
        task,
        stored.as_ref().and_then(Value::as_object),
        &field_hlcs,
    )? {
        Some(bag) => {
            rebuilt = TaskRecord {
                facets: bag,
                ..task.clone()
            };
            &rebuilt
        }
        None => task,
    };
    let mut new_val = serde_json::to_value(task).map_err(|e| e.to_string())?;
    let prev_fence = existing.first().map(|r| r.get_i64(2)).unwrap_or(0);
    let fence = prev_fence.max(requested_fence);

    // Compute changed top-level fields relative to previous row, and merge any pending outbox changed_cols.
    let mut changed_set: BTreeSet<String> = BTreeSet::new();
    if let Some(pending) = conn
        .query(
            "SELECT changed_cols_json FROM _vapor_outbox WHERE namespace = 'core' AND table_name = 'core_tasks' AND pk = ?1",
            &[SqlVal::from(task.id.as_str())],
        )?
        .first()
        && let Ok(cols) = pending.json::<Vec<String>>(0)
    {
        changed_set.extend(cols);
    }

    let prev_obj = existing.first().and_then(|r| r.json::<Value>(0).ok());
    if let Some(previous) = &prev_obj
        && let Ok(typed) = serde_json::from_value::<TaskRecord>(previous.clone())
        && let (Some(projected), Some(raw), Some(next)) = (
            serde_json::to_value(typed)
                .ok()
                .and_then(|v| v.as_object().cloned()),
            previous.as_object(),
            new_val.as_object_mut(),
        )
    {
        for (key, value) in raw {
            if !projected.contains_key(key) && !key.starts_with('_') {
                next.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }
    if prev_obj.as_ref() == Some(&new_val)
        && prev_fence == fence
        && existing[0].get_i64(3) == 0
        && !restamp_facets
    {
        return Ok(());
    }
    if restamp_facets {
        changed_set.insert("facets".into());
        field_hlcs.insert("facets".into(), hlc.clone());
    }
    if let (Some(previous), Some(next)) = (
        prev_obj.as_ref().and_then(Value::as_object),
        new_val.as_object(),
    ) {
        for key in previous.keys().filter(|k| !next.contains_key(*k)) {
            changed_set.insert(key.clone());
            field_hlcs.insert(key.clone(), hlc.clone());
        }
    }
    if let Some(obj) = new_val.as_object() {
        for (k, v) in obj {
            let differed = match prev_obj.as_ref().and_then(Value::as_object) {
                Some(old) => old.get(k) != Some(v),
                None => true,
            };
            if differed {
                changed_set.insert(k.clone());
                field_hlcs.insert(k.clone(), hlc.clone());
            }
        }
    }
    if changed_set.is_empty() {
        changed_set.insert("updated_at_secs".to_string());
        field_hlcs.insert("updated_at_secs".to_string(), hlc.clone());
    }

    let record_json = serde_json::to_string(&new_val).map_err(|e| e.to_string())?;
    let facets_json = serde_json::to_string(&task.facets).map_err(|e| e.to_string())?;
    let field_hlcs_json = serde_json::to_string(&field_hlcs).map_err(|e| e.to_string())?;
    let changed_cols: Vec<String> = changed_set.into_iter().collect();
    let changed_cols_json = serde_json::to_string(&changed_cols).map_err(|e| e.to_string())?;

    // Outbound envelope is scrubbed before entering SQLite triggers / _vapor_outbox.
    scrub::scrub_task_envelope(&task.id, &mut new_val);
    let envelope_json = {
        if let Some(object) = new_val.as_object_mut() {
            object.remove("pid");
            object.insert(
                "_col_hlcs".into(),
                serde_json::to_value(&field_hlcs).map_err(|e| e.to_string())?,
            );
        }
        // Send time blanks again; this keeps the queued bytes free of the text too.
        blank_task_envelope(&mut new_val);
        serde_json::to_string(&new_val).map_err(|e| e.to_string())?
    };

    conn.execute_cached(
        TASK_UPSERT,
        &[
            SqlVal::from(task.id.as_str()),
            SqlVal::from(record_json),
            SqlVal::from(facets_json),
            SqlVal::from(field_hlcs_json),
            SqlVal::from(hlc.as_str()),
            SqlVal::from(fence),
            SqlVal::from(changed_cols_json),
            SqlVal::from(envelope_json),
            SqlVal::from(task.updated_at_secs),
        ],
    )?;

    if let Some(host) = shadow_host
        && stored.is_none()
    {
        mission_shadow::first_flush(conn, host, task)?;
    }

    index_doc_locked(
        conn,
        fts_enabled,
        &format!("task:{}", task.id),
        "task",
        &task.project,
        &task.title,
        &format!("{}\n{}", task.prompt, task.headline),
        false,
    )?;

    Ok(())
}

/// A host keeps its own text and title, even if an older client sends a pin.
// spec[impl sync.own-record.kept+2]
const OWN_FIELDS: &[&str] = &[
    "prompt",
    "cwd",
    "project",
    "headline",
    "attention",
    "rex_session",
    "rex_window",
    "rex_block",
    "title",
];

/// The version of the sent form whose rewrite of queued bytes has run on this store.
const SENT_FORM_VERSION: &str = "2";

/// Rewrites, once per sent form, the queued bytes an older build wrote readable: session
/// record and session facet row envelopes in the outbox, and the queued copy of each
/// session record, so no readable copy waits on disk to be sent. Send time blanks them
/// in any case. Stored records and rows are not touched.
// spec[impl sync.facets.queued-rewritten]
fn rewrite_queued_sent_forms(conn: &SqliteConn) -> Result<(), String> {
    let done = conn
        .query(
            "SELECT value FROM _vapor_meta WHERE key='sync.sent_form'",
            &[],
        )?
        .first()
        .is_some_and(|row| row.get_string(0) == SENT_FORM_VERSION);
    if done {
        return Ok(());
    }
    conn.with_tx(|conn| {
        conn.execute(
            "UPDATE _vapor_sync_suppress SET suppress = 1 WHERE id = 1",
            &[],
        )?;
        let result = (|| -> Result<(), String> {
            for row in conn.query(
                "SELECT local_seq, table_name, pk, envelope_json FROM _vapor_outbox
                 WHERE namespace='core' AND table_name IN ('core_tasks','core_record_facets')",
                &[],
            )? {
                let Ok(mut envelope) = row.json::<Value>(3) else {
                    continue;
                };
                let before = envelope.clone();
                blank_sent_envelope(
                    "core",
                    &row.get_string(1),
                    &row.get_string(2),
                    &mut envelope,
                );
                if envelope != before {
                    conn.execute(
                        "UPDATE _vapor_outbox SET envelope_json=?2 WHERE local_seq=?1",
                        &[
                            SqlVal::from(row.get_i64(0)),
                            SqlVal::from(envelope.to_string()),
                        ],
                    )?;
                }
            }
            for row in conn.query("SELECT id, envelope_json FROM core_tasks", &[])? {
                let Ok(mut envelope) = row.json::<Value>(1) else {
                    continue;
                };
                let before = envelope.clone();
                blank_task_envelope(&mut envelope);
                if envelope != before {
                    conn.execute(
                        "UPDATE core_tasks SET envelope_json=?2 WHERE id=?1",
                        &[
                            SqlVal::from(row.get_string(0)),
                            SqlVal::from(envelope.to_string()),
                        ],
                    )?;
                }
            }
            conn.execute(
                "INSERT OR REPLACE INTO _vapor_meta(key,value) VALUES('sync.sent_form',?1)",
                &[SqlVal::from(SENT_FORM_VERSION)],
            )?;
            Ok(())
        })();
        // A failed reset fails the transaction, so suppress = 1 is never committed.
        let reset = conn.execute(
            "UPDATE _vapor_sync_suppress SET suppress = 0 WHERE id = 1",
            &[],
        );
        result?;
        reset.map(|_| ())
    })
}

/// The bag an own record takes from `incoming`: each namespace as it arrives, except one
/// whose incoming value is the sent blank of this host's differing value, which keeps
/// this host's value. A namespace the incoming bag lacks is removed.
// spec[impl sync.facets.origin-keeps]
fn keep_own_facets(local: Option<&Value>, incoming: Option<&Value>) -> Option<Value> {
    let incoming = incoming?;
    let (Some(local), Some(namespaces)) = (local.and_then(Value::as_object), incoming.as_object())
    else {
        return Some(incoming.clone());
    };
    let mut bag = namespaces.clone();
    for (namespace, value) in bag.iter_mut() {
        if let Some(own) = local.get(namespace)
            && own != value
        {
            let mut sent = own.clone();
            blank_session_facet(namespace, &mut sent);
            if sent == *value {
                *value = own.clone();
            } else if namespace == scrub::LANDING_NAMESPACE {
                keep_own_landing_text(own, value);
            }
        }
    }
    Some(Value::Object(bag))
}

/// A landing for the same pull request never takes a blank repository, URL, or detail
/// over this host's value, whatever its stamp.
fn keep_own_landing_text(own: &Value, incoming: &mut Value) {
    let (Some(own), Some(fields)) = (own.as_object(), incoming.as_object_mut()) else {
        return;
    };
    if own.get("pr").is_none() || own.get("pr") != fields.get("pr") {
        return;
    }
    for key in scrub::UNSENT_LANDING_FIELDS {
        if fields.get(*key).is_some_and(|value| value == "")
            && let Some(text) = own.get(*key)
        {
            fields.insert((*key).to_owned(), text.clone());
        }
    }
}

/// This host ran the session. A legacy row without `host_id` is this host's when its `id`
/// field clock carries this device (as `task_history_origins` decides).
// spec[ref sync.own-record.kept+2]
fn own_record(
    local: &serde_json::Map<String, Value>,
    field_hlcs: &BTreeMap<String, HlcStamp>,
    device: &str,
) -> bool {
    match local.get("host_id").and_then(Value::as_str) {
        Some(host) => normalize_device_hex16(host) == device,
        None => field_hlcs
            .get("id")
            .is_some_and(|stamp| stamp.as_str().ends_with(&format!("-{device}"))),
    }
}

fn apply_change(
    conn: &SqliteConn,
    fts5_enabled: bool,
    device: &str,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let authority = (ch.namespace == "plugin:forum" && ch.table == "tasks")
        .then(|| vapor_proto::forum_claim::authority(&ch.pk))
        .flatten();
    let mut timed_claim = false;
    if let Some(owner) = authority {
        let projected =
            ch.envelope.get("claim_protocol").and_then(Value::as_str) == Some("host-v1");
        let local_scheme = forum_claims::timed_scheme(conn, &ch.pk)?;
        // Only the host may allocate its reserved IDs. Preexisting free-form
        // claims keep their original protocol, even when their name matches.
        if local_scheme.is_none() && (owner == device || !projected) {
            report.skipped_stale_fields += 1;
            return Ok(());
        }
        timed_claim = projected || local_scheme == Some(true);
        // A timed projection is one whole revision, and cannot change the owner's
        // state or take over a historical free-form ID with the same spelling.
        if timed_claim
            && (owner == device
                || !projected
                || local_scheme == Some(false)
                || ch.op != "upsert"
                || ch.hlc.parse_parts().map(|(_, _, origin)| origin) != Some(owner)
                || ch.fence <= 0
                || ch.envelope.get("fence").and_then(Value::as_i64) != Some(ch.fence))
        {
            report.skipped_stale_fields += 1;
            return Ok(());
        }
    }
    let mut hydrated;
    let ch = if ch
        .envelope
        .as_object()
        .is_some_and(|fields| fields.values().any(|v| v.get("_vapor_blob").is_some()))
    {
        hydrated = ch.clone();
        for field in hydrated
            .envelope
            .as_object_mut()
            .into_iter()
            .flat_map(|fields| fields.values_mut())
        {
            if let Some(reference) = sync_blobs::JsonBlob::from_value(field)? {
                let blob = conn.query(
                    "SELECT data FROM _vapor_blobs WHERE sha256=?1 AND bytes=?2",
                    &[
                        SqlVal::from(reference.sha256.as_str()),
                        SqlVal::from(reference.bytes as i64),
                    ],
                )?;
                let bytes = blob
                    .first()
                    .ok_or("missing verified JSON blob")?
                    .get_blob(0);
                *field = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            }
        }
        &hydrated
    } else {
        ch
    };
    if ch.namespace == "core" && ch.table == "core_record_facets" {
        return facets::apply(conn, device, ch, report);
    }
    if ch.namespace == "plugin:forum"
        && ch.table == "answer_revisions"
        && ch.op == "upsert"
        && forum_answers::ingest(conn, &ch.pk, &ch.envelope)?
    {
        report.applied_rows += 1;
        return Ok(());
    }
    let known_forum = ch.namespace == "plugin:forum"
        && matches!(
            ch.table.as_str(),
            "threads" | "posts" | "tasks" | "questions" | "decisions"
        );
    if ch.namespace == "core" && ch.table == "core_plugins" {
        return offers::apply(conn, ch);
    }
    let core_task = ch.namespace == "core" && ch.table == "core_tasks";
    if ch.op == "delete" || (!known_forum && !core_task) {
        conn.execute(
                            "INSERT INTO _vapor_sync_envelopes(namespace,table_name,pk,server_seq,hlc,fence,op,envelope_json,col_hlcs)
                             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
                             ON CONFLICT(namespace,table_name,pk) DO UPDATE SET
                                 server_seq=excluded.server_seq,hlc=excluded.hlc,fence=excluded.fence,
                                 op=excluded.op,envelope_json=excluded.envelope_json,col_hlcs=excluded.col_hlcs
                             WHERE excluded.server_seq > _vapor_sync_envelopes.server_seq",
                            &[SqlVal::from(ch.namespace.as_str()),SqlVal::from(ch.table.as_str()),SqlVal::from(ch.pk.as_str()),
                                SqlVal::from(ch.server_seq),SqlVal::from(ch.hlc.as_str()),SqlVal::from(ch.fence),
                                SqlVal::from(ch.op.as_str()),SqlVal::from(ch.envelope.to_string()),SqlVal::from(serde_json::to_string(&ch.col_hlcs).map_err(|e|e.to_string())?)],
                        )?;
    }
    if ch.op == "upsert" && (known_forum || core_task) {
        let deleted = conn.query(
            "SELECT 1 FROM _vapor_sync_envelopes WHERE namespace=?1 AND table_name=?2 AND pk=?3
                             AND op='delete' AND (fence>?4 OR (fence=?4 AND hlc>=?5))",
            &[
                SqlVal::from(ch.namespace.as_str()),
                SqlVal::from(ch.table.as_str()),
                SqlVal::from(ch.pk.as_str()),
                SqlVal::from(ch.fence),
                SqlVal::from(ch.hlc.as_str()),
            ],
        )?;
        if !deleted.is_empty() {
            return Ok(());
        }
    }
    if known_forum && ch.op == "delete" {
        // The table name is from the strict five-value match above.
        let eligible = if ch.table == "tasks" {
            "(fence < ?3 OR (fence=?3 AND hlc<=?2))"
        } else {
            "hlc<=?2"
        };
        let mut parameters = vec![SqlVal::from(ch.pk.as_str()), SqlVal::from(ch.hlc.as_str())];
        if ch.table == "tasks" {
            parameters.push(SqlVal::from(ch.fence));
        }
        let count = conn.execute(
            &format!(
                "DELETE FROM plugin_forum__{} WHERE id=?1 AND {eligible}",
                ch.table
            ),
            &parameters,
        )?;
        if count > 0 {
            if let Some(kind) = ch.table.strip_suffix('s') {
                remove_doc_index_locked(conn, fts5_enabled, &format!("forum_{kind}:{}", ch.pk))?;
            }
            conn.execute(
                "DELETE FROM _vapor_forum_fields WHERE table_name=?1 AND pk=?2",
                &[
                    SqlVal::from(ch.table.as_str()),
                    SqlVal::from(ch.pk.as_str()),
                ],
            )?;
            report.applied_rows += 1;
        }
        return Ok(());
    }
    // Check the original scope before merging field timestamps. A newer local
    // project field must not legitimize a foreign envelope's higher claim fence.
    if known_forum
        && ch.table == "tasks"
        && ch.op == "upsert"
        && let Some(project) = ch.envelope.get("project").and_then(Value::as_str)
        && !conn
            .query(
                "SELECT 1 FROM plugin_forum__tasks WHERE id=?1 AND project!=?2",
                &[ch.pk.as_str().into(), project.into()],
            )?
            .is_empty()
    {
        report.skipped_stale_fields += 1;
        return Ok(());
    }
    let canonical_claim = known_forum
        && ch.table == "tasks"
        && ch.op == "upsert"
        && !timed_claim
        && forum_merge::canonical_claim(conn, ch)?;
    let merged;
    let ch = if known_forum && ch.op == "upsert" && ch.table != "posts" && !timed_claim {
        merged = forum_merge::merge(conn, ch, canonical_claim)?;
        &merged
    } else {
        ch
    };
    match (ch.namespace.as_str(), ch.table.as_str()) {
        ("core", "core_tasks") => {
            apply_remote_core_task(conn, fts5_enabled, device, ch, report)?;
        }
        ("plugin:forum", "threads") => {
            apply_remote_forum_thread(conn, fts5_enabled, ch, report)?;
        }
        ("plugin:forum", "posts") => {
            apply_remote_forum_post(conn, fts5_enabled, ch, report)?;
        }
        ("plugin:forum", "tasks") => {
            apply_remote_forum_task(conn, ch, report, timed_claim)?;
            if canonical_claim {
                forum_merge::rebase_title(conn, &ch.pk, ch.server_seq)?;
            }
        }
        ("plugin:forum", "questions") => {
            apply_remote_forum_question(conn, fts5_enabled, ch, report)?;
            if ch.envelope["answer_selection"].is_object() {
                forum_answers::wake_ready(conn, &ch.pk)?;
            }
        }
        ("plugin:forum", "decisions") => {
            apply_remote_forum_decision(conn, fts5_enabled, ch, report)?;
            // A promoted decision may arrive on a later page than the question.
            conn.execute_cached(
                "UPDATE mission_records SET due=affordable_at WHERE waiting_question IS NOT NULL
                 AND EXISTS (SELECT 1 FROM _vapor_mission_answers a JOIN plugin_forum__questions q
                     ON a.id=q.id WHERE q.promoted_decision_id=?1 AND q.id=mission_records.waiting_question
                     AND a.project=mission_records.project)",
                &[ch.pk.as_str().into()],
            )?;
        }
        _ => {}
    }

    Ok(())
}

fn apply_remote_core_task(
    conn: &SqliteConn,
    fts5_enabled: bool,
    device: &str,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let existing = conn.query(
        "SELECT record_json, field_hlcs_json, hlc, fence, deleted FROM core_tasks WHERE id = ?1",
        &[SqlVal::from(ch.pk.as_str())],
    )?;

    if ch.op == "delete" {
        if let Some(row) = existing.first() {
            let local_hlc = HlcStamp(row.get_string(2));
            let local_fence = row.get_i64(3);
            if ch.fence < local_fence || (ch.fence == local_fence && ch.hlc < local_hlc) {
                report.skipped_stale_fields += 1;
                return Ok(());
            }
        }
        conn.execute(
            "INSERT INTO core_tasks (id, record_json, facets_json, field_hlcs_json, hlc, fence, changed_cols_json, envelope_json, updated_at_secs, deleted)
             VALUES (?1, '{}', '{}', '{}', ?2, ?3, '[\"deleted\"]', '{}', 0, 1)
             ON CONFLICT(id) DO UPDATE SET deleted = 1, hlc = excluded.hlc, fence = MAX(core_tasks.fence, excluded.fence)",
            &[
                SqlVal::from(ch.pk.as_str()),
                SqlVal::from(ch.hlc.as_str()),
                SqlVal::from(ch.fence),
            ],
        )?;
        remove_doc_index_locked(conn, fts5_enabled, &format!("task:{}", ch.pk))?;
        report.applied_rows += 1;
        return Ok(());
    }

    // A former client can send a title edit. Strip it before initial insert,
    // field merges, and resurrection of a deleted record.
    let mut legacy;
    let envelope = if ch.envelope.get("title_pinned").is_some() {
        legacy = ch.envelope.clone();
        let fields = legacy.as_object_mut().ok_or("invalid remote task")?;
        if let Some(title) = fields.get_mut("title") {
            *title = Value::String(scrub::UNKNOWN_HOST_TITLE.into());
        }
        fields.remove("title_pinned");
        &legacy
    } else {
        &ch.envelope
    };
    let remote_obj = envelope.as_object().ok_or("invalid remote task")?;
    if remote_obj.get("id").and_then(Value::as_str) != Some(&ch.pk) {
        return Err("remote task key mismatch".into());
    }

    if let Some(row) = existing.first()
        && row.get_i64(4) == 0
        && let Ok(mut local_val) = row.json::<Value>(0)
        && let Some(local_obj) = local_val.as_object_mut()
    {
        let mut field_hlcs: BTreeMap<String, HlcStamp> = row.json(1).unwrap_or_default();
        let row_hlc = HlcStamp(row.get_string(2));
        let local_fence = row.get_i64(3);
        let own = own_record(local_obj, &field_hlcs, device);

        let candidate_cols: Vec<String> = if ch.changed_cols.is_empty() {
            remote_obj
                .keys()
                .chain(ch.col_hlcs.keys())
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            ch.changed_cols.clone()
        };

        let mut any_applied = false;
        for col in candidate_cols {
            if col == "pid" || col == "id" || col == "title_pinned" || col.starts_with('_') {
                continue;
            }
            // A synced wrapper identifier cannot prove that this host launched Rex.
            // Keep ordinary records' field clocks and cross-host updates intact.
            if own
                && (OWN_FIELDS.contains(&col.as_str())
                    || (col == "session_id" && session_views::reserved_launch(conn, &ch.pk)?))
            {
                report.skipped_stale_fields += 1;
                continue;
            }
            let field_stamp = ch.col_hlcs.get(&col).unwrap_or(&ch.hlc);
            let is_fenced_col = matches!(
                col.as_str(),
                "account_id" | "session_id" | "state" | "host_id"
            );
            if is_fenced_col && ch.fence < local_fence {
                report.skipped_stale_fields += 1;
                continue;
            }
            let cur_field_hlc = field_hlcs.get(&col).unwrap_or(&row_hlc);
            let wins = if is_fenced_col && ch.fence > local_fence {
                true
            } else {
                field_stamp > cur_field_hlc
            };
            if wins && col == "facets" && own && facets::session_rows_on(conn)? {
                // The origin keeps its bag, rebuilt from its stored rows and bag-only
                // values, and sends it again when the incoming one differed.
                let differed = remote_obj.get("facets") != local_obj.get("facets");
                facets::queue_rebuild(conn, &ch.pk, differed)?;
                report.skipped_stale_fields += 1;
                continue;
            }
            if wins {
                let kept;
                let remote_value = if col == "facets" && own {
                    // Rows off: the origin keeps each value whose incoming copy is its
                    // own sent blank.
                    kept = keep_own_facets(local_obj.get("facets"), remote_obj.get("facets"));
                    kept.as_ref()
                } else {
                    remote_obj.get(&col)
                };
                if let Some(rv) = remote_value.filter(|v| !v.is_null()) {
                    local_obj.insert(col.clone(), rv.clone());
                } else {
                    local_obj.remove(&col);
                }
                if col == "facets" && !own {
                    facets::ingest(conn, &ch.pk, remote_obj.get("facets"), field_stamp)?;
                }
                field_hlcs.insert(col, field_stamp.clone());
                any_applied = true;
            } else {
                report.skipped_stale_fields += 1;
            }
        }

        if !any_applied {
            return Ok(());
        }

        let record_json = serde_json::to_string(&local_val).map_err(|e| e.to_string())?;
        let merged_task: TaskRecord = serde_json::from_value(local_val)
            .map_err(|e| format!("merged remote TaskRecord invalid: {e}"))?;

        let facets_json = serde_json::to_string(&merged_task.facets).map_err(|e| e.to_string())?;
        let field_hlcs_json = serde_json::to_string(&field_hlcs).map_err(|e| e.to_string())?;
        let next_hlc = if ch.hlc > row_hlc { &ch.hlc } else { &row_hlc };
        let next_fence = local_fence.max(ch.fence);

        conn.execute(
            "UPDATE core_tasks
             SET record_json = ?2, facets_json = ?3, field_hlcs_json = ?4, hlc = ?5, fence = ?6, updated_at_secs = ?7, deleted = 0
             WHERE id = ?1",
            &[
                SqlVal::from(merged_task.id.as_str()),
                SqlVal::from(record_json),
                SqlVal::from(facets_json),
                SqlVal::from(field_hlcs_json),
                SqlVal::from(next_hlc.as_str()),
                SqlVal::from(next_fence),
                SqlVal::from(merged_task.updated_at_secs),
            ],
        )?;
        index_doc_locked(
            conn,
            fts5_enabled,
            &format!("task:{}", merged_task.id),
            "task",
            &merged_task.project,
            &merged_task.title,
            &format!("{}\n{}", merged_task.prompt, merged_task.headline),
            false,
        )?;
        report.applied_rows += 1;
    } else {
        if let Some(row) = existing.first()
            && (ch.fence < row.get_i64(3)
                || (ch.fence == row.get_i64(3) && ch.hlc.as_str() <= row.get_string(2).as_str()))
        {
            return Ok(());
        }
        let mut remote_task =
            serde_json::from_value::<TaskRecord>(envelope.clone()).map_err(|e| e.to_string())?;
        if remote_task.id != ch.pk {
            return Err("remote task key mismatch".into());
        }
        remote_task.pid = None;
        let mut field_hlcs = BTreeMap::new();
        for k in remote_obj.keys() {
            field_hlcs.insert(k.clone(), ch.col_hlcs.get(k).unwrap_or(&ch.hlc).clone());
        }
        let mut remote_record = envelope.clone();
        if let Some(raw) = remote_record.as_object_mut() {
            raw.retain(|key, _| !key.starts_with('_'));
            raw.insert("pid".into(), Value::Null);
            // A record this host ran and deleted, written again elsewhere, keeps its text.
            if let Some(row) = existing.first()
                && let Ok(Value::Object(local)) = row.json::<Value>(0)
                && let Ok(local_hlcs) = row.json::<BTreeMap<String, HlcStamp>>(1)
                && own_record(&local, &local_hlcs, device)
            {
                if let Some(facets) = keep_own_facets(local.get("facets"), remote_obj.get("facets"))
                {
                    raw.insert("facets".into(), facets);
                }
                for col in OWN_FIELDS.iter().chain(["id"].iter()) {
                    match local.get(*col) {
                        Some(value) => raw.insert((*col).to_owned(), value.clone()),
                        None => raw.remove(*col),
                    };
                    match local_hlcs.get(*col) {
                        Some(stamp) => field_hlcs.insert((*col).to_owned(), stamp.clone()),
                        None => field_hlcs.remove(*col),
                    };
                }
                remote_task =
                    serde_json::from_value(remote_record.clone()).map_err(|e| e.to_string())?;
            }
        }
        let revived_own = existing.first().is_some_and(|row| {
            matches!(row.json::<Value>(0), Ok(Value::Object(local))
                if own_record(&local, &row.json(1).unwrap_or_default(), device))
        });
        if remote_obj.contains_key("facets") && !revived_own {
            let stamp = ch.col_hlcs.get("facets").unwrap_or(&ch.hlc);
            facets::ingest(conn, &ch.pk, remote_obj.get("facets"), stamp)?;
        }
        let record_json = serde_json::to_string(&remote_record).map_err(|e| e.to_string())?;
        let facets_json = serde_json::to_string(&remote_task.facets).map_err(|e| e.to_string())?;
        let field_hlcs_json = serde_json::to_string(&field_hlcs).map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO core_tasks (id, record_json, facets_json, field_hlcs_json, hlc, fence, changed_cols_json, envelope_json, updated_at_secs, deleted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]', '{}', ?7, 0)
             ON CONFLICT(id) DO UPDATE SET
               record_json = excluded.record_json,
               facets_json = excluded.facets_json,
               field_hlcs_json = excluded.field_hlcs_json,
               hlc = excluded.hlc,
               fence = MAX(core_tasks.fence, excluded.fence),
               updated_at_secs = excluded.updated_at_secs,
               deleted = 0",
            &[
                SqlVal::from(remote_task.id.as_str()),
                SqlVal::from(record_json),
                SqlVal::from(facets_json),
                SqlVal::from(field_hlcs_json),
                SqlVal::from(ch.hlc.as_str()),
                SqlVal::from(ch.fence),
                SqlVal::from(remote_task.updated_at_secs),
            ],
        )?;
        index_doc_locked(
            conn,
            fts5_enabled,
            &format!("task:{}", remote_task.id),
            "task",
            &remote_task.project,
            &remote_task.title,
            &format!("{}\n{}", remote_task.prompt, remote_task.headline),
            false,
        )?;
        report.applied_rows += 1;
    }

    Ok(())
}

fn apply_remote_forum_thread(
    conn: &SqliteConn,
    _fts5_enabled: bool,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let t = serde_json::from_value::<ForumThread>(ch.envelope.clone())
        .map_err(|e| format!("invalid Forum change: {e}"))?;
    if t.id != ch.pk {
        return Err("Forum key mismatch".into());
    }
    if let Some(row) = conn
        .query(
            "SELECT hlc FROM plugin_forum__threads WHERE id = ?1",
            &[SqlVal::from(t.id.as_str())],
        )?
        .first()
        && ch.hlc < HlcStamp(row.get_string(0))
    {
        report.skipped_stale_fields += 1;
        return Ok(());
    }
    conn.execute(
        "INSERT INTO plugin_forum__threads (id, project, title, status, created_by, hlc, envelope_json, created_at_secs, updated_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            max(?9,coalesce((SELECT created_at_secs FROM plugin_forum__posts
                WHERE thread_id=?1 AND project=?2 ORDER BY created_at_secs DESC LIMIT 1),?9)))
         ON CONFLICT(id) DO UPDATE SET
           project = excluded.project,
           title = excluded.title,
           status = excluded.status,
           hlc = excluded.hlc,
           envelope_json = excluded.envelope_json,
           updated_at_secs = excluded.updated_at_secs",
        &[
            SqlVal::from(t.id.as_str()),
            SqlVal::from(t.project.as_str()),
            SqlVal::from(t.title.as_str()),
            SqlVal::from(t.status.as_str()),
            SqlVal::from(t.created_by.as_str()),
            SqlVal::from(ch.hlc.as_str()),
            SqlVal::from(ch.envelope.to_string()),
            SqlVal::from(t.created_at_secs),
            SqlVal::from(t.updated_at_secs),
        ],
    )?;
    report.applied_rows += 1;
    Ok(())
}

// The activity shown in the list includes only posts this device has.
// Keep the signed or queued thread envelope and its field clocks intact.
// Both callers suppress the outbox in the surrounding write transaction.
fn record_reply_time(
    conn: &SqliteConn,
    thread: &str,
    project: &str,
    at: u64,
) -> Result<(), String> {
    conn.execute_cached(
        "UPDATE plugin_forum__threads SET updated_at_secs=?3
         WHERE id=?1 AND project=?2 AND updated_at_secs<?3",
        &[thread.into(), project.into(), at.into()],
    )?;
    Ok(())
}

fn apply_remote_forum_post(
    conn: &SqliteConn,
    fts5_enabled: bool,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let p = serde_json::from_value::<ForumPost>(ch.envelope.clone())
        .map_err(|e| format!("invalid Forum change: {e}"))?;
    if p.id != ch.pk {
        return Err("Forum key mismatch".into());
    }
    let inserted = conn.execute_cached(
        "INSERT OR IGNORE INTO plugin_forum__posts (id, thread_id, project, author, body, hlc, envelope_json, created_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        &[
            SqlVal::from(p.id.as_str()),
            SqlVal::from(p.thread_id.as_str()),
            SqlVal::from(p.project.as_str()),
            SqlVal::from(p.author.as_str()),
            SqlVal::from(p.body.as_str()),
            SqlVal::from(ch.hlc.as_str()),
            SqlVal::from(ch.envelope.to_string()),
            SqlVal::from(p.created_at_secs),
        ],
    )?;
    if inserted == 1 {
        record_reply_time(conn, &p.thread_id, &p.project, p.created_at_secs)?;
    }
    index_doc_locked(
        conn,
        fts5_enabled,
        &format!("forum_post:{}", p.id),
        "forum_post",
        &p.project,
        &p.thread_id,
        &p.body,
        false,
    )?;
    report.applied_rows += 1;
    Ok(())
}

fn insert_forum_question_locked(
    conn: &SqliteConn,
    fts5_enabled: bool,
    hlc: &HlcStamp,
    rec: &ForumQuestion,
) -> Result<(), String> {
    let aud_str = match rec.audience {
        ForumQuestionAudience::Agent => "agent",
        ForumQuestionAudience::Owner => "owner",
    };
    let mut env = serde_json::to_value(rec).unwrap_or_default();
    scrub_secrets(&mut env);
    conn.execute(
            "INSERT INTO plugin_forum__questions
             (id, project, audience, author, question, answer, answered_by, promoted_decision_id, hlc, envelope_json, created_at_secs, updated_at_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, NULL, ?6, ?7, ?8, ?8)",
            &[
                SqlVal::from(rec.id.as_str()),
                SqlVal::from(rec.project.as_str()),
                SqlVal::from(aud_str),
                SqlVal::from(rec.author.as_str()),
                SqlVal::from(rec.question.as_str()),
                SqlVal::from(hlc.as_str()),
                SqlVal::from(env.to_string()),
                SqlVal::from(rec.created_at_secs),
            ],
        )?;
    index_doc_locked(
        conn,
        fts5_enabled,
        &format!("forum_question:{}", rec.id),
        "forum_question",
        &rec.project,
        &rec.question,
        &rec.question,
        false,
    )?;
    Ok(())
}
fn project_dependencies(
    conn: &SqliteConn,
    task: &ForumTask,
    stamp: &HlcStamp,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM plugin_forum__task_deps WHERE task_id=?1",
        &[task.id.as_str().into()],
    )?;
    for dep in &task.depends_on {
        conn.execute("INSERT OR IGNORE INTO plugin_forum__task_deps(task_id,depends_on_id,hlc) VALUES(?1,?2,?3)",
            &[task.id.as_str().into(),dep.as_str().into(),stamp.as_str().into()])?;
    }
    Ok(())
}

fn apply_remote_forum_task(
    conn: &SqliteConn,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
    timed: bool,
) -> Result<(), String> {
    let t = serde_json::from_value::<ForumTask>(ch.envelope.clone())
        .map_err(|e| format!("invalid Forum change: {e}"))?;
    if t.id != ch.pk {
        return Err("Forum key mismatch".into());
    }
    let remote_fence = ch.fence.max(t.fence);
    if let Some(row) = conn
        .query(
            "SELECT fence, hlc, project FROM plugin_forum__tasks WHERE id = ?1",
            &[SqlVal::from(t.id.as_str())],
        )?
        .first()
    {
        let local_fence = row.get_i64(0);
        let local_hlc = HlcStamp(row.get_string(1));
        // An existing claim ID cannot be relocated by a stale replica's envelope.
        if row.get_string(2) != t.project {
            report.skipped_stale_fields += 1;
            return Ok(());
        }
        if remote_fence < local_fence
            || (remote_fence == local_fence && (timed || ch.hlc < local_hlc))
        {
            report.skipped_stale_fields += 1;
            return Ok(());
        }
    }
    let paths_json = serde_json::to_string(&t.advisory_paths).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO plugin_forum__tasks (id, project, title, status, assignee, fence, advisory_paths_json, hlc, envelope_json, updated_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
           project = excluded.project,
           title = excluded.title,
           status = excluded.status,
           assignee = excluded.assignee,
           fence = excluded.fence,
           advisory_paths_json = excluded.advisory_paths_json,
           hlc = excluded.hlc,
           envelope_json = excluded.envelope_json,
           updated_at_secs = excluded.updated_at_secs",
        &[
            SqlVal::from(t.id.as_str()),
            SqlVal::from(t.project.as_str()),
            SqlVal::from(t.title.as_str()),
            // The relay authenticates the batch sender; the row clock alone
            // does not authenticate its writer. Keep timed replicas advisory.
            SqlVal::from(if timed { "unconfirmed" } else { t.status.as_str() }),
            SqlVal::from(t.assignee.clone()),
            SqlVal::from(remote_fence),
            SqlVal::from(paths_json),
            SqlVal::from(ch.hlc.as_str()),
            SqlVal::from(ch.envelope.to_string()),
            SqlVal::from(t.updated_at_secs),
        ],
    )?;
    project_dependencies(conn, &t, &ch.hlc)?;
    report.applied_rows += 1;
    Ok(())
}

fn apply_remote_forum_question(
    conn: &SqliteConn,
    fts5_enabled: bool,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let q = serde_json::from_value::<ForumQuestion>(ch.envelope.clone())
        .map_err(|e| format!("invalid Forum change: {e}"))?;
    if q.id != ch.pk {
        return Err("Forum key mismatch".into());
    }
    if let Some(row) = conn
        .query(
            "SELECT hlc FROM plugin_forum__questions WHERE id = ?1",
            &[SqlVal::from(q.id.as_str())],
        )?
        .first()
        && ch.hlc < HlcStamp(row.get_string(0))
    {
        report.skipped_stale_fields += 1;
        return Ok(());
    }
    let aud_str = match q.audience {
        ForumQuestionAudience::Owner => "owner",
        ForumQuestionAudience::Agent => "agent",
    };
    conn.execute(
        "INSERT INTO plugin_forum__questions
         (id, project, audience, author, question, answer, answered_by, promoted_decision_id, hlc, envelope_json, created_at_secs, updated_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET
           answer = excluded.answer,
           answered_by = excluded.answered_by,
           promoted_decision_id = excluded.promoted_decision_id,
           hlc = excluded.hlc,
           envelope_json = excluded.envelope_json,
           updated_at_secs = excluded.updated_at_secs",
        &[
            SqlVal::from(q.id.as_str()),
            SqlVal::from(q.project.as_str()),
            SqlVal::from(aud_str),
            SqlVal::from(q.author.as_str()),
            SqlVal::from(q.question.as_str()),
            SqlVal::from(q.answer.clone()),
            SqlVal::from(q.answered_by.clone()),
            SqlVal::from(q.promoted_decision_id.clone()),
            SqlVal::from(ch.hlc.as_str()),
            SqlVal::from(ch.envelope.to_string()),
            SqlVal::from(q.created_at_secs),
            SqlVal::from(q.updated_at_secs),
        ],
    )?;
    let body = match &q.answer {
        Some(a) => format!("{}\n{a}", q.question),
        None => q.question.clone(),
    };
    index_doc_locked(
        conn,
        fts5_enabled,
        &format!("forum_question:{}", q.id),
        "forum_question",
        &q.project,
        &q.question,
        &body,
        false,
    )?;
    report.applied_rows += 1;
    Ok(())
}

fn apply_remote_forum_decision(
    conn: &SqliteConn,
    fts5_enabled: bool,
    ch: &SyncChange,
    report: &mut ApplySyncReport,
) -> Result<(), String> {
    let d = serde_json::from_value::<ForumDecision>(ch.envelope.clone())
        .map_err(|e| format!("invalid Forum change: {e}"))?;
    if d.id != ch.pk {
        return Err("Forum key mismatch".into());
    }
    if let Some(row) = conn
        .query(
            "SELECT hlc FROM plugin_forum__decisions WHERE id = ?1",
            &[SqlVal::from(d.id.as_str())],
        )?
        .first()
        && ch.hlc < HlcStamp(row.get_string(0))
    {
        report.skipped_stale_fields += 1;
        return Ok(());
    }
    let status_str = match d.status {
        ForumDecisionStatus::Proposed => "proposed",
        ForumDecisionStatus::Kept => "kept",
        ForumDecisionStatus::Retired => "retired",
    };
    conn.execute(
        "INSERT INTO plugin_forum__decisions
         (id, project, title, summary, status, author, hlc, envelope_json, created_at_secs, updated_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
           title = excluded.title,
           summary = excluded.summary,
           status = excluded.status,
           hlc = excluded.hlc,
           envelope_json = excluded.envelope_json,
           updated_at_secs = excluded.updated_at_secs",
        &[
            SqlVal::from(d.id.as_str()),
            SqlVal::from(d.project.as_str()),
            SqlVal::from(d.title.as_str()),
            SqlVal::from(d.summary.as_str()),
            SqlVal::from(status_str),
            SqlVal::from(d.author.as_str()),
            SqlVal::from(ch.hlc.as_str()),
            SqlVal::from(ch.envelope.to_string()),
            SqlVal::from(d.created_at_secs),
            SqlVal::from(d.updated_at_secs),
        ],
    )?;
    index_doc_locked(
        conn,
        fts5_enabled,
        &format!("forum_decision:{}", d.id),
        "forum_decision",
        &d.project,
        &d.title,
        &d.summary,
        d.status == ForumDecisionStatus::Kept,
    )?;
    report.applied_rows += 1;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_decision_locked(
    guard: &mut StoreInner,
    project: &str,
    title: &str,
    summary: &str,
    status: ForumDecisionStatus,
    author: &str,
    now_secs: u64,
    hlc: HlcStamp,
    revision: Option<&str>,
) -> Result<ForumDecision, String> {
    let did = format!("dec-{}", hlc.as_str());
    let (clean_title, _) = scrub_text_secrets(title);
    let (clean_summary, _) = scrub_text_secrets(summary);
    let rec = ForumDecision {
        id: did,
        project: project.to_string(),
        title: clean_title,
        summary: clean_summary,
        status,
        author: author.to_string(),
        created_at_secs: now_secs,
        updated_at_secs: now_secs,
    };
    let status_str = match status {
        ForumDecisionStatus::Proposed => "proposed",
        ForumDecisionStatus::Kept => "kept",
        ForumDecisionStatus::Retired => "retired",
    };
    let mut env = serde_json::to_value(&rec).unwrap_or_default();
    if let Some(revision) = revision {
        env["answer_revision_id"] = Value::String(revision.into());
    }
    scrub_secrets(&mut env);
    guard.conn.execute(
        "INSERT INTO plugin_forum__decisions
         (id, project, title, summary, status, author, hlc, envelope_json, created_at_secs, updated_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        &[
            SqlVal::from(rec.id.as_str()),
            SqlVal::from(rec.project.as_str()),
            SqlVal::from(rec.title.as_str()),
            SqlVal::from(rec.summary.as_str()),
            SqlVal::from(status_str),
            SqlVal::from(rec.author.as_str()),
            SqlVal::from(hlc.as_str()),
            SqlVal::from(env.to_string()),
            SqlVal::from(now_secs),
        ],
    )?;
    index_doc_locked(
        &guard.conn,
        guard.fts5_enabled,
        &format!("forum_decision:{}", rec.id),
        "forum_decision",
        &rec.project,
        &rec.title,
        &rec.summary,
        status == ForumDecisionStatus::Kept,
    )?;
    Ok(rec)
}

#[allow(clippy::too_many_arguments)]
fn index_doc_locked(
    conn: &SqliteConn,
    fts5_enabled: bool,
    doc_id: &str,
    kind: &str,
    project: &str,
    title: &str,
    body: &str,
    is_kept_decision: bool,
) -> Result<(), String> {
    let combined = format!("{title}\n{body}");
    let content_sha = hex_encode(&Sha256::digest(
        format!("{doc_id}\0{is_kept_decision}\0{combined}").as_bytes(),
    ));
    // Task snapshots are written repeatedly even when the searchable content is unchanged.
    // Keep an existing document embedding when its indexed fields still match.
    if !conn.query("SELECT 1 FROM _vapor_vec_index WHERE content_sha256 = ?1 AND kind = ?2 AND project = ?3
            AND title = ?4 AND body = ?5 LIMIT 1",
        &[SqlVal::from(content_sha.as_str()),SqlVal::from(kind),SqlVal::from(project),SqlVal::from(title),SqlVal::from(body)])?.is_empty() {
        return Ok(());
    }
    let (vec_i8, vec_bits) = embed_text_256d(&combined);
    let raw_i8: Vec<u8> = vec_i8.iter().map(|&x| x as u8).collect();

    conn.execute(
        "DELETE FROM _vapor_vec_index WHERE doc_id = ?1",
        &[SqlVal::from(doc_id)],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO _vapor_vec_index
         (content_sha256, doc_id, kind, project, title, body, is_kept_decision, model_id, vec_int8, vec_bits)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'vapor-hash-256d-v1', ?8, ?9)",
        &[
            SqlVal::from(content_sha),
            SqlVal::from(doc_id),
            SqlVal::from(kind),
            SqlVal::from(project),
            SqlVal::from(title),
            SqlVal::from(body),
            SqlVal::from(is_kept_decision),
            SqlVal::from(raw_i8),
            SqlVal::from(vec_bits.to_vec()),
        ],
    )?;

    if fts5_enabled {
        let _ = conn.execute(
            "DELETE FROM _vapor_search_fts WHERE doc_id = ?1",
            &[SqlVal::from(doc_id)],
        );
        let _ = conn.execute(
            "INSERT INTO _vapor_search_fts (doc_id, kind, project, title, body) VALUES (?1, ?2, ?3, ?4, ?5)",
            &[
                SqlVal::from(doc_id),
                SqlVal::from(kind),
                SqlVal::from(project),
                SqlVal::from(title),
                SqlVal::from(body),
            ],
        );
    }
    Ok(())
}

fn remove_doc_index_locked(
    conn: &SqliteConn,
    fts5_enabled: bool,
    doc_id: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM _vapor_vec_index WHERE doc_id = ?1",
        &[SqlVal::from(doc_id)],
    )?;
    if fts5_enabled {
        let _ = conn.execute(
            "DELETE FROM _vapor_search_fts WHERE doc_id = ?1",
            &[SqlVal::from(doc_id)],
        );
    }
    Ok(())
}

fn paths_overlap(a: &[String], b: &[String]) -> bool {
    let norm = |s: &str| s.trim().trim_matches('/').to_string();
    for pa in a {
        let na = norm(pa);
        if na.is_empty() {
            continue;
        }
        for pb in b {
            let nb = norm(pb);
            if nb.is_empty() {
                continue;
            }
            if na == nb || na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/")) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod sent_text_tests;

#[cfg(test)]
mod task_id_sync_tests;

#[cfg(test)]
mod session_facet_tests;

#[cfg(test)]
mod facet_blank_tests;

#[cfg(test)]
mod local_durability;

#[cfg(test)]
mod schema_mark_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything a test store holds, apart from its event and view authorities' random identifiers: the header values
    /// that matter, the schema (temporary objects too), then every row of every table. The
    /// recorded schema mark is left out: it counts schema changes in the order they ran.
    fn contents(store: &VaporStore) -> Vec<String> {
        let inner = store.inner.lock().unwrap();
        let mut out: Vec<String> = [
            "user_version",
            "application_id",
            "page_size",
            "auto_vacuum",
            "encoding",
            "journal_mode",
            "foreign_keys",
        ]
        .iter()
        .map(|pragma| {
            let rows = inner.conn.query(&format!("PRAGMA {pragma}"), &[]).unwrap();
            format!("{pragma} = {:?}", rows[0])
        })
        .collect();
        for schema in ["sqlite_master", "sqlite_temp_master"] {
            let rows = inner
                .conn
                .query(
                    &format!(
                        "SELECT '{schema} ' || type || ' ' || name || ' ' || COALESCE(sql, '') FROM {schema} ORDER BY type, name"
                    ),
                    &[],
                )
                .unwrap();
            out.extend(rows.iter().map(|row| row.get_string(0)));
        }
        let tables = inner
            .conn
            .query(
                "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
                &[],
            )
            .unwrap();
        for table in tables {
            let name = table.get_string(0);
            let filter = if name == "_vapor_meta" {
                " WHERE key NOT IN ('events_log_id', 'search_log_token', 'schema_build')"
            } else {
                ""
            };
            let columns = if name == "_vapor_view_epoch" {
                "slot,length(stamp)"
            } else {
                "*"
            };
            let rows = inner
                .conn
                .query(&format!("SELECT {columns} FROM \"{name}\"{filter}"), &[])
                .unwrap();
            out.extend(rows.iter().map(|row| format!("{name}: {row:?}")));
        }
        out
    }

    // Test builds copy new stores from one migrated database. A copy must be what the
    // migrations make from empty, and must have an event log of its own.
    #[test]
    fn a_copied_store_is_what_the_migrations_make_from_empty() {
        let migrated = template::from_empty("h").unwrap();
        let copied = VaporStore::open_in_memory("h").unwrap();
        let other = VaporStore::open_in_memory("h").unwrap();
        assert!(contents(&migrated).len() > 50);
        assert_eq!(contents(&copied), contents(&migrated));
        assert_eq!(
            copied.inner.lock().unwrap().fts5_enabled,
            migrated.inner.lock().unwrap().fts5_enabled
        );
        // On disk too: one real migration of a new WAL file, against a copy into a new
        // file, as `open` makes it in test builds.
        let dir = std::env::temp_dir().join(format!("vapor-store-template-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let migrated_file = VaporStore::from_conn(
            SqliteConn::open_file(&dir.join("migrated.db")).unwrap(),
            "h",
        )
        .unwrap();
        let copied_file = VaporStore::open(&dir.join("copied.db"), "h").unwrap();
        // Only changes after the initial copy belong in the new file's WAL.
        {
            let store = copied_file.inner.lock().unwrap();
            let pages = store.conn.query("PRAGMA main.page_count", &[]).unwrap()[0].get_i64(0);
            let frames = store
                .conn
                .query("PRAGMA main.wal_checkpoint(PASSIVE)", &[])
                .unwrap()[0]
                .get_i64(1);
            assert!(
                (0..pages).contains(&frames),
                "{frames} WAL frames for {pages} pages"
            );
        }
        let on_disk = contents(&migrated_file);
        assert!(
            on_disk
                .iter()
                .any(|line| line.starts_with("journal_mode") && line.contains("wal")),
            "{on_disk:?}"
        );
        assert_eq!(contents(&copied_file), on_disk);
        let epochs = [&migrated, &copied, &other, &migrated_file, &copied_file].map(|s| {
            let db = s.inner.lock().unwrap();
            db.conn
                .query("SELECT stamp FROM _vapor_view_epoch WHERE slot=1", &[])
                .unwrap()[0]
                .get_string(0)
        });
        assert_eq!(
            epochs
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            epochs.len()
        );
        let ids = [&migrated, &copied, &other, &migrated_file, &copied_file]
            .map(|store| store.event_log_id().unwrap());
        assert!(ids.iter().all(|id| id.len() == 32), "{ids:?}");
        let distinct: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(distinct.len(), ids.len(), "{ids:?}");
        migrated.enable_search_log().unwrap();
        migrated_file.enable_search_log().unwrap();
        let daemon_mem = VaporStore::open_in_memory_with_search_log("h").unwrap();
        let daemon_file = VaporStore::open_with_search_log(&dir.join("daemon.db"), "h").unwrap();
        assert_eq!(contents(&daemon_mem), contents(&migrated));
        assert_eq!(contents(&daemon_file), contents(&migrated_file));
        // The main database copy does not include attached databases or
        // TEMP triggers. Compare those separately and exercise the trigger.
        let witness = |store: &VaporStore| {
            let db = store.inner.lock().unwrap();
            let conn = &db.conn;
            let schema = conn
                .query(
                    "SELECT name,sql FROM view_witness.sqlite_schema
                 UNION ALL SELECT name,sql FROM temp.sqlite_schema
                 WHERE name='vapor_session_view_witness' ORDER BY name",
                    &[],
                )
                .unwrap();
            assert_eq!(
                conn.query("PRAGMA view_witness.application_id", &[])
                    .unwrap()[0]
                    .get_i64(0),
                1448302130
            );
            let stamp = || {
                conn.query(
                "SELECT e.stamp FROM _vapor_view_epoch e JOIN view_witness.session_view_witness_v1 w
                 ON w.slot=e.slot AND w.stamp=e.stamp WHERE e.slot=1", &[],
            ).unwrap()[0].get_string(0)
            };
            let before = stamp();
            conn.exec_batch(
                "UPDATE _vapor_view_epoch SET stamp=lower(hex(randomblob(16))) WHERE slot=1;",
            )
            .unwrap();
            assert_ne!(before, stamp());
            schema
        };
        let original = witness(&migrated);
        assert_eq!(witness(&copied), original);
        assert_eq!(witness(&daemon_mem), original);
        let tokens = [&migrated, &migrated_file, &daemon_mem, &daemon_file]
            .map(|store| store.search_log_bounds(None).unwrap().token);
        assert!(tokens.iter().all(|t| t.len() == 32), "{tokens:?}");
        assert_eq!(
            tokens
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            tokens.len(),
            "{tokens:?}"
        );
        drop((migrated_file, copied_file, daemon_file));
        let _ = std::fs::remove_dir_all(&dir);
    }
    use std::time::Duration;
    use vapor_proto::{ProviderKind, TaskOrigin, TaskState};

    #[test]
    fn forum_claim_stays_with_one_project_and_holder() {
        let db = VaporStore::open_in_memory("claims").unwrap();
        let claim = |project: &str, holder: &str| {
            db.forum_claim_task(project, "work", "Review", holder, &[], &[], 1)
        };
        let a = claim("sample", "run-a").unwrap();
        assert!(claim("foreign", "run-a").is_err());
        assert!(claim("sample", "other").is_err());
        assert_eq!(db.forum_snapshot("sample").unwrap().tasks[0], a.task);
        let current = db
            .forum_update_claim(&a.task, "new title", &["src".into()], &[], 2)
            .unwrap();
        assert!(db.forum_release_claim(&a.task, 3).is_err());
        let mut foreign = current.task.clone();
        foreign.project = "elsewhere".into();
        assert!(db.forum_release_claim(&foreign, 3).is_err());
        let released = db.forum_release_claim(&current.task, 4).unwrap();
        assert_eq!(released.status, "ready");
        let reclaimed = claim("sample", "other").unwrap();
        assert!(reclaimed.task.fence > released.fence);
        assert!(
            db.forum_update_claim(&a.task, "stale", &[], &[], 5)
                .is_err()
        );
        assert_eq!(reclaimed.task, claim("sample", "other").unwrap().task);
        let remote = serde_json::json!({"serverSeq":1,"namespace":"plugin:forum","table":"tasks","pk":"work","op":"upsert",
            "hlc":HlcStamp::format(20000,0,"000000000000000a"),"fence":100,
            "envelope":{"id":"work","project":"foreign","title":"Misplaced","status":"claimed","fence":100,"assignee":"intruder","updated_at_secs":20}});
        db.apply_remote_changes(&[serde_json::from_value(remote).unwrap()], 1)
            .unwrap();
        assert_eq!(
            db.forum_snapshot("sample").unwrap().tasks[0],
            reclaimed.task
        );
        assert!(db.forum_snapshot("foreign").unwrap().tasks.is_empty());
    }

    #[test]
    fn mission_forum_legacy_remote_dependencies_use_persisted_envelope() {
        let db = VaporStore::open_in_memory("legacy").unwrap();
        db.forum_claim_task(
            "p",
            "legacy",
            "Legacy task",
            "a",
            &[],
            &["upstream".into()],
            1,
        )
        .unwrap();
        // Earlier clients persisted the replicated envelope without refreshing the projection.
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute(
                "DELETE FROM plugin_forum__task_deps WHERE task_id='legacy'",
                &[],
            )
            .unwrap();
        assert_eq!(
            db.forum_snapshot("p").unwrap().tasks[0].depends_on,
            ["upstream"]
        );
    }

    #[test]
    fn mission_forum_dependencies_survive_remote_projection() {
        let db = VaporStore::open_in_memory("replica").unwrap();
        let row = serde_json::json!({
            "serverSeq":1,"namespace":"plugin:forum","table":"tasks","pk":"work","op":"upsert",
            "hlc":HlcStamp::format(1000,0,"000000000000000a"),"fence":1,
            "envelope":{"id":"work","project":"p","title":"Next","status":"claimed","fence":1,"depends_on":["earlier"],"updated_at_secs":1}
        });
        db.apply_remote_changes(&[serde_json::from_value(row).unwrap()], 1)
            .unwrap();
        assert_eq!(
            db.forum_snapshot("p").unwrap().tasks[0].depends_on,
            ["earlier"]
        );
    }

    #[test]
    fn mission_forum_brief_retains_active_decisions_beyond_display_window() {
        let db = VaporStore::open_in_memory("local").unwrap();
        db.forum_decide(
            "p",
            "governing decision",
            "判断".repeat(150).as_str(),
            ForumDecisionStatus::Kept,
            "owner",
            1,
        )
        .unwrap();
        for i in 2..104 {
            db.forum_decide(
                "p",
                "proposal",
                "discuss",
                ForumDecisionStatus::Proposed,
                "agent",
                i,
            )
            .unwrap();
        }
        let prime = db.forum_prime("p", 64).unwrap();
        assert!(prime.markdown.contains("governing decision"));
        assert!(prime.estimated_tokens <= 64);
    }

    #[test]
    fn imported_media_stays_local_and_is_found_using_its_model_vector() {
        let db = VaporStore::open_in_memory("device").unwrap();
        let vector = [17; 256];
        let bits = [255; 32];
        for title in ["initial.png", "renamed.png"] {
            db.index_local_media("sample", "image", "design", title, &vector, &bits)
                .unwrap();
        }
        assert!(db.pending_embeddings(None, 8).unwrap().is_empty());
        assert_eq!(db.outbox_len().unwrap(), 0);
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

    #[test]
    fn history_filters_full_rows_previews_and_continuations_by_durable_host_origin() {
        let db = VaporStore::open_in_memory("mac-a").unwrap();
        let mut owned = sample_task("a-new", "owned", 10);
        owned.host_id = Some(vapor_proto::HostId("mac-a".into()));
        db.upsert_task(&owned).unwrap();
        db.upsert_task(&sample_task("legacy-a", "old local", 8))
            .unwrap();
        let mut foreign = sample_task("b-large", "foreign", 11);
        foreign.host_id = Some(vapor_proto::HostId("mac-b".into()));
        db.upsert_task(&foreign).unwrap();
        // Opaque facets trigger the bounded preview without changing the real index.
        {
            let db = db.inner.lock().unwrap();
            db.conn.execute("UPDATE core_tasks SET facets_json=json_object('opaque',?1) WHERE id IN ('a-new','b-large')", &[SqlVal::from("x".repeat(100_000))]).unwrap();
        }
        let legacy_b = sample_task("legacy-b", "foreign legacy", 12);
        let stamp = HlcStamp::format(1000, 0, &hlc::normalize_device_hex16("mac-b"));
        let change: SyncChange = serde_json::from_value(serde_json::json!({
            "serverSeq":1,"namespace":"core","table":"core_tasks","pk":legacy_b.id,"op":"upsert",
            "hlc":stamp,"envelope":legacy_b
        }))
        .unwrap();
        db.apply_remote_changes(&[change], 1).unwrap();
        let own = db
            .task_history("mac-a", true, None, 1, &[], |_| true)
            .unwrap();
        assert_eq!(own.preview_ids, ["a-new"]);
        assert_eq!(own.tasks[0]["host_id"], "mac-a");
        assert_eq!(own.next_cursor.as_ref().unwrap().id, "a-new");
        let end = db
            .task_history("mac-a", true, own.next_cursor.as_ref(), 1, &[], |_| true)
            .unwrap();
        assert_eq!(end.tasks[0]["id"], "legacy-a");
        assert!(end.next_cursor.is_none());
        let mobile = db
            .task_history("mac-a", false, None, 10, &[], |_| true)
            .unwrap();
        assert_eq!(mobile.tasks.len(), 1);
        let other = db
            .task_history("mac-b", true, None, 10, &[], |_| true)
            .unwrap();
        assert_eq!(other.preview_ids, ["b-large"]);
        assert_eq!(other.tasks.len(), 1);
        assert!(other.next_cursor.is_none());
    }

    #[test]
    fn older_unicode_identifiers_survive_history_continuations() {
        let db = VaporStore::open_in_memory("historical-id").unwrap();
        let long = "界".repeat(500);
        db.upsert_task(&sample_task(&long, "old host session", 200))
            .unwrap();
        db.upsert_task(&sample_task("other", "older", 100)).unwrap();
        let first = db
            .task_history("historical-id", true, None, 1, &[], |_| true)
            .unwrap();
        let cursor = first.next_cursor.unwrap();
        assert_eq!(cursor.id, long);
        let next = db
            .task_history("historical-id", true, Some(&cursor), 1, &[], |_| true)
            .unwrap();
        assert_eq!(next.tasks[0]["id"], "other");
    }

    #[test]
    fn history_admits_bounded_source_bytes_across_large_nonmatching_rows() {
        let db = VaporStore::open_in_memory("history-source").unwrap();
        for n in 0..20 {
            let row = sample_task(
                &format!("session-{n:02}"),
                if n == 1 { "needle" } else { "ordinary" },
                n,
            );
            db.upsert_task(&row).unwrap();
            // Model existing opaque plugin facets without paying to sync/index a multi-MiB test
            // fixture. Ordinary tasks and their actual search-document projections are created above.
            let facet = if n % 3 == 0 { 192 * 1024 } else { 80 * 1024 };
            db.inner
                .lock()
                .unwrap()
                .conn
                .execute(
                    "UPDATE core_tasks SET facets_json=json_object('payload',?2) WHERE id=?1",
                    &[SqlVal::from(row.id), SqlVal::from("x".repeat(facet))],
                )
                .unwrap();
        }
        let terms = vec!["needle".into()];
        let first = db
            .task_history("history-source", true, None, 25, &terms, |t| {
                t.title == "needle"
            })
            .unwrap();
        assert!(first.tasks.is_empty());
        let cursor = first
            .next_cursor
            .expect("source cap reached before exhausting all rows");
        let second = db
            .task_history("history-source", true, Some(&cursor), 25, &terms, |t| {
                t.title == "needle"
            })
            .unwrap();
        assert_eq!(second.tasks[0]["id"], "session-01");
        assert!(second.next_cursor.is_none());
    }

    #[test]
    fn large_history_preview_preserves_durable_prompt_and_next_page() {
        let db = VaporStore::open_in_memory("large-history").unwrap();
        let mut huge = sample_task("long", "long", 200);
        huge.prompt = "界".repeat(200_000);
        db.upsert_task(&huge).unwrap();
        db.upsert_task(&sample_task("ordinary", "old", 100))
            .unwrap();
        let page = db
            .task_history("large-history", true, None, 1, &[], |_| true)
            .unwrap();
        assert_eq!(page.preview_ids, ["long"]);
        assert!(serde_json::to_vec(&page).unwrap().len() <= 512 * 1024);
        assert_eq!(db.get_task("long").unwrap().unwrap().prompt, huge.prompt);
        let next = db
            .task_history(
                "large-history",
                true,
                page.next_cursor.as_ref(),
                1,
                &[],
                |_| true,
            )
            .unwrap();
        assert_eq!(next.tasks[0]["id"], "ordinary");
    }

    #[test]
    fn history_pages_past_live_cap_with_ties_removals_search_and_resume() {
        let db = VaporStore::open_in_memory("history").unwrap();
        for n in 0..141 {
            db.upsert_task(&sample_task(
                &format!("session-{n:03}"),
                if n == 2 { "needle" } else { "ordinary" },
                100 + n / 100,
            ))
            .unwrap();
        }
        db.remove_task("session-128", 105).unwrap();
        let mut ids = Vec::new();
        let mut cursor = None;
        loop {
            let page = db
                .task_history("history", true, cursor.as_ref(), 19, &[], |_| true)
                .unwrap();
            ids.extend(
                page.tasks
                    .into_iter()
                    .map(|t| t["id"].as_str().unwrap().to_owned()),
            );
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(ids.len(), 140);
        assert_eq!(ids.first().unwrap(), "session-140");
        assert_eq!(ids.last().unwrap(), "session-000");
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            140
        );
        assert!(!ids.iter().any(|id| id == "session-128"));
        let first = db
            .task_history("history", true, None, 2, &[], |t| t.title == "needle")
            .unwrap();
        assert!(first.tasks.is_empty());
        let next = db
            .task_history("history", true, first.next_cursor.as_ref(), 2, &[], |t| {
                t.title == "needle"
            })
            .unwrap();
        assert_eq!(next.tasks[0]["id"], "session-002");
        assert!(next.next_cursor.is_none());
    }

    // spec[verify forum.compat.v1-routes]
    #[test]
    fn a_forum_reply_must_match_the_supplied_project_before_writing() {
        let db = VaporStore::open_in_memory("forum-destinations").unwrap();
        let (thread, _) = db
            .forum_post("café", None, "Title", "A", "First", 1)
            .unwrap();
        let before = db.outbox_len().unwrap();
        for wrong in ["elsewhere", "cafe\u{301}", " café", "*", " "] {
            let result = db.forum_post(wrong, Some(&thread.id), "", "B", "Reply", 2);
            assert_eq!(result.unwrap_err(), "thread not found");
            let saved = db.forum_snapshot("café").unwrap();
            assert_eq!(saved.posts.len(), 1);
            assert_eq!(saved.threads[0].updated_at_secs, 1);
            assert_eq!(db.outbox_len().unwrap(), before);
        }
        for project in ["café", ""] {
            let (_, reply) = db
                .forum_post(project, Some(&thread.id), "", "B", "Reply", 3)
                .unwrap();
            assert_eq!(reply.project, "café");
            assert_eq!(reply.thread_id, thread.id);
        }
        assert_eq!(db.forum_snapshot("café").unwrap().posts.len(), 3);
    }

    #[test]
    fn deferring_a_row_suspends_sync_until_a_replacement_is_available() {
        let db = VaporStore::open_in_memory("hold").unwrap();
        let (thread, _) = db
            .forum_post("project", None, "thread", "author", "body", 1)
            .unwrap();
        for op in db.pending_outbox_ops(2).unwrap() {
            db.defer_oversize_op(op.local_seq).unwrap();
        }
        assert_eq!(db.outbox_len().unwrap(), 2);
        assert!(!db.has_sendable_ops().unwrap());
        db.forum_post(
            "project",
            Some(&thread.id),
            "thread",
            "author",
            "another post",
            2,
        )
        .unwrap();
        assert!(db.has_sendable_ops().unwrap());
        assert!(
            db.pending_outbox_ops(2)
                .unwrap()
                .iter()
                .all(|op| op.local_seq > 2)
        );
    }

    #[test]
    fn opaque_rows_survive_reopen_and_forum_edits_merge_by_field() {
        let dir = crate::TestDir::new("vapor-opaque");
        let temp = dir.join("opaque.db");
        let foreign: HlcStamp = HlcStamp("20000000000000001-0000000000000002".into());
        let mut incoming = SyncChange {
            server_seq: 1,
            namespace: "plugin:future".into(),
            table: "records".into(),
            pk: "p".into(),
            op: "upsert".into(),
            hlc: HlcStamp("10000000000000001-0000000000000002".into()),
            fence: 0,
            changed_cols: vec![],
            col_hlcs: BTreeMap::from([("body".into(), foreign.clone())]),
            envelope: serde_json::json!({"body":"retained"}),
            device_id: None,
        };
        {
            let db = VaporStore::open(&temp, "demo").unwrap();
            db.apply_remote_changes(std::slice::from_ref(&incoming), 1)
                .unwrap();
        }
        let db = VaporStore::open(&temp, "demo").unwrap();
        {
            let g = db.inner.lock().unwrap();
            let rows = g
                .conn
                .query(
                    "SELECT envelope_json,col_hlcs FROM _vapor_sync_envelopes WHERE pk='p'",
                    &[],
                )
                .unwrap();
            assert_eq!(rows[0].get_string(0), r#"{"body":"retained"}"#);
            assert!(rows[0].get_string(1).contains(foreign.as_str()));
        }
        let (thread, _) = db
            .forum_post("project", None, "Original", "author", "body", 1)
            .unwrap();
        let before = db
            .pending_outbox_ops(2)
            .unwrap()
            .into_iter()
            .find(|o| o.table == "threads")
            .unwrap();
        incoming.namespace = "plugin:forum".into();
        incoming.table = "threads".into();
        incoming.pk = thread.id;
        incoming.server_seq = 2;
        incoming.envelope = before.envelope.clone();
        incoming.envelope["title"] = "Renamed remotely".into();
        incoming.envelope["status"] = "obsolete".into();
        incoming.col_hlcs = serde_json::from_value(before.envelope["_col_hlcs"].clone()).unwrap();
        incoming.col_hlcs.insert("title".into(), foreign);
        incoming.col_hlcs.insert(
            "status".into(),
            HlcStamp("00000000000000000-0000000000000001".into()),
        );
        db.apply_remote_changes(&[incoming], 2).unwrap();
        let row = &db.forum_snapshot("project").unwrap().threads[0];
        assert_eq!(row.title, "Renamed remotely");
        assert_eq!(row.status, before.envelope["status"]);
    }

    #[test]
    fn upgrading_an_existing_forum_trigger_writes_clock_objects_in_place() {
        let conn = SqliteConn::open_in_memory().unwrap();
        conn.exec_batch(SCHEMA_SQL).unwrap();
        conn.exec_batch(
            "CREATE TRIGGER trg_forum_change_clocks AFTER INSERT ON _vapor_outbox
             WHEN NEW.namespace='plugin:forum' AND NEW.op='upsert' BEGIN
             UPDATE _vapor_outbox SET envelope_json=json_set(NEW.envelope_json,'$._col_hlcs','{}')
             WHERE local_seq=NEW.local_seq; END;",
        )
        .unwrap();
        let store = VaporStore::from_conn(conn, "upgrade").unwrap();
        store
            .forum_post("project", None, "Thread", "author", "post", 1)
            .unwrap();
        let guard = store.inner.lock().unwrap();
        let rows = guard
            .conn
            .query(
                "SELECT json_type(envelope_json,'$._col_hlcs') FROM _vapor_outbox
             WHERE namespace='plugin:forum' AND table_name='threads'",
                &[],
            )
            .unwrap();
        assert_eq!(rows[0].get_string(0), "object");
    }

    #[test]
    fn queued_forum_field_clocks_from_an_older_trigger_remain_objects_on_the_wire() {
        let db = VaporStore::open_in_memory("legacy").unwrap();
        db.forum_post("project", None, "Thread", "author", "body", 1)
            .unwrap();
        let clocks = r#"{"title":"20000000000000001-0000000000000002"}"#;
        let guard = db.inner.lock().unwrap();
        guard
            .conn
            .execute(
                "UPDATE _vapor_outbox SET envelope_json=json_set(envelope_json,'$._col_hlcs',?1)
             WHERE namespace='plugin:forum' AND table_name='threads'",
                &[SqlVal::from(clocks)],
            )
            .unwrap();
        drop(guard);
        let thread = db
            .pending_outbox_ops(10)
            .unwrap()
            .into_iter()
            .find(|op| op.table == "threads")
            .unwrap();
        assert_eq!(
            thread.envelope["_col_hlcs"],
            serde_json::from_str::<Value>(clocks).unwrap()
        );
    }

    #[test]
    fn independent_writers_share_clock_and_ack_cannot_remove_newer_row() {
        let dir = crate::TestDir::new("vapor-clock");
        let path = dir.join("clock.db");
        let db = VaporStore::open(&path, "same-host").unwrap();
        let second = VaporStore::open(&path, "same-host").unwrap();
        let first = db.next_hlc(10_000).unwrap();
        assert!(second.next_hlc(10).unwrap() > first);
        let mut task = sample_task("local", "old", 1);
        db.upsert_task(&task).unwrap();
        let old = db.pending_outbox_ops(1).unwrap().remove(0);
        task.title = "new".into();
        second.upsert_task(&task).unwrap();
        assert_eq!(db.ack_pushed_ops(old.local_seq).unwrap(), 0);
        let new = second.pending_outbox_ops(1).unwrap().remove(0);
        assert!(new.hlc > old.hlc);
        // The title is sent as the neutral title, at the newer stamp.
        assert!(new.changed_cols.contains_key("title"));
    }

    #[test]
    fn fifty_rapid_updates_collapse_into_one_outbox_row_and_retain_over_100_tasks() {
        let store = VaporStore::open_in_memory("mac-studio-01").unwrap();

        // 150 distinct tasks must ALL survive (no 100-task amnesia!).
        for i in 0..150 {
            let t = sample_task(&format!("task-{i:03}"), &format!("Task {i}"), 1000 + i);
            store.upsert_task(&t).unwrap();
        }
        assert_eq!(store.list_tasks().unwrap().len(), 150);
        assert_eq!(store.outbox_len().unwrap(), 150);

        // Now hammer task-000 with 50 rapid local updates (including inline secret scrubbing check!).
        for step in 0..50 {
            let mut t = sample_task("task-000", &format!("Refined {step}"), 2000 + step);
            t.headline = format!("Using key sk-ant-api03-secretsecretsecret123456 on step {step}");
            // Session text is sent empty; the scrub covers what is sent, such as the
            // facets that leave whole.
            t.facets.insert(
                "vapor.mission".into(),
                serde_json::json!({"step": step, "note": t.headline, "dir": t.cwd}),
            );
            store.upsert_task(&t).unwrap();
        }

        // Still exactly 150 outbox entries (task-000 collapsed 51 writes -> 1 row!).
        assert_eq!(store.outbox_len().unwrap(), 150);
        let ops = store.pending_outbox_ops(200).unwrap();
        let last = ops.last().unwrap();
        assert_eq!(last.pk, "task-000");
        assert!(last.changed_cols.contains_key("title"));
        assert!(last.changed_cols.contains_key("facets"));
        let env_str = last.envelope.to_string();
        assert!(
            !env_str.contains("sk-ant-api03-"),
            "outbound outbox envelope leaked secret: {env_str}"
        );
        assert!(env_str.contains("[REDACTED]"));
        assert!(!env_str.contains("/Users/dev/"));
        assert_eq!(last.envelope["cwd"], "");
        assert_eq!(
            last.envelope["facets"]["vapor.mission"]["dir"],
            "~/src/vapor"
        );
        assert_eq!(
            store.get_task("task-000").unwrap().unwrap().cwd,
            "/Users/dev/src/vapor"
        );
    }

    #[test]
    fn older_client_keeps_unknown_fields_when_editing_a_newer_snapshot() {
        let db = VaporStore::open_in_memory("second-device").unwrap();
        let task = sample_task("cross-version", "Remote", 1);
        let mut envelope = serde_json::to_value(&task).unwrap();
        envelope["future_layout"] = serde_json::json!({"panes":3});
        let change: SyncChange = serde_json::from_value(serde_json::json!({
            "serverSeq":1,"namespace":"core","table":"core_tasks","pk":task.id,"op":"upsert",
            "hlc":"17000000000000000-0000000000000001","envelope":envelope
        }))
        .unwrap();
        db.apply_remote_changes(&[change], 1).unwrap();
        let mut edit = db.get_task("cross-version").unwrap().unwrap();
        edit.title = "Edited locally".into();
        db.upsert_task(&edit).unwrap();
        let op = db.pending_outbox_ops(1).unwrap().remove(0);
        assert_eq!(op.envelope["future_layout"]["panes"], 3);
        assert!(!op.changed_cols.contains_key("future_layout"));
    }

    #[test]
    fn field_level_hlc_lww_and_max_fence_resolve_concurrent_remote_changes() {
        let store_a = VaporStore::open_in_memory("aaaa0000aaaa0000").unwrap();
        let base = sample_task("task-sync", "Initial title", 1000);
        store_a.upsert_task_fenced(&base, 2, 1_000_000).unwrap();
        let initial_ops = store_a.pending_outbox_ops(10).unwrap();
        store_a.ack_pushed_ops(initial_ops[0].local_seq).unwrap();
        assert_eq!(store_a.outbox_len().unwrap(), 0);

        // Remote device updates `model` with newer HLC, while trying to overwrite `state` with stale fence=1.
        let mut remote_env = serde_json::to_value(&base).unwrap();
        remote_env["model"] = serde_json::json!("Remote finished check");
        remote_env["state"] = serde_json::json!("exited");
        let report = store_a
            .apply_remote_changes(
                &[SyncChange {
                    server_seq: 55,
                    namespace: "core".into(),
                    table: "core_tasks".into(),
                    pk: "task-sync".into(),
                    op: "upsert".into(),
                    hlc: HlcStamp::format(2_000_000, 0, "bbbb1111bbbb1111"),
                    fence: 1, // Stale fence (< 2) for fenced `state` column!
                    changed_cols: vec!["model".into(), "state".into()],
                    col_hlcs: BTreeMap::new(),
                    envelope: remote_env,
                    device_id: Some("bbbb1111bbbb1111".into()),
                }],
                2_000_005,
            )
            .unwrap();

        assert_eq!(report.applied_rows, 1);
        assert_eq!(report.skipped_stale_fields, 1);
        assert_eq!(store_a.sync_watermark_seq().unwrap(), 55);
        // Remote changes must NEVER re-enter local _vapor_outbox!
        assert_eq!(store_a.outbox_len().unwrap(), 0);

        let merged = store_a.get_task("task-sync").unwrap().unwrap();
        assert_eq!(merged.model.as_deref(), Some("Remote finished check"));
        assert_eq!(merged.state, TaskState::Working); // Protected by fence=2!
        assert_eq!(merged.title, "Initial title");
    }

    #[test]
    fn forum_promote_decision_blobs_plugins_and_gc() {
        let store = VaporStore::open_in_memory("dev0123456789abc").unwrap();

        // Forum post + owner question -> one-action answer & promote to kept decision!
        let (_thr, _post) = store
            .forum_post(
                "vapor",
                None,
                "SQLite sync storage strategy",
                "agent-1",
                "Exploring WAL triggers and outbox compaction for D1 sync",
                100,
            )
            .unwrap();
        let q = store
            .forum_ask_question(
                "vapor",
                ForumQuestionAudience::Owner,
                "agent-2",
                "SQLite sync storage strategy for embeddings?",
                105,
            )
            .unwrap();
        assert_eq!(
            store
                .forum_snapshot("vapor")
                .unwrap()
                .unanswered_owner_questions,
            1
        );

        let (_answered, promoted) = store
            .forum_answer_question(
                &q.id,
                "owner",
                "Keep FTS5 and int8 embeddings 100% local in SQLite; never sync shadow FTS5 tables to D1.",
                true,
                110,
            )
            .unwrap();
        let decision = promoted.expect("promoted kept decision");
        assert_eq!(decision.status, ForumDecisionStatus::Kept);
        assert_eq!(
            store
                .forum_snapshot("vapor")
                .unwrap()
                .unanswered_owner_questions,
            0
        );

        // Fenced claim + overlap check.
        let claim1 = store
            .forum_claim_task(
                "vapor",
                "ft-1",
                "Wire SQLite store",
                "worker-b",
                &["crates/vapor-store".into()],
                &[],
                112,
            )
            .unwrap();
        assert_eq!(claim1.task.fence, 1);
        assert!(claim1.overlapping_tasks.is_empty());

        let claim2 = store
            .forum_claim_task(
                "vapor",
                "ft-2",
                "Edit store vectors",
                "worker-c",
                &["crates/vapor-store/src/vectors.rs".into()],
                &[],
                113,
            )
            .unwrap();
        assert_eq!(claim2.overlapping_tasks, vec!["ft-1".to_string()]);

        // Prime context respects token cap and surfaces kept decisions.
        let prime = store.forum_prime("vapor", 180).unwrap();
        assert!(prime.estimated_tokens <= 185);
        assert!(prime.markdown.contains("Kept Decisions"));

        // Blobs + stepped GC.
        let sha = store.put_blob("image/png", b"\x89PNG-mock", 120).unwrap();
        assert_eq!(store.get_blob(&sha).unwrap().unwrap().bytes, 9);
        store.release_blob(&sha).unwrap();
        let gc = store
            .gc_step(999_999, 200, Duration::from_millis(20))
            .unwrap();
        assert_eq!(gc.pruned_blobs, 1);
        assert!(store.get_blob(&sha).unwrap().is_none());

        // Ed25519 signed plugin install + permission diff gating.
        let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
        let ts_src = "export default definePlugin({ id: 'test' });";
        let perms_v1 = PluginPermissions {
            storage: false,
            ui_slots: vec!["session.row.badges".into()],
            ..Default::default()
        };
        let sig_hex =
            sign_plugin_bundle(&pkcs8, "acme/lens", "0.1.0", ts_src.as_bytes(), &perms_v1).unwrap();
        assert!(
            verify_plugin_bundle_ed25519(
                &pub_hex,
                &sig_hex,
                "acme/lens",
                "0.1.0",
                ts_src.as_bytes(),
                &PluginPermissions::default()
            )
            .is_err()
        );
        assert!(
            store
                .install_signed_plugin(
                    "acme/lens",
                    "0.1.0",
                    &pub_hex,
                    &sig_hex,
                    ts_src,
                    &perms_v1,
                    false,
                    130,
                )
                .is_err(),
            "unapproved new scope must require approval"
        );
        let (_, diff_v1) = store
            .install_signed_plugin(
                "acme/lens",
                "0.1.0",
                &pub_hex,
                &sig_hex,
                ts_src,
                &perms_v1,
                true,
                130,
            )
            .unwrap();
        assert!(diff_v1.requires_approval());

        // Upgrading with identical scopes requires zero re-approval!
        let sig_v2 =
            sign_plugin_bundle(&pkcs8, "acme/lens", "0.1.1", ts_src.as_bytes(), &perms_v1).unwrap();
        let (_, diff_v2) = store
            .install_signed_plugin(
                "acme/lens",
                "0.1.1",
                &pub_hex,
                &sig_v2,
                ts_src,
                &perms_v1,
                false,
                135,
            )
            .unwrap();
        assert!(!diff_v2.requires_approval());
    }
}
