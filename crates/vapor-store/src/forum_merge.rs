// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Materialize a full relay row while retaining newer unpushed local columns.
use super::{HlcStamp, SqlVal, SqliteConn, SyncChange, Value};

/// Only sequenced relay rows reach this path. At a colliding fence the accepted
/// claim owns the slot, even when the refused edit had a later local clock.
// spec[impl forum.hold.stale-fence]
pub(super) fn canonical_claim(conn: &SqliteConn, incoming: &SyncChange) -> Result<bool, String> {
    Ok(!conn.query_cached(
        "SELECT 1 FROM plugin_forum__tasks t WHERE t.id=?1 AND (
            t.fence<?2 OR (t.fence=?2 AND (
                EXISTS (SELECT 1 FROM _vapor_outbox WHERE namespace='plugin:forum' AND table_name='tasks' AND pk=?1)
                OR EXISTS (SELECT 1 FROM _vapor_sync_conflicts WHERE namespace='plugin:forum'
                    AND table_name='tasks' AND pk=?1
                    AND (server_seq<=?3 OR reason='unconfirmed legacy claim'))
            )))",
        &[incoming.pk.as_str().into(),incoming.fence.into(),incoming.server_seq.into()],
    )?.is_empty())
}

pub(super) fn merge(
    conn: &SqliteConn,
    incoming: &SyncChange,
    canonical: bool,
) -> Result<SyncChange, String> {
    let params = [
        SqlVal::from(incoming.table.as_str()),
        SqlVal::from(incoming.pk.as_str()),
    ];
    if canonical {
        // An absent optional field is absent on the winning row as well.
        conn.execute_cached(
            "DELETE FROM _vapor_forum_fields WHERE table_name=?1 AND pk=?2",
            &params,
        )?;
    }
    let fields = conn.query(
        "SELECT field,value_json,stamp FROM _vapor_forum_fields WHERE table_name=?1 AND pk=?2",
        &params,
    )?;
    let mut change = incoming.clone();
    if canonical
        && let Some(row) = conn
            .query_cached(
                "SELECT hlc FROM plugin_forum__tasks WHERE id=?1 AND fence=?2",
                &[incoming.pk.as_str().into(), incoming.fence.into()],
            )?
            .first()
    {
        change.hlc = change.hlc.max(HlcStamp(row.get_string(0)));
    }
    let answered = incoming.table == "questions" && crate::forum_answers::merge(conn, &mut change)?;
    let remote = change
        .envelope
        .as_object_mut()
        .ok_or("invalid Forum envelope")?;
    remote.remove("_col_hlcs");
    if remote.get("id").and_then(Value::as_str) != Some(&incoming.pk) {
        return Err("Forum key mismatch".into());
    }
    let local_fence = fields
        .iter()
        .find(|row| row.get_string(0) == "fence")
        .and_then(|row| row.get_string(1).parse::<i64>().ok())
        .unwrap_or(0);
    for field in fields {
        let key = field.get_string(0);
        if answered && crate::forum_answers::ANSWER_FIELDS.contains(&key.as_str()) {
            continue;
        }
        let value: Value = field.json(1).map_err(|e| e.to_string())?;
        let local = HlcStamp(field.get_string(2));
        let stamp = incoming.col_hlcs.get(&key).unwrap_or(&incoming.hlc);
        let fenced =
            incoming.table == "tasks" && matches!(key.as_str(), "fence" | "assignee" | "status");
        let prefer_local = if fenced && local_fence != incoming.fence {
            local_fence > incoming.fence
        } else {
            local > *stamp
                || (local == *stamp
                    && remote
                        .get(&key)
                        .is_none_or(|v| field.get_string(1).as_bytes() > v.to_string().as_bytes()))
        };
        if prefer_local {
            remote.insert(key.clone(), value);
            change.col_hlcs.insert(key, local.clone());
            change.hlc = change.hlc.max(local);
        }
    }
    change.fence = incoming.fence.max(local_fence);
    for (key, value) in remote.iter().filter(|(k, _)| !k.starts_with('_')) {
        let stamp = change.col_hlcs.get(key).unwrap_or(&incoming.hlc);
        conn.execute("INSERT INTO _vapor_forum_fields(table_name,pk,field,value_json,stamp) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(table_name,pk,field) DO UPDATE SET value_json=excluded.value_json,stamp=excluded.stamp",
            &[params[0].clone(),params[1].clone(),SqlVal::from(key.as_str()),SqlVal::from(value.to_string()),SqlVal::from(stamp.as_str())])?;
    }
    Ok(change)
}

/// A title-only edit can cross a claim if its original title stamp is unchanged.
/// Hold every other conflict for inspection. The sparse rebase cannot reassert
/// an old holder, status, deadline or dependency.
// spec[impl forum.hold.stale-fence]
pub(super) fn rebase_title(conn: &SqliteConn, pk: &str, cursor: i64) -> Result<(), String> {
    let rows = conn.query_cached(
        "SELECT c.local_seq,c.op_json,t.fence,f.stamp,t.project
         FROM _vapor_sync_conflicts c JOIN plugin_forum__tasks t ON t.id=c.pk
         JOIN _vapor_forum_fields f ON f.table_name='tasks' AND f.pk=t.id AND f.field='title'
         WHERE c.namespace='plugin:forum' AND c.table_name='tasks' AND c.pk=?1
           AND c.server_seq<=?2 AND c.fence=t.fence AND c.rebase_seq IS NULL
           AND c.reason='stale fence' AND c.title_base=f.stamp
           AND json_extract(t.envelope_json,'$.claim_protocol') IS NULL
           AND NOT EXISTS (SELECT 1 FROM _vapor_outbox q WHERE q.namespace=c.namespace AND q.table_name=c.table_name AND q.pk=c.pk)
         ORDER BY c.local_seq DESC LIMIT 1",
        &[pk.into(),cursor.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(());
    };
    let op: vapor_proto::SyncOp = row.json(1).map_err(|e| e.to_string())?;
    if op.envelope["project"] != row.get_string(4)
        || op
            .changed_cols
            .keys()
            .any(|key| !matches!(key.as_str(), "fence" | "title" | "updated_at_secs"))
        || !op.changed_cols.get("title").is_some_and(Value::is_string)
        || op.hlc.as_str() <= row.get_string(3).as_str()
    {
        return Ok(());
    }
    let envelope =
        serde_json::json!({"title":op.changed_cols["title"],"_col_hlcs":{"title":op.hlc}})
            .to_string();
    let seq = conn.query(
        "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,fence,changed_cols_json,envelope_json)
         VALUES('plugin:forum','tasks',?1,'upsert',?2,?3,'[\"title\"]',?4) RETURNING local_seq",
        &[pk.into(),op.hlc.as_str().into(),row.get_i64(2).into(),envelope.as_str().into()],
    )?[0].get_i64(0);
    // The general trigger recomputes the clocks for a full projection.
    conn.execute("UPDATE _vapor_outbox SET changed_cols_json='[\"title\"]',envelope_json=?2 WHERE local_seq=?1",
        &[seq.into(),envelope.into()])?;
    conn.execute(
        "UPDATE _vapor_sync_conflicts SET rebase_seq=?2 WHERE local_seq=?1",
        &[row.get_i64(0).into(), seq.into()],
    )?;
    Ok(())
}
