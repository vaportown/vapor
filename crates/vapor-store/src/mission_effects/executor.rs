// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::SqliteConn;
use serde_json::Value;

/// Work selected from the local durable journal. The start transaction rereads
/// the row and its current subject before any call reaches a wrapper.
#[derive(Clone, Debug)]
pub struct MissionEffect {
    pub mission: String,
    pub key: String,
    pub command: String,
    pub args: Value,
    pub target: Option<String>,
    pub started_at: Option<u64>,
    pub initial_prompt: Option<Value>,
    pub project: Option<String>,
}

/// Check the journal again at start. Another action can become uncertain after
/// this one was planned. Both a launch's child name and its prompt are subjects.
pub(super) fn unknown_blocks(conn: &SqliteConn, mission: &str, key: &str) -> Result<bool, String> {
    let rows = conn.query_cached(
        "SELECT 1 FROM mission_effects e JOIN mission_effects u ON u.mission=e.mission
         AND u.state='unknown' WHERE e.mission=?1 AND e.key=?2
         AND ((e.command=u.command AND e.command!='session.stop@1'
                 AND (u.subject=e.subject OR (e.command='session.start@1' AND e.prompt_ref=u.prompt_ref)))
           OR (e.command='session.prompt@1' AND u.command='session.start@1' AND e.prompt_ref=u.prompt_ref)
           OR (e.command='session.start@1' AND u.command IN ('session.prompt@1','session.answer@1') AND e.continues=u.subject))
         LIMIT 1",
        &[mission.into(), key.into()],
    )?;
    Ok(!rows.is_empty())
}

/// Ends one effect. The actor that read results back is gone, so only the row changes.
pub(super) fn settle(
    conn: &SqliteConn,
    mission: &str,
    key: &str,
    state: &str,
    reason: Option<&str>,
    result: Option<&Value>,
    at: u64,
) -> Result<bool, String> {
    let changed = conn.execute_cached(
        "UPDATE mission_effects SET state=?3,reason=?4,result=?5,settled_at=?6,
         resolved_by=CASE WHEN state='unknown' THEN 'observe' ELSE resolved_by END
         WHERE mission=?1 AND key=?2 AND state!=?3 AND state IN ('planned','started','unknown')",
        &[
            mission.into(),
            key.into(),
            state.into(),
            reason.map(str::to_owned).into(),
            result.map(Value::to_string).into(),
            at.into(),
        ],
    )?;
    Ok(changed != 0)
}
