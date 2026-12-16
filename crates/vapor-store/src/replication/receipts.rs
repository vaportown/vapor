// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Validate the entire receipt before retiring any operation. A retry may
//! overlap a previous attempt and a new edit can replace the sent version.
use super::{SyncPushRequest, SyncPushResponse, VaporStore, queue::read_op};
use crate::SqliteConn;
use vapor_proto::{SyncOp, SyncOpStatus};

const INVALID: &str = "invalid relay acknowledgement";

fn validate(request: &SyncPushRequest, ack: &SyncPushResponse) -> Result<(), String> {
    if ack.rejected_quota {
        return Err("relay sync quota reached".into());
    }
    if ack.accepted > request.ops.len() || ack.server_seq < request.watermark_seq {
        return Err(INVALID.into());
    }
    let Some(outcomes) = &ack.outcomes else {
        return Ok(());
    };
    let mut applied = 0;
    let mut partial = 0;
    let mut last = request.watermark_seq;
    for (op, outcome) in request.ops.iter().zip(outcomes) {
        let same_fence = outcome.fence == op.fence;
        let valid = match outcome.status {
            SyncOpStatus::StaleFence => outcome.fence > op.fence,
            SyncOpStatus::Identical => same_fence,
            SyncOpStatus::Superseded => {
                partial += 1;
                same_fence
            }
            SyncOpStatus::Applied => {
                applied += 1;
                let ordered = outcome.server_seq > last;
                last = outcome.server_seq;
                same_fence && ordered
            }
        };
        if !valid
            || outcome.local_seq != op.local_seq
            || outcome.server_seq <= 0
            || outcome.server_seq > ack.server_seq
        {
            return Err(INVALID.into());
        }
    }
    // A superseded operation may have advanced other columns. V1 counts a
    // materialized revision in accepted, even when a changed field lost.
    if outcomes.len() != request.ops.len() || !(applied..=applied + partial).contains(&ack.accepted)
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn keep_conflict(
    conn: &SqliteConn,
    original: &SyncOp,
    reason: &str,
    server_seq: i64,
    fence: i64,
) -> Result<(), String> {
    conn.execute_cached(
        "INSERT OR IGNORE INTO _vapor_sync_conflicts
         (local_seq,namespace,table_name,pk,reason,server_seq,fence,op_json,title_base)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,(SELECT stamp FROM _vapor_claim_title_base WHERE pk=?4))",
        &[
            original.local_seq.into(),
            original.namespace.as_str().into(),
            original.table.as_str().into(),
            original.pk.as_str().into(),
            reason.into(),
            server_seq.into(),
            fence.into(),
            serde_json::to_string(original)
                .map_err(|e| e.to_string())?
                .into(),
        ],
    )?;
    Ok(())
}

/// A restored writer can reuse both a sequence and a clock. Compare the bytes
/// behind each transport reference as well as the operation's identity.
pub(super) fn matches_sent(original: &SyncOp, sent: &SyncOp) -> Result<bool, String> {
    if original == sent {
        return Ok(true);
    }
    let mut normalized = original.clone();
    for (key, value) in sent.envelope.as_object().ok_or(INVALID)? {
        let Some(reference) = crate::sync_blobs::JsonBlob::from_value(value)? else {
            continue;
        };
        if original.envelope[key] == *value {
            continue;
        }
        let raw = serde_json::to_vec(&original.envelope[key]).map_err(|e| e.to_string())?;
        super::push::verify_bytes(&reference.sha256, Some(reference.bytes), &raw)?;
        normalized.envelope[key] = value.clone();
        if let Some(changed) = normalized.changed_cols.get_mut(key) {
            *changed = value.clone();
        }
    }
    Ok(normalized == *sent)
}

