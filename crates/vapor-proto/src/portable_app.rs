// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Portable view data. Decoding a file does not verify it or authorize a read.
//! The wire order is part of the signature. Keep it aligned with the shared fixture.
use serde::{Deserialize, Serialize};

pub const MAX_APP_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppField {
    Note,
    Url,
    Date,
    Tag,
    Author,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppLayout {
    List,
    Cards,
    Date,
    Tag,
    Author,
}

// spec[impl app.definition.portable+2]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AppDefinition {
    pub format: String,
    pub id: String,
    pub version: u32,
    pub name: String,
    pub item_label: String,
    pub query: String,
    pub layout: AppLayout,
    pub fields: Vec<AppField>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRelease {
    pub format: String,
    pub publisher: String,
    pub definition: AppDefinition,
    pub reusable: bool,
    pub digest: String,
    pub signature: String,
}
