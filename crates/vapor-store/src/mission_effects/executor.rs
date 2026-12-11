// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{SqliteConn, VaporStore};
use serde_json::{Value, json};
use vapor_kernel::{
    Config,
    ids::EffectKey,
    mailbox::{EffectResult, Occurrence},
};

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

impl MissionEffect {
    fn fail(&self, conn: &SqliteConn, reason: &str, at: u64) -> Result<bool, String> {
        settle(
            conn,
            &self.mission,
            &self.key,
            "failed",
            Some(reason),
            None,
            at,
        )
    }
}

/// Start limits resolved by the daemon from the same definition head that the
/// durable-record callback checks before making the keyed record.
#[derive(Clone, Debug)]
pub struct LaunchPolicy {
    pub global_head: Option<String>,
    pub verified_bytes: usize,
    pub max_parallel: u64,
    pub unattended: u64,
    pub starts_per_hour: u64,
    pub harness: Option<String>,
    pub model: Option<String>,
}

/// A refusal before the keyed record is written. Once that record exists,
/// only observation can settle the launch.
#[derive(Clone, Copy)]
pub enum LaunchRefusal {
    Dispatch,
    Invalid,
    Reference,
    Settings,
}

impl LaunchRefusal {
    fn reason(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Invalid => "invalid",
            Self::Reference => "reference",
            Self::Settings => "settings",
        }
    }
}

impl Default for LaunchPolicy {
    fn default() -> Self {
        Self {
            global_head: None,
            verified_bytes: 0,
            max_parallel: 1,
            unattended: 8,
            starts_per_hour: 12,
            harness: None,
            model: None,
        }
    }
}

impl VaporStore {
    #[cfg(test)]
    pub fn planned_mission_effects(&self, limit: u32) -> Result<Vec<MissionEffect>, String> {
        self.planned_mission_effects_at(limit, i64::MAX as u64)
    }
    pub fn planned_mission_effects_at(
        &self,
        limit: u32,
        at: u64,
    ) -> Result<Vec<MissionEffect>, String> {
        self.ready_effects(limit, at, false, false)
    }

    pub fn ready_browser_reads(&self, limit: u32, at: u64) -> Result<Vec<MissionEffect>, String> {
        self.ready_effects(limit, at, true, true)
    }
    pub fn ready_mission_reads(&self, limit: u32, at: u64) -> Result<Vec<MissionEffect>, String> {
        self.ready_effects(limit, at, true, false)
    }

