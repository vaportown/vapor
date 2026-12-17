// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local person selects a session before knowing its implicit Mission ID.
//! Resolve membership and commit the control together. The receipt belongs to
//! root so a lost reply can be recovered even after the session has gone away.

use super::{AdmissionAnswer, CommandWriter, VaporStore, first_answer, request_digest, valid_key};
use serde_json::json;
use vapor_kernel::{ids::MissionId, shapes::CommandRequest};
use vapor_proto::{
    missions::local::{Kept, KeptMission, KeptPage, PAGE_SIZE, Prompt},
    session_approval::Subject,
};

impl VaporStore {
    // spec[impl mission.keep.no-copy]
    pub fn keep_session_mission(
        &self,
        writer: CommandWriter<'_>,
        request_id: &str,
        subject: &Subject,
        live_pid: Option<u32>,
        at: u64,
    ) -> Result<AdmissionAnswer, String> {
        if !matches!(writer, CommandWriter::Person) {
            return Ok(AdmissionAnswer::refused(403, "grant"));
        }
        if !valid_key(request_id) || !subject.valid() {
            return Ok(AdmissionAnswer::refused(422, "invalid"));
        }
        let digest = request_digest("keep_session", &json!(subject))?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host().filter(|host| *host == subject.host_id) else {
            return Ok(AdmissionAnswer::refused(404, "mission"));
        };
        inner.conn.with_tx(|conn| {
            if let Some(first) = first_answer(conn, "root", "person", request_id, &digest)? {
                return Ok(first);
            }
            let Some(pid) = live_pid.filter(|pid| *pid > 0) else {
                return Ok(AdmissionAnswer::refused(409, "session"));
            };
            // A historical stay or a v1 source pointer never authorizes a keep.
            // Native continuation can advance generation without moving the child.
            let rows = conn.query_cached(
                "SELECT a.id,a.kept,a.status,a.claim_state,a.step
                 FROM core_tasks t JOIN mission_children c ON c.child='session/'||t.id
                 JOIN mission_child_stays s ON s.child=c.child AND s.to_log_seq IS NULL
                    AND s.mission=c.mission AND s.name=c.name AND s.generation=c.generation
                 JOIN mission_actors a ON a.id=c.mission
                 WHERE t.id=?1 AND t.deleted=0 AND a.origin_host=?2 AND a.parent='root'
                    AND a.v1_ledger IS NULL AND c.name='main' AND c.rule='adopted' AND c.kind='session'
                    AND s.joined_by IN ('launch','repair','continue') AND c.status IN ('running','paused')
                    AND json_extract(t.record_json,'$.host_id')=?2
                    AND json_extract(t.record_json,'$.created_at_secs')=?3
                    AND json_extract(t.record_json,'$.session_id')=?4
                    AND json_extract(t.record_json,'$.pid')=?5
                    AND json_extract(t.record_json,'$.state') IN ('working','waiting','idle')
                    AND json_type(t.facets_json,'$.\"vapor.mission\"') IS NULL",
                &[
                    subject.task_id.as_str().into(), host.into(), subject.created_at_secs.into(),
                    subject.session_id.as_str().into(), i64::from(pid).into(),
                ],
            )?;
            let [row] = rows.as_slice() else {
                return Ok(AdmissionAnswer::refused(409, "session"));
            };
            if row.get_string(3) != "held" {
                return Ok(AdmissionAnswer::refused(409, "claim_lost"));
            }
            if row.get_i64(1) != 0 || row.get_u64(4) == 0
                || !matches!(row.get_string(2).as_str(), "active" | "paused")
            {
                return Ok(AdmissionAnswer::refused(409, "mission"));
            }
            let mission = row.get_string(0);
            let id = mission.as_str();
            let answer = json!(Kept {
                mission:mission.clone(), kept:true, subject:subject.clone(), request_id:request_id.into(),
            });
            let key = format!("req/root/keep/{request_id}");
            conn.execute_cached(
                "UPDATE mission_actors SET kept=1,kept_at=?2,updated=max(updated,?2),
                    revision=revision+1,step=step+1 WHERE id=?1",
                &[id.into(), at.into()],
            )?;
            // The control is complete in this transaction. There is no executable
            // command in the normal lane, pending effect, or wrapper inbox entry.
            conn.execute_cached(
                "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,
                   first_at,last_at,state,step)
                 SELECT id,'control',?2,'command','command','person','mission/'||id,?3,?4,?4,'done',step
                 FROM mission_actors WHERE id=?1",
                &[id.into(), key.as_str().into(),
                  json!({"command":"keep_session","request_id":request_id}).to_string().into(), at.into()],
            )?;
            let entry = conn.query_cached("SELECT last_insert_rowid()", &[])?[0].get_u64(0);
            conn.execute_cached(
                "INSERT INTO mission_steps(mission,claim,step,entry,entry_kind,entry_key,definition,
                   revision_before,revision_after,handler,outcome,took_us,tx_us,at)
                 SELECT id,claim,step,?2,'command',?3,definition_hash,revision-1,revision,'kernel',
                   'committed',0,0,?4 FROM mission_actors WHERE id=?1",
                &[id.into(), entry.into(), key.into(), at.into()],
            )?;
            conn.execute_cached(
                "INSERT INTO mission_requests(mission,issuer,request_id,command,args_digest,
                  first_status,first_answer,entry,at)
                 VALUES('root','person',?1,'keep_session',?2,200,?3,?4,?5)",
                &[request_id.into(), digest.into(), answer.to_string().into(), entry.into(), at.into()],
            )?;
            Ok(AdmissionAnswer { status: 200, body: answer })
        })
    }
}

