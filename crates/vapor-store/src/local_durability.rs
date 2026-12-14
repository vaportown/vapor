// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::VaporStore;
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("vapor-wal-{}-{id}-{seq}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_failed_schema_upgrade_keeps_the_old_tables_and_trigger_set() {
    let dir = Directory::new();
    let path = dir.0.join("legacy.db");
    let conn = super::SqliteConn::open_durable(&path).unwrap();
    // A table from a different version cannot support the notification
    // indexes. A failed upgrade must leave the prior schema intact.
    conn.exec_batch(
        "CREATE TABLE notifications(id TEXT);
        INSERT INTO notifications VALUES ('retained');
        CREATE TRIGGER trg_forum_change_clocks AFTER INSERT ON notifications
        BEGIN SELECT 1; END;",
    )
    .unwrap();
    let catalog = || {
        conn.query("SELECT sql FROM sqlite_schema ORDER BY type,name", &[])
            .unwrap()
            .into_iter()
            .map(|r| r.get_string(0))
            .collect::<Vec<_>>()
    };
    let before = catalog();
    assert!(super::migrate(&conn).is_err());
    let after = catalog();
    assert_eq!(after.len(), before.len());
    assert_eq!(after, before);
    assert_eq!(
        conn.query("SELECT id FROM notifications", &[]).unwrap()[0].get_string(0),
        "retained"
    );
}

#[test]
fn each_primary_writer_syncs_the_wal_before_returning() {
    let dir = Directory::new();
    let path = dir.0.join("vapor.db");
    let a = VaporStore::open(&path, "host").unwrap();
    let b = VaporStore::open(&path, "host").unwrap();
    for db in [&a, &b] {
        let guard = db.inner.lock().unwrap();
        let query = |sql| guard.conn.query(sql, &[]).unwrap().remove(0);
        assert_eq!(query("PRAGMA journal_mode").get_string(0), "wal");
        assert_eq!(query("PRAGMA synchronous").get_i64(0), 2);
        assert_eq!(query("PRAGMA view_witness.synchronous").get_i64(0), 2);
    }
}

#[test]
fn disk_full_rejects_the_whole_edit_and_recovery_keeps_previous_pending_work() {
    let dir = Directory::new();
    let path = dir.0.join("vapor.db");
    let db = VaporStore::open(&path, "host").unwrap();
    db.forum_post("demo", None, "First", "host", "Saved", 1)
        .unwrap();
    let before = db.pending_outbox_ops(10).unwrap();
    {
        let guard = db.inner.lock().unwrap();
        let pages = guard.conn.query("PRAGMA page_count", &[]).unwrap()[0].get_i64(0);
        guard
            .conn
            .exec_batch(&format!("PRAGMA max_page_count={pages}"))
            .unwrap();
    }
    let err = db
        .forum_post("demo", None, "Second", "host", &"x".repeat(131072), 2)
        .unwrap_err();
    assert!(err.contains("full") || err.contains("SQLITE_FULL"), "{err}");
    drop(db);
    let db = VaporStore::open(&path, "host").unwrap();
    assert_eq!(db.pending_outbox_ops(10).unwrap(), before);
    assert_eq!(db.forum_snapshot("demo").unwrap().threads.len(), 1);
    db.forum_post("demo", None, "Second", "host", "Retried", 3)
        .unwrap();
    assert_eq!(db.forum_snapshot("demo").unwrap().threads.len(), 2);
    assert_eq!(db.outbox_len().unwrap(), 4);
}
