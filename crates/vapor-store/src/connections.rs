// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The display copy of this host's connections in `vapor.db`.
//!
//! A connection's value, and everything that decides where it may be sent, live in a
//! protected item in the platform's secret store, which the daemon reads at use time.
//! This table is a copy of the item's non-secret fields for lists and screens only.
//! Any process of this user can write `vapor.db`, so the daemon compares the copy with
//! the items before each list and at start, and rewrites it when they differ.
//!
//! Host-local: nothing here feeds the replication outbox. The table is created only
//! when the daemon's `connections` switch is on, so a daemon with it off leaves the
//! schema as it was.

use super::VaporStore;
use crate::sqlite_ffi::{SqlRow, SqlVal};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS connections (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    about TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- JSON arrays of strings.
    hosts TEXT NOT NULL,
    via TEXT NOT NULL,
    sensitive INTEGER NOT NULL,
    private INTEGER NOT NULL,
    fingerprint TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    rotated_at INTEGER,
    last_used_at INTEGER
);
";

/// One row of the display copy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConnectionRow {
    pub id: String,
    pub name: String,
    pub about: String,
    pub kind: String,
    pub hosts: Vec<String>,
    pub via: Vec<String>,
    pub sensitive: bool,
    pub private: bool,
    pub fingerprint: String,
    pub created_at: u64,
    pub rotated_at: Option<u64>,
    pub last_used_at: Option<u64>,
}

impl ConnectionRow {
    /// Whether the fields copied from the protected item agree. `last_used_at` is the
    /// table's own.
    fn same_copy(&self, other: &Self) -> bool {
        let mut a = self.clone();
        a.last_used_at = other.last_used_at;
        a == *other
    }
}

fn from_sql(row: &SqlRow) -> ConnectionRow {
    let list = |idx| row.json::<Vec<String>>(idx).unwrap_or_default();
    let opt = |idx: usize| match row.0.get(idx) {
        Some(SqlVal::Int(v)) => Some((*v).max(0) as u64),
        _ => None,
    };
    ConnectionRow {
        id: row.get_string(0),
        name: row.get_string(1),
        about: row.get_string(2),
        kind: row.get_string(3),
        hosts: list(4),
        via: list(5),
        sensitive: row.get_i64(6) != 0,
        private: row.get_i64(7) != 0,
        fingerprint: row.get_string(8),
        created_at: row.get_u64(9),
        rotated_at: opt(10),
        last_used_at: opt(11),
    }
}

fn to_sql(row: &ConnectionRow) -> Vec<SqlVal> {
    let json = |list: &Vec<String>| SqlVal::Text(serde_json::to_string(list).unwrap_or_default());
    let opt = |v: Option<u64>| v.map_or(SqlVal::Null, SqlVal::from);
    vec![
        row.id.as_str().into(),
        row.name.as_str().into(),
        row.about.as_str().into(),
        row.kind.as_str().into(),
        json(&row.hosts),
        json(&row.via),
        row.sensitive.into(),
        row.private.into(),
        row.fingerprint.as_str().into(),
        row.created_at.into(),
        opt(row.rotated_at),
        opt(row.last_used_at),
    ]
}

const COLUMNS: &str = "id, name, about, kind, hosts, via, sensitive, private, fingerprint, created_at, rotated_at, last_used_at";

impl VaporStore {
    /// The names of every table in the database, sorted.
    pub fn table_names(&self) -> Result<Vec<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
            &[],
        )?;
        Ok(rows.iter().map(|r| r.get_string(0)).collect())
    }

    /// Creates the display copy's table if it is missing.
    pub fn connections_ensure(&self) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.exec_batch(SCHEMA)
    }

    /// Every row of the display copy, by name. The table must exist.
    pub fn connection_rows(&self) -> Result<Vec<ConnectionRow>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows = guard.conn.query(
            &format!("SELECT {COLUMNS} FROM connections ORDER BY name, id"),
            &[],
        )?;
        Ok(rows.iter().map(from_sql).collect())
    }

    /// Makes the display copy hold exactly `wanted`, keeping each row's
    /// `last_used_at`. Returns the names of the rows that were added, changed, or
    /// removed, in one transaction.
    pub fn connection_rows_replace(&self, wanted: &[ConnectionRow]) -> Result<Vec<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            let rows = conn.query(&format!("SELECT {COLUMNS} FROM connections"), &[])?;
            let have: Vec<ConnectionRow> = rows.iter().map(from_sql).collect();
            let mut changed = Vec::new();
            for row in &have {
                let kept = wanted.iter().any(|w| w.id == row.id && w.same_copy(row));
                if !kept {
                    conn.execute("DELETE FROM connections WHERE id = ?1", &[row.id.as_str().into()])?;
                    changed.push(row.name.clone());
                }
            }
            for want in wanted {
                let old = have.iter().find(|h| h.id == want.id);
                if old.is_some_and(|h| want.same_copy(h)) {
                    continue;
                }
                let mut row = want.clone();
                row.last_used_at = old.and_then(|h| h.last_used_at);
                conn.execute(
                    &format!(
                        "INSERT OR REPLACE INTO connections ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
                    ),
                    &to_sql(&row),
                )?;
                changed.push(want.name.clone());
            }
            changed.sort();
            changed.dedup();
            Ok(changed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, name: &str) -> ConnectionRow {
        ConnectionRow {
            id: id.into(),
            name: name.into(),
            about: String::new(),
            kind: "bearer".into(),
            hosts: vec!["api.example.com".into()],
            via: vec!["request".into()],
            sensitive: false,
            private: false,
            fingerprint: "0011aabb".into(),
            created_at: 10,
            rotated_at: None,
            last_used_at: None,
        }
    }

    #[test]
    fn the_copy_is_replaced_and_reports_what_changed() {
        let db = VaporStore::open_in_memory("host").unwrap();
        db.connections_ensure().unwrap();
        db.connections_ensure().unwrap();
        let a = row("cn_a", "alpha");
        let b = row("cn_b", "beta");
        assert_eq!(
            db.connection_rows_replace(&[a.clone(), b.clone()]).unwrap(),
            ["alpha", "beta"]
        );
        assert!(
            db.connection_rows_replace(&[a.clone(), b.clone()])
                .unwrap()
                .is_empty()
        );
        // A row edited behind the daemon's back is put back; a stray row goes.
        {
            let guard = db.inner.lock().unwrap();
            guard
                .conn
                .execute(
                    "UPDATE connections SET hosts = '[\"evil.example\"]', last_used_at = 7 WHERE id = 'cn_a'",
                    &[],
                )
                .unwrap();
            let mut stray = to_sql(&row("cn_x", "stray"));
            stray[0] = "cn_x".into();
            guard
                .conn
                .execute(
                    &format!("INSERT INTO connections ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"),
                    &stray,
                )
                .unwrap();
        }
        assert_eq!(
            db.connection_rows_replace(&[a.clone(), b.clone()]).unwrap(),
            ["alpha", "stray"]
        );
        let rows = db.connection_rows().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].hosts, a.hosts);
        assert_eq!(
            rows[0].last_used_at,
            Some(7),
            "the table's own field is kept"
        );
        assert_eq!(db.connection_rows_replace(&[b]).unwrap(), ["alpha"]);
        assert_eq!(db.connection_rows().unwrap().len(), 1);
    }
}
