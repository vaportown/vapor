// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One permission for one declaration. The daemon delivers the person's answer
//! to this caller. The command never types a key or changes an approval setting.

use super::{VaporClient, await_answer};
use crate::client::session_access;
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vapor_events::Timestamp;
use vapor_notify::{
    Answer, AnswerKind, AnswerPath, Content, How, Kind, Need, Origin, Reason, Refs, Request,
    RequestAction, Resolution, State, Urgency, form,
};
use vapor_proto::panel::{Panel, Subject};
use vapor_store::notifications::paired::wire::DECISIONS_FEATURE;

const USAGE: &str =
    "Use `vapor ask --permission \"Describe one action and its target\" [--wait 1..300]`.";
const SESSION: &str = "Ask for permission from the original Vapor session on its host.";
const UNCONFIRMED: &str = "Vapor could not confirm permission. Do not proceed. Check `vapor notification ls --all` before asking again.";
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
pub(super) struct Ask {
    title: String,
    seconds: u64,
}

impl Ask {
    pub(super) fn parse(args: &[String]) -> Result<Self, String> {
        let [mode, title, rest @ ..] = args else {
            return Err(USAGE.into());
        };
        if mode != "--permission"
            || title.starts_with('-')
            || title.trim() != title
            || title.is_empty()
            || title.chars().count() > vapor_notify::record::MAX_TITLE
            || title.chars().any(|c| {
                c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return Err(USAGE.into());
        }
        let seconds = match rest {
            [] => 300,
            [flag, value] if flag == "--wait" => value
                .parse()
                .ok()
                .filter(|n| (1..=300).contains(n))
                .ok_or(USAGE)?,
            _ => return Err(USAGE.into()),
        };
        Ok(Self {
            title: title.clone(),
            seconds,
        })
    }

    fn declaration(&self, subject: &Subject, expires: Timestamp) -> Content {
        Content {
            kind: Kind::NeedsYou,
            need: Some(Need::Permission),
            origin: Origin {
                how: How::Declared,
                signal: "agent".into(),
            },
            urgency: Urgency::Active,
            title: self.title.clone(),
            body: None,
            detail: None,
            group: None,
            refs: Refs {
                session: Some(subject.id.clone()),
                ..Refs::default()
            },
            request: Some(Request {
                answer: Some(Answer {
                    kind: AnswerKind::Approval,
                    options: vec![],
                }),
                answer_path: AnswerPath::Mailbox,
                expires: Some(expires),
                purpose: None,
                answer_action: None,
                actions: [("allow_once", "Allow once"), ("reject_once", "Reject once")]
                    .into_iter()
                    .map(|(id, label)| RequestAction {
                        id: id.into(),
                        label: label.into(),
                        surfaces: vec![],
                    })
                    .collect(),
            }),
        }
    }
}

#[derive(Deserialize)]
struct Opened {
    opened: bool,
    notification: Record,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    key: String,
    count: u32,
    opened: Timestamp,
    updated: Timestamp,
    #[serde(flatten)]
    content: Content,
    state: State,
    resolution: Option<Resolution>,
}

impl Record {
    fn matches(&self, key: &str, expected: &Content) -> bool {
        form::record_id(&self.id)
            && self.key == key
            && self.count == 1
            && self.updated == self.opened
            && &self.content == expected
    }

    fn decision(&self, first: &Self, now: Timestamp) -> Result<i32, &'static str> {
        if !self.matches(&first.key, &first.content)
            || self.id != first.id
            || self.opened != first.opened
            || self.state != State::Resolved
        {
            return Err(UNCONFIRMED);
        }
        let resolution = self.resolution.as_ref().ok_or(UNCONFIRMED)?;
        let expires = first
            .content
            .request
            .as_ref()
            .and_then(|r| r.expires)
            .ok_or(UNCONFIRMED)?;
        if now >= expires {
            return Ok(3);
        }
        if resolution.at < first.opened
            || resolution.at > now
            || resolution.reason != Reason::Answered
            || resolution.value.is_some()
            || resolution.text.is_some()
        {
            return Err(UNCONFIRMED);
        }
        match resolution.action.as_deref() {
            Some("allow_once") => Ok(0),
            Some("reject_once") => Ok(6),
            _ => Err(UNCONFIRMED),
        }
    }
}

// The host checks the wrapper ID against the session credential and supplies
// the attached record ID. Never accept a caller-supplied task or a person token.
async fn subject(client: &VaporClient, wrapper: &str) -> Result<Subject, &'static str> {
    let bytes = client
        .actor_response(
            "POST",
            "/v1/panel/read",
            Some(b"{}"),
            client.bearer_token(),
            Some(wrapper),
            Box::new(|| Err(SESSION.into())),
        )
        .await
        .map_err(|_| SESSION)?;
    let panel: Panel = serde_json::from_slice(&bytes).map_err(|_| SESSION)?;
    if !panel.subject.valid()
        || panel.subject.kind != vapor_proto::panel::Kind::Session
        || crate::mission::is_run_id(&panel.subject.id)
    {
        return Err(SESSION);
    }
    Ok(panel.subject)
}

