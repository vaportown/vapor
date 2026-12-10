// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The static builds give SQLite mimalloc before its first connection.
//! Its own test binary, so no other test can start SQLite first. CI runs it on both static
//! targets twice: as shipped, and with `test-template`, which adds the test builds' switch
//! for SQLite's memory statistics to the same one-time configuration.
#![cfg(target_env = "musl")]

use rusqlite::ffi;
use vapor_os::rusqlite;
use vapor_store::sqlite_alloc::{MI_OPTION_ARENA_EAGER_COMMIT, MIMALLOC_VERSION};
use vapor_store::sqlite_ffi::{SqlVal, SqliteConn};

#[test]
fn sqlite_allocates_through_mimalloc_from_the_first_connection() {
    let conn = SqliteConn::open_in_memory().unwrap();
    assert_eq!(vapor_store::sqlite_alloc::install(), ffi::SQLITE_OK);
    // Arena memory is committed as it is used.
    assert_eq!(
        unsafe { libmimalloc_sys::mi_option_get(MI_OPTION_ARENA_EAGER_COMMIT) },
        0
    );
    unsafe {
        let p = ffi::sqlite3_malloc(1000);
        assert!(!p.is_null());
        assert!(libmimalloc_sys::mi_is_in_heap_region(p.cast()));
        assert!(ffi::sqlite3_msize(p) >= 1000);
        let p = ffi::sqlite3_realloc(p, 100_000);
        assert!(libmimalloc_sys::mi_is_in_heap_region(p.cast()));
        ffi::sqlite3_free(p);
    }
    // SQLite works on the new allocator, including full-text search.
    conn.exec_batch(
        "CREATE VIRTUAL TABLE t USING fts5(body); INSERT INTO t VALUES ('static builds allocate');",
    )
    .unwrap();
    let rows = conn
        .query(
            "SELECT count(*) FROM t WHERE t MATCH ?1",
            &[SqlVal::from("allocate")],
        )
        .unwrap();
    assert_eq!(rows[0].get_i64(0), 1);
    // Test builds turn SQLite's memory statistics off in the same one-time configuration.
    let (mut used, mut high) = (0i64, 0i64);
    assert_eq!(
        unsafe { ffi::sqlite3_status64(ffi::SQLITE_STATUS_MEMORY_USED, &mut used, &mut high, 0) },
        ffi::SQLITE_OK
    );
    if cfg!(feature = "test-template") {
        assert_eq!(used, 0, "memory statistics are off in test builds");
    } else {
        assert!(used > 0, "memory statistics are on as shipped");
    }
}

#[test]
fn the_bundled_mimalloc_is_the_release_its_option_index_was_checked_against() {
    assert_eq!(
        unsafe { libmimalloc_sys::mi_version() },
        MIMALLOC_VERSION,
        "the bundled mimalloc changed: recheck MI_OPTION_ARENA_EAGER_COMMIT against its mimalloc.h, then update MIMALLOC_VERSION"
    );
}
