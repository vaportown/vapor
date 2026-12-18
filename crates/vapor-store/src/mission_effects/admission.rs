// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{SqliteConn, VaporStore};

mod keep;

/// Arrival from the authenticated daemon route. The request body carries no writer.
#[derive(Debug, Clone, Copy)]
pub enum CommandWriter<'a> {
    Person,
    Session(&'a str),
}

impl CommandWriter<'_> {
    fn stored(self) -> String {
        match self {
            Self::Person => "person".into(),
            Self::Session(id) => format!("session/{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionAnswer {
    pub status: u16,
    pub body: serde_json::Value,
}

impl AdmissionAnswer {
    pub(super) fn refused(status: u16, reason: &str) -> Self {
        Self {
            status,
            body: serde_json::json!({"reason":reason}),
        }
    }
}

pub(super) fn request_digest(command: &str, args: &serde_json::Value) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut canonical = serde_json::json!([command, args]);
    canonical.sort_all_objects();
    let encoded = serde_json::to_vec(&canonical).map_err(|err| err.to_string())?;
    Ok(format!("sha256:{:x}", Sha256::digest(encoded)))
}

fn first_answer(
    conn: &SqliteConn,
    mission: &str,
    issuer: &str,
    key: &str,
    digest: &str,
) -> Result<Option<AdmissionAnswer>, String> {
    let rows = conn.query_cached(
        "SELECT args_digest,first_status,first_answer FROM mission_requests
         WHERE mission=?1 AND issuer=?2 AND request_id=?3",
        &[mission.into(), issuer.into(), key.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.get_string(0) != digest {
        return Ok(Some(AdmissionAnswer::refused(409, "request_reused")));
    }
    Ok(Some(AdmissionAnswer {
        status: u16::try_from(row.get_u64(1)).map_err(|_| "invalid stored status")?,
        body: row.json(2).map_err(|_| "invalid stored answer")?,
    }))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn implemented(command: &str) -> bool {
    matches!(
        command,
        "browser.read"
            | "turn.summarize"
            | "session.start"
            | "session.stop"
            | "session.prompt"
            | "mission.start"
            | "mission.adopt"
            | "mission.finish"
            | "notify"
            | "event.emit"
            | "timer.set"
            | "timer.cancel"
            | "state.set"
            | "record.write"
    )
}

impl VaporStore {
    /// Records the first answer and its mailbox entry in one transaction. Replay
    /// is answered before checking mutable ownership, the claim or the mission state.
    pub fn admit_mission_command(
        &self,
        mission: &str,
        writer: CommandWriter<'_>,
        request: &vapor_kernel::shapes::CommandRequest,
        at: u64,
    ) -> Result<AdmissionAnswer, String> {
        self.admit_command(mission, writer, request, None, at)
    }

    fn admit_command(
        &self,
        mission: &str,
        writer: CommandWriter<'_>,
        request: &vapor_kernel::shapes::CommandRequest,
        kept: Option<(&str, u64)>,
        at: u64,
    ) -> Result<AdmissionAnswer, String> {
        use serde_json::json;
        let issuer = writer.stored();
        let command = request
            .command
            .strip_suffix("@1")
            .unwrap_or(&request.command);
        let digest = request_digest(command, &request.args)?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.mission_effects_enabled {
            return Ok(AdmissionAnswer::refused(404, "mission"));
        }
        let host = inner
            .mission_shadow_host
            .as_deref()
            .ok_or("local mission execution is disabled")?;
        if kept.is_some_and(|(expected, _)| expected != host) {
            return Ok(AdmissionAnswer::refused(404, "host"));
        }
        inner.conn.with_tx(|conn| {
            if let Some(first) = first_answer(conn, mission, &issuer, &request.request_id, &digest)? {
                return Ok(first);
            }
            if !valid_key(&request.request_id)
                || !request.args.is_object()
                || !implemented(command)
                || (command == "turn.summarize" && super::digest::request(&request.args).is_none())
                || (command == "browser.read" && !super::browser::valid_request(&request.args))
                || serde_json::to_vec(&request.args)
                    .map_err(|e| e.to_string())?
                    .len()
                    > 16_384
            {
                return Ok(AdmissionAnswer::refused(422, "invalid"));
            }
            let rows = conn.query_cached(
                "SELECT status,claim_state,revision,kept=1 AND parent='root' AND v1_ledger IS NULL
                   FROM mission_actors WHERE id=?1 AND origin_host=?2",
                &[mission.into(), host.into()],
            )?;
            let Some(actor) = rows.first() else {
                return Ok(AdmissionAnswer::refused(404, "mission"));
            };
            if let CommandWriter::Person = writer
                && !vapor_kernel::effects::Command::from_name(command)
                    .is_some_and(|command| vapor_kernel::vocabulary::who_may_issue(command).person == vapor_kernel::vocabulary::Allow::Yes)
            {
                return Ok(AdmissionAnswer::refused(403, "grant"));
            }
            if matches!(writer, CommandWriter::Session(_)) {
                // The installed grant supply for session-issued effects arrives separately.
                // A session token is never promoted to a person token.
                return Ok(AdmissionAnswer::refused(403, "grant"));
            }
            if actor.get_string(1) != "held" {
                return Ok(AdmissionAnswer::refused(409, "claim_lost"));
            }
            if let Some((_, revision)) = kept
                && (actor.get_u64(3) != 1 || actor.get_u64(2) != revision || actor.text(0) != "active")
            {
                return Ok(AdmissionAnswer::refused(409, "stale"));
            }
            if actor.get_string(0) == "ended" {
                return Ok(AdmissionAnswer::refused(409, "ended"));
            }
            let full = conn.query_cached(
                "SELECT 1 FROM mission_mailbox WHERE mission=?1 AND lane='normal'
                 AND state IN ('pending','held') LIMIT 1 OFFSET ?2",
                &[mission.into(), ((vapor_kernel::mailbox::MAX_NORMAL - 1) as u64).into()],
            )?;
            if !full.is_empty() {
                return Ok(AdmissionAnswer::refused(429, "rate"));
            }
            let key = format!("req/{}/{}", issuer, request.request_id);
            conn.execute_cached(
                "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
                 VALUES(?1,'normal',?2,'command','command',?3,?4,?5,?6,?6)",
                &[
                    mission.into(),
                    key.into(),
                    issuer.as_str().into(),
                    format!("mission/{mission}").into(),
                    json!({"request_id":request.request_id,"command":command,"args":request.args})
                        .to_string()
                        .into(),
                    at.into(),
                ],
            )?;
            conn.execute_cached(
                "UPDATE mission_mailbox SET ready=seq WHERE seq=last_insert_rowid()",
                &[],
            )?;
            let accepted = AdmissionAnswer {
                status: 202,
                body: json!({"mission":mission,"entry":format!("req/{}",request.request_id),
                                                                      "state":"queued","request_id":request.request_id}),
            };
            conn.execute_cached(
                "INSERT INTO mission_requests(mission,issuer,request_id,command,args_digest,first_status,
                 first_answer,entry,at) VALUES(?1,?2,?3,?4,?5,?6,?7,last_insert_rowid(),?8)",
                &[
                    mission.into(),
                    issuer.as_str().into(),
                    request.request_id.as_str().into(),
                    command.into(),
                    digest.as_str().into(),
                    i64::from(accepted.status).into(),
                    accepted.body.to_string().into(),
                    at.into(),
                ],
            )?;
            Ok(accepted)
        })
    }
}

/// Reads a request in the namespace of the authenticated writer, and the effects
/// of its admitted entry when the step has run.
impl VaporStore {
    pub fn mission_request(
        &self,
        mission: &str,
        writer: CommandWriter<'_>,
        request: &str,
    ) -> Result<AdmissionAnswer, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.mission_effects_enabled {
            return Ok(AdmissionAnswer::refused(404, "mission"));
        }
        let issuer = writer.stored();
        let rows = guard.conn.query_cached(
            "SELECT first_answer,entry FROM mission_requests
             WHERE mission=?1 AND issuer=?2 AND request_id=?3",
            &[mission.into(), issuer.as_str().into(), request.into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(AdmissionAnswer::refused(404, "request"));
        };
        // The creation request lives under root, while its initial step belongs
        // to the newly created actor. A pruned mailbox row still has a step receipt.
        let first: serde_json::Value = row.json(0).map_err(|_| "unreadable request receipt")?;
        let owner = first["mission"]
            .as_str()
            .ok_or("request receipt has no owner")?;
        let entry = row.get_u64(1);
        let steps = guard.conn.query_cached(
            "SELECT s.step,e.key,e.state,e.reason,e.result
             FROM mission_steps s LEFT JOIN mission_effects e
             ON e.mission=s.mission AND e.claim=s.claim AND e.step=s.step AND e.idx=0
             WHERE s.mission=?1 AND s.entry=?2",
            &[owner.into(), entry.into()],
        )?;
        let mailbox = guard.conn.query_cached(
            "SELECT state FROM mission_mailbox WHERE mission=?1 AND seq=?2",
            &[owner.into(), entry.into()],
        )?;
        let receipt = steps.first();
        let state = mailbox.first().map(|r| r.get_string(0)).unwrap_or_else(|| {
            if receipt.is_some() {
                "done".into()
            } else {
                "dropped".into()
            }
        });
        let body = serde_json::json!({"entry":if state=="held" {"pending"} else {&state},
            "step":receipt.map(|r|r.get_u64(0)), "effect":receipt.and_then(|r|r.get_opt_string(1).map(|key|
                serde_json::json!({"key":format!("fx={key}"),"state":r.get_string(2),"reason":r.get_opt_string(3),
                                   "result":r.json::<serde_json::Value>(4).ok()})))});
        Ok(AdmissionAnswer { status: 200, body })
    }

    pub fn create_actor_mission(
        &self,
        writer: CommandWriter<'_>,
        request: &vapor_kernel::shapes::MissionStartRequest,
        at: u64,
    ) -> Result<AdmissionAnswer, String> {
        use serde_json::json;
        let issuer = writer.stored();
        let args = serde_json::to_value(request).map_err(|e| e.to_string())?;
        let digest = request_digest("mission.start", &args)?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.mission_effects_enabled {
            return Ok(AdmissionAnswer::refused(404, "mission"));
        }
        let host = inner
            .mission_shadow_host
            .as_deref()
            .ok_or("local mission execution is disabled")?;
        inner.conn.with_tx(|conn| {
            if let Some(answer) = first_answer(conn, "root", &issuer, &request.request_id, &digest)? {
                return Ok(answer);
            }
            if !matches!(writer, CommandWriter::Person) {
                return Ok(AdmissionAnswer::refused(403, "grant"));
            }
            if !valid_key(&request.request_id)
                || request
                    .definition
                    .as_deref()
                    .is_some_and(|v| v != "core/default.1")
                || request
                    .name
                    .as_deref()
                    .is_some_and(|n| vapor_kernel::ids::ChildName::parse(n).is_err())
                || request
                    .project
                    .as_ref()
                    .is_some_and(|p| !project_ref(p))
                || request
                    .start
                    .as_ref()
                    .is_some_and(|start| checked_start(start).is_err())
            {
                return Ok(AdmissionAnswer::refused(422, "invalid"));
            }
            if let Some(name) = &request.name
                && !conn
                    .query_cached(
                        "SELECT 1 FROM mission_actors WHERE name=?1 AND status!='ended'",
                        &[name.as_str().into()],
                    )?
                    .is_empty()
            {
                return Ok(AdmissionAnswer::refused(409, "name"));
            }
            let mission = crate::mission_shadow::mint_id(at)?;
            let prompt_ref = request.prompt.as_ref().map(serde_json::Value::to_string);
            conn.execute_cached(
                "INSERT INTO mission_actors(id,name,parent,kept,status,definition_hash,prompt_ref,project,
                 origin_host,created,updated,title,title_source,origin,revision,step)
                 VALUES(?1,?2,'root',?3,'active','core/default.1',?4,?5,?6,?7,?7,?8,?9,?10,1,1)",
                &[
                    mission.as_str().into(),
                    request.name.clone().into(),
                    i64::from(request.kept).into(),
                    prompt_ref.into(),
                    request.project.clone().into(),
                    host.into(),
                    at.into(),
                    request.name.as_deref().unwrap_or("Mission").into(),
                    if request.name.is_some() {
                        "person"
                    } else {
                        "auto"
                    }
                    .into(),
                    json!({"via":"mission","by":issuer}).to_string().into(),
                ],
            )?;
            conn.execute_cached(
                "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,
                 last_at,state,step) VALUES (?1,'normal','kernel/started','mission.started','kernel','kernel',?2,'{}',?3,?3,'done',1)",
                &[
                    mission.as_str().into(),
                    format!("mission/{mission}").into(),
                    at.into(),
                ],
            )?;
            let initial_entry = conn.query_cached("SELECT last_insert_rowid()", &[])?[0].get_u64(0);
            conn.execute_cached(
                "INSERT INTO mission_steps(mission,claim,step,entry,entry_kind,entry_key,definition,
                 revision_before,revision_after,handler,outcome,took_us,tx_us,at) VALUES(?1,1,1,?2,'mission.started',
                 'kernel/started','core/default.1',0,1,'kernel','committed',0,0,?3)",
                &[mission.as_str().into(), initial_entry.into(), at.into()],
            )?;
            super::local::lifecycle(conn, &mission, "mission.started", "1:1/started", at)?;
            let mut answer = json!({"mission":mission,"request_id":request.request_id,"session":null});
            if let Some(args) = &request.start {
                let target = planned_session(&mission, 1, 1, 0)?;
                let child_name = args
                    .pointer("/child/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("main");
                let session = format!("session/{target}");
                conn.execute_cached(
                    "INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,role,start_fx)
                     VALUES (?1,?2,?3,'session','person',1,'starting','main','1:1.0')",
                    &[
                        mission.as_str().into(),
                        child_name.into(),
                        session.as_str().into(),
                    ],
                )?;
                conn.execute_cached(
                    "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,args_digest,
                     grant_id,source,issuer,subject,state,created,target,generation,once_key,notify)
                     VALUES(?1,'1:1.0',1,1,0,'session.start@1','outside',?2,?3,'person','command',?4,?5,'planned',?6,?7,1,?8,?9)",
                    &[
                        mission.as_str().into(),
                        args.to_string().into(),
                        request_digest("session.start", args)?.into(),
                        issuer.as_str().into(),
                        child_name.into(),
                        at.into(),
                        target.into(),
                        args["once"].as_str().map(str::to_owned).into(),
                        i64::from(args["notify"].as_bool() == Some(true)).into(),
                    ],
                )?;
                super::executor::record_subjects(conn, &mission, "1:1.0", "session.start", args)?;
                answer["session"] = json!(session);
            }
            conn.execute_cached(
                "INSERT INTO mission_requests(mission,issuer,request_id,command,args_digest,
                 first_status,first_answer,entry,at) VALUES('root',?1,?2,'mission.start',?3,201,?4,?5,?6)",
                &[
                    issuer.as_str().into(),
                    request.request_id.as_str().into(),
                    digest.into(),
                    answer.to_string().into(),
                    initial_entry.into(),
                    at.into(),
                ],
            )?;
            Ok(AdmissionAnswer {
                status: 201,
                body: answer,
            })
        })
    }
}

