// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
fn a_failed_upgrade_keeps_the_old_tables_and_triggers() {
    let dir = Directory::new();
    let path = dir.0.join("legacy.db");
    let conn = super::SqliteConn::open_durable(&path).unwrap();
    // A table from a different version cannot support the notification
    // indexes. A failed upgrade must leave the prior schema intact.
    conn.exec_batch(
        "CREATE TABLE notifications(id TEXT);
        INSERT INTO notifications VALUES ('retained');
        CREATE TRIGGER vapor_mission_mailbox_changed AFTER INSERT ON notifications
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
    assert!(super::schema::migrate(&conn).is_err());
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
    }
}

// [missions.recover] Restore can replace the file between inspecting it
// and opening SQLite. Refuse the replacement before configuring its WAL.
#[test]
fn a_worker_does_not_reconfigure_a_replacement_database() {
    use vapor_os::private_file::private_database;
    let dir = Directory::new();
    let path = dir.0.join("state.db");
    let replacement = dir.0.join("restored.db");
    drop(super::SqliteConn::open_durable(&path).unwrap());
    let identity = private_database(&path).unwrap();
    super::SqliteConn::seed_bytes_to_file(&replacement, b"retained").unwrap();
    fs::rename(&replacement, &path).unwrap();
    if identity.is_some() {
        assert!(super::SqliteConn::checked_file(&path, identity).is_err());
    }
    let mut perms = path.metadata().unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms).unwrap();
    assert!(super::SqliteConn::checked_file(&path, identity).is_err());
    assert!(path.metadata().unwrap().permissions().readonly());
    assert_eq!(fs::read(&path).unwrap(), b"retained");
}

// [missions.recover] A worker opens a second connection to check its mission.
// Only another process can tell whether that disturbed the daemon's file lock.
#[test]
fn a_worker_open_preserves_the_daemons_database_lock() {
    use std::process::{Command, exit};
    use vapor_os::rusqlite::ErrorCode;

    const CHILD: &str = "VAPOR_STORE_LOCK_TEST";
    const BUSY: i32 = 42;
    const EXCLUSIVE: i32 = 43;
    let thread = std::thread::current();
    let name = thread.name().unwrap();
    if std::env::var(CHILD).as_deref() == Ok(name) {
        let db = super::sqlite_ffi::open_raw_for_tests("worker.db").unwrap();
        db.busy_timeout(std::time::Duration::ZERO).unwrap();
        let result = db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;");
        let status = match result {
            Ok(()) => EXCLUSIVE,
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => BUSY,
            Err(e) => panic!("unexpected lock result: {e}"),
        };
        drop(db);
        exit(status);
    }

    let dir = Directory::new();
    let path = dir.0.join("worker.db");
    let daemon = super::SqliteConn::open_durable(&path).unwrap();
    daemon.exec_batch("CREATE TABLE sample(n INTEGER)").unwrap();
    let check = |expected| {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .current_dir(&dir.0)
            .env(CHILD, name)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    check(BUSY);
    drop(super::SqliteConn::open_file(&path).unwrap());
    check(BUSY);
    drop(daemon);
    check(EXCLUSIVE);
}

#[test]
fn a_full_disk_refuses_the_whole_change_and_keeps_what_was_there() {
    let dir = Directory::new();
    let path = dir.0.join("vapor.db");
    let db = VaporStore::open(&path, "host").unwrap();
    let mut task = super::tests::sample_task("kept", "First", 1);
    db.upsert_task(&task).unwrap();
    {
        let guard = db.lock();
        let pages = guard.conn.query("PRAGMA page_count", &[]).unwrap()[0].get_i64(0);
        guard
            .conn
            .exec_batch(&format!("PRAGMA max_page_count={pages}"))
            .unwrap();
    }
    task.title = "x".repeat(131_072);
    let err = db.upsert_task(&task).unwrap_err();
    assert!(err.contains("full"), "{err}");
    drop(db);
    let db = VaporStore::open(&path, "host").unwrap();
    assert_eq!(db.get_task("kept").unwrap().unwrap().title, "First");
    db.upsert_task(&task).unwrap();
    assert_eq!(db.get_task("kept").unwrap().unwrap().title, task.title);
}
