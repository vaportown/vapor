// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Launch receipts, which stop one request from starting two sessions, and the
//! local witness that keeps them when a database is restored.

use super::{SqliteConn, VaporStore, normalize_device_hex16};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use vapor_proto::{TaskOrigin, TaskRecord, TaskState};

/// Where the witness of this database is. One in memory has none.
pub(super) fn witness_path(conn: &SqliteConn) -> Result<Option<PathBuf>, String> {
    let database = conn
        .query("PRAGMA database_list", &[])?
        .into_iter()
        .find(|r| r.get_string(1) == "main")
        .ok_or("main database missing")?
        .get_string(2);
    Ok((!database.is_empty()).then(|| format!("{database}.session-views").into()))
}

/// Attaches the witness: a small database beside the main one that knows each request that
/// has started a session. The main one can be put back from a copy that is older than a
/// launch. The witness holds only digests, never a prompt or the name of a session.
pub(super) fn open_witness(conn: &SqliteConn) -> Result<(), String> {
    const APPLICATION: i64 = 1_448_302_130;
    let target = match witness_path(conn)? {
        None => ":memory:".to_owned(),
        Some(path) => {
            if std::fs::symlink_metadata(&path).is_ok_and(|st| !st.file_type().is_file()) {
                return Err("the witness must be a regular file".into());
            }
            drop(SqliteConn::database_file(&path)?);
            path.into_os_string()
                .into_string()
                .map_err(|_| "invalid witness path")?
        }
    };
    conn.execute("ATTACH DATABASE ?1 AS view_witness", &[target.into()])?;
    let number = |pragma: &str| -> Result<i64, String> {
        let rows = conn.query(&format!("PRAGMA view_witness.{pragma}"), &[])?;
        Ok(rows.first().map_or(0, |row| row.get_i64(0)))
    };
    if number("user_version")? != 0 {
        return Err("a later version made this witness".into());
    }
    conn.with_tx(|tx| {
        match number("application_id")? {
            APPLICATION => {}
            0 if tx
                .query("SELECT 1 FROM view_witness.sqlite_schema LIMIT 1", &[])?
                .is_empty() =>
            {
                // The version before this one reads the first table, and refuses a witness
                // that doesn't have it.
                tx.exec_batch(&format!(
                    "PRAGMA view_witness.application_id={APPLICATION};
                     CREATE TABLE view_witness.session_view_witness_v1(
                         slot INTEGER PRIMARY KEY CHECK(slot=1), stamp TEXT NOT NULL);"
                ))?;
            }
            _ => return Err("this file is not a witness".into()),
        }
        tx.exec_batch(
            "CREATE TABLE IF NOT EXISTS view_witness.spent_launch_v1(
                 digest TEXT PRIMARY KEY) WITHOUT ROWID;",
        )
    })
}

/// The local request id and the exact inputs that were authorized for it.
/// The lookup action is deliberately absent from the fingerprint.
#[derive(Clone)]
pub struct DispatchKey {
    id: vapor_proto::dispatch::DispatchRequestId,
    fingerprint: String,
}

impl DispatchKey {
    pub fn for_request(
        request: &vapor_proto::dispatch::RoutedDispatchRequest,
    ) -> Result<Option<Self>, String> {
        let Some(receipt) = &request.receipt else {
            return Ok(None);
        };
        let canonical = serde_json::to_vec(&(
            "local-dispatch-v1",
            &receipt.id,
            &request.host_id,
            &request.prompt,
            &request.project,
            &request.cwd,
            request.route,
        ))
        .map_err(|_| "could not identify dispatch inputs")?;
        // Keep unpinned receipts byte-compatible across upgrades. The original
        // request determines the first provider even after the task rotates.
        let mut hash = Sha256::new();
        if let Some(provider) = request.provider {
            hash.update(b"local-dispatch-provider-v1\0");
            hash.update(provider.as_str().as_bytes());
            hash.update([0]);
        }
        hash.update(canonical);
        Ok(Some(Self {
            id: receipt.id.clone(),
            fingerprint: format!("{:x}", hash.finalize()),
        }))
    }

    fn witness(&self, host: &str) -> String {
        let request = format!("vapor-launch-v1\0{host}\0{}", self.id.as_str());
        format!("{:x}", Sha256::digest(request))
    }

    fn record(&self, tx: &SqliteConn, host: &str, task: &str) -> Result<(), String> {
        if !tx.view_files_current()? {
            return Err("local launch store unavailable".into());
        }
        tx.execute_cached(
            "INSERT INTO view_witness.spent_launch_v1(digest) VALUES(?1)",
            &[self.witness(host).as_str().into()],
        )?;
        let n = tx.execute_cached(
            "INSERT INTO _vapor_dispatch_receipts(host,request_id,fingerprint,task,incarnation)
             SELECT ?1,?2,?3,task,incarnation FROM _vapor_view_sources
             WHERE task=?4 AND live=1 AND origin='h:'||?1",
            &[
                host.into(),
                self.id.as_str().into(),
                self.fingerprint.as_str().into(),
                task.into(),
            ],
        )?;
        if n != 1 {
            return Err("local launch identity unavailable".into());
        }
        Ok(())
    }
}

