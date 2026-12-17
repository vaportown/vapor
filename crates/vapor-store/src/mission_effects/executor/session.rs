// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keyed session starts and stops, and observations made after their callbacks.

use super::{
    LaunchPolicy, LaunchRefusal, MissionEffect, VaporStore, claim_once, defer, settle,
    unknown_blocks,
};
use serde_json::{Value, json};

impl VaporStore {
    /// Called from keyed dispatch's durable-record callback, before Rex can launch.
    /// The task, its stay, the fuel reservation and the started marker share one commit.
    pub fn record_mission_launch(
        &self,
        effect: &MissionEffect,
        task: &vapor_proto::TaskRecord,
        policy: &LaunchPolicy,
        at: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT e.target,e.generation,e.once_key,a.claim,e.claim,a.claim_state,a.status,
                 c.name,c.generation,e.args,a.definition_hash,a.definition_owner_rev FROM mission_effects e JOIN mission_actors a ON a.id=e.mission
                 LEFT JOIN mission_children c ON c.mission=e.mission AND c.child='session/'||e.target
                 WHERE e.mission=?1 AND e.key=?2 AND e.command='session.start@1' AND e.state='planned'
                 AND a.origin_host=?3",
                &[
                    effect.mission.as_str().into(),
                    effect.key.as_str().into(),
                    host.into(),
                ],
            )?;
            let Some(row) = rows.first() else {
                return Ok(false);
            };
            let args: Value = row.json(9).map_err(|_| "invalid stored launch arguments")?;
            let reason = if row.get_u64(3) != row.get_u64(4) || row.get_string(5) != "held" {
                Some("claim_lost")
            } else if row.get_string(6) == "paused" {
                Some("paused")
            } else if row.get_string(6) != "active" {
                Some("ending")
            } else if row.get_string(0) != task.id
                || row.get_opt_string(7).is_none()
                || row.get_u64(1) != row.get_u64(8)
            {
                Some("moved")
            } else if task.host_id.as_ref().is_some_and(|h| h.0 != host)
                || args
                    .get("cwd")
                    .and_then(Value::as_str)
                    .is_some_and(|cwd| cwd != task.cwd)
                || args
                    .get("project")
                    .and_then(Value::as_str)
                    .is_some_and(|p| p.trim_start_matches("project/") != task.project)
            {
                Some("settings")
            } else {
                None
            };
            if let Some(reason) = reason {
                effect.fail(conn, reason, at)?;
                return Ok(false);
            }
            if !conn
                .query_cached(
                    "SELECT 1 FROM core_tasks WHERE id=?1",
                    &[task.id.as_str().into()],
                )?
                .is_empty()
            {
                effect.fail(conn, "dispatch", at)?;
                return Ok(false);
            }
            if unknown_blocks(conn, &effect.mission, &effect.key)? {
                effect.fail(conn, "unknown_pending", at)?;
                return Ok(false);
            }
            use super::super::{LaunchDefinition, launch_definition};
            let current = launch_definition(conn, policy.verified_bytes)?;
            let agrees = match current {
                LaunchDefinition::Missing => policy.global_head.is_none(),
                LaunchDefinition::Present { hash, .. } => policy.global_head.as_ref() == Some(&hash),
                LaunchDefinition::Invalid => false,
            };
            if !agrees {
                // Recompute the effective limits at the new head before the next keyed attempt.
                defer(conn, effect, "settings_changed", at)?;
                return Ok(false);
            }
            let usage = conn.query_cached(
                "SELECT (SELECT count(*) FROM mission_children c JOIN core_tasks t
                 ON c.child='session/'||t.id AND t.deleted=0 WHERE c.mission=?1 AND c.status!='exited'),
                 (SELECT count(*) FROM mission_effects s JOIN mission_children c ON c.child='session/'||s.target
                     WHERE s.command='session.start@1' AND s.state IN ('started','unknown','ok') AND c.status!='exited'),
                 (SELECT count(*) FROM mission_effects s WHERE s.mission=?1 AND s.command='session.start@1'
                      AND s.started_at>=?2 AND s.started_at IS NOT NULL)",
                &[
                    effect.mission.as_str().into(),
                    at.saturating_sub(3600).into(),
                ],
            )?;
            // Resolve the actor pin under this same immediate transaction. A
            // control committed after selection must also bind a waiting start.
            let Some(limit) = super::super::limits::ceiling(
                conn, &effect.mission, row.text(10), row.get_u64(11)
            )? else {
                effect.fail(conn, "settings", at)?;
                return Ok(false);
            };
            if usage[0].get_u64(2) >= limit.starts_per_hour(policy.starts_per_hour) {
                effect.fail(conn, "rate", at)?;
                return Ok(false);
            }
            if usage[0].get_u64(0) >= limit.max_parallel(policy.max_parallel)
                || usage[0].get_u64(1) >= policy.unattended
            {
                defer(conn, effect, "waiting_slot", at)?;
                return Ok(false);
            }
            if policy
                .harness
                .as_deref()
                .is_some_and(|h| h != task.provider.as_str())
                || policy
                    .model
                    .as_ref()
                    .is_some_and(|m| Some(m) != task.model.as_ref())
            {
                effect.fail(conn, "settings", at)?;
                return Ok(false);
            }
            // Fuel reservations come from the mission's configured budget, not a request's claimed cost.
            if args
                .get("harness")
                .and_then(Value::as_str)
                .is_some_and(|name| name != task.provider.as_str())
                || ["model", "effort", "ultra", "permissions", "continue"]
                    .iter()
                    .any(|key| args.get(*key).is_some())
            {
                effect.fail(conn, "settings", at)?;
                return Ok(false);
            }
            // spec[impl mission.fuel.parts]
            // Only the summary call may reserve its grant or settle it against a receipt.
            let budgets = conn.query_cached(
                "SELECT budget_id,limit_microfuel,spent,reserved,debt,start_floor
                 FROM mission_budgets WHERE owner=?1 AND budget_id!='turn.summarize'",
                &[effect.mission.as_str().into()],
            )?;
            let available = budgets
                .iter()
                .filter_map(|budget| {
                    let limit = budget.0.get(1)?.as_i64()?;
                    Some(
                        limit
                            .saturating_sub(budget.get_i64(2))
                            .saturating_sub(budget.get_i64(3))
                            .saturating_sub(budget.get_i64(4)),
                    )
                })
                .min();
            let floor = budgets
                .iter()
                .map(|budget| budget.get_i64(5))
                .max()
                .unwrap_or(0);
            if available.is_some_and(|amount| amount <= 0 || amount < floor) {
                effect.fail(conn, "fuel", at)?;
                return Ok(false);
            }
            if !claim_once(
                conn,
                &effect.mission,
                &effect.key,
                row.get_opt_string(2).as_deref(),
                at,
            )? {
                return Ok(false);
            }
            if let Some(reserve) = available {
                for budget in &budgets {
                    let id = budget.get_string(0);
                    conn.execute_cached(
                        "INSERT INTO mission_budget_entries(owner,budget_id,effect,movement,amount,at)
                         VALUES(?1,?2,?3,'reserve',?4,?5)",
                        &[
                            effect.mission.as_str().into(),
                            id.as_str().into(),
                            effect.key.as_str().into(),
                            reserve.into(),
                            at.into(),
                        ],
                    )?;
                    conn.execute_cached(
                        "UPDATE mission_budgets SET reserved=reserved+?3 WHERE owner=?1 AND budget_id=?2",
                        &[
                            effect.mission.as_str().into(),
                            id.as_str().into(),
                            reserve.into(),
                        ],
                    )?;
                }
            }
            let stamp = inner.stamp(task.updated_at_secs.saturating_mul(1000))?;
            crate::write_task(conn, inner.fts5_enabled, stamp, task, 0, Some(host))?;
            conn.execute_cached(
                "INSERT INTO mission_child_stays(child,mission,name,from_log_seq,generation,joined_at,joined_by)
                 VALUES(?1,?2,?3,0,?4,?5,'launch')",
                &[
                    format!("session/{}", task.id).into(),
                    effect.mission.as_str().into(),
                    row.get_string(7).into(),
                    row.get_u64(1).into(),
                    at.into(),
                ],
            )?;
            conn.execute_cached(
                "UPDATE mission_effects SET state='started',reason=NULL,started_at=?3 WHERE mission=?1 AND key=?2",
                &[
                    effect.mission.as_str().into(),
                    effect.key.as_str().into(),
                    at.into(),
                ],
            )?;
            Ok(true)
        })
    }

    /// A stop is eligible for a signal only after this exact generation was claimed.
    pub fn begin_mission_stop(
        &self,
        effect: &MissionEffect,
        close_now: bool,
        at: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT e.claim,a.claim,a.claim_state,e.generation,c.generation,c.status,e.once_key,t.id,
                    EXISTS(SELECT 1 FROM task_history_origins o WHERE o.task_rowid=t.rowid
                           AND o.origin IN ('h:'||?4,'d:'||?5)),json_extract(t.record_json,'$.state')
                 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission LEFT JOIN mission_children c
                 ON c.mission=e.mission AND c.child='session/'||e.target LEFT JOIN core_tasks t ON t.id=e.target AND t.deleted=0
                 WHERE e.mission=?1 AND e.key=?2 AND e.state='planned' AND e.command='session.stop@1' AND e.target=?3 AND a.origin_host=?4",
                &[
                    effect.mission.as_str().into(),
                    effect.key.as_str().into(),
                    effect.target.clone().into(),
                    host.into(),
                    crate::hlc::normalize_device_hex16(host).into(),
                ],
            )?;
            let Some(row) = rows.first() else {
                return Ok(false);
            };
            let reason = if row.get_u64(0) != row.get_u64(1) || row.get_string(2) != "held" {
                Some("claim_lost")
            } else if row.get_opt_string(5).is_none() || row.get_u64(3) == 0 || row.get_u64(3) != row.get_u64(4) {
                Some("moved")
            } else if row.get_opt_string(7).is_none() || row.get_string(5) == "exited" {
                Some("ended")
            } else if row.get_i64(8) == 0 {
                Some("moved")
            } else if matches!(row.get_string(9).as_str(), "exited" | "failed") {
                Some("ended")
            } else {
                None
            };
            if let Some(reason) = reason {
                effect.fail(conn, reason, at)?;
                return Ok(false);
            }
            if !claim_once(
                conn,
                &effect.mission,
                &effect.key,
                row.get_opt_string(6).as_deref(),
                at,
            )? {
                return Ok(false);
            }
            Ok(conn.execute_cached(
                "UPDATE mission_effects SET state='started',reason=NULL,started_at=?3,stop_closed=?4 WHERE mission=?1 AND key=?2",
                &[
                    effect.mission.as_str().into(),
                    effect.key.as_str().into(),
                    at.into(),
                    close_now.into(),
                ],
            )? == 1)
        })
    }

    /// After an interrupt, a still-owned session may be closed once it reaches
    /// an idle prompt. A lost claim, moved generation, or expired signal never closes it.
    pub fn claim_idle_stops(&self, at: u64) -> Result<Vec<(String, u64)>, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(Vec::new());
        };
        inner.conn.with_tx(|conn| {
            let ready = conn.query_cached(
                "SELECT e.mission,e.key,t.id,json_extract(t.record_json,'$.updated_at_secs')
                 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission AND a.claim=e.claim AND a.claim_state='held' AND a.origin_host=?2
                 JOIN mission_children c ON c.mission=e.mission AND c.child='session/'||e.target AND c.generation=e.generation
                 JOIN core_tasks t ON t.id=e.target AND t.deleted=0 WHERE e.command='session.stop@1' AND e.state='started'
                 AND EXISTS(SELECT 1 FROM task_history_origins o WHERE o.task_rowid=t.rowid AND o.origin IN ('h:'||?2,'d:'||?3))
                 AND e.stop_closed=0 AND e.started_at+60>?1 AND json_extract(t.record_json,'$.state') IN ('idle','waiting')
                 ORDER BY e.started_at,e.mission,e.step LIMIT 16",
                &[at.into(), host.into(), crate::hlc::normalize_device_hex16(host).into()],
            )?;
            let mut work = Vec::new();
            for row in ready {
                if conn.execute_cached(
                    "UPDATE mission_effects SET stop_closed=1 WHERE mission=?1 AND key=?2 AND stop_closed=0 AND state='started'",
                    &[row.get_string(0).into(), row.get_string(1).into()],
                )? == 1
                {
                    work.push((row.get_string(2), row.get_u64(3)));
                }
            }
            Ok(work)
        })
    }

    /// A keyed launch rejected before its callback has not crossed the execution
    /// boundary. A later transport error after the durable record is observational.
    pub fn refuse_unstarted_launch(
        &self,
        effect: &MissionEffect,
        reason: LaunchRefusal,
        at: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT 1 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission AND a.origin_host=?3 WHERE e.mission=?1 AND e.key=?2
                 AND e.state='planned' AND e.command='session.start@1' AND e.next_attempt<=?4",
                &[
                    effect.mission.as_str().into(),
                    effect.key.as_str().into(),
                    host.into(),
                    at.into(),
                ],
            )?;
            if rows.is_empty() {
                return Ok(false);
            }
            effect.fail(conn, reason.reason(), at)
        })
    }

    pub fn observe_mission_sessions(&self, boot: u64, at: u64) -> Result<usize, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(0);
        };
        inner.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT e.mission,e.key,e.command,e.target,e.started_at,t.record_json,t.facets_json,e.state
                 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission AND a.origin_host=?3
                 LEFT JOIN core_tasks t ON t.id=e.target AND t.deleted=0 AND EXISTS(
                     SELECT 1 FROM task_history_origins o WHERE o.task_rowid=t.rowid AND o.origin IN ('h:'||?3,'d:'||?4))
                 WHERE e.state IN ('started','unknown') AND e.command IN ('session.start@1','session.stop@1')
                 AND ((e.command='session.start@1' AND json_type(t.record_json,'$.session_id')='text')
                      OR (e.command='session.stop@1' AND json_extract(t.record_json,'$.state') IN ('exited','failed')
                          AND json_type(t.facets_json,'$.\"vapor.lost\"') IS NULL) OR
                      (e.state='started' AND ?1>=max(e.started_at,?2)+CASE e.command WHEN 'session.start@1' THEN 120 ELSE 60 END))
                 ORDER BY e.settled_at,e.started_at,e.mission,e.step,e.idx LIMIT 16",
                &[at.into(), boot.into(), host.into(), crate::hlc::normalize_device_hex16(host).into()],
            )?;
            let mut changed = 0;
            for row in rows {
                let mission = row.get_string(0);
                let key = row.get_string(1);
                let command = row.get_string(2);
                let target = row.get_string(3);
                let task = row.json::<vapor_proto::TaskRecord>(5).ok();
                let facets = row.json::<Value>(6).unwrap_or_default();
                let observed = if command == "session.start@1" {
                    task.as_ref().is_some_and(|t| t.session_id.is_some())
                } else {
                    task.as_ref().is_some_and(|t| {
                        matches!(
                            t.state,
                            vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
                        )
                    }) && facets.get(vapor_proto::LOST_FACET).is_none()
                };
                if observed {
                    changed += usize::from(settle(
                        conn,
                        &mission,
                        &key,
                        "ok",
                        None,
                        Some(&json!({"session":format!("session/{target}")})),
                        at,
                    )?);
                } else if row.get_string(7) == "started"
                    && at.saturating_sub(boot.max(row.get_u64(4)))
                        >= if command == "session.start@1" {
                            120
                        } else {
                            60
                        }
                {
                    changed += usize::from(settle(
                        conn,
                        &mission,
                        &key,
                        "unknown",
                        Some("unclear"),
                        None,
                        at,
                    )?);
                }
            }
            Ok(changed)
        })
    }
}
