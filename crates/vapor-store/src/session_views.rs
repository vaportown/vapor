// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Launch receipts, which stop one request from starting two sessions, and the
//! local witness that keeps them when a database is restored.

use super::{SqliteConn, VaporStore, hex_encode, normalize_device_hex16};
use sha2::{Digest, Sha256};
use vapor_proto::{TaskOrigin, TaskRecord, TaskState};

const VALID_EPOCH: &str = "SELECT 1 FROM _vapor_view_epoch e JOIN view_witness.session_view_witness_v1 w ON w.slot=e.slot AND w.stamp=e.stamp WHERE e.slot=1";

fn fresh_file_witness(conn: &SqliteConn) -> Result<bool, String> {
    if conn.query("PRAGMA view_witness.user_version", &[])?[0].get_i64(0) != 0 {
        return Err("unsupported session view witness version".into());
    }
    match conn.query("PRAGMA view_witness.application_id", &[])?[0].get_i64(0) {
        1448302130 => Ok(false),
        0 if conn
            .query("SELECT name FROM view_witness.sqlite_schema LIMIT 1", &[])?
            .is_empty() =>
        {
            Ok(true)
        }
        _ => Err("unrecognized session view witness".into()),
    }
}

const INITIALIZE_WITNESS: &str = "PRAGMA view_witness.application_id=1448302130;
              CREATE TABLE view_witness.session_view_witness_v1(slot INTEGER PRIMARY KEY CHECK(slot=1),stamp TEXT NOT NULL);";
const RESET_EPOCH: &str = "INSERT OR REPLACE INTO _vapor_view_epoch VALUES(1,lower(hex(randomblob(16))));
                INSERT OR REPLACE INTO view_witness.session_view_witness_v1 SELECT * FROM _vapor_view_epoch;";
const ADVANCE_WITNESS: &str = "CREATE TEMP TRIGGER vapor_session_view_witness AFTER UPDATE OF stamp ON main._vapor_view_epoch BEGIN
             UPDATE session_view_witness_v1 SET stamp=NEW.stamp WHERE slot=1 AND stamp=OLD.stamp;
          END;";
const REPLAY_TABLES: &str = "CREATE TABLE IF NOT EXISTS view_witness.spent_launch_v1(
                       digest TEXT PRIMARY KEY) WITHOUT ROWID;
                       CREATE TABLE IF NOT EXISTS view_witness.sync_denials_v1(
                       key TEXT PRIMARY KEY) WITHOUT ROWID;";

// The in-memory test template already migrated both sets of paired tables.
// Every copy still needs its own empty witness, fresh epoch and update trigger.
// Existing databases always run the complete recovery path below.
#[cfg(any(test, feature = "test-template"))]
pub(super) fn fresh_template_witness(conn: &SqliteConn) -> Result<(), String> {
    conn.exec_batch("ATTACH DATABASE ':memory:' AS view_witness;")?;
    conn.with_tx(|tx| {
        tx.exec_batch(INITIALIZE_WITNESS)?;
        tx.exec_batch(REPLAY_TABLES)?;
        tx.exec_batch(ADVANCE_WITNESS)?;
        tx.exec_batch(RESET_EPOCH)
    })
}

