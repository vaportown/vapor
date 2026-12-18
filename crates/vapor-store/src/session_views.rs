// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local authority for one first-party named query. Every readable member has been shown
//! to the person before acceptance. Only a trusted host-side creation can start a live source.
pub mod paired;

use super::{SqliteConn, VaporStore, hex_encode, normalize_device_hex16};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use vapor_proto::session_views::*;
use vapor_proto::{TaskOrigin, TaskRecord, TaskState};

const VALID_EPOCH: &str = "SELECT 1 FROM _vapor_view_epoch e JOIN view_witness.session_view_witness_v1 w ON w.slot=e.slot AND w.stamp=e.stamp WHERE e.slot=1";

/// The witness keeps a random stamp and spent launch digests outside the product database. Both databases
/// must corroborate every authority change; a torn multi-database WAL commit fails closed.
pub(super) const PAIRED_SCHEMA: &str = include_str!("session_views/paired.sql");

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
        tx.exec_batch(PAIRED_SCHEMA)?;
        tx.exec_batch(include_str!("notifications/paired/schema.sql"))?;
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
        if !anonymous {
            crate::replication::uploads::reopen(tx, reset)?;
        }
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
            // A paired sign-in can outlive its primary database in a backup.
            // Retire both copies of the counter before accepting a fresh sync.
            if !anonymous && !tx.query(
                "SELECT 1 FROM _vapor_meta WHERE key IN ('paired_generation','paired_last_sync')
                 UNION ALL SELECT 1 FROM view_witness.sqlite_schema WHERE name='paired_generation_v1'
                 LIMIT 1",
                &[],
            )?.is_empty() {
                crate::replication::suspend_paired(tx)?;
            }
            tx.exec_batch(RESET_EPOCH)?;
        }
        Ok(())
    })
}

