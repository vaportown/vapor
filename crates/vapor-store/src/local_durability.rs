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
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("vapor-wal-{}-{id}", std::process::id()));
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
