// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local-only queue inspection and disposition. None of the diagnostic paths
//! bypass the same scrubbing rules as a push.
use crate::{SqliteConn, VaporStore, sqlite_ffi::SqlRow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_proto::{HlcStamp, SyncOp};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncQueueStatus {
    pub pending: usize,
    pub deferred: usize,
    pub conflicts: usize,
    #[serde(default)]
    pub pending_icons: usize,
    pub oldest_pending_ms: Option<u64>,
    pub cursor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncIssue {
    pub local_seq: i64,
    pub namespace: String,
    pub table: String,
    pub pk: String,
    pub reason: String,
    pub retryable: bool,
}

const INVALID_KEY: &str = "invalid queued key";

/// Reasons that a retry cannot clear. The stored row has to change first.
const PERMANENT: &str = "('package needs review','invalid queued columns','invalid queued envelope','invalid queued key')";

fn facet_key(pk: &str) -> bool {
    serde_json::from_str::<[String; 3]>(pk).is_ok_and(|[kind, id, name]| {
        crate::facets::validate_key(&kind, &id, &name).is_ok()
            && serde_json::to_string(&[&kind, &id, &name]).is_ok_and(|canonical| canonical == pk)
    })
}

// spec[impl sync.never.prompt]
pub(crate) fn queued_op(row: &SqlRow) -> Result<SyncOp, &'static str> {
    let columns: Vec<String> = row.json(7).map_err(|_| "invalid queued columns")?;
    let mut envelope: Value = row.json(8).map_err(|_| "invalid queued envelope")?;
    if !envelope.is_object() {
        return Err("invalid queued envelope");
    }
    let namespace = row.get_string(1);
    let table = row.get_string(2);
    let pk = row.get_string(3);
    let op = row.get_string(4);
    // A key is sent as written. Rows queued before facet keys were checked
    // can hold a local path where an identifier belongs.
    if namespace == "core" && table == "core_record_facets" && !facet_key(&pk) {
        return Err(INVALID_KEY);
    }
    let hlc = HlcStamp(row.get_string(5));
    if namespace == "plugin:forum" && op == "upsert" {
        // Some v1 triggers encoded the per-field clock object as JSON text.
        if let Some(clocks) = envelope.get_mut("_col_hlcs")
            && let Some(raw) = clocks.as_str()
            && let Ok(Value::Object(fields)) = serde_json::from_str(raw)
            && fields.values().all(Value::is_string)
        {
            *clocks = Value::Object(fields);
        }
    }
    if namespace == "core" && table == "core_tasks" && op == "upsert" {
        crate::scrub::scrub_task_envelope(&pk, &mut envelope);
    } else {
        crate::scrub_secrets(&mut envelope);
    }
    crate::blank_sent_envelope(&namespace, &table, &pk, &mut envelope);
    if namespace == "core"
        && table == "core_plugins"
        && op == "upsert"
        && (columns != ["package"] || !crate::offers::sendable(&pk, &envelope))
    {
        return Err("package needs review");
    }
    let mut changed_cols = columns
        .into_iter()
        .filter(|key| key != "pid")
        .map(|key| {
            let value = envelope.get(&key).cloned().unwrap_or(Value::Null);
            (key, value)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    if namespace == "plugin:forum" && op == "upsert" {
        let release = table == "tasks"
            && envelope.get("assignee").is_none()
            && matches!(
                envelope["status"].as_str(),
                Some("ready" | "released" | "open" | "todo" | "done")
            );
        // An omitted optional field means "no change" to a v1 relay. A release
        // and an answer without a promotion both require an explicit clear.
        if release || (table == "questions" && envelope["answer"].is_string()) {
            if !envelope["_col_hlcs"].is_object() {
                envelope["_col_hlcs"] = serde_json::json!({});
            }
            let fields: &[&str] = if release {
                &["assignee"]
            } else {
                crate::forum_answers::ANSWER_FIELDS
            };
            let stamp = if release {
                hlc.as_str()
            } else {
                envelope["_col_hlcs"]["answer"]
                    .as_str()
                    .unwrap_or(hlc.as_str())
            }
            .to_owned();
            for &key in fields {
                let value = envelope[key].clone();
                envelope[key] = value.clone();
                envelope["_col_hlcs"][key] = Value::String(stamp.clone());
                changed_cols.insert(key.to_owned(), value);
            }
        }
    }
    Ok(SyncOp {
        local_seq: row.get_i64(0),
        namespace,
        table,
        pk,
        op,
        hlc,
        fence: row.get_i64(6),
        changed_cols,
        envelope,
    })
}

pub(super) fn read_op(conn: &SqliteConn, seq: i64) -> Result<Option<SyncOp>, String> {
    conn.query_cached(
        "SELECT local_seq, namespace, table_name, pk, op, hlc, fence, changed_cols_json, envelope_json
         FROM _vapor_outbox WHERE local_seq=?1",
        &[seq.into()],
    )?.first().map(queued_op).transpose().map_err(str::to_owned)
}

impl VaporStore {
    pub fn sync_queue_status(&self) -> Result<SyncQueueStatus, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let rows = guard.conn.query(
            "SELECT (SELECT COUNT(*) FROM _vapor_outbox),
                (SELECT COUNT(*) FROM _vapor_sync_deferred),
                (SELECT COUNT(*) FROM _vapor_sync_conflicts),
                (SELECT hlc FROM _vapor_outbox WHERE local_seq NOT IN
                 (SELECT local_seq FROM _vapor_sync_deferred) ORDER BY local_seq LIMIT 1),
                (SELECT CAST(value AS INTEGER) FROM _vapor_meta WHERE key='sync_watermark_seq'),
                (SELECT count(*) FROM _vapor_icon_repairs)",
            &[],
        )?;
        let row = rows.first().ok_or("missing sync queue status")?;
        Ok(SyncQueueStatus {
            pending: (row.get_u64(0) - row.get_u64(1)) as usize,
            deferred: row.get_u64(1) as usize,
            conflicts: row.get_u64(2) as usize,
            oldest_pending_ms: HlcStamp(row.get_string(3))
                .parse_parts()
                .map(|parts| parts.0),
            cursor: row.get_i64(4),
            pending_icons: row.get_u64(5) as usize,
        })
    }

    /// Show identities and static reasons only. Reading a mutation is a separate action.
    pub fn sync_issues(&self, limit: usize) -> Result<Vec<SyncIssue>, String> {
        self.sync_issues_after(0, limit)
    }

    pub fn sync_issues_after(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<SyncIssue>, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let rows = guard.conn.query(
            &format!(
                "SELECT q.local_seq,q.namespace,q.table_name,q.pk,d.reason,d.reason NOT IN {PERMANENT}
             FROM _vapor_sync_deferred d JOIN _vapor_outbox q USING(local_seq) WHERE q.local_seq>?2
             UNION ALL
             SELECT local_seq,namespace,table_name,pk,reason,0 FROM _vapor_sync_conflicts WHERE local_seq>?2
             ORDER BY 1 LIMIT ?1"
            ),
            &[i64::try_from(limit).unwrap_or(i64::MAX).into(), after_seq.into()],
        )?;
        Ok(rows
            .into_iter()
            .map(|row| SyncIssue {
                local_seq: row.get_i64(0),
                namespace: row.get_string(1),
                table: row.get_string(2),
                pk: row.get_string(3),
                reason: row.get_string(4),
                retryable: row.get_i64(5) == 1,
            })
            .collect())
    }

    /// Export the scrubbed original, before any transport-only blob substitutions.
    pub fn export_sync_issue(&self, seq: i64) -> Result<Option<SyncOp>, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(row) = guard
            .conn
            .query(
                "SELECT op_json FROM _vapor_sync_conflicts WHERE local_seq=?1",
                &[seq.into()],
            )?
            .first()
        {
            return row.json(0).map(Some).map_err(|e| e.to_string());
        }
        if guard
            .conn
            .query(
                "SELECT 1 FROM _vapor_sync_deferred WHERE local_seq=?1",
                &[seq.into()],
            )?
            .is_empty()
        {
            return Ok(None);
        }
        read_op(&guard.conn, seq)
    }

    /// Retry only a deferred group. Replaying an old claim or replacing the
    /// winner of an authored conflict requires a new, conditional user edit.
    pub fn retry_sync_issue(&self, seq: i64) -> Result<bool, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let count = guard.conn.execute(
            &format!(
                "DELETE FROM _vapor_sync_deferred
             WHERE reason NOT IN {PERMANENT}
             AND (local_seq=?1 OR local_seq IN (
                SELECT local_seq FROM _vapor_sync_flags WHERE deferred_group=(
                    SELECT deferred_group FROM _vapor_sync_flags WHERE local_seq=?1
                )
             ))"
            ),
            &[seq.into()],
        )?;
        Ok(count > 0)
    }

    pub(super) fn defer_group(&self, ops: &[SyncOp], reason: &str) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            for op in ops {
                conn.execute_cached(
                    "INSERT OR IGNORE INTO _vapor_sync_deferred SELECT local_seq,?2 FROM _vapor_outbox WHERE local_seq=?1",
                    &[op.local_seq.into(), reason.into()],
                )?;
                if ops.len() > 1 {
                    conn.execute_cached(
                        "INSERT INTO _vapor_sync_flags(local_seq,deferred_group)
                         SELECT local_seq,?2 FROM _vapor_outbox WHERE local_seq=?1
                         ON CONFLICT(local_seq) DO UPDATE SET deferred_group=excluded.deferred_group",
                        &[op.local_seq.into(), ops[0].local_seq.into()],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub(super) fn compact_ops(&self, ops: &[SyncOp]) -> Result<(), String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            for op in ops {
                conn.execute_cached(
                    "INSERT INTO _vapor_sync_flags(local_seq,compact)
                     SELECT local_seq,1 FROM _vapor_outbox WHERE local_seq=?1
                     ON CONFLICT(local_seq) DO UPDATE SET compact=1",
                    &[op.local_seq.into()],
                )?;
            }
            Ok(())
        })
    }

    pub(super) fn compact_seqs(
        &self,
        first: i64,
        last: i64,
    ) -> Result<std::collections::BTreeSet<i64>, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        Ok(guard.conn.query_cached(
            "SELECT local_seq FROM _vapor_sync_flags WHERE local_seq BETWEEN ?1 AND ?2 AND compact=1",
            &[first.into(), last.into()],
        )?.into_iter().map(|row| row.get_i64(0)).collect())
    }
}