fn project_ref(value: &str) -> bool {
    vapor_events::Subject::parse(value).is_ok_and(|reference| reference.kind() == "project")
}

pub(super) fn checked_start(args: &serde_json::Value) -> Result<(), ()> {
    let object = args.as_object().ok_or(())?;
    // The current keyed dispatch accepts these options without dropping a
    // constraint. A later dispatcher can extend this list with its implementation.
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "prompt" | "project" | "cwd" | "harness" | "child" | "once" | "notify"
        )
    }) {
        return Err(());
    }
    if args.get("notify").is_some_and(|v| !v.is_boolean())
        || args
            .get("project")
            .is_some_and(|v| v.as_str().is_none_or(|s| !project_ref(s)))
        || args.get("cwd").is_some_and(|v| {
            v.as_str().is_none_or(|s| {
                !std::path::Path::new(s).is_absolute()
                    || s.chars().any(char::is_control)
                    || std::path::Path::new(s)
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
            })
        })
        || args.get("harness").is_some_and(|v| {
            serde_json::from_value::<vapor_proto::ProviderKind>(v.clone()).is_err()
        })
        || args.get("child").is_some_and(|v| {
            v.as_object()
                .is_none_or(|fields| fields.keys().any(|key| key != "name"))
        })
    {
        return Err(());
    }
    if args.get("once").is_some_and(|value| {
        value
            .as_str()
            .is_none_or(|s| vapor_kernel::ids::OnceKey::parse(s).is_err())
    }) {
        return Err(());
    }
    let prompt = args.get("prompt").and_then(|p| p.as_object()).ok_or(())?;
    if prompt.len() != 1 {
        return Err(());
    }
    match prompt.iter().next().map(|(k, v)| (k.as_str(), v.as_str())) {
        Some(("text", Some(text)))
            if !text.trim().is_empty()
                && text.len() <= vapor_proto::missions::local::MAX_PROMPT_BYTES => {}
        Some(("writing", Some(id)))
            if id.starts_with("writing/") && id.len() > 8 && id.len() <= 256 => {}
        Some(("from", Some("mission"))) => {}
        _ => return Err(()),
    }
    if let Some(name) = args.pointer("/child/name") {
        vapor_kernel::ids::ChildName::parse(name.as_str().ok_or(())?).map_err(|_| ())?;
    }
    Ok(())
}

pub(super) fn planned_session(
    mission: &str,
    claim: u64,
    step: u64,
    index: u32,
) -> Result<String, String> {
    use vapor_kernel::ids::{ChildRef, EffectKey, MissionId};
    let mission = MissionId::parse(mission).map_err(|_| "invalid mission id for keyed launch")?;
    let child = ChildRef::minted_session(&mission, EffectKey { claim, step, index });
    Ok(child
        .as_str()
        .strip_prefix("session/")
        .ok_or("invalid minted session")?
        .to_owned())
}