pub enum DispatchLookup {
    Missing,
    Different,
    Unconfirmed,
    Confirmed(Box<TaskRecord>),
}

impl VaporStore {
    /// A wrapper for this launch must register on the host that reserved it.
    pub fn requires_local_attachment(&self, task: &str) -> Result<bool, String> {
        let rows = self.lock().conn.query_cached(
            "SELECT 1 FROM _vapor_dispatch_receipts WHERE task=?1 LIMIT 1",
            &[task.into()],
        )?;
        Ok(!rows.is_empty())
    }

    /// Only the original local task can prove the launch. A missing source, a tombstone,
    /// and an interrupted launch all consume the key without confirming a session.
    pub fn local_dispatch(&self, host: &str, key: &DispatchKey) -> Result<DispatchLookup, String> {
        let db = self.lock();
        if normalize_device_hex16(host) != db.clock.device_hex16() {
            return Err("local launch host mismatch".into());
        }
        db.conn.with_tx(|tx| {
            if !tx.view_files_current()? {
                return Ok(DispatchLookup::Unconfirmed);
            }
            let spent = !tx
                .query_cached(
                    "SELECT 1 FROM view_witness.spent_launch_v1 WHERE digest=?1",
                    &[key.witness(host).as_str().into()],
                )?
                .is_empty();
            let rows = tx.query_cached(
                "SELECT r.fingerprint,s.task FROM _vapor_dispatch_receipts r
                 LEFT JOIN _vapor_view_sources s ON s.task=r.task AND s.incarnation=r.incarnation
                      AND s.live=1 AND s.origin='h:'||r.host
                 WHERE r.host=?1 AND r.request_id=?2",
                &[host.into(), key.id.as_str().into()],
            )?;
            let Some(row) = rows.first() else {
                return Ok(if spent {
                    DispatchLookup::Unconfirmed
                } else {
                    DispatchLookup::Missing
                });
            };
            if !spent {
                return Ok(DispatchLookup::Unconfirmed);
            }
            if row.get_string(0) != key.fingerprint {
                return Ok(DispatchLookup::Different);
            }
            let Some(id) = row.get_opt_string(1) else {
                return Ok(DispatchLookup::Unconfirmed);
            };
            let Some(task) = super::get_task_locked(tx, &id)? else {
                return Ok(DispatchLookup::Unconfirmed);
            };
            if task.id != id
                || task.origin != TaskOrigin::Dispatch
                || task.host_id.as_ref().map(|h| h.0.as_str()) != Some(host)
                || !task.has_launch_evidence()
            {
                return Ok(DispatchLookup::Unconfirmed);
            }
            Ok(DispatchLookup::Confirmed(Box::new(task)))
        })
    }

    /// Persist the ordinary daemon-created launch and its private incarnation as one operation.
    /// Never treats a previous/imported task of the same name as a new local birth.
    pub fn create_local_session_task(&self, host: &str, task: &TaskRecord) -> Result<(), String> {
        self.create_local_dispatch(host, task, None)
    }

    /// Reserve a request id and create its task in one transaction, before asking Rex.
    pub fn create_local_dispatch(
        &self,
        host: &str,
        task: &TaskRecord,
        key: Option<&DispatchKey>,
    ) -> Result<(), String> {
        let db = self.lock();
        if normalize_device_hex16(host) != db.clock.device_hex16()
            || task.origin != TaskOrigin::Dispatch
            || task.host_id.as_ref().map(|h| h.0.as_str()) != Some(host)
            || task.state != TaskState::Launching
            || (key.is_some() && (task.rex_block.is_some() || task.session_id.is_some()))
        {
            return Err("local session identity mismatch".into());
        }
        db.conn.with_tx(|tx| {
            if !tx
                .query_cached(
                    "SELECT 1 FROM core_tasks WHERE id=?1",
                    &[task.id.as_str().into()],
                )?
                .is_empty()
            {
                return Err("session record ID already exists".into());
            }
            super::write_task(tx, db.clock.device_hex16(), task)?;
            // Only this row's `incarnation` proves later that the session is the one that was
            // started here. Its triggers take it away when the session is removed or replaced.
            tx.execute_cached(
                "INSERT INTO _vapor_view_sources(task,incarnation,live,project,origin,state,updated)
                 VALUES(?1,lower(hex(randomblob(16))),1,?2,'h:'||?3,?4,?5)",
                &[
                    task.id.as_str().into(),
                    task.project.as_str().into(),
                    host.into(),
                    "launching".into(),
                    task.updated_at_secs.into(),
                ],
            )?;
            if let Some(key) = key {
                key.record(tx, host, &task.id)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