fn actor_id(id: &str) -> bool {
    id != "root" && MissionId::parse(id).is_ok()
}

impl VaporStore {
    /// One host snapshot. An ambiguous active child, an obsolete membership or
    /// a missing wrapper suppresses the subject, never the actor's own address.
    pub fn kept_missions(
        &self,
        writer: CommandWriter<'_>,
        host: &str,
        after: Option<&str>,
    ) -> Result<AdmissionAnswer, String> {
        if !matches!(writer, CommandWriter::Person) {
            return Ok(AdmissionAnswer::refused(403, "grant"));
        }
        if after.is_some_and(|id| !actor_id(id)) {
            return Ok(AdmissionAnswer::refused(422, "invalid"));
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.effects_host() != Some(host) {
            return Ok(AdmissionAnswer::refused(404, "mission"));
        }
        let rows = inner.conn.query_cached(
            "WITH page AS (
                SELECT id,substr(title,1,120) AS title,project,status,revision,claim_state
                FROM mission_actors
                WHERE origin_host=?1 AND id>?2 AND kept=1 AND parent='root' AND v1_ledger IS NULL
                ORDER BY id LIMIT ?3
             )
             SELECT a.id,a.title,a.project,a.status,a.revision,a.claim_state,
                    t.id,json_extract(t.record_json,'$.session_id'),
                    json_extract(t.record_json,'$.created_at_secs')
             FROM page a
             LEFT JOIN mission_children c ON c.mission=a.id AND c.child=(
                SELECT CASE WHEN count(*)=1 THEN min(child) END
                FROM mission_children WHERE mission=a.id AND kind='session'
                  AND status IN ('starting','running','paused'))
             LEFT JOIN mission_child_stays s ON s.child=c.child AND s.mission=c.mission
                AND s.name=c.name AND s.generation=c.generation AND s.to_log_seq IS NULL
             LEFT JOIN core_tasks t ON t.id=substr(s.child,9) AND s.child='session/'||t.id
                AND t.deleted=0 AND json_extract(t.record_json,'$.host_id')=?1
                AND json_extract(t.record_json,'$.state') IN ('working','waiting','idle')
                AND json_type(t.record_json,'$.created_at_secs')='integer'
             ORDER BY a.id",
            &[
                host.into(),
                after.unwrap_or_default().into(),
                ((PAGE_SIZE + 1) as u64).into(),
            ],
        )?;
        let missions: Vec<_> = rows
            .iter()
            .take(PAGE_SIZE)
            .map(|row| {
                let subject = Subject {
                    host_id: host.into(),
                    task_id: row.get_string(6),
                    session_id: row.get_string(7),
                    created_at_secs: row.get_u64(8),
                };
                KeptMission {
                    id: row.get_string(0),
                    title: row.get_string(1),
                    project: row.get_opt_string(2),
                    status: row.get_string(3),
                    revision: row.get_u64(4),
                    can_prompt: row.text(3) == "active" && row.text(5) == "held",
                    subject: subject.valid().then_some(subject),
                }
            })
            .collect();
        let next = missions
            .last()
            .filter(|_| rows.len() > PAGE_SIZE)
            .map(|last| last.id.clone());
        Ok(AdmissionAnswer {
            status: 200,
            body: json!(KeptPage {
                host_id: host.into(),
                missions,
                next
            }),
        })
    }

    /// Admit a new named child, never a follow-up into the active wrapper.
    /// Bind the actor snapshot into the stable child name. The command journal
    /// can replay an exact input after the Mission revision has advanced.
    // spec[impl mission.domain.prompt-into]
    pub fn prompt_kept_mission(
        &self,
        mission: &str,
        writer: CommandWriter<'_>,
        body: &Prompt,
        at: u64,
    ) -> Result<AdmissionAnswer, String> {
        if !matches!(writer, CommandWriter::Person) {
            return Ok(AdmissionAnswer::refused(403, "grant"));
        }
        if !actor_id(mission) || !valid_key(&body.request_id) || body.prompt.contains('\0') {
            return Ok(AdmissionAnswer::refused(422, "invalid"));
        }
        let digest = request_digest(
            "prompt_kept",
            &json!([
                body.host_id,
                mission,
                body.expected_revision,
                body.request_id
            ]),
        )?;
        let request = CommandRequest {
            command: "session.start@1".into(),
            request_id: body.request_id.clone(),
            args: json!({"child":{"name":format!("work-{}",&digest[7..39])},"prompt":{"text":body.prompt}}),
        };
        if super::checked_start(&request.args).is_err() {
            return Ok(AdmissionAnswer::refused(422, "invalid"));
        }
        self.admit_command(
            mission,
            writer,
            &request,
            Some((&body.host_id, body.expected_revision)),
            at,
        )
    }
}
