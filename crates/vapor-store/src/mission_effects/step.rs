// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::SqliteConn;
use super::admission::{checked_start, planned_session, request_digest};
use super::executor::{claim_once, settle};
use serde_json::{Value, json};
use vapor_kernel::effects::{Class, Command};

pub(crate) struct CommandStep<'a> {
    pub mission: &'a str,
    pub entry: u64,
    pub claim: u64,
    pub step: u64,
    pub at: u64,
    pub body: &'a Value,
}

impl CommandStep<'_> {
    pub fn authorized(&self, conn: &SqliteConn) -> Result<bool, String> {
        let Some(command) = self.body["command"].as_str() else {
            return Ok(false);
        };
        let digest = request_digest(command, &self.body["args"])?;
        let rows = conn.query_cached(
            "SELECT issuer,command,args_digest FROM mission_requests WHERE
             mission=?1 AND entry=?2 AND request_id=?3",
            &[
                self.mission.into(),
                self.entry.into(),
                self.body["request_id"].as_str().unwrap_or("").into(),
            ],
        )?;
        Ok(rows.first().is_some_and(|row| {
            row.get_string(0) == "person"
                && row.get_string(1) == command
                && row.get_string(2) == digest
        }))
    }

    pub fn apply(&self, conn: &SqliteConn) -> Result<(), String> {
        let name = self.body["command"]
            .as_str()
            .ok_or("missing stored command")?;
        let command = Command::from_name(name).ok_or("unknown stored command")?;
        let args = &self.body["args"];
        let key = format!("{}:{}.0", self.claim, self.step);
        let once = args.get("once").and_then(Value::as_str);
        let mut refusal = args
            .get("once")
            .filter(|value| {
                value
                    .as_str()
                    .is_none_or(|s| vapor_kernel::ids::OnceKey::parse(s).is_err())
            })
            .map(|_| "invalid");
        if command.start_bearing() {
            let actors = conn.query_cached(
                "SELECT status FROM mission_actors WHERE id=?1",
                &[self.mission.into()],
            )?;
            match actors.first().map(|actor| actor.get_string(0)).as_deref() {
                Some("active") => {}
                Some("paused") => refusal = Some("paused"),
                _ => refusal = Some("ending"),
            }
        }
        let (target, generation, subject) = match command {
            Command::TurnSummarize => {
                if super::digest::request(args).is_none() {
                    refusal = Some("invalid");
                }
                (
                    None,
                    None,
                    request_digest(
                        "turn.summarize.scope",
                        &json!([args["session_id"], args["exchange_id"]]),
                    )?,
                )
            }
            Command::BrowserRead => {
                if !super::browser::valid_request(args) {
                    refusal = Some("invalid");
                }
                (
                    None,
                    None,
                    request_digest(
                        "browser.read.scope",
                        &json!([args["profile"], args["origin"]]),
                    )?,
                )
            }
            Command::SessionPrompt | Command::SessionStop => {
                let session = args["session"].as_str().unwrap_or_default();
                let id = session.strip_prefix("session/").filter(|v| !v.is_empty());
                let rows = conn.query_cached(
                    "SELECT generation,status FROM mission_children WHERE mission=?1 AND child=?2",
                    &[self.mission.into(), session.into()],
                )?;
                if id.is_none() {
                    refusal = Some("invalid");
                } else if rows.is_empty() {
                    refusal = Some("moved");
                } else if rows[0].get_string(1) == "exited" {
                    refusal = Some("ended");
                }
                if command == Command::SessionPrompt
                    && args
                        .get("when")
                        .is_some_and(|v| v.as_str() != Some("turn_end"))
                {
                    refusal = Some("invalid");
                }
                if command == Command::SessionPrompt
                    && args["text"].as_str().is_none_or(|s| {
                        s.trim().is_empty()
                            || s.chars().count() > 450
                            || s.chars().any(char::is_control)
                    })
                {
                    refusal = Some("invalid");
                }
                if command == Command::SessionStop
                    && !matches!(args["mode"].as_str(), Some("now" | "turn_end"))
                {
                    refusal = Some("invalid");
                }
                (
                    id.map(str::to_owned),
                    rows.first().map(|r| r.get_u64(0)),
                    session.to_owned(),
                )
            }
            Command::SessionStart => {
                if checked_start(args).is_err() {
                    refusal = Some("invalid");
                }
                let child = args
                    .pointer("/child/name")
                    .and_then(Value::as_str)
                    .unwrap_or("main");
                let exists = conn.query_cached(
                    "SELECT 1 FROM mission_children WHERE mission=?1 AND name=?2",
                    &[self.mission.into(), child.into()],
                )?;
                if !exists.is_empty() {
                    refusal = Some("invalid");
                }
                (
                    Some(planned_session(self.mission, self.claim, self.step, 0)?),
                    Some(1),
                    child.to_owned(),
                )
            }
            _ => (None, None, self.mission.to_owned()),
        };
        if let Some(once) = once
            && !conn
                .query_cached(
                    "SELECT 1 FROM mission_once WHERE mission=?1 AND key=?2",
                    &[self.mission.into(), once.into()],
                )?
                .is_empty()
        {
            refusal = Some("duplicate");
        }
        let class = match command.class() {
            Class::Local => "local",
            Class::Outside => "outside",
            Class::Model => "model",
        };
        conn.execute_cached(
            "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,args_digest,grant_id,once_key,
                    source,issuer,subject,state,created,target,generation,notify)
             VALUES(?1,?2,?3,?4,0,?5,?6,?7,?8,'person',?9,'command','person',?10,'planned',?11,?12,?13,?14)",
            &[
                self.mission.into(),
                key.as_str().into(),
                self.claim.into(),
                self.step.into(),
                format!("{name}@1").into(),
                class.into(),
                args.to_string().into(),
                request_digest(name, args)?.into(),
                once.map(str::to_owned).into(),
                subject.as_str().into(),
                self.at.into(),
                target.clone().into(),
                generation.map_or(super::super::sqlite_ffi::SqlVal::Null, Into::into),
                i64::from(args["notify"].as_bool() == Some(true)).into(),
            ],
        )?;
        super::executor::record_subjects(conn, self.mission, &key, name, args)?;
        if !command.repeat_safe() && super::executor::unknown_blocks(conn, self.mission, &key)? {
            refusal = Some("unknown_pending");
        }
        if let Some(reason) = refusal {
            let result = if reason == "duplicate" {
                conn.query_cached(
                    "SELECT first_effect FROM mission_once WHERE mission=?1 AND key=?2",
                    &[self.mission.into(), once.unwrap_or_default().into()],
                )?
                .first()
                .map(|r| json!({"first":r.get_string(0)}))
            } else {
                None
            };
            settle(
                conn,
                self.mission,
                &key,
                "failed",
                Some(reason),
                result.as_ref(),
                self.at,
            )?;
        } else if command == Command::SessionStart {
            let id = target.ok_or("missing planned session")?;
            conn.execute_cached(
                "INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,role,start_fx)
                 VALUES(?1,?2,?3,'session','person',1,'starting','launched',?4)",
                &[
                    self.mission.into(),
                    subject.into(),
                    format!("session/{id}").into(),
                    key.as_str().into(),
                ],
            )?;
        } else if command.class() == Class::Local {
            // Local work and its result are invisible until the step commits.
            if !claim_once(conn, self.mission, &key, once, self.at)? {
                return Ok(());
            }
            match self.apply_local(conn, command, args)? {
                Ok(value) => {
                    settle(conn, self.mission, &key, "ok", None, Some(&value), self.at)?;
                }
                Err(reason) => {
                    // A refused local operation has not used the once key.
                    conn.execute_cached(
                        "DELETE FROM mission_once WHERE mission=?1 AND first_effect=?2",
                        &[self.mission.into(), key.as_str().into()],
                    )?;
                    settle(
                        conn,
                        self.mission,
                        &key,
                        "failed",
                        Some(reason),
                        None,
                        self.at,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn apply_local(
        &self,
        conn: &SqliteConn,
        command: Command,
        args: &Value,
    ) -> Result<Result<Value, &'static str>, String> {
        let result = match command {
            Command::Notify => return self.notify(conn, args),
            Command::EventEmit => return self.emit(conn, args),
            Command::MissionStart => return self.start_child(conn, args),
            Command::MissionAdopt => return self.adopt(conn, args),
            Command::TimerSet => {
                let Some(key) = args["key"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                else {
                    return Ok(Err("invalid"));
                };
                let due = match (args["at"].as_u64(), args["after_secs"].as_u64()) {
                    (Some(due), None) => due,
                    (None, Some(delay)) => self.at.saturating_add(delay),
                    _ => return Ok(Err("invalid")),
                };
                let period = args["every_secs"].as_u64();
                let body = &args["body"];
                if due > self.at.saturating_add(366 * 86400)
                    || period.is_some_and(|n| !(60..=366 * 86400).contains(&n))
                    || body.to_string().len() > 4096
                {
                    return Ok(Err("range"));
                }
                conn.execute_cached(
                    "INSERT INTO mission_timers(owner,kind,key,due,every_secs,body)
                     VALUES(?1,'mission',?2,?3,?4,?5) ON CONFLICT(owner,kind,key) DO UPDATE SET
                     due=excluded.due,every_secs=excluded.every_secs,body=excluded.body",
                    &[
                        self.mission.into(),
                        key.into(),
                        due.into(),
                        period.map_or(super::super::sqlite_ffi::SqlVal::Null, Into::into),
                        body.to_string().into(),
                    ],
                )?;
                json!({"key":key,"due":due})
            }
            Command::TimerCancel => {
                let Some(key) = args["key"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                else {
                    return Ok(Err("invalid"));
                };
                conn.execute_cached(
                    "DELETE FROM mission_timers WHERE owner=?1 AND kind='mission' AND key=?2",
                    &[self.mission.into(), key.into()],
                )?;
                json!({"key":key})
            }
            Command::StateSet => {
                let rows = conn.query_cached(
                    "SELECT state FROM mission_actors WHERE id=?1",
                    &[self.mission.into()],
                )?;
                let mut state: Value = rows[0].json(0).map_err(|_| "unreadable mission state")?;
                if set_pointer(&mut state, args).is_err() {
                    return Ok(Err("invalid"));
                }
                let encoded = state.to_string();
                if encoded.len() > 65536 {
                    return Ok(Err("size"));
                }
                conn.execute_cached(
                    "UPDATE mission_actors SET state=?2 WHERE id=?1",
                    &[self.mission.into(), encoded.into()],
                )?;
                json!({})
            }
            Command::RecordWrite => {
                let Some(record) = args["record"]
                    .as_str()
                    .filter(|s| matches!(*s, "summary" | "goals" | "result"))
                else {
                    return Ok(Err("invalid"));
                };
                let Some(value) = args.get("value") else {
                    return Ok(Err("invalid"));
                };
                if args.get("from").is_some() {
                    return Ok(Err("invalid"));
                }
                if value.as_str().is_some_and(|s| s.chars().count() > 4000)
                    || value.to_string().len() > 8192
                {
                    return Ok(Err("size"));
                }
                conn.execute_cached(
                    &format!("UPDATE mission_actors SET {record}=?2 WHERE id=?1"),
                    &[self.mission.into(), value.to_string().into()],
                )?;
                json!({"record":record})
            }
            Command::MissionFinish => {
                let Some(outcome) = args["outcome"]
                    .as_str()
                    .filter(|x| matches!(*x, "finished" | "failed"))
                else {
                    return Ok(Err("invalid"));
                };
                let changed = conn.execute_cached(
                    "UPDATE mission_actors SET status='ending',ending_outcome=?2,ending_since=?3
                     WHERE id=?1 AND status NOT IN ('ending','ended')",
                    &[self.mission.into(), outcome.into(), self.at.into()],
                )?;
                if changed == 0 {
                    return Ok(Err("ended"));
                }
                super::local::lifecycle(
                    conn,
                    self.mission,
                    "mission.ending",
                    &format!("{}:{}/ending", self.claim, self.step),
                    self.at,
                )?;
                json!({"outcome":outcome})
            }
            _ => return Ok(Err("invalid")),
        };
        Ok(Ok(result))
    }
}

fn set_pointer(state: &mut Value, args: &Value) -> Result<(), ()> {
    let path = args["path"].as_str().ok_or(())?;
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return Err(());
        }
    }
    let remove = args["remove"].as_bool() == Some(true);
    if args.get("value").is_some() == remove {
        return Err(());
    }
    let Some((parent, last)) = path.rsplit_once('/') else {
        if path.is_empty() && !remove && args["value"].is_object() {
            *state = args["value"].clone();
            return Ok(());
        }
        return Err(());
    };
    let parent = state.pointer_mut(parent).ok_or(())?;
    let key = last.replace("~1", "/").replace("~0", "~");
    match parent {
        Value::Object(object) => {
            if remove {
                object.remove(&key);
            } else {
                object.insert(key, args["value"].clone());
            }
        }
        Value::Array(array) => {
            if key == "-" && !remove {
                array.push(args["value"].clone());
                return Ok(());
            }
            let i: usize = key.parse().map_err(|_| ())?;
            if i >= array.len() || i.to_string() != key {
                return Err(());
            }
            if remove {
                array.remove(i);
            } else {
                array[i] = args["value"].clone();
            }
        }
        _ => return Err(()),
    }
    Ok(())
}
