// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_os::rusqlite::{Connection, params};
use vapor_store::{VaporStore, definitions::GLOBAL_OWNER, mission_effects::LaunchDefinition};

#[derive(Debug)]
pub(super) struct TooLarge {
    pub size: u64,
    pub cap: u64,
    pub lower_bound: bool,
}
impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let qualifier = if self.lower_bound { "at least " } else { "" };
        write!(
            f,
            "file is {qualifier}{} bytes; the import limit is {} bytes",
            self.size, self.cap
        )
    }
}
impl std::error::Error for TooLarge {}
impl TooLarge {
    pub(super) fn response(&self) -> HttpError {
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(
                json!({"error":self.to_string(),"size_bytes":self.size,"cap_bytes":self.cap,"size_is_lower_bound":self.lower_bound}),
            ),
        )
    }
}

pub(super) struct Policy {
    pub cap: u64,
    definition: Option<(String, Vec<u8>)>,
}

impl Policy {
    pub(super) fn load(store: &VaporStore) -> io::Result<Self> {
        use vapor_core::settings::{DEFINITION_FORMAT, MAX_DEFINITION_BYTES, resolve_global};
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid global file admission settings",
            )
        };
        let (hash, body) = match store
            .mission_launch_definition(MAX_DEFINITION_BYTES)
            .map_err(service::sql)?
        {
            LaunchDefinition::Missing => {
                return Ok(Self {
                    cap: vapor_files::DEFAULT_MAX_BYTES,
                    definition: None,
                });
            }
            LaunchDefinition::Present { hash, body } => (hash, body),
            LaunchDefinition::Invalid => return Err(invalid()),
        };
        let doc: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
        if doc["vapor"].as_str() != Some(DEFINITION_FORMAT)
            || doc["vocabulary"].as_u64() != Some(1)
            || !doc["settings"].is_object()
        {
            return Err(invalid());
        }
        let resolved = resolve_global(&doc);
        if resolved
            .problems
            .iter()
            .any(|p| p.path.is_empty() || p.path == "/files" || p.path.starts_with("/files/"))
        {
            return Err(invalid());
        }
        let cap = resolved
            .value("/files/max_file_bytes")
            .and_then(Value::as_u64)
            .filter(|n| (1..=vapor_files::DEFAULT_MAX_BYTES).contains(n))
            .ok_or_else(invalid)?;
        Ok(Self {
            cap,
            definition: Some((hash, body)),
        })
    }

    pub(super) fn confirm(&self, db: &Connection) -> io::Result<()> {
        let same:bool=if let Some((hash,body))=&self.definition {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM definition_heads h JOIN definition_versions v ON v.owner=h.owner AND v.revision=h.revision AND v.hash=h.hash JOIN definitions d ON d.hash=h.hash WHERE h.owner=?1 AND h.hash=?2 AND d.body=?3)",
                params![GLOBAL_OWNER,hash,body],|r|r.get(0))
        } else {
            db.query_row("SELECT NOT EXISTS(SELECT 1 FROM definition_heads WHERE owner=?1)",[GLOBAL_OWNER],|r|r.get(0))
        }.map_err(service::sql)?;
        if same {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "file admission settings changed during upload",
            ))
        }
    }
}