impl VaporStore {
    pub(super) fn record_outcomes(
        &self,
        request: &SyncPushRequest,
        ack: &SyncPushResponse,
    ) -> Result<(), String> {
        validate(request, ack)?;
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.conn.with_tx(|conn| {
            for (i, op) in request.ops.iter().enumerate() {
                let Some(original) = read_op(conn,op.local_seq)? else {
                    // Another connection already confirmed or replaced this edit.
                    continue;
                };
                if !matches_sent(&original, op)? {
                    return Err("queued edit changed during sync".into());
                }
                let claim = op.namespace == "plugin:forum" && op.table == "tasks"
                    && op.envelope.get("claim_protocol").is_none();
                let selection = op.namespace == "plugin:forum" && op.table == "questions"
                    && op.envelope["answer_selection"].is_object();
                // A count cannot establish that the relay checked the
                // reviewed set of answers. Preserve the exact choice for
                // retry and keep its Mission blocked, even for accepted=1.
                if selection && ack.outcomes.is_none() {
                    conn.execute_cached(
                        "INSERT OR IGNORE INTO _vapor_sync_deferred
                         SELECT local_seq,'retry when the relay can confirm the answer choice'
                         FROM _vapor_outbox WHERE local_seq=?1",
                        &[op.local_seq.into()],
                    )?;
                    continue;
                }
                let (status, seq, fence) = if let Some(outcomes) = &ack.outcomes {
                    let outcome = &outcomes[i];
                    let status = match outcome.status {
                        SyncOpStatus::Applied => "applied",
                        SyncOpStatus::Identical => "identical",
                        SyncOpStatus::StaleFence => "stale_fence",
                        SyncOpStatus::Superseded => "superseded",
                    };
                    (status, outcome.server_seq, outcome.fence)
                } else {
                    ("legacy", ack.server_seq, op.fence)
                };
                let conflict = match status {
                    "stale_fence" => Some("stale fence"),
                    "superseded" => Some("another revision won"),
                    "legacy" if claim && ack.accepted < request.ops.len() => Some("unconfirmed legacy claim"),
                    _ => None,
                };
                if let Some(reason) = conflict {
                    keep_conflict(conn, &original, reason, seq, fence)?;
                } else {
                    if matches!(status, "applied" | "identical") {
                        crate::forum_answers::confirmed(conn, &original, seq)?;
                    }
                    conn.execute_cached("DELETE FROM _vapor_sync_conflicts WHERE rebase_seq=?1", &[op.local_seq.into()])?;
                }
                conn.execute_cached(
                    "INSERT OR IGNORE INTO _vapor_sync_receipts(local_seq,status,server_seq,fence)
                     SELECT local_seq,?2,?3,?4 FROM _vapor_outbox WHERE local_seq=?1",
                    &[op.local_seq.into(), status.into(), seq.into(), fence.into()],
                )?;
                let removed = conn.execute_cached(
                    "DELETE FROM _vapor_outbox WHERE local_seq=?1",
                    &[op.local_seq.into()],
                )?;
                if claim && removed == 1 {
                    conn.execute_cached("DELETE FROM _vapor_claim_title_base WHERE pk=?1", &[op.pk.as_str().into()])?;
                    if conflict.is_some() {
                        // A pull can have committed before a retry's receipt.
                        let cursor = conn.query("SELECT CAST(value AS INTEGER) FROM _vapor_meta WHERE key='sync_watermark_seq'", &[])?
                            .first().map_or(0, |row| row.get_i64(0));
                        crate::forum_merge::rebase_title(conn, &op.pk, cursor)?;
                    }
                }
                // A competing canonical choice may already have arrived.
                // The view excludes conflicts for the current field stamp.
                if selection && removed == 1 {
                    crate::forum_answers::wake_ready(conn, &op.pk)?;
                }
            }
            conn.execute("DELETE FROM _vapor_sync_receipts WHERE local_seq <= (
                SELECT local_seq FROM _vapor_sync_receipts ORDER BY local_seq DESC LIMIT 1 OFFSET 256
            )", &[])?;
            Ok(())
        })
    }
}