pub(super) fn checked_epoch(conn: &SqliteConn) -> Result<bool, String> {
    Ok(conn.view_files_current()? && !conn.query_cached(VALID_EPOCH, &[])?.is_empty())
}
fn text_key(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}
pub(super) fn reader_hash(token: &str) -> String {
    hex_encode(&Sha256::digest(token.as_bytes()))
}
fn mode_label(mode: SessionViewMode) -> &'static str {
    match mode {
        SessionViewMode::Saved => "saved",
        SessionViewMode::Live => "live",
    }
}
fn row(value: &crate::sqlite_ffi::SqlRow) -> Result<SessionViewRow, String> {
    Ok(SessionViewRow {
        id: value.get_string(0),
        revision: value.get_string(1),
        name: value.get_string(2),
        project: value.get_opt_string(3),
        status: value.json(4).map_err(|_| "invalid session state")?,
        mode: match value.get_string(5).as_str() {
            "live" => SessionViewMode::Live,
            "saved" => SessionViewMode::Saved,
            _ => return Err("invalid view member".into()),
        },
    })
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

fn insert_grant(
    tx: &SqliteConn,
    data: &CreateSessionView,
    credential_hash: Option<String>,
) -> Result<Option<String>, String> {
    const CREATE_GRANT: &str = "INSERT INTO _vapor_view_grants
                SELECT 'g-'||lower(hex(randomblob(16))),?1,?2,?3,?4,'c-'||lower(hex(randomblob(16)))
                WHERE (SELECT count(*) FROM (SELECT 1 FROM _vapor_view_grants LIMIT 1024))<1024 RETURNING id";
    let rows = tx.query_cached(
        CREATE_GRANT,
        &[
            data.host_id.as_str().into(),
            data.project.as_str().into(),
            data.instance_id.as_str().into(),
            credential_hash.into(),
        ],
    )?;
    Ok(rows.first().map(|row| row.get_string(0)))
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
        // spec[ref writing.send.once-per-request]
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

    pub fn create_session_view(
        &self,
        data: &CreateSessionView,
    ) -> Result<Option<SessionViewProfile>, String> {
        if !text_key(&data.host_id, 256)
            || !text_key(&data.project, 1024)
            || data.project == "*"
            || !identifier(&data.instance_id)
        {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&data.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        let mut secret = [0; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| "reader credential generation failed")?;
        let credential = format!("vapor-view-{}", hex_encode(&secret));
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(None);
            }
            let id = insert_grant(tx, data, Some(reader_hash(&credential)))?;
            Ok(id.map(|grant_id| SessionViewProfile {
                version: 1,
                host_id: data.host_id.clone(),
                grant_id,
                credential,
            }))
        })
    }

    /// Prepare exactly one source on the person's existing local host/project read surface.
    /// Saved mode grants retention of the reviewed finite status and person-authored aliases only.
    pub fn prepare_session_view(
        &self,
        request: &PrepareSessionView,
        check: &super::forum_quotes::TextCheck<'_>,
    ) -> Result<Option<PreparedSessionView>, String> {
        let name = request.name.as_deref().unwrap_or("Session");
        if !opaque_id(&request.grant_id, "g-")
            || !text_key(&request.task_id, 256)
            || !display_label(name)
            || request
                .project_label
                .as_deref()
                .is_some_and(|s| !display_label(s))
            || !displayable(name, check)?
            || !displayable(request.project_label.as_deref().unwrap_or(""), check)?
        {
            return Ok(None);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let explicit = format!("h:{}", request.host_id);
        if normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        let legacy = format!("d:{}", db.clock.device_hex16());
        const PREPARE_MEMBER: &str = "INSERT INTO _vapor_view_members(id,grant_id,task,incarnation,mode,name,project_label,status,revision,updated,receipt)
                SELECT 'r-'||lower(hex(randomblob(16))),?1,task,incarnation,?5,?6,?7,state,'v-'||lower(hex(randomblob(16))),updated,'p-'||lower(hex(randomblob(16)))
                  FROM _vapor_view_sources WHERE task=?2 AND origin IN (?3,?8) AND project=?4 AND (?5='saved' OR live=1)
                ON CONFLICT(grant_id,task) DO NOTHING RETURNING id,revision,name,project_label,json_quote(status),mode,receipt";

        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? { return Ok(None); }
            let grant = tx.query_cached(
                "SELECT project FROM _vapor_view_grants WHERE id=?1 AND host=?2",
                &[request.grant_id.as_str().into(), request.host_id.as_str().into()],
            )?;
            let Some(grant) = grant.first() else { return Ok(None) };
            let project = grant.get_string(0);
            // A later preparation replaces only an outstanding review for this member.
            tx.execute_cached(
                "DELETE FROM _vapor_view_members WHERE grant_id=?1 AND task=?2 AND receipt IS NOT NULL",
                &[request.grant_id.as_str().into(), request.task_id.as_str().into()],
            )?;
            let cap = tx.query_cached(
                "SELECT 1 FROM _vapor_view_members WHERE grant_id=?1 LIMIT 1 OFFSET 255",
                &[request.grant_id.as_str().into()],
            )?;
            if !cap.is_empty() { return Ok(None); }
            if request.mode == SessionViewMode::Saved {
                tracked_source(tx, &request.task_id, &explicit, Some(legacy.clone()), &project, false)?;
            }
            let prepared = tx.query_cached(PREPARE_MEMBER, &[
                request.grant_id.as_str().into(), request.task_id.as_str().into(), explicit.as_str().into(),
                project.into(), mode_label(request.mode).into(), name.into(),
                request.project_label.clone().into(), legacy.as_str().into(),
            ])?;
            prepared.first().map(|record| Ok(PreparedSessionView { receipt: record.get_string(6), row: row(record)? })).transpose()
        })
    }

    pub fn admit_session_view(
        &self,
        request: &AdmitSessionView,
        check: &super::forum_quotes::TextCheck<'_>,
    ) -> Result<bool, String> {
        if !opaque_id(&request.receipt, "p-") {
            return Ok(false);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        const CHECK_REVIEW: &str = "SELECT m.name,m.project_label FROM _vapor_view_grants g CROSS JOIN _vapor_view_members m CROSS JOIN _vapor_view_sources s
                WHERE g.id=?1 AND g.host=?2 AND m.grant_id=g.id AND m.receipt=?3 AND s.task=m.task AND s.incarnation=m.incarnation AND s.project=g.project AND s.origin IN ('h:'||?2,?4)
                 AND (m.mode='saved' OR s.live=1) AND m.status=s.state";
        const ACCEPT_REVIEW: &str = "UPDATE _vapor_view_members SET receipt=NULL,
                  updated=CASE WHEN mode='live' THEN (SELECT updated FROM _vapor_view_sources s WHERE s.task=_vapor_view_members.task) ELSE updated END
                  WHERE grant_id=?1 AND receipt=?2";
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(false);
            }
            let args = [
                request.grant_id.as_str().into(),
                request.host_id.as_str().into(),
                request.receipt.as_str().into(),
                format!("d:{}", db.clock.device_hex16()).into(),
            ];
            let proposal = tx.query_cached(CHECK_REVIEW, &args)?;
            let Some(p) = proposal.first() else {
                return Ok(false);
            };
            if !displayable(&p.get_string(0), check)?
                || !displayable(p.get_opt_string(1).as_deref().unwrap_or(""), check)?
            {
                return Ok(false);
            }
            Ok(tx.execute_cached(
                ACCEPT_REVIEW,
                &[
                    request.grant_id.as_str().into(),
                    request.receipt.as_str().into(),
                ],
            )? == 1)
        })
    }

    pub fn forget_session_view_row(&self, request: &ForgetSessionViewRow) -> Result<bool, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? || tx.execute_cached(
                "DELETE FROM _vapor_view_members WHERE id=?1 AND grant_id=?2 AND EXISTS(SELECT 1 FROM _vapor_view_grants WHERE id=?2 AND host=?3)",
                &[request.row_id.as_str().into(), request.grant_id.as_str().into(), request.host_id.as_str().into()],
            )? != 1 {
                return Ok(false);
            }
            // A preview awaiting consent also owns a row. Only a successful
            // forget can retire the marked view, never a failed or stale request.
            tx.execute_cached(
                "DELETE FROM _vapor_view_grants WHERE id=?1 AND host=?2 AND credential_hash IS NULL
                 AND EXISTS (SELECT 1 FROM _vapor_view_while_shared WHERE grant_id=?1)
                 AND EXISTS (SELECT 1 FROM _vapor_view_paired WHERE grant_id=?1)
                 AND NOT EXISTS (SELECT 1 FROM _vapor_view_members WHERE grant_id=?1)",
                &[request.grant_id.as_str().into(), request.host_id.as_str().into()],
            )?;
            Ok(true)
        })
    }
    pub fn revoke_session_view(&self, request: &RevokeSessionView) -> Result<bool, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        db.conn.with_tx(|tx| {
            Ok(checked_epoch(tx)?
                && tx.execute_cached(
                    "DELETE FROM _vapor_view_grants WHERE id=?1 AND host=?2",
                    &[
                        request.grant_id.as_str().into(),
                        request.host_id.as_str().into(),
                    ],
                )? == 1)
        })
    }

    /// Authenticate the narrow socket before upgrading. Reads recheck the full grant.
    pub fn session_view_reader(&self, host: &str, credential: &str) -> Result<bool, String> {
        if !reader_credential(credential) {
            return Ok(false);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(host) != db.clock.device_hex16() {
            return Ok(false);
        }
        let _snapshot = db.conn.read_snapshot()?;
        Ok(checked_epoch(&db.conn)?
            && !db
                .conn
                .query_cached(
                    "SELECT 1 FROM _vapor_view_grants WHERE credential_hash=?1 AND host=?2",
                    &[reader_hash(credential).into(), host.into()],
                )?
                .is_empty())
    }

    /// Validate a computed window against a separate, fresh read transaction immediately
    /// before handoff. Permission changes may commit after the computation's WAL snapshot.
    pub fn session_view_cursor_current(
        &self,
        request: &SessionViewRequest,
        credential: &str,
        cursor: &str,
    ) -> Result<bool, String> {
        if !request.valid() || !reader_credential(credential) {
            return Ok(false);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(false);
        }
        let _snapshot = db.conn.read_snapshot()?;
        Ok(checked_epoch(&db.conn)? && !db.conn.query_cached(
            "SELECT 1 FROM _vapor_view_grants WHERE id=?1 AND host=?2 AND credential_hash=?3 AND cursor=?4",
            &[request.grant_id.as_str().into(),request.host_id.as_str().into(),reader_hash(credential).into(),cursor.into()]
        )?.is_empty())
    }

    pub fn read_session_view(
        &self,
        request: &SessionViewRequest,
        credential: &str,
        check: &super::forum_quotes::TextCheck<'_>,
    ) -> Result<SessionViewResult, String> {
        if !request.valid() || !reader_credential(credential) {
            return Ok(SessionViewResult::Unavailable);
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(SessionViewResult::Unavailable);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(SessionViewResult::Unavailable);
        }
        let grant=db.conn.query_cached("SELECT g.cursor,g.project FROM _vapor_view_grants g WHERE g.id=?1 AND g.host=?2 AND g.credential_hash=?3",
             &[request.grant_id.as_str().into(),request.host_id.as_str().into(),reader_hash(credential).into()])?;
        let Some(grant) = grant.first() else {
            return Ok(SessionViewResult::Unavailable);
        };
        project_members(
            &db.conn,
            db.clock.device_hex16(),
            request,
            grant.get_string(0),
            grant.get_string(1),
            check,
        )
    }
}

