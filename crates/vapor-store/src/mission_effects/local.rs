// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::SqliteConn;
use super::step::CommandStep;
use serde_json::{Value, json};
use vapor_events::{Append, Class, EventType, Refs, Subject, Timestamp, Trust};
use vapor_kernel::ids::{ChildName, EffectKey, MissionId};
use vapor_notify::record::{self, Content, How, Kind, Origin, Urgency};

pub(super) type LocalResult = Result<Result<Value, &'static str>, String>;

pub(crate) fn record_event(
    conn: &SqliteConn,
    mission: &str,
    key: &str,
    kind: EventType,
    subject: Subject,
    data: Value,
    at: u64,
) -> Result<u64, String> {
    let trust = if kind.as_str().starts_with("user.") {
        Trust::Declared
    } else {
        Trust::Internal
    };
    let actor = conn.query_cached(
        "SELECT origin_host FROM mission_actors WHERE id=?1",
        &[mission.into()],
    )?;
    let host = actor
        .first()
        .ok_or("mission event has no local host")?
        .get_string(0);
    let time = Timestamp::from_secs(at);
    let append = Append {
        id: Some(key.to_owned()),
        source: format!("mission/{mission}"),
        event_type: kind,
        class: Class::Fact,
        time,
        received: time,
        host,
        subject,
        refs: Refs {
            mission: Some(mission.to_owned()),
            ..Default::default()
        },
        cause: None,
        depth: 0,
        trust,
        data,
    };
    append.check()?;
    let event = crate::events::insert(conn, &append, &append.data.to_string())?;
    Ok(event.map_or(0, |event| event.seq))
}

pub(crate) fn lifecycle(
    conn: &SqliteConn,
    mission: &str,
    kind: &str,
    key: &str,
    at: u64,
) -> Result<(), String> {
    record_event(
        conn,
        mission,
        key,
        EventType::parse(kind)?,
        Subject::new("mission", mission)?,
        json!({"mission":mission}),
        at,
    )?;
    Ok(())
}

pub(super) fn mission_notification(
    mission: &str,
    kind: Kind,
    origin: Origin,
    urgency: Urgency,
    text: &str,
) -> Content {
    // The mission command accepts 500 characters; the notification title is one
    // line of at most 200. Preserve longer or multiline messages in the body.
    let (title, body) =
        if text.chars().count() <= record::MAX_TITLE && !text.chars().any(char::is_control) {
            (text.to_owned(), None)
        } else {
            let title = if kind == Kind::Problem {
                "Mission problem"
            } else {
                "Mission report"
            };
            (title.to_owned(), Some(text.to_owned()))
        };
    Content {
        kind,
        need: None,
        origin,
        urgency,
        title,
        body,
        detail: None,
        request: None,
        group: None,
        refs: record::Refs {
            mission: Some(mission.to_owned()),
            ..Default::default()
        },
    }
}

