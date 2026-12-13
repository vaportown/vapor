// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Admission shared by trusted notification forms. It has no transport or actor authority.
use crate::{AnswerPath, Content, Given, Kind, Request, Resolution, State};
use serde::{Deserialize, Serialize};
use vapor_events::Timestamp;

pub const INPUT_LIMIT: usize = 24 * 1024;
pub const RECORD_LIMIT: usize = 96 * 1024;
pub const LIST_LIMIT: usize = 32;
pub const UNAVAILABLE: &str = "Notification form unavailable";

pub fn record_id(value: &str) -> bool {
    value.strip_prefix("ntf_").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 60
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

pub fn host_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

#[derive(Deserialize)]
struct Record {
    id: String,
    #[serde(flatten)]
    content: Content,
    state: State,
    updated: Timestamp,
    snoozed_until: Option<Timestamp>,
    resolution: Option<Resolution>,
}

/// The record's current disposition and only the fields a person needs to review and answer.
#[derive(Serialize)]
pub struct Form {
    pub id: String,
    pub session_id: Option<String>,
    pub mission_id: Option<String>,
    pub title: String,
    pub body: Option<String>,
    pub detail: Option<String>,
    pub request: Option<Request>,
    pub updated: Timestamp,
    pub state: State,
    pub resolution: Option<Resolution>,
    pub snoozed_until: Option<Timestamp>,
}

impl TryFrom<Record> for Form {
    type Error = &'static str;
    fn try_from(raw: Record) -> Result<Self, Self::Error> {
        let c = raw.content;
        if !record_id(&raw.id)
            || c.kind != Kind::NeedsYou
            || c.check().is_err()
            || (raw.state == State::Resolved) != raw.resolution.is_some()
        {
            return Err(UNAVAILABLE);
        }
        Ok(Self {
            id: raw.id,
            session_id: c.refs.session,
            mission_id: c.refs.mission,
            title: c.title,
            body: c.body,
            detail: c.detail,
            request: c.request,
            updated: raw.updated,
            state: raw.state,
            resolution: raw.resolution,
            snoozed_until: raw.snoozed_until,
        })
    }
}

pub fn detail(id: &str, raw: &[u8]) -> Result<Form, &'static str> {
    if !record_id(id) || raw.len() > RECORD_LIMIT {
        return Err(UNAVAILABLE);
    }
    let r: Record = serde_json::from_slice(raw).map_err(|_| UNAVAILABLE)?;
    if r.id != id {
        return Err(UNAVAILABLE);
    }
    r.try_into()
}

#[derive(Serialize)]
pub struct Summary {
    id: String,
    title: String,
    session_id: Option<String>,
    mission_id: Option<String>,
    updated: Timestamp,
}
#[derive(Serialize)]
pub struct List {
    pub items: Vec<Summary>,
    pub needs_you: u64,
    pub next_before: Option<String>,
}

