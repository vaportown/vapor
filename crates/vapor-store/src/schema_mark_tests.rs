// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! An open skips the scripts only on a store this build migrated whose schema nothing has
//! changed since.

use super::{AFTER, RUNS, mark};
use crate::{TestDir, VaporStore};

fn runs() -> usize {
    RUNS.with(|runs| runs.get())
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
fn new_stores_omit_home_views_and_upgrades_leave_saved_data_alone() {
    let dir = TestDir::new("vapor-schema-attachments");
    let path = dir.join("vapor.db");
    let (store, _) = open_counting(&path);
    assert!(!present(&store, "home_views"));
    exec(
        &store,
        "CREATE TABLE home_views(subject TEXT PRIMARY KEY, state TEXT NOT NULL, preview TEXT);
         INSERT INTO home_views VALUES('session/s', 'saved', 'previous');",
    );
    drop(store);
    for expected in [1, 0] {
        let (store, ran) = open_counting(&path);
        assert_eq!(ran, expected);
        let db = store.inner.lock().unwrap();
        let rows = db
            .conn
            .query(
                "SELECT state, preview FROM home_views WHERE subject='session/s'",
                &[],
            )
            .unwrap();
        assert_eq!(rows[0].get_string(0), "saved");
        assert_eq!(rows[0].get_string(1), "previous");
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
    let expected = mark(&store.inner.lock().unwrap().conn).unwrap();
    assert_eq!(recorded(&store), expected);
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
    AFTER.with(|sql| sql.set(Some("CREATE VIEW other_build AS SELECT 1;")));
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

#[path = "schema_scripts.rs"]
mod schema_scripts;

#[test]
fn packed_migrations_preserve_script_boundaries_and_the_schema_mark() {
    use schema_scripts::SCRIPTS;
    use sha2::{Digest, Sha256};
    let decoded = super::scripts().unwrap();
    assert!(decoded.split('\0').eq(SCRIPTS.iter().copied()));
    let mut source = SCRIPTS.concat();
    source.push_str(include_str!("automatic_summaries.sql"));
    assert_eq!(
        format!("{:x}", Sha256::digest(source)),
        env!("VAPOR_SCHEMA_DIGEST")
    );
}