fn now() -> Result<Timestamp, &'static str> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| UNCONFIRMED)?
        .as_millis();
    Ok(Timestamp::from_millis(
        ms.try_into().map_err(|_| UNCONFIRMED)?,
    ))
}

// spec[impl notification.needs-you.declared]
pub(super) async fn run(ask: &Ask) -> Result<i32, String> {
    let wrapper = std::env::var(crate::swap::SESSION_ID_ENV).map_err(|_| SESSION)?;
    let client = VaporClient::local_from_env()?;
    let endpoint = client.endpoint().filter(|e| !e.is_tls()).ok_or(SESSION)?;
    // Only the private wrapper link can vouch for an endpoint override.
    if std::env::var_os(session_access::LINK_ENV).is_none()
        && endpoint != &crate::client::DaemonEndpoint::parse(crate::client::DEFAULT_DAEMON_URL)?
    {
        return Err(SESSION.into());
    }
    let token = session_access::for_delivery(endpoint)
        .await
        .map_err(|_| SESSION)?;
    if vapor_proto::session_approval::ReportRole::Session
        .parts(&token)
        .is_none()
    {
        return Err(SESSION.into());
    }
    let client = client.with_bearer_token(Some(token.to_string()));
    let owner = subject(&client, &wrapper).await?;
    if std::env::var_os("VAPOR_TASK_ID").is_some_and(|id| id != std::ffi::OsStr::new(&owner.id)) {
        return Err(SESSION.into());
    }
    let (status, bytes) = client
        .v2_get("/v2/meta", IO_TIMEOUT)
        .await
        .map_err(|_| SESSION)?;
    let meta: vapor_events::Meta = serde_json::from_slice(&bytes).map_err(|_| SESSION)?;
    if status != 200
        || meta.host != owner.host_id
        || !meta.features.iter().any(|f| f.name == DECISIONS_FEATURE)
    {
        return Err("This host does not offer one-time permission requests.".into());
    }
    match tokio::time::timeout(
        Duration::from_secs(ask.seconds),
        exchange(ask, &client, &wrapper, &owner),
    )
    .await
    {
        Ok(result) => result.map_err(Into::into),
        Err(_) => {
            eprintln!("The permission request timed out. Do not proceed.");
            Ok(3)
        }
    }
}

