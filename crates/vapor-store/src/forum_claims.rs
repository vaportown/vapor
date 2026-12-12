// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local claim edits are conditional. A released fence cannot write its successor.
use super::*;

mod deadlines;

// Earlier versions accepted arbitrary task IDs. A matching historical ID still
// belongs to its original scheme. Only new timed writes set the envelope marker.
pub(super) fn timed_scheme(db: &SqliteConn, id: &str) -> Result<Option<bool>, String> {
    Ok(db.query_cached(
        "SELECT json_extract(envelope_json,'$.claim_protocol')='host-v1' FROM plugin_forum__tasks WHERE id=?1",
        &[id.into()],
    )?.first().map(|row| row.get_i64(0) == 1))
}

fn require_legacy_id(db: &SqliteConn, id: &str) -> Result<(), String> {
    if vapor_proto::forum_claim::authority(id).is_some() && timed_scheme(db, id)? != Some(false) {
        return Err("Use a timed claim operation on the authoritative host".into());
    }
    Ok(())
}

fn active(task: &ForumTask) -> bool {
    matches!(task.status.as_str(), "claimed" | "in_progress" | "running")
}

// The first bound value is one sample of host time for the whole read.
pub(super) const ACTIVE_AT: &str = "status IN ('claimed','in_progress','running')
    AND coalesce(json_extract(envelope_json,'$.expires_at_secs') > ?1, 1)";

// Expiry changes the display, never the recorded holder or fence. The host
// checks its own clock again when a caller requests a transition.
pub(super) fn display_status(status: &str, deadline: Option<u64>, now: u64) -> &str {
    if status == "claimed" && deadline.is_some_and(|end| now >= end) {
        "expired"
    } else {
        status
    }
}

fn read_task(db: &SqliteConn, id: &str) -> Result<Option<ForumTask>, String> {
    let sql = "SELECT id,project,title,status,assignee,fence,advisory_paths_json,updated_at_secs,
        json_extract(envelope_json,'$.depends_on'),json_extract(envelope_json,'$.expires_at_secs') FROM plugin_forum__tasks WHERE id=?1";
    let Some(row) = db.query(sql, &[id.into()])?.pop() else {
        return Ok(None);
    };
    let depends_on=match row.get_opt_string(8) {
        Some(json) => serde_json::from_str(&json).map_err(|e|format!("invalid Forum task dependencies: {e}"))?,
        None => db.query("SELECT depends_on_id FROM plugin_forum__task_deps WHERE task_id=?1 ORDER BY depends_on_id",&[id.into()])?.iter().map(|r|r.get_string(0)).collect(),
    };
    Ok(Some(ForumTask {
        id: row.get_string(0),
        project: row.get_string(1),
        title: row.get_string(2),
        status: row.get_string(3),
        assignee: row.get_opt_string(4),
        fence: row.get_i64(5),
        advisory_paths: row.json(6).map_err(|e| e.to_string())?,
        updated_at_secs: row.get_u64(7),
        expires_at_secs: row.0[9].as_i64().and_then(|n| n.try_into().ok()),
        depends_on,
    }))
}

fn check_holder(current: &ForumTask, expected: &ForumTask) -> Result<(), String> {
    if !active(current)
        || current.assignee.is_none()
        || current.project != expected.project
        || current.fence != expected.fence
        || current.assignee != expected.assignee
    {
        return Err("Forum task holder, project or fence changed".into());
    }
    Ok(())
}

fn overlapping(db: &SqliteConn, task: &ForumTask, now: u64) -> Result<Vec<String>, String> {
    let rows = db.query(
        &format!(
            "SELECT id,advisory_paths_json FROM plugin_forum__tasks
            WHERE {ACTIVE_AT} AND project=?2 AND id!=?3 ORDER BY id"
        ),
        &[
            now.into(),
            task.project.as_str().into(),
            task.id.as_str().into(),
        ],
    )?;
    let mut peers = Vec::new();
    for row in rows {
        let paths: Vec<String> = row.json(1).map_err(|e| e.to_string())?;
        if paths_overlap(&paths, &task.advisory_paths) {
            peers.push(row.get_string(0))
        }
    }
    Ok(peers)
}