    fn ready_effects(
        &self,
        limit: u32,
        at: u64,
        background: bool,
        browser_only: bool,
    ) -> Result<Vec<MissionEffect>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(Vec::new());
        };
        let rows = inner.conn.query_cached(
            "SELECT e.mission,e.key,e.command,e.args,e.target,e.started_at,a.prompt_ref,a.project FROM mission_effects e
             JOIN mission_actors a ON a.id=e.mission WHERE (e.state='planned' OR ((e.command='browser.read@1' AND e.state IN ('started','unknown') OR e.command='turn.summarize@1' AND e.state='started')))
                 AND (e.command IN ('browser.read@1','turn.summarize@1'))=?5 AND (?6=0 OR e.command='browser.read@1')
                 AND (e.class='outside' OR e.command='turn.summarize@1') AND e.next_attempt<=?2 AND a.origin_host=?3 AND a.claim_state='held'
                 AND NOT (e.command='session.stop@1' AND json_extract(e.args,'$.mode')='turn_end'
                     AND EXISTS(SELECT 1 FROM core_tasks t WHERE t.id=e.target AND t.deleted=0
                                  AND json_extract(t.record_json,'$.state') IN ('launching','working')
                                  AND EXISTS(SELECT 1 FROM task_history_origins o WHERE o.task_rowid=t.rowid
                                             AND o.origin IN ('h:'||?3,'d:'||?4))))
             ORDER BY e.created,e.mission,e.claim,e.step,e.idx LIMIT ?1",
            &[i64::from(limit.min(32)).into(), at.into(), host.into(), crate::hlc::normalize_device_hex16(host).into(), i64::from(background).into(),i64::from(browser_only).into()],
        )?;
        rows.iter()
            .map(|row| {
                Ok(MissionEffect {
                    mission: row.get_string(0),
                    key: row.get_string(1),
                    command: row.get_string(2),
                    args: row.json(3).map_err(|_| "invalid stored effect arguments")?,
                    target: row.get_opt_string(4),
                    initial_prompt: row.json(6).ok(),
                    project: row.get_opt_string(7),
                    started_at: row
                        .0
                        .get(5)
                        .and_then(|v| v.as_i64())
                        .and_then(|n| u64::try_from(n).ok()),
                })
            })
            .collect()
    }

    /// Queues exactly one non-repeatable wrapper message in the same transaction
    /// that records the effect as started. Claim, subject and generation can all
    /// change after planning; the earlier snapshot grants nothing at this boundary.
    pub fn start_mission_prompt(&self, effect: &MissionEffect, at: u64) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT e.args,e.target,e.generation,e.once_key,a.claim,e.claim,a.claim_state
                 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission WHERE e.mission=?1 AND e.key=?2
                   AND e.state='planned' AND e.command='session.prompt@1' AND a.origin_host=?3",
                &[
                    effect.mission.as_str().into(),
                    effect.key.as_str().into(),
                    host.into(),
                ],
            )?;
            let Some(row) = rows.first() else {
                return Ok(false);
            };
            if row.get_u64(4) != row.get_u64(5) || row.get_string(6) != "held" {
                return effect.fail(conn, "claim_lost", at);
            }
            let args: Value = row.json(0).map_err(|_| "invalid stored prompt arguments")?;
            let (Some(target), Some(text)) = (row.get_opt_string(1), args["text"].as_str()) else {
                return effect.fail(conn, "invalid", at);
            };
            if text.trim().is_empty()
                || text.chars().count() > 450
                || text.chars().any(char::is_control)
            {
                return effect.fail(conn, "invalid", at);
            }
            let found = conn.query_cached(
                "SELECT c.status,json_extract(t.record_json,'$.session_id'),json_extract(t.record_json,'$.state'),
                    EXISTS(SELECT 1 FROM task_history_origins o WHERE o.task_rowid=t.rowid
                           AND o.origin IN ('h:'||?4,'d:'||?5))
                 FROM mission_children c JOIN core_tasks t ON c.child='session/'||t.id WHERE c.mission=?1
                 AND t.id=?2 AND c.generation=?3 AND t.deleted=0",
                &[
                    effect.mission.as_str().into(),
                    target.as_str().into(),
                    row.get_u64(2).into(),
                    host.into(),
                    crate::hlc::normalize_device_hex16(host).into(),
                ],
            )?;
            let Some(child) = found.first() else {
                return effect.fail(conn, "moved", at);
            };
            if child.get_i64(3) == 0 {
                return effect.fail(conn, "moved", at);
            }
            if !matches!(child.get_string(0).as_str(), "running" | "paused")
                || matches!(child.get_string(2).as_str(), "exited" | "failed")
            {
                return effect.fail(conn, "ended", at);
            }
            let Some(wrapper) = child.get_opt_string(1) else {
                return effect.fail(conn, "not_reader", at);
            };
            if conn
                .query_cached(
                    "SELECT 1 FROM session_inbox_readers WHERE wrapper_session=?1",
                    &[wrapper.as_str().into()],
                )?
                .is_empty()
            {
                return effect.fail(conn, "not_reader", at);
            }
            if unknown_blocks(conn, &effect.mission, &effect.key)? {
                return effect.fail(conn, "unknown_pending", at);
            }
            if !claim_once(
                conn,
                &effect.mission,
                &effect.key,
                row.get_opt_string(3).as_deref(),
                at,
            )? {
                return Ok(true);
            }
            let address = format!("mission/{}#fx={}", effect.mission, effect.key);
            conn.execute_cached(
                "INSERT INTO session_inbox(id,session,wrapper_session,text,source,state,created,requeue)
                 VALUES(?1,?2,?3,?4,'mission_effect','queued',?5,0)",
                &[
                    address.into(),
                    target.into(),
                    wrapper.into(),
                    text.into(),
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

    /// The first recovery pass fences still-queued requests. A claim wins the
    /// race with cancellation or it does not. An unresolved claim remains open
    /// to a late wrapper settlement even after the effect was marked unknown.
    pub fn observe_mission_prompts(&self, restart: bool, at: u64) -> Result<usize, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(0);
        };
        inner.conn.with_tx(|conn| {
            let candidates = conn.query_cached(
                "SELECT e.mission,e.key,i.id,i.state,i.outcome FROM mission_effects e JOIN mission_actors a ON a.id=e.mission AND a.origin_host=?3
                 LEFT JOIN session_inbox i ON i.id='mission/'||e.mission||'#fx='||e.key
                 WHERE e.command='session.prompt@1' AND e.state IN ('started','unknown')
                   AND ((e.state='started' AND (?1=1 OR (i.state='claimed' AND ?2>=i.claimed_at+120)))
                     OR i.state IN ('delivered','cancelled')
                     OR (i.state='failed' AND (e.state='started' OR i.outcome IN ('refused','left_in_editor','empty','session_ended'))))
                 ORDER BY e.created,e.mission,e.step,e.idx LIMIT 16",
                &[i64::from(restart).into(), at.into(),host.into()],
            )?;
            let mut changed = 0;
            for row in candidates {
                let mission = row.get_string(0);
                let key = row.get_string(1);
                let (state, reason, result) = match row.get_string(3).as_str() {
                    "delivered" => ("ok", None, Some(json!({"delivered":true}))),
                    "failed" => match row.get_string(4).as_str() {
                        "left_in_editor" => ("failed", Some("left_in_editor"), None),
                        "refused" | "empty" => ("failed", Some("refused"), None),
                        "session_ended" => ("failed", Some("ended"), None),
                        // A partial write or an unconfirmed Enter may have reached the harness.
                        _ => ("unknown", Some("unclear"), None),
                    },
                    "cancelled" => ("failed", Some("cancelled"), None),
                    "queued" => {
                        let fenced = conn.execute_cached(
                            "UPDATE session_inbox SET state='cancelled',outcome='cancelled',settled_at=?2
                             WHERE id=?1 AND requeue=0 AND state='queued'",
                            &[row.get_string(2).into(), at.into()],
                        )?;
                        if fenced == 1 {
                            ("failed", Some("cancelled"), None)
                        } else {
                            ("unknown", Some("unclear"), None)
                        }
                    }
                    _ => ("unknown", Some("unclear"), None),
                };
                changed += usize::from(settle(
                    conn,
                    &mission,
                    &key,
                    state,
                    reason,
                    result.as_ref(),
                    at,
                )?);
            }
            Ok(changed)
        })
    }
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

