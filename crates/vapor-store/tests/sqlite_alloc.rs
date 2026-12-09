//! The static builds give SQLite mimalloc before its first connection.
//! Its own test binary, so no other test can start SQLite first.
#![cfg(target_env = "musl")]

use rusqlite::ffi;
use vapor_store::sqlite_ffi::{SqlVal, SqliteConn};

#[test]
fn sqlite_allocates_through_mimalloc_from_the_first_connection() {
    let conn = SqliteConn::open_in_memory().unwrap();
    assert_eq!(vapor_store::sqlite_alloc::install(), ffi::SQLITE_OK);
    // Arena memory is committed as it is used.
    assert_eq!(unsafe { libmimalloc_sys::mi_option_get(4) }, 0);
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
}
