// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A locator selects one reviewed live row. Only the issuer can authenticate
//! its phone, and only the host can authorize a delivery to its current child.

use super::{Timing, valid_text};
use crate::{
    selection_effects::request_id,
    session_views::{
        PAIRED_ISSUER, opaque_id,
        paired::{PairedSessionAudience, device_identifier},
    },
};
use serde::{Deserialize, Serialize};

pub const AUDIENCE: &str = "vapor.sessions.input.v1";
pub const FEATURE: &str = "paired-session-input-v1";
pub const LIFETIME: u64 = 300;
const LIMIT: u64 = 1 << 53;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locator {
    pub version: u8,
    pub issuer: String,
    pub audience: String,
    pub host_id: String,
    pub device_id: String,
    pub grant_id: String,
    pub view_id: String,
    pub row_id: String,
}

impl Locator {
    pub fn valid(&self) -> bool {
        self.version == 1
            && self.issuer == PAIRED_ISSUER
            && self.audience == AUDIENCE
            && device_identifier(&self.host_id)
            && device_identifier(&self.device_id)
            && opaque_id(&self.grant_id, "i-")
            && opaque_id(&self.view_id, "g-")
            && opaque_id(&self.row_id, "r-")
    }
    pub fn matches(&self, authority: &PairedSessionAudience) -> bool {
        self.valid()
            && authority.valid_for_input()
            && self.host_id == authority.host_id
            && self.device_id == authority.device_id
    }
}

pub fn actions_valid(actions: &[Timing]) -> bool {
    (1..=3).contains(&actions.len())
        && actions
            .iter()
            .enumerate()
            .all(|(n, action)| !actions[..n].contains(action))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub request_id: String,
    pub timing: Timing,
    pub prompt_revision: u64,
    pub text: String,
    #[serde(
        default,
        deserialize_with = "token",
        skip_serializing_if = "Option::is_none"
    )]
    pub steer_turn: Option<String>,
}

impl Submission {
    pub fn valid(&self) -> bool {
        request_id(&self.request_id)
            && self.prompt_revision < LIMIT
            && valid_text(&self.text)
            && match self.timing {
                Timing::Steer => self.steer_turn.as_deref().is_some_and(request_id),
                Timing::Queue | Timing::Reply => self.steer_turn.is_none(),
            }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Form {
    pub locator: Locator,
    pub actions: Vec<Timing>,
    pub expires_at: u64,
    pub prompt_revision: u64,
    pub idle: bool,
    #[serde(
        default,
        deserialize_with = "token",
        skip_serializing_if = "Option::is_none"
    )]
    pub steer_turn: Option<String>,
}

impl Form {
    pub fn matches(&self, locator: &Locator) -> bool {
        self.locator == *locator
            && locator.valid()
            && actions_valid(&self.actions)
            && (1..LIMIT).contains(&self.expires_at)
            && self.prompt_revision < LIMIT
            && self.steer_turn.as_deref().is_none_or(|x| {
                !self.idle && self.actions.contains(&Timing::Steer) && request_id(x)
            })
    }
}

fn token<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