pub fn list(raw: &[u8]) -> Result<List, &'static str> {
    #[derive(Deserialize)]
    struct Page {
        next_before: Option<String>,
        notifications: Vec<Record>,
        needs_you: u64,
    }
    if raw.len() > LIST_LIMIT * RECORD_LIMIT {
        return Err(UNAVAILABLE);
    }
    let page: Page = serde_json::from_slice(raw).map_err(|_| UNAVAILABLE)?;
    if page.notifications.len() > LIST_LIMIT {
        return Err(UNAVAILABLE);
    }
    if page.next_before.as_deref().is_some_and(|id| {
        !record_id(id) || page.notifications.last().map(|r| r.id.as_str()) != Some(id)
    }) {
        return Err(UNAVAILABLE);
    }
    let mut ids = std::collections::HashSet::new();
    let mut items = Vec::new();
    for r in page.notifications {
        let f = Form::try_from(r)?;
        let available = f.request.as_ref().is_some_and(|request| {
            request.answer_path == AnswerPath::Mailbox
                && request.actions.iter().any(|action| {
                    crate::record::answers(&action.id)
                        && (action.surfaces.is_empty()
                            || action.surfaces.iter().any(|s| s == "mac"))
                })
        });
        if f.state == State::Resolved || !available {
            return Err(UNAVAILABLE);
        }
        if !ids.insert(f.id.clone()) {
            return Err(UNAVAILABLE);
        }
        items.push(Summary {
            id: f.id,
            title: f.title,
            session_id: f.session_id,
            mission_id: f.mission_id,
            updated: f.updated,
        });
    }
    Ok(List {
        items,
        needs_you: page.needs_you,
        next_before: page.next_before,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub host_id: String,
    pub request_id: String,
    pub seen_updated: Timestamp,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Submission {
    pub fn decode(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() > INPUT_LIMIT {
            return Err(UNAVAILABLE);
        }
        let s: Self = serde_json::from_slice(raw).map_err(|_| UNAVAILABLE)?;
        if !host_id(&s.host_id)
            || s.request_id.len() != 32
            || !s
                .request_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(UNAVAILABLE);
        }
        Ok(s)
    }
    /// Only the host decides whether the generation, deadline and recipient are still current.
    pub fn admits(&self, form: &Form, surface: &str) -> bool {
        let Some(request) = form.request.as_ref() else {
            return false;
        };
        form.state != State::Resolved
            && self.seen_updated == form.updated
            && request.answer_path == AnswerPath::Mailbox
            && request.actions.iter().any(|a| {
                a.id == self.action
                    && (a.surfaces.is_empty() || a.surfaces.iter().any(|s| s == surface))
            })
            && Given {
                action: self.action.clone(),
                value: self.value.clone(),
                text: self.text.clone(),
            }
            .check(request)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn raw() -> Value {
        json!({"id":"ntf_ab12","kind":"needs_you","need":"question","origin":{"how":"declared","signal":"agent"},
            "urgency":"active","title":"Choose a fixture","refs":{"session":"fixture"},"state":"open",
            "updated":"2026-12-10T14:00:00.000Z","request":{"answer":{"kind":"choice","options":["one","two"]},
            "actions":[{"id":"choose","label":"Set","surfaces":["ios"]}],"answer_path":"mailbox"}})
    }
    #[test]
    fn requires_the_rendered_generation_surface_and_typed_choice() {
        let f = detail("ntf_ab12", &serde_json::to_vec(&raw()).unwrap()).unwrap();
        let mut s = Submission::decode(
            &serde_json::to_vec(&json!({"host_id":"desk", "request_id":"a".repeat(32),
            "seen_updated":f.updated,"action":"choose","value":"two"}))
            .unwrap(),
        )
        .unwrap();
        assert!(s.admits(&f, "ios"));
        assert!(!s.admits(&f, "mac"));
        s.value = Some(json!("other"));
        assert!(!s.admits(&f, "ios"));
        s.value = Some(json!("two"));
        s.seen_updated = Timestamp::from_secs(1);
        assert!(!s.admits(&f, "ios"));
        let mut resolved = raw();
        resolved["state"] = json!("resolved");
        assert!(detail("ntf_ab12", &serde_json::to_vec(&resolved).unwrap()).is_err());
        assert!(detail("ntf_other", &serde_json::to_vec(&raw()).unwrap()).is_err());
    }
    #[test]
    fn removes_unneeded_fields_and_refuses_duplicate_or_extra_submit_keys() {
        let mut data = raw();
        data["deliveries"] = json!(["private_delivery_sentinel"]);
        let f = detail("ntf_ab12", &serde_json::to_vec(&data).unwrap()).unwrap();
        assert!(
            !serde_json::to_string(&f)
                .unwrap()
                .contains("private_delivery_sentinel")
        );
        let double = json!({"notifications":[data,data],"needs_you":1});
        assert!(list(&serde_json::to_vec(&double).unwrap()).is_err());
        for raw in [
            br#"{"host_id":"desk","host_id":"private_sentinel"}"#.as_slice(),
            br#"{"private_sentinel":42}"#,
        ] {
            assert_eq!(Submission::decode(raw).err(), Some(UNAVAILABLE));
        }
    }
}