pub(super) fn record_subjects(
    conn: &SqliteConn,
    mission: &str,
    key: &str,
    command: &str,
    args: &Value,
) -> Result<(), String> {
    let prompt = match command {
        "session.prompt" => args["text"].as_str().map(|text| json!({"text":text})),
        "session.start" if args["prompt"]["from"] == "mission" => conn
            .query_cached(
                "SELECT prompt_ref FROM mission_actors WHERE id=?1",
                &[mission.into()],
            )?
            .first()
            .and_then(|r| r.json(0).ok()),
        "session.start" => args.get("prompt").cloned(),
        _ => None,
    };
    let id = prompt
        .as_ref()
        .map(|p| super::admission::request_digest("prompt", p))
        .transpose()?;
    conn.execute_cached(
        "UPDATE mission_effects SET prompt_ref=?3,continues=?4 WHERE mission=?1 AND key=?2",
        &[
            mission.into(),
            key.into(),
            id.into(),
            args["continue"].as_str().map(str::to_owned).into(),
        ],
    )?;
    Ok(())
}

fn defer(conn: &SqliteConn, effect: &MissionEffect, reason: &str, at: u64) -> Result<(), String> {
    conn.execute_cached(
        "UPDATE mission_effects SET reason=?3,next_attempt=?4 WHERE mission=?1 AND key=?2 AND state='planned'",
        &[
            effect.mission.as_str().into(),
            effect.key.as_str().into(),
            reason.into(),
            at.saturating_add(1).into(),
        ],
    )?;
    Ok(())
}

