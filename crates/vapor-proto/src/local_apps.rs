// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native app library. The client passes the storage path separately. A shared file
//! contains only a signed release or proposal, never these records or commands.
use crate::portable_app::AppDefinition;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppsRequest {
    /// Only List may omit the revision. Every other command uses the last snapshot.
    pub revision: Option<u64>,
    pub command: AppsCommand,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AppsCommand {
    #[serde(deserialize_with = "empty_list_request")]
    List,
    Create {
        name: String,
    },
    Edit {
        app: String,
        source: String,
    },
    /// An absent id adds an item. Editing preserves its favorite state.
    SaveItem {
        app: String,
        id: Option<String>,
        values: AppValues,
    },
    Favorite {
        app: String,
        id: String,
        favorite: bool,
    },
    DeleteItem {
        app: String,
        id: String,
    },
    DeleteApp {
        app: String,
    },
    /// Restore a design from history, leaving the signed base and all items alone.
    Restore {
        app: String,
        index: u32,
    },
    /// An absent selection shares the design. For a recipient this is the
    /// publisher's original. A selection proposes only those local edits.
    PreviewShare {
        app: String,
        selection: Option<Vec<AppProperty>>,
    },
    Share {
        app: String,
        selection: Option<Vec<AppProperty>>,
    },
    PreviewOpen {
        file: String,
    },
    /// For a proposal, apply only the selected edits as a private draft.
    Open {
        file: String,
        selection: Option<Vec<AppProperty>>,
    },
}

// Serde's internally tagged unit visitor skips unknown fields even under
// deny_unknown_fields. List accepts only its action, like every other command.
fn empty_list_request<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(), D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}
    Empty::deserialize(d).map(|_| ())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppProperty {
    Name,
    ItemLabel,
    Layout,
    Fields,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppValues {
    pub title: String,
    pub note: String,
    pub url: String,
    pub date: String,
    pub tag: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppItem {
    pub id: String,
    pub values: AppValues,
    pub favorite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalApp {
    /// Local installation id, independent of the publisher's definition id.
    pub id: String,
    pub view: AppDefinition,
    pub base: Option<AppDefinition>,
    pub mine: bool,
    pub items: Vec<AppItem>,
    /// Prior views, newest first.
    pub history: Vec<AppDefinition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppReviewKind {
    Share,
    Suggest,
    Add,
    Update,
    Proposal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppReview {
    pub kind: AppReviewKind,
    pub app: Option<String>,
    pub publisher: String,
    pub digest: String,
    /// The exact release or the base with the proposed edits applied.
    pub definition: AppDefinition,
    pub changes: Vec<AppProperty>,
    /// On update these personal choices will be kept.
    pub conflicts: Vec<AppProperty>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppsReply {
    pub revision: u64,
    pub apps: Vec<LocalApp>,
    pub focus: Option<String>,
    pub review: Option<AppReview>,
    /// Canonical signed bytes as UTF-8, returned only from Share.
    pub file: Option<String>,
}
