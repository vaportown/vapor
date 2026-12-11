// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The issuer supplies the authenticated device tuple. A locator is safe to share and grants no authority.

use serde::{Deserialize, Serialize};
use vapor_events::Timestamp;
use vapor_notify::{Given, record::ACTION_IDS};
use vapor_proto::session_views::{PAIRED_ISSUER, opaque_id, paired::device_identifier};

pub const AUDIENCE: &str = "vapor.notifications.answer.paired.v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    pub host_id: String,
    pub device_id: String,
    pub notification_id: String,
    pub seen_updated: Timestamp,
    pub actions: Vec<String>,
}
impl Prepare {
    pub fn valid(&self) -> bool {
        device_identifier(&self.host_id)
            && device_identifier(&self.device_id)
            && valid_notification_id(&self.notification_id)
            && (1..=8).contains(&self.actions.len())
            && self
                .actions
                .iter()
                .enumerate()
                .all(|(i, a)| offered_answer(a) && !self.actions[..i].contains(a))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revoke {
    pub host_id: String,
    pub grant_id: String,
}
impl Revoke {
    pub fn valid(&self) -> bool {
        device_identifier(&self.host_id) && opaque_id(&self.grant_id, "n-")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locator {
    pub version: u8,
    pub issuer: String,
    pub audience: String,
    pub host_id: String,
    pub device_id: String,
    pub grant_id: String,
    pub notification_id: String,
    pub seen_updated: Timestamp,
}

impl Locator {
    pub fn valid(&self) -> bool {
        self.version == 1
            && self.issuer == PAIRED_ISSUER
            && self.audience == AUDIENCE
            && device_identifier(&self.host_id)
            && device_identifier(&self.device_id)
            && opaque_id(&self.grant_id, "n-")
            && valid_notification_id(&self.notification_id)
    }
}

pub fn valid_notification_id(value: &str) -> bool {
    (5..=64).contains(&value.len())
        && value.strip_prefix("ntf_").is_some_and(|suffix| {
            suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

pub fn offered_answer(value: &str) -> bool {
    ACTION_IDS.contains(&value) && vapor_notify::record::answers(value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audience {
    pub issuer: String,
    pub audience: String,
    pub account_id: String,
    pub host_device_id: String,
    pub host_id: String,
    pub device_id: String,
}

impl Audience {
    pub fn matches(&self, locator: &Locator) -> bool {
        locator.valid()
            && self.issuer == locator.issuer
            && self.audience == locator.audience
            && self.host_id == locator.host_id
            && self.device_id == locator.device_id
            && self.device_id != self.host_device_id
            && device_identifier(&self.host_device_id)
            && device_identifier(&self.account_id)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    pub fn matches(&self, locator: &Locator) -> bool {
        locator.valid()
            && self.host_id == locator.host_id
            && self.seen_updated == locator.seen_updated
            && opaque_id(&self.request_id, "")
            && offered_answer(&self.action)
    }
    pub fn given(&self) -> Given {
        Given {
            action: self.action.clone(),
            value: self.value.clone(),
            text: self.text.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Applied,
    AlreadyResolvedElsewhere,
    NotApplied,
    OutcomeUnknown,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub request_id: String,
    pub disposition: Disposition,
}

/// The exact phone projection. No terminal resolution or arbitrary notification metadata is representable.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneForm {
    pub id: String,
    pub mission_id: Option<String>,
    pub session_id: Option<String>,
    pub title: String,
    pub body: Option<String>,
    pub detail: Option<String>,
    pub updated: Timestamp,
    pub state: vapor_notify::State,
    pub snoozed_until: Option<Timestamp>,
    pub request: PhoneRequest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneRequest {
    pub answer: Option<PhoneAnswer>,
    pub actions: Vec<PhoneAction>,
    pub answer_path: vapor_notify::AnswerPath,
    pub expires: Option<Timestamp>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneAction {
    pub id: String,
    pub label: String,
    pub surfaces: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneAnswer {
    pub kind: vapor_notify::AnswerKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

impl PhoneForm {
    pub fn matches(&self, loc: &Locator) -> bool {
        let request = vapor_notify::Request {
            answer: self.request.answer.as_ref().map(|a| vapor_notify::Answer {
                kind: a.kind,
                options: a.options.clone(),
            }),
            actions: self
                .request
                .actions
                .iter()
                .map(|a| vapor_notify::RequestAction {
                    id: a.id.clone(),
                    label: a.label.clone(),
                    surfaces: a.surfaces.clone(),
                })
                .collect(),
            answer_path: self.request.answer_path,
            expires: self.request.expires,
            answer_action: None,
            purpose: None,
        };
        let actions = &self.request.actions;
        self.id == loc.notification_id
            && self.updated == loc.seen_updated
            && self.state != vapor_notify::State::Resolved
            && self.request.answer_path == vapor_notify::AnswerPath::Mailbox
            && (1..=8).contains(&actions.len())
            && actions.iter().enumerate().all(|(i, a)| {
                offered_answer(&a.id)
                    && !actions[..i].iter().any(|previous| previous.id == a.id)
                    && !a.label.is_empty()
                    && a.surfaces == ["ios"]
            })
            && vapor_notify::record::check_mailbox_form(
                &self.title,
                self.body.as_deref(),
                self.detail.as_deref(),
                self.session_id.as_deref(),
                self.mission_id.as_deref(),
                &request,
            )
            .is_ok()
    }
}
