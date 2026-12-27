// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [work.request] Decisions that depend on other durable records run inside
//! the transaction that changes the work revision. No job is run here.
use super::*;

/// Open requests are bounded to 128. Match the pinned runner key as well as
/// the display name. A shared host must also enforce its own display limit
/// for submissions from other databases or CI providers.
pub(super) fn upgrade_fence(conn: &SqliteConn, record: &Record, edit: &Edit) -> Result<(), String> {
    let Edit::Upgrade { change } = edit else {
        return Ok(());
    };
    if !matches!(
        change,
        UpgradeEdit::Propose { .. } | UpgradeEdit::Authorize { .. } | UpgradeEdit::Claim { .. }
    ) {
        return Ok(());
    }
    if let Subject::Mission(id) = &record.owner {
        let active = conn.query_cached(
            "SELECT 1 FROM missions WHERE id=?1 AND status='active' AND done=0
             AND NOT EXISTS (SELECT 1 FROM mission_log WHERE mission_id=?1 AND kind='brief'
                             AND request_id LIKE 'start/shepherd/%')",
            &[id.as_str().into()],
        )?;
        if active.is_empty() {
            return Err("Choose an active project mission outside Shepherd.".into());
        }
    }
    for dep in &record.dependencies {
        if decision(conn, &record.project, &dep.topic)? != Some(dep.number) {
            return Err("Review the current Field decision before the upgrade.".into());
        }
    }
    if matches!(change, UpgradeEdit::Claim { .. }) {
        let job = record
            .upgrade
            .as_deref()
            .ok_or("Read the current proposal.")?;
        let busy = conn.query_cached(
            "SELECT 1 FROM work_records WHERE open=1 AND id<>?1
             AND json_extract(state,'$.upgrade.phase')='claimed'
             AND (json_extract(state,'$.upgrade.plan.runner')=?2
                  OR json_extract(state,'$.upgrade.public_key')=?3) LIMIT 1",
            &[
                record.id.into(),
                job.plan.runner.as_str().into(),
                job.public_key.as_str().into(),
            ],
        )?;
        if !busy.is_empty() {
            return Err("The runner has an unresolved job. Wait for its receipt.".into());
        }
    }
    Ok(())
}