fn write_claim(
    db: &SqliteConn,
    stamp: &HlcStamp,
    task: &ForumTask,
    timed: bool,
) -> Result<(), String> {
    let mut envelope = serde_json::to_value(task).map_err(|e| e.to_string())?;
    if timed {
        envelope["claim_protocol"] = serde_json::json!("host-v1");
        // Relay column clocks need explicit clears to remove a released holder and deadline.
        envelope["assignee"] = serde_json::json!(task.assignee);
        envelope["expires_at_secs"] = serde_json::json!(task.expires_at_secs);
    }
    scrub_secrets(&mut envelope);
    db.execute("INSERT INTO plugin_forum__tasks(id,project,title,status,assignee,fence,advisory_paths_json,hlc,envelope_json,updated_at_secs)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
        ON CONFLICT(id) DO UPDATE SET title=excluded.title,status=excluded.status,assignee=excluded.assignee,fence=excluded.fence,advisory_paths_json=excluded.advisory_paths_json,hlc=excluded.hlc,envelope_json=excluded.envelope_json,updated_at_secs=excluded.updated_at_secs",
        &[task.id.as_str().into(),task.project.as_str().into(),task.title.as_str().into(),task.status.as_str().into(),task.assignee.clone().into(),task.fence.into(),serde_json::to_string(&task.advisory_paths).map_err(|e|e.to_string())?.into(),stamp.as_str().into(),envelope.to_string().into(),task.updated_at_secs.into()])?;
    project_dependencies(db, task, stamp)
}

impl VaporStore {
    /// Claim a new or released task. Repeating the same claim returns the current fence.
    #[allow(clippy::too_many_arguments)]
    pub fn forum_claim_task(
        &self,
        project: &str,
        task_id: &str,
        title: &str,
        assignee: &str,
        advisory_paths: &[String],
        depends_on: &[String],
        now_secs: u64,
    ) -> Result<ForumClaimOutcome, String> {
        if project.trim().is_empty() || task_id.trim().is_empty() || assignee.trim().is_empty() {
            return Err("Supply a project, task ID and holder".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = guard.stamp(now_secs.saturating_mul(1000).max(now_ms_system()))?;
        guard.conn.with_tx(|db| {
            require_legacy_id(db, task_id)?;
            let mut fence = 0;
            if let Some(current) = read_task(db, task_id)? {
                if current.project != project {
                    return Err("Forum task belongs to another project".into());
                }
                if active(&current) {
                    if current.assignee.as_deref() != Some(assignee) {
                        return Err("Forum task already has an active holder".into());
                    }
                    if current.title != title
                        || current.advisory_paths != advisory_paths
                        || current.depends_on != depends_on
                    {
                        return Err("Use the current fence to edit this Forum claim".into());
                    }
                    return Ok(ForumClaimOutcome {
                        overlapping_tasks: overlapping(db, &current, now_secs)?,
                        task: current,
                    });
                }
                if !matches!(
                    current.status.as_str(),
                    "ready" | "open" | "released" | "todo"
                ) {
                    return Err("Forum task is unavailable for a claim".into());
                }
                fence = current.fence;
            }
            let next = fence.checked_add(1).ok_or("Forum claim fence overflow")?;
            let task = ForumTask {
                id: task_id.into(),
                project: project.into(),
                title: title.into(),
                assignee: Some(assignee.into()),
                status: "claimed".into(),
                advisory_paths: advisory_paths.to_vec(),
                depends_on: depends_on.to_vec(),
                updated_at_secs: now_secs,
                expires_at_secs: None,
                fence: next,
            };
            let overlapping_tasks = overlapping(db, &task, now_secs)?;
            write_claim(db, &stamp, &task, false)?;
            Ok(ForumClaimOutcome {
                task,
                overlapping_tasks,
            })
        })
    }

    pub fn forum_update_claim(
        &self,
        expected: &ForumTask,
        title: &str,
        paths: &[String],
        depends_on: &[String],
        now: u64,
    ) -> Result<ForumClaimOutcome, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = guard.stamp(now.saturating_mul(1000).max(now_ms_system()))?;
        guard.conn.with_tx(|db| {
            let mut task = read_task(db, &expected.id)?.ok_or("Forum task not found")?;
            require_legacy_id(db, &task.id)?;
            check_holder(&task, expected)?;
            task.title = title.into();
            task.advisory_paths = paths.to_vec();
            task.depends_on = depends_on.to_vec();
            task.updated_at_secs = now;
            task.fence = task
                .fence
                .checked_add(1)
                .ok_or("Forum claim fence overflow")?;
            let overlapping_tasks = overlapping(db, &task, now)?;
            write_claim(db, &stamp, &task, false)?;
            Ok(ForumClaimOutcome {
                task,
                overlapping_tasks,
            })
        })
    }

    pub fn forum_release_claim(&self, expected: &ForumTask, now: u64) -> Result<ForumTask, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = guard.stamp(now.saturating_mul(1000).max(now_ms_system()))?;
        guard.conn.with_tx(|db| {
            let mut task = read_task(db, &expected.id)?.ok_or("Forum task not found")?;
            require_legacy_id(db, &task.id)?;
            check_holder(&task, expected)?;
            task.assignee = None;
            task.status = "ready".into();
            task.updated_at_secs = now;
            task.fence = task
                .fence
                .checked_add(1)
                .ok_or("Forum claim fence overflow")?;
            write_claim(db, &stamp, &task, false)?;
            Ok(task)
        })
    }
}

#[cfg(test)]
mod deadline_tests;
