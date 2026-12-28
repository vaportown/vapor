// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local client configuration and the subset saved on a session.

use crate::ProviderKind;
use serde::{Deserialize, Serialize};

pub const CONNECTION_FACET: &str = "vapor.connection";
pub const FOLDER_FACET: &str = "vapor.connection_folder";
pub const SPACE_FACET: &str = "vapor.connection_space";

/// A wrapper carries this binding across daemon restarts. The random directory name
/// never comes from a project or a client argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pinned {
    pub selection: Selection,
    pub space: String,
    pub folder_key: String,
}

impl crate::TaskRecord {
    /// A partially restored record must never take a subscription route.
    pub fn uses_connection(&self) -> bool {
        self.facets.contains_key(CONNECTION_FACET)
            || self.facets.contains_key(FOLDER_FACET)
            || self.facets.contains_key(SPACE_FACET)
            || [crate::NATIVE_SESSION_FACET, crate::RESUME_FACET]
                .iter()
                .any(|facet| {
                    self.facets
                        .get(*facet)
                        .and_then(|v| v["account_id"].as_str())
                        .is_some_and(|id| id.starts_with("connection/"))
                })
            || self
                .account_id
                .as_ref()
                .is_some_and(|id| id.0.starts_with("connection/"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    CodexApi,
    CodexProvider,
    ClaudeApi,
    ClaudeGateway,
    Bedrock,
    Vertex,
    Foundry,
    AgyGemini,
    AgyAdc,
}

impl Source {
    pub fn provider(self) -> ProviderKind {
        match self {
            Self::CodexApi | Self::CodexProvider => ProviderKind::Codex,
            Self::ClaudeApi
            | Self::ClaudeGateway
            | Self::Bedrock
            | Self::Vertex
            | Self::Foundry => ProviderKind::Claude,
            Self::AgyGemini | Self::AgyAdc => ProviderKind::Antigravity,
        }
    }
}

/// Secret references only. Never serialize the resolved environment into a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub id: String,
    pub source: Source,
    pub model: String,
    pub payer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub connection: Connection,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    pub revision: String,
    pub source: Source,
    pub model: String,
    pub payer: String,
}

impl Bound {
    pub fn selection(&self) -> Selection {
        Selection {
            id: self.connection.id.clone(),
            revision: self.revision.clone(),
            source: self.connection.source,
            model: self.connection.model.clone(),
            payer: self.connection.payer.clone(),
        }
    }
}

impl Selection {
    pub fn token(&self) -> String {
        format!("connection/{}/{}", self.id, self.revision)
    }
}

/// Visible decisions only. The daemon reopens the trusted files before acting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub managed: bool,
    pub connections_only: bool,
    /// A version 1 managed list accepts no personal preferences.
    #[serde(default)]
    pub managed_preferences: bool,
    #[serde(default)]
    pub defaults: std::collections::BTreeMap<ProviderKind, ConnectionDefault>,
}

impl Policy {
    pub fn can_remember(&self, client: ProviderKind) -> bool {
        (!self.managed || self.managed_preferences)
            && !self.defaults.get(&client).is_some_and(|p| p.admin)
    }

    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Identifies one choice the person or administrator made for a client.
/// A stale preference requires an explicit choice, even if its ID was reused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionDefault {
    pub id: String,
    pub revision: String,
    pub admin: bool,
    pub stale: bool,
}

impl ConnectionDefault {
    pub fn matches(&self, selection: &Selection) -> bool {
        !self.stale && self.id == selection.id && self.revision == selection.revision
    }
}