const MEMBER_PAGE: &str = "SELECT m.id,m.revision,m.name,m.project_label,json_quote(m.status),m.mode
            FROM _vapor_view_members m INDEXED BY idx_vapor_view_order CROSS JOIN _vapor_view_sources s WHERE m.grant_id=?1 AND m.receipt IS NULL
              AND s.task=m.task AND s.incarnation=m.incarnation AND s.project=?2 AND s.origin IN (?3,?4)
              AND (m.mode='saved' OR s.live=1) ORDER BY m.updated DESC,m.id LIMIT 256";

// The caller has resolved the grant's audience and current host inside this read snapshot.
fn project_members(
    conn: &SqliteConn,
    device: &str,
    request: &SessionViewRequest,
    cursor: String,
    project: String,
    check: &super::forum_quotes::TextCheck<'_>,
) -> Result<SessionViewResult, String> {
    let origin = format!("h:{}", request.host_id);
    let legacy = format!("d:{}", device);
    // Scan at most the grant's own 256 compact rows in presentation order. Never read core_tasks
    // or parse private source JSON on paint. Counts share the page's current label policy.
    let records = conn.query_cached(
        MEMBER_PAGE,
        &[
            request.grant_id.as_str().into(),
            project.into(),
            origin.into(),
            legacy.into(),
        ],
    )?;
    let mut visible = Vec::with_capacity(records.len());
    for record in &records {
        let item = row(record)?;
        // If disclosure policy changed, withhold the whole result (including row counts and
        // cursor) until it becomes readable. No private data is carried by failure results.
        if !displayable(&item.name, check)?
            || !displayable(item.project.as_deref().unwrap_or(""), check)?
        {
            return Ok(SessionViewResult::Unavailable);
        }
        visible.push(item);
    }
    let total = visible.len() as u16;
    let reset = request
        .cursor
        .as_ref()
        .is_some_and(|expected| expected != &cursor)
        || (request.offset > 0 && request.offset >= total);
    let offset = if let Some(target) = &request.locate {
        let Some(index) = visible
            .iter()
            .position(|r| r.id == target.id && r.revision == target.revision)
        else {
            return Ok(SessionViewResult::Unavailable);
        };
        (index / PAGE_SIZE * PAGE_SIZE) as u16
    } else if reset {
        0
    } else {
        request.offset
    };
    let rows = visible
        .into_iter()
        .skip(usize::from(offset))
        .take(PAGE_SIZE)
        .collect();
    Ok(SessionViewResult::Snapshot {
        cursor,
        previous: None,
        offset,
        total,
        rows,
        reset,
    })
}

pub(super) fn displayable(
    text: &str,
    check: &super::forum_quotes::TextCheck<'_>,
) -> Result<bool, String> {
    Ok(super::scrub_text_secrets(text).1 == 0 && check(text)?)
}

#[cfg(test)]
mod tests;
