// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An open skips the schema scripts only on a store this build migrated whose schema
//! nothing has changed since.

use crate::{AFTER_MIGRATION, SCHEMA_RUNS, TestDir, VaporStore, schema_mark};

fn runs() -> usize {
    SCHEMA_RUNS.with(|runs| runs.get())
}

/// Opens the store at `path` and returns how many times that ran the schema scripts.
fn open_counting(path: &std::path::Path) -> (VaporStore, usize) {
    let before = runs();
    let store = VaporStore::open(path, "host").unwrap();
    (store, runs() - before)
}

fn exec(store: &VaporStore, sql: &str) {
    store.inner.lock().unwrap().conn.exec_batch(sql).unwrap();
}

fn present(store: &VaporStore, name: &str) -> bool {
    !store
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT 1 FROM sqlite_schema WHERE name=?1",
            &[name.to_owned().into()],
        )
        .unwrap()
        .is_empty()
}

fn recorded(store: &VaporStore) -> String {
    let db = store.inner.lock().unwrap();
    db.conn
        .query(
            "SELECT value FROM _vapor_meta WHERE key='schema_build'",
            &[],
        )
        .unwrap()[0]
        .get_string(0)
}

#[test]
fn reopening_a_store_this_build_migrated_skips_the_schema_scripts() {
    let dir = TestDir::new("vapor-schema-current");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    store
        .upsert_task(&crate::tests::sample_task("kept", "Kept across reopen", 1))
        .unwrap();
    drop(store);
    for _ in 0..2 {
        let (store, ran) = open_counting(&path);
        assert_eq!(ran, 0);
        assert_eq!(store.list_tasks().unwrap().len(), 1);
    }
}

#[test]
fn a_schema_changed_after_migration_is_migrated_again() {
    let dir = TestDir::new("vapor-schema-changed");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    exec(&store, "DROP INDEX idx_core_tasks_updated;");
    drop(store);

    let (store, ran) = open_counting(&path);
    assert_eq!(ran, 1);
    assert!(present(&store, "idx_core_tasks_updated"));
    drop(store);
    assert_eq!(open_counting(&path).1, 0);
}

#[test]
fn a_store_another_build_migrated_is_migrated_again() {
    let dir = TestDir::new("vapor-schema-other-build");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    // Another build records its own sources beside the same schema cookie.
    exec(
        &store,
        "UPDATE _vapor_meta SET value='0.0.0-other:'||substr(value,instr(value,':')+1)
         WHERE key='schema_build';",
    );
    drop(store);

    let (store, ran) = open_counting(&path);
    assert_eq!(ran, 1);
    let mark = schema_mark(&store.inner.lock().unwrap().conn).unwrap();
    assert_eq!(recorded(&store), mark);
}

#[test]
fn a_daemon_store_with_its_search_log_skips_the_scripts_after_a_restart() {
    let dir = TestDir::new("vapor-schema-daemon");
    let path = dir.join("vapor.db");
    // What the daemon does at each start: open with the search log, then enable it.
    let start = || {
        let before = runs();
        let store = VaporStore::open_with_search_log(&path, "host").unwrap();
        store.enable_search_log().unwrap();
        runs() - before
    };
    start();
    // A real install has no test template to record the mark for it.
    let store = VaporStore::open(&path, "host").unwrap();
    exec(&store, "DELETE FROM _vapor_meta WHERE key='schema_build';");
    drop(store);
    assert_eq!(start(), 1);
    assert_eq!(start(), 0);
    assert_eq!(start(), 0);
}

#[test]
fn another_builds_change_right_after_a_migration_is_not_recorded_as_this_builds() {
    let dir = TestDir::new("vapor-schema-race");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    exec(&store, "DELETE FROM _vapor_meta WHERE key='schema_build';");
    drop(store);

    // Another build changes the schema after this open's migration commits and before
    // the open finishes.
    AFTER_MIGRATION.with(|sql| sql.set(Some("CREATE VIEW other_build AS SELECT 1;")));
    let (store, ran) = open_counting(&path);
    assert_eq!(ran, 1);
    assert!(present(&store, "other_build"));
    drop(store);
    assert_eq!(open_counting(&path).1, 1);
    assert_eq!(open_counting(&path).1, 0);
}

#[test]
fn a_store_without_a_mark_is_migrated_and_then_skips() {
    let dir = TestDir::new("vapor-schema-unmarked");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    // What a store from a build before the mark holds.
    exec(&store, "DELETE FROM _vapor_meta WHERE key='schema_build';");
    drop(store);

    assert_eq!(open_counting(&path).1, 1);
    assert_eq!(open_counting(&path).1, 0);
}

#[test]
fn a_journal_filled_after_migration_gets_its_guards_on_a_skipping_open() {
    let dir = TestDir::new("vapor-schema-journal");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    assert!(!present(&store, "idx_selection_listing"));
    // An older build writes a selection without installing the guards. A row is not
    // a schema change, so the next open skips the scripts.
    exec(
        &store,
        "INSERT INTO _vapor_selection_effects VALUES('host','request','{}','project','',
         'revision','task','incarnation','generation','wrapper',1,'destination','receipt',
         'prepared',1,NULL,NULL,NULL);",
    );
    drop(store);

    let (store, ran) = open_counting(&path);
    assert_eq!(ran, 0);
    assert!(present(&store, "idx_selection_listing"));
    drop(store);
    // Installing the guards changed the schema: the next open migrates once to record it.
    assert_eq!(open_counting(&path).1, 1);
    assert_eq!(open_counting(&path).1, 0);
}