/// Each database must corroborate an authority change. The witness keeps a
/// random stamp and spent launch digests outside the main database.
pub(super) fn open_authority(conn: &SqliteConn) -> Result<(), String> {
    let database = conn
        .query("PRAGMA database_list", &[])?
        .into_iter()
        .find(|r| r.get_string(1) == "main")
        .ok_or("main database missing")?
        .get_string(2);
    let anonymous = database.is_empty();
    let target = if anonymous {
        ":memory:".to_string()
    } else {
        let path = std::path::PathBuf::from(format!("{database}.session-views"));
        if std::fs::symlink_metadata(&path).is_ok_and(|st| !st.file_type().is_file()) {
            return Err("session view witness must be a regular file".into());
        }
        drop(SqliteConn::database_file(&path)?);
        path.into_os_string()
            .into_string()
            .map_err(|_| "invalid witness path")?
    };
    conn.execute("ATTACH DATABASE ?1 AS view_witness", &[target.into()])?;
    conn.with_tx(|tx| {
        let sql = crate::schema::shared()?;
        tx.exec_batch(&sql.views)?;
        tx.exec_batch(&sql.notifications)?;
        // ATTACH ':memory:' creates a private, empty witness for this connection.
        let fresh = anonymous || fresh_file_witness(tx)?;
        if fresh {
            tx.exec_batch(INITIALIZE_WITNESS)?;
        }
        // A restored primary store might predate a launch. Keep spent hashes separate
        // from the resettable grants. Never put prompt or task data in the witness.
        tx.exec_batch(REPLAY_TABLES)?;
        let reset = fresh || tx.query(VALID_EPOCH, &[])?.is_empty();
        tx.exec_batch(ADVANCE_WITNESS)?;
        if reset {
            // This is also how a fresh database, a missing witness or an interrupted commit
            // recovers. Forget both prepared and accepted interests before issuing new grants.
            // On an empty store there is nothing to revoke. Preparing these
            // deletions also compiles all dependent member and Fuel triggers.
            let has_state = !tx.query(
                "SELECT 1 WHERE EXISTS(SELECT 1 FROM _vapor_view_grants) OR EXISTS(SELECT 1 FROM _vapor_view_sources) OR EXISTS(SELECT 1 FROM _vapor_selection_effects) OR EXISTS(SELECT 1 FROM _vapor_paired_answers)",
                &[],
            )?.is_empty();
            if has_state {
                // An in-flight disclosure can outlive the last authorized source.
                tx.exec_batch("UPDATE _vapor_selection_effects SET phase='outcome_unknown', settled=coalesce(settled,0), generation=''
                    WHERE phase IN ('prepared','queued','outcome_unknown');
                    DELETE FROM _vapor_paired_answers; DELETE FROM _vapor_view_grants; DELETE FROM _vapor_view_sources;")?;
            }
            tx.exec_batch(RESET_EPOCH)?;
        }
        Ok(())
    })
}

pub(super) fn checked_epoch(conn: &SqliteConn) -> Result<bool, String> {
    Ok(conn.view_files_current()? && !conn.query_cached(VALID_EPOCH, &[])?.is_empty())
}
fn tracked_source(
    conn: &SqliteConn,
    task: &str,
    origin: &str,
    legacy: Option<String>,
    project: &str,
    live: bool,
) -> Result<(), String> {
    const TRACK_SOURCE: &str = "INSERT INTO _vapor_view_sources(task,incarnation,live,project,origin,state,updated)
        SELECT t.id,lower(hex(randomblob(16))),?5,?4,o.origin,json_extract(t.record_json,'$.state'),t.updated_at_secs
        FROM core_tasks t CROSS JOIN task_history_origins o WHERE t.id=?1 AND o.task_rowid=t.rowid AND t.deleted=0
        AND o.origin IN (?2,?3) AND json_extract(t.record_json,'$.project')=?4
        AND json_extract(t.record_json,'$.state') IN ('launching','working','idle','waiting','failed','exited')
        ON CONFLICT(task) DO NOTHING";
    conn.execute_cached(
        TRACK_SOURCE,
        &[
            task.into(),
            origin.into(),
            legacy.into(),
            project.into(),
            live.into(),
        ],
    )?;
    Ok(())
}
/// Called exclusively by a verified local creator *inside* its initial record transaction.
pub(super) fn birth(conn: &SqliteConn, task: &TaskRecord, host: &str) -> Result<(), String> {
    if task.host_id.as_ref().map(|h| h.0.as_str()) == Some(host) {
        tracked_source(
            conn,
            &task.id,
            &format!("h:{host}"),
            None,
            &task.project,
            true,
        )?;
    }
    Ok(())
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
            fingerprint: hex_encode(&hash.finalize()),
        }))
    }

    fn witness(&self, host: &str) -> String {
        hex_encode(&Sha256::digest(format!(
            "vapor-launch-v1\0{host}\0{}",
            self.id.as_str()
        )))
    }

    fn record(&self, tx: &SqliteConn, host: &str, task: &str) -> Result<(), String> {
        if !checked_epoch(tx)? {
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

pub(super) fn reserved_launch(conn: &SqliteConn, task: &str) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM _vapor_dispatch_receipts WHERE task=?1 LIMIT 1",
            &[task.into()],
        )?
        .is_empty())
}

impl VaporStore {
    /// A wrapper for this launch must register on the host that reserved it.
    pub fn requires_local_attachment(&self, task: &str) -> Result<bool, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        reserved_launch(&db.conn, task)
    }

    /// Only the original local task can prove the launch. A missing source, a tombstone,
    /// and an interrupted launch all consume the key without confirming a session.
    pub fn local_dispatch(&self, host: &str, key: &DispatchKey) -> Result<DispatchLookup, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(host) != db.clock.device_hex16() {
            return Err("local launch host mismatch".into());
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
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
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
            super::write_task(
                tx,
                db.fts5_enabled,
                db.stamp(task.updated_at_secs.saturating_mul(1000))?,
                task,
                0,
                db.mission_shadow_host.as_deref(),
            )?;
            birth(tx, task, host)?;
            if let Some(key) = key {
                key.record(tx, host, &task.id)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
