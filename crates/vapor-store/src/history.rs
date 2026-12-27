// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which conversation a session of this host is.

use super::{SqliteConn, VaporStore, normalize_device_hex16};

/// What finds a session's chapters.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ChapterBinding {
    pub provider: String,
    pub wrapper: Option<String>,
    pub native: Option<String>,
    /// To compare a generated title with the project, without giving the project to a helper.
    pub project: String,
}

/// Nothing for a session of another host. Such a record can have the same ID, and must not
/// choose a conversation on this computer. Exclude every marker used by
/// TaskRecord::uses_connection, even if only part of a pin survived. The
/// summary worker reads this binding without first loading the Home row.
pub(crate) fn chapter_binding_from(
    db: &SqliteConn,
    device: &str,
    host: &str,
    task_id: &str,
) -> Result<Option<ChapterBinding>, String> {
    let rows = db.query_cached(
        "SELECT json_extract(record_json,'$.provider'), json_extract(record_json,'$.session_id'),
                json_extract(facets_json,'$.\"vapor.native_session\".id'),
                json_extract(facets_json,'$.\"vapor.native_session\".provider'),
                json_extract(record_json,'$.host_id'), json_extract(record_json,'$.project'),
                substr(json_extract(field_hlcs_json,'$.id'),-16)
         FROM core_tasks WHERE id=?1 AND deleted=0
           AND json_type(facets_json,'$.\"vapor.connection\"') IS NULL
           AND json_type(facets_json,'$.\"vapor.connection_space\"') IS NULL
           AND json_type(facets_json,'$.\"vapor.connection_folder\"') IS NULL
           AND coalesce(json_extract(record_json,'$.account_id'),'') NOT GLOB 'connection/*'
           AND coalesce(json_extract(facets_json,'$.\"vapor.native_session\".account_id'),'') NOT GLOB 'connection/*'
           AND coalesce(json_extract(facets_json,'$.\"vapor.resume\".account_id'),'') NOT GLOB 'connection/*'",
        &[task_id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let ours = match row.get_opt_string(4) {
        Some(origin) => origin == host,
        // An old record doesn't name its host. The stamp of its ID does.
        None => row.text(6) == device && normalize_device_hex16(host) == device,
    };
    if !ours {
        return Ok(None);
    }
    let provider = row.get_string(0);
    let native = row.get_opt_string(2).filter(|id| {
        row.get_opt_string(3).as_deref() == Some(provider.as_str())
            && vapor_proto::is_conversation_id(id)
    });
    Ok(Some(ChapterBinding {
        provider,
        wrapper: row.get_opt_string(1),
        native,
        project: row.get_string(5),
    }))
}

impl VaporStore {
    /// Reads neither the prompt nor the path of a transcript.
    pub fn task_chapter_binding(
        &self,
        host: &str,
        task_id: &str,
    ) -> Result<Option<ChapterBinding>, String> {
        self.read(|conn| chapter_binding_from(conn, self.device_hex16(), host, task_id))
    }
}