pub(super) fn claim_once(
    conn: &SqliteConn,
    mission: &str,
    key: &str,
    once: Option<&str>,
    at: u64,
) -> Result<bool, String> {
    let Some(once) = once else { return Ok(true) };
    let added = conn.execute_cached(
        "INSERT INTO mission_once(mission,key,first_effect,at) VALUES(?1,?2,?3,?4)
         ON CONFLICT(mission,key) DO NOTHING",
        &[mission.into(), once.into(), key.into(), at.into()],
    )?;
    if added == 1 {
        return Ok(true);
    }
    let existing = conn.query_cached(
        "SELECT first_effect FROM mission_once WHERE mission=?1 AND key=?2",
        &[mission.into(), once.into()],
    )?;
    settle(
        conn,
        mission,
        key,
        "failed",
        Some("duplicate"),
        Some(&json!({"first":existing[0].get_string(0)})),
        at,
    )?;
    Ok(false)
}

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
    if changed == 0 {
        return Ok(false);
    }
    let rows = conn.query_cached(
        "SELECT e.notify,e.command,e.once_key,e.resolved_by,a.origin_host FROM mission_effects e
         JOIN mission_actors a ON a.id=e.mission WHERE e.mission=?1 AND e.key=?2",
        &[mission.into(), key.into()],
    )?;
    let e = &rows[0];
    let host = e.get_string(4);
    let write = crate::notifications::Write {
        host: &host,
        request_id: None,
        writer: "kernel",
        trust: vapor_events::Trust::Internal,
        now: vapor_events::Timestamp::from_secs(at),
    };
    let observed = e.get_opt_string(3).as_deref() == Some("observe");
    let notification_key = format!("mission/{mission}/effect/{key}");
    if state == "failed" && e.get_string(1) == "session.start@1" {
        conn.execute_cached(
            "UPDATE mission_children SET status='exited',exit_reason='failed'
             WHERE mission=?1 AND status='starting' AND child='session/'||(
                 SELECT target FROM mission_effects WHERE mission=?1 AND key=?2)
             AND generation=(SELECT generation FROM mission_effects WHERE mission=?1 AND key=?2)
             AND NOT EXISTS(SELECT 1 FROM core_tasks t WHERE 'session/'||t.id=mission_children.child AND t.deleted=0)",
            &[mission.into(), key.into()],
        )?;
        let ended = conn.execute_cached(
            "UPDATE mission_actors SET status='ended',outcome='failed',outcome_reason=?2,ended_at=?3
             WHERE id=?1 AND kept=0 AND status='active'
               AND NOT EXISTS(SELECT 1 FROM mission_child_stays WHERE mission=?1)
               AND NOT EXISTS(SELECT 1 FROM mission_children WHERE mission=?1 AND status!='exited')
               AND NOT EXISTS(SELECT 1 FROM mission_effects WHERE mission=?1 AND command='session.start@1'
                               AND state IN ('planned','started','ok','unknown'))",
            &[mission.into(), reason.map(str::to_owned).into(), at.into()],
        )?;
        if ended != 0 {
            super::local::lifecycle(conn, mission, "mission.ended", &format!("{key}/ended"), at)?;
        }
    }
    if state == "unknown" {
        use vapor_notify::record::{How, Kind, Origin, Urgency};
        let content = super::local::mission_notification(
            mission,
            Kind::Problem,
            Origin {
                how: How::Detected,
                signal: "mission_effect_unknown".into(),
            },
            Urgency::Passive,
            "An action needs its outcome checked",
        );
        crate::notifications::open_in(
            conn,
            &write,
            &crate::notifications::fresh_id()?,
            &notification_key,
            content,
        )?;
    } else if observed {
        crate::notifications::clear_in(conn, &write, &notification_key)?;
    }
    if state == "ok" && e.get_i64(0) == 0 && !observed {
        return Ok(true);
    }
    let result_kind = match state {
        "ok" => EffectResult::Ok,
        "failed" => EffectResult::Failed,
        "unknown" => EffectResult::Unknown,
        _ => return Err("unknown effect result".into()),
    };
    let occurrence = Occurrence::Effect {
        key: key
            .parse::<EffectKey>()
            .map_err(|_| "invalid stored effect key")?,
        result: result_kind,
    };
    let body = json!({"key":key,"command":e.get_string(1),"once":e.get_opt_string(2),"reason":reason,"result":result,
                   "settled_at_ms":at.saturating_mul(1000)});
    let added = conn.execute_cached(
        "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
         VALUES(?1,'normal',?2,?3,'effect','kernel',?4,?5,?6,?6) ON CONFLICT(mission,key) DO NOTHING",
        &[
            mission.into(),
            occurrence.key(&Config::default()).into(),
            occurrence.kind().into(),
            format!("mission/{mission}#fx={key}").into(),
            body.to_string().into(),
            at.into(),
        ],
    )?;
    if added == 1 {
        conn.execute_cached(
            "UPDATE mission_mailbox SET ready=seq WHERE seq=last_insert_rowid()",
            &[],
        )?;
    }
    Ok(true)
}

mod session;
