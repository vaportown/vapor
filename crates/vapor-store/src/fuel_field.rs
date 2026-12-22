// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Field citations are gone. These are the wire types the command line still names.
pub mod wire;

use super::forum_quotes::{
    FieldKind, QuoteSurface, valid_field_id, valid_project, valid_request_id,
};
use super::scrub_text_secrets;
use serde::{Deserialize, Serialize};
use vapor_proto::fuel_views::{FuelMark, FuelMarkReference};
use vapor_proto::session_views::opaque_id;

const PAGE: usize = 8;
const PAGE_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelSelection {
    pub request_id: String,
    pub source: FuelMarkReference,
    pub comment: String,
    pub surface: QuoteSurface,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FuelPreview {
    pub request_id: String,
    pub receipt: String,
    pub mark: FuelMark,
    pub end_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldFuelState {
    Prepared,
    Saved,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FieldFuelRow")]
pub struct FieldFuelItem {
    #[serde(flatten)]
    pub selection: FieldFuelSelection,
    pub mark: FuelMark,
    pub end_secs: u64,
}

// The wire row is flat. Deserializing via a flattened selection would silently
// drop keys outside that selection, even when the selection denies unknown fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldFuelRow {
    request_id: String,
    source: FuelMarkReference,
    comment: String,
    surface: QuoteSurface,
    mark: FuelMark,
    end_secs: u64,
}

impl From<FieldFuelRow> for FieldFuelItem {
    fn from(row: FieldFuelRow) -> Self {
        Self {
            selection: FieldFuelSelection {
                request_id: row.request_id,
                source: row.source,
                comment: row.comment,
                surface: row.surface,
            },
            mark: row.mark,
            end_secs: row.end_secs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelPage {
    pub items: Vec<FieldFuelItem>,
    pub next_before: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelSearch {
    pub host_id: String,
    pub project: String,
    #[serde(default)]
    pub q: String,
    pub before: Option<i64>,
    pub origin_session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelKey {
    pub host_id: String,
    pub request_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveFieldFuel {
    pub host_id: String,
    pub request_id: String,
    pub receipt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldFuelStatus {
    pub state: FieldFuelState,
}

impl FieldFuelKey {
    pub fn valid(&self) -> bool {
        valid_field_id(&self.host_id) && valid_request_id(&self.request_id)
    }
}
impl SaveFieldFuel {
    pub fn valid(&self) -> bool {
        valid_field_id(&self.host_id)
            && valid_request_id(&self.request_id)
            && opaque_id(&self.receipt, "p-")
    }
}
impl FieldFuelSearch {
    fn normalized_term(&self) -> String {
        self.q.trim().to_lowercase()
    }

    pub fn valid(&self) -> bool {
        valid_field_id(&self.host_id)
            && valid_project(&self.project)
            && self.q.len() <= 256
            && self.before.is_none_or(|v| v > 0)
            && self
                .origin_session_id
                .as_ref()
                .is_none_or(|v| valid_field_id(v))
    }
}

impl FieldFuelItem {
    // The host and its clients apply the same literal filter to each saved point.
    fn matches_term(&self, term: &str) -> Result<bool, &'static str> {
        let fuel = self
            .mark
            .measured_microfuel
            .parse::<u128>()
            .map_err(|_| "Invalid Fuel")?;
        Ok(term.is_empty()
            || self.selection.comment.to_lowercase().contains(term)
            || format!("{}.{:06} fuel", fuel / 1_000_000, fuel % 1_000_000).contains(term))
    }
}

impl FieldFuelSelection {
    pub fn valid(&self) -> bool {
        let s = &self.source;
        valid_request_id(&self.request_id)
            && valid_field_id(&s.host_id)
            && valid_project(&s.project)
            && opaque_id(&s.grant_id, "f-")
            && opaque_id(&s.mark_id, "m-")
            && opaque_id(&s.revision, "v-")
            && self.comment.len() <= 4096
            && !self.comment.contains('\0')
            && scrub_text_secrets(&self.comment).1 == 0
            && self.surface.revision > 0
            && [
                &self.surface.instance_id,
                &self.surface.view_id,
                &self.surface.component_id,
            ]
            .into_iter()
            .all(|v| vapor_proto::valid_forum_post_id(v))
            && self
                .surface
                .field
                .as_ref()
                .is_none_or(|v| valid_field_id(&v.id))
    }
}

pub(super) type Previews = ();