impl CommandStep<'_> {
    pub(super) fn notify(&self, conn: &SqliteConn, args: &Value) -> LocalResult {
        let Some(kind) = args["kind"]
            .as_str()
            .and_then(Kind::parse)
            .filter(|kind| matches!(kind, Kind::Report | Kind::Problem))
        else {
            return Ok(Err("invalid"));
        };
        let Some(text) = args["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 500)
        else {
            return Ok(Err("invalid"));
        };
        let Some(key) = args["key"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        else {
            return Ok(Err("invalid"));
        };
        let key = format!("mission/{}/notify/{key}", self.mission);
        if record::check_key(&key).is_err() || !args["need"].is_null() {
            return Ok(Err("invalid"));
        }
        let urgency = match args.get("urgency") {
            None | Some(Value::Null) => Urgency::Passive,
            Some(value) => match value.as_str().and_then(Urgency::parse) {
                Some(urgency) => urgency,
                None => return Ok(Err("invalid")),
            },
        };
        let content = mission_notification(
            self.mission,
            kind,
            Origin {
                how: How::Declared,
                signal: "mission".into(),
            },
            urgency,
            text,
        );
        if content.check().is_err() {
            return Ok(Err("invalid"));
        }
        if !conn
            .query_cached(
                "SELECT 1 FROM notifications WHERE key=?1 AND state='resolved'
                 AND NOT EXISTS(SELECT 1 FROM notifications WHERE key=?1 AND state!='resolved') LIMIT 1",
                &[key.as_str().into()],
            )?
            .is_empty()
        {
            return Ok(Err("closed"));
        }
        let rows = conn.query_cached(
            "SELECT origin_host FROM mission_actors WHERE id=?1",
            &[self.mission.into()],
        )?;
        let host = rows[0].get_string(0);
        let write = crate::notifications::Write {
            host: &host,
            request_id: None,
            writer: "kernel",
            trust: Trust::Declared,
            now: Timestamp::from_secs(self.at),
        };
        let (row, _) = crate::notifications::open_in(
            conn,
            &write,
            &crate::notifications::fresh_id()?,
            &key,
            content,
        )?;
        Ok(Ok(json!({"notification":row.id})))
    }

    pub(super) fn emit(&self, conn: &SqliteConn, args: &Value) -> LocalResult {
        let Some(kind) = args["type"]
            .as_str()
            .filter(|s| s.starts_with("user."))
            .and_then(|s| EventType::parse(s).ok())
        else {
            return Ok(Err("type"));
        };
        let Some(subject) = args["subject"]
            .as_str()
            .and_then(|s| Subject::parse(s).ok())
        else {
            return Ok(Err("invalid"));
        };
        let data = &args["data"];
        if !data.is_object() || data.to_string().len() > 8192 || contains_text_field(data) {
            return Ok(Err("invalid"));
        }
        let seq = record_event(
            conn,
            self.mission,
            &format!("fx={}:{}.0", self.claim, self.step),
            kind,
            subject,
            data.clone(),
            self.at,
        )?;
        Ok(Ok(json!({"seq":seq})))
    }

    pub(super) fn start_child(&self, conn: &SqliteConn, args: &Value) -> LocalResult {
        let Some(name) = args["name"]
            .as_str()
            .filter(|name| ChildName::parse(name).is_ok())
        else {
            return Ok(Err("invalid"));
        };
        if args
            .get("definition")
            .and_then(Value::as_str)
            .is_some_and(|s| s != "core/default.1")
        {
            return Ok(Err("definition"));
        }
        // A nonempty supplied grant is applied only by the later grants slice.
        if args
            .get("grants")
            .is_some_and(|v| v.as_object().is_none_or(|o| !o.is_empty()))
        {
            return Ok(Err("grant"));
        }
        let ancestors = conn.query_cached(
            "WITH RECURSIVE ancestors(id,parent,depth) AS (
              SELECT id,parent,1 FROM mission_actors WHERE id=?1 UNION ALL
              SELECT a.id,a.parent,p.depth+1 FROM mission_actors a JOIN ancestors p ON a.id=p.parent WHERE p.depth<=4)
             SELECT max(depth) FROM ancestors",
            &[self.mission.into()],
        )?;
        if ancestors[0].get_u64(0) >= 4 {
            return Ok(Err("depth"));
        }
        let count = conn.query_cached(
            "SELECT count(*) FROM mission_children WHERE mission=?1 AND status!='exited'",
            &[self.mission.into()],
        )?;
        if count[0].get_u64(0) >= 64 {
            return Ok(Err("count"));
        }
        if !conn
            .query_cached(
                "SELECT 1 FROM mission_children WHERE mission=?1 AND name=?2
                 UNION ALL SELECT 1 FROM mission_actors WHERE name=?2 AND status!='ended' LIMIT 1",
                &[self.mission.into(), name.into()],
            )?
            .is_empty()
        {
            return Ok(Err("name_taken"));
        }
        let parent = MissionId::parse(self.mission).map_err(|_| "unreadable parent mission id")?;
        let key = EffectKey {
            claim: self.claim,
            step: self.step,
            index: 0,
        };
        let child = vapor_kernel::step::child_mission_id(&parent, key);
        let prompt = args.get("prompt").map(Value::to_string);
        let kept = args["kept"].as_bool().unwrap_or(false);
        let count = conn.execute_cached(
            "INSERT INTO mission_actors(id,name,parent,kept,status,definition_hash,
                  prompt_ref,project,origin_host,created,updated,title,title_source,origin)
             SELECT ?2,?3,id,?4,'active','core/default.1',?5,coalesce(?6,project),origin_host,?7,?7,?3,'person',?8
             FROM mission_actors WHERE id=?1 AND status='active'",
            &[
                self.mission.into(),
                child.as_str().into(),
                name.into(),
                i64::from(kept).into(),
                prompt.into(),
                args["project"].as_str().map(str::to_owned).into(),
                self.at.into(),
                json!({"via":"mission","parent":self.mission,"key":key.to_string()})
                    .to_string()
                    .into(),
            ],
        )?;
        if count == 0 {
            return Ok(Err("ending"));
        }
        conn.execute_cached(
            "INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,role)
             VALUES(?1,?2,?3,'mission','person',1,'running','launched')",
            &[self.mission.into(), name.into(), child.address().into()],
        )?;
        conn.execute_cached(
            "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
             VALUES(?1,'normal','kernel/started','mission.started','kernel','kernel',?2,'{}',?3,?3)",
            &[
                child.as_str().into(),
                child.address().into(),
                self.at.into(),
            ],
        )?;
        conn.execute_cached(
            "UPDATE mission_mailbox SET ready=seq WHERE seq=last_insert_rowid()",
            &[],
        )?;
        Ok(Ok(json!({"mission":child.as_str()})))
    }
}

/// User events carry structured metadata. Prompt carriers cannot be embedded as fields.
fn contains_text_field(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            matches!(
                key.as_str(),
                "prompt"
                    | "text"
                    | "transcript"
                    | "content"
                    | "messages"
                    | "authorization"
                    | "token"
            ) || contains_text_field(value)
        }),
        Value::Array(items) => items.iter().any(contains_text_field),
        _ => false,
    }
}