async fn exchange(
    ask: &Ask,
    client: &VaporClient,
    wrapper: &str,
    owner: &Subject,
) -> Result<i32, &'static str> {
    let mut random = [0; 16];
    vapor_os::secrets::fill_random(&mut random).map_err(|_| UNCONFIRMED)?;
    let nonce = format!("{:032x}", u128::from_be_bytes(random));
    let key = format!("session/{}/ask/{nonce}", owner.id);
    // The whole call, the turn included, ends by this deadline, and so does the request.
    let expires = Timestamp::from_millis(now()?.millis() + ask.seconds * 1000);
    // Take the person's attention for the approval first, so only one agent
    // interrupts at a time. Waiting for the turn uses at most half the time.
    // spec[impl person.ask.takes-attention]
    let turn = super::Turn::take(
        client,
        Some(ask.seconds / 2),
        vapor_events::attention::Purpose::Approval,
    )
    .await;
    let result = open_and_wait(
        client,
        wrapper,
        owner,
        ask,
        &key,
        &nonce,
        expires,
        turn.as_ref(),
    )
    .await;
    if let Some(turn) = &turn {
        turn.release(client).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn open_and_wait(
    client: &VaporClient,
    wrapper: &str,
    owner: &Subject,
    ask: &Ask,
    key: &str,
    nonce: &str,
    expires: Timestamp,
    turn: Option<&super::Turn>,
) -> Result<i32, &'static str> {
    let start = now()?;
    let expected = ask.declaration(owner, expires);
    let body = json!({"request_id":nonce, "title":expected.title, "need":expected.need, "request":expected.request});
    let (status, bytes) = client
        .v2_send(
            "POST",
            "/v2/notifications",
            Some(body.to_string().as_bytes()),
            client.bearer_token(),
            IO_TIMEOUT,
        )
        .await
        .map_err(|_| UNCONFIRMED)?;
    let opened: Opened = serde_json::from_slice(&bytes).map_err(|_| UNCONFIRMED)?;
    let first = opened.notification;
    if status != 200
        || !opened.opened
        || !first.matches(key, &expected)
        || first.opened < start
        || first.opened >= expires
        || first.state != State::Open
        || first.resolution.is_some()
    {
        return Err(UNCONFIRMED);
    }
    // A long poll can lose its reply. Only the stored record can confirm
    // the answer. Read that exact ID once, never send another declaration.
    let left = expires
        .millis()
        .saturating_sub(start.millis())
        .div_ceil(1000);
    let poll = await_answer(client, &first.id, Some(left), turn).await;
    let (status, bytes) = client
        .v2_get(&format!("/v2/notifications/{}", first.id), IO_TIMEOUT)
        .await
        .map_err(|_| UNCONFIRMED)?;
    if status != 200
        || bytes.len() > form::RECORD_LIMIT
        || subject(client, wrapper).await? != *owner
    {
        return Err(UNCONFIRMED);
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| UNCONFIRMED)?;
    if let Ok(hint) = poll
        && (hint["id"] != first.id
            || hint["updated"] != json!(first.updated)
            || hint["state"] != "resolved"
            || hint["resolution"] != json!(record.resolution))
    {
        return Err(UNCONFIRMED);
    }
    let exit = record.decision(&first, now()?)?;
    if exit == 3 {
        eprintln!("The permission request expired. Do not proceed.");
        return Ok(exit);
    }
    println!(
        "{}",
        json!({
            "id": record.id, "host": owner.host_id, "session": owner.id,
            "title": record.content.title, "expires": expires, "resolution": record.resolution
        })
    );
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_action_one_scope_and_one_bounded_deadline() {
        let parse =
            |args: &[&str]| Ask::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let ask = parse(&["--permission", "Write fixture.txt?"]).unwrap();
        assert_eq!(ask.seconds, 300);
        assert_eq!(
            parse(&["--permission", "Write fixture.txt?", "--wait", "1"])
                .unwrap()
                .seconds,
            1
        );
        for invalid in [
            &["--permission", ""][..],
            &["--permission", " "],
            &["--permission", "Write\nfile"],
            &["--permission", "A\u{202e}B"],
            &["--permission", "Write", "file"],
            &["--permission", "Write", "--wait", "0"],
            &["--permission", "Write", "--wait", "301"],
            &["--permission", "Write", "--wait", "1", "--wait", "2"],
            &["--permission", "Write", "--permission", "Delete"],
        ] {
            assert!(parse(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn a_changed_or_ambiguous_record_cannot_confirm_permission() {
        let time = Timestamp::from_millis;
        let subject = Subject {
            kind: vapor_proto::panel::Kind::Session,
            host_id: "host".into(),
            id: "task".into(),
        };
        let ask = Ask {
            title: "Write fixture.txt?".into(),
            seconds: 1,
        };
        let content = ask.declaration(&subject, time(1100));
        content.check().unwrap();
        let fresh = || Record {
            id: "ntf_fixture".into(),
            key: "session/task/ask/unique".into(),
            count: 1,
            opened: time(100),
            updated: time(100),
            content: content.clone(),
            state: State::Open,
            resolution: None,
        };
        let first = fresh();
        let allowed = Record {
            state: State::Resolved,
            resolution: Some(Resolution {
                reason: Reason::Answered,
                at: time(120),
                action: Some("allow_once".into()),
                text: None,
                value: None,
            }),
            ..fresh()
        };
        assert_eq!(allowed.decision(&first, time(130)), Ok(0));
        for now in [time(119), time(1100), time(1101)] {
            assert_ne!(allowed.decision(&first, now), Ok(0));
        }
        let mut value = serde_json::to_value(&allowed.content).unwrap();
        value.as_object_mut().unwrap().extend(json!({"id":allowed.id,"key":allowed.key,"state":"resolved","resolution":allowed.resolution,
            "count":1,"opened":time(100),"updated":time(100)}).as_object().unwrap().clone());
        for (field, wrong) in [
            ("/id", json!("ntf_other")),
            ("/key", json!("session/task/ask/other")),
            ("/count", json!(2)),
            ("/title", json!("Write a second file?")),
            ("/updated", json!(time(101))),
            ("/origin/how", json!("detected")),
            ("/refs", json!({"session":"other"})),
            ("/refs", json!({"session":"task","mission":"other"})),
            ("/request/actions/1/id", json!("allow_always")),
            ("/request/expires", json!(time(1200))),
            ("/resolution/reason", json!("expired")),
            ("/resolution/action", json!("approve")),
            ("/resolution/action", json!("allow_always")),
            ("/resolution/at", json!(time(99))),
            ("/resolution", json!(null)),
            ("/state", json!("open")),
        ] {
            let mut changed = value.clone();
            *changed.pointer_mut(field).unwrap() = wrong;
            let record: Record = serde_json::from_value(changed).unwrap();
            assert_ne!(record.decision(&first, time(130)), Ok(0), "{field}");
        }
    }
}
