// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The trigger engine is gone. The tables stay, so the migration that completes them
//! stays too.

use crate::sqlite_ffi::SqliteConn;

/// Adds the `phase` column that `triggers.sql` does not make, to a database any build
/// wrote. Additive and idempotent.
pub(crate) fn migrate(conn: &SqliteConn) -> Result<(), String> {
    let has_phase = !conn
        .query(
            "SELECT 1 FROM pragma_table_info('trigger_firings') WHERE name = 'phase'",
            &[],
        )?
        .is_empty();
    if !has_phase {
        add_phase(conn)?;
    }
    Ok(())
}

/// Another process opening the same file may add the column first.
fn add_phase(conn: &SqliteConn) -> Result<(), String> {
    match conn.exec_batch("ALTER TABLE trigger_firings ADD COLUMN phase TEXT") {
        Err(err) if err.contains("duplicate column") => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VaporStore;

    // Opening a new database runs the migration after the schema. Without the column,
    // a build that still writes it fails.
    #[test]
    fn a_new_database_has_the_phase_column_and_migrating_again_is_fine() {
        let store = VaporStore::open_in_memory("host").unwrap();
        let guard = store.inner.lock().unwrap();
        guard
            .conn
            .query("SELECT phase FROM trigger_firings", &[])
            .unwrap();
        migrate(&guard.conn).unwrap();
        add_phase(&guard.conn).unwrap();
    }
}
