// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Presentation-only Sessions table from the published Vapor UI v1 view document.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use vapor_proto::session_views::{SessionViewQuery, display_label, identifier};

const SHIPPED: &[u8] = include_bytes!("../../../specs/ui/sessions-view.json");

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SessionField {
    Name,
    Status,
    Project,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionColumn {
    pub id: String,
    pub field: SessionField,
    pub label: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsTable {
    schema: u8,
    pub id: String,
    pub revision: u64,
    pub query: SessionViewQuery,
    pub title: String,
    pub columns: Vec<SessionColumn>,
}

impl SessionsTable {
    pub fn shipped() -> Self {
        Self::parse(SHIPPED).expect("shipped Sessions layout")
    }

    /// Accept the whole replacement before letting a renderer adopt any of its columns.
    pub fn parse(document: &[u8]) -> Option<Self> {
        if document.len() > 16 * 1024 {
            return None;
        }
        let table: Self = serde_json::from_slice(document).ok()?;
        let label = |s: &str| {
            display_label(s)
                && !s
                    .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                    .is_empty()
        };
        let mut ids = HashSet::new();
        (table.schema == 1
            && identifier(&table.id)
            && (1..=(1u64 << 53) - 1).contains(&table.revision)
            && label(&table.title)
            && (1..=16).contains(&table.columns.len())
            && table
                .columns
                .iter()
                .all(|c| identifier(&c.id) && label(&c.label) && ids.insert(&c.id)))
        .then_some(table)
    }
}

/// Return the complete validated table that a native renderer can install atomically.
#[cfg(feature = "surface")]
#[uniffi::export]
pub fn sessions_table_presentation(
    document: Option<Vec<u8>>,
) -> Result<Vec<u8>, crate::bindings::SurfaceError> {
    let layout = match document {
        None => SessionsTable::shipped(),
        Some(bytes) => {
            SessionsTable::parse(&bytes).ok_or_else(|| crate::bindings::SurfaceError::Invalid {
                message: "Invalid Sessions layout".into(),
            })?
        }
    };
    serde_json::to_vec(&layout).map_err(|_| crate::bindings::SurfaceError::Invalid {
        message: "Could not encode Sessions layout".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn a_personal_table_can_reorder_and_rename_the_three_reviewed_fields() {
        let mut doc: Value = serde_json::from_slice(SHIPPED).unwrap();
        let cols = doc["columns"].as_array_mut().unwrap();
        cols.remove(2);
        cols.reverse();
        cols[0]["label"] = json!("Activity");
        doc["title"] = json!("My sessions");
        let parsed = SessionsTable::parse(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(parsed.columns[0].label, "Activity");
        for (key, invalid) in [
            ("field", "prompt"),
            ("id", "session-name"),
            ("label", "\u{feff}"),
            ("label", "\u{202e}private"),
        ] {
            let mut bad = doc.clone();
            bad["columns"][0][key] = json!(invalid);
            assert!(SessionsTable::parse(&serde_json::to_vec(&bad).unwrap()).is_none());
        }
        doc["query"] = json!("other.list");
        assert!(SessionsTable::parse(&serde_json::to_vec(&doc).unwrap()).is_none());
    }
}
