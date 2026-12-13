// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read-only keyset paging over durable session history, independent of live pool retention.
use super::{SqlVal, SqliteConn, VaporStore, get_task_locked};
use serde::Serialize;
use serde_json::Value;
use vapor_proto::TaskRecord;

#[derive(Debug, Clone, Serialize)]
pub struct HistoryCursor {
    /// Decimal text also round-trips through JavaScript relay RPCs.
    pub updated_at_secs: String,
    pub id: String,
}

#[derive(Debug, Default, Serialize)]
pub struct HistoryPage {
    pub tasks: Vec<Value>,
    pub next_cursor: Option<HistoryCursor>,
    /// These rows contain the stored ID, timestamp, title, project and prompt excerpt only.
    pub preview_ids: Vec<String>,
}

const WINDOW: usize = 128;
const SOURCE_BUDGET: usize = 1024 * 1024;
const FULL_ROW: usize = 96 * 1024;
const PREVIEW_BYTES: usize = 8192;
const WIRE_BUDGET: usize = 480 * 1024;

fn preview(conn: &SqliteConn, id: &str, updated: u64) -> Result<Value, String> {
    let mut result =
        serde_json::json!({"id":id, "updated_at_secs":updated,"title":"","project":"","prompt":""});
    let index = conn.query(
        "SELECT rowid FROM _vapor_vec_index WHERE doc_id=?1",
        &[SqlVal::from(format!("task:{id}"))],
    )?;
    if let Some(row) = index.first() {
        for (field, column, cap) in [
            ("title", "title", 1024),
            ("project", "project", 1024),
            ("prompt", "body", PREVIEW_BYTES - 2048),
        ] {
            let blob = conn.read_column("_vapor_vec_index", column, row.get_i64(0))?;
            let mut bytes = vec![0u8; cap.min(blob.len())];
            blob.read_at_exact(&mut bytes, 0)
                .map_err(|e| e.to_string())?;
            result[field] = Value::String(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    Ok(result)
}

/// The small, origin-bound portion of a task record needed to find a chapter lane.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ChapterBinding {
    pub provider: String,
    pub wrapper: Option<String>,
    pub native: Option<String>,
    /// Compare the generated title to the local project without sending it to a helper.
    pub project: String,
}

pub(crate) fn chapter_binding_from(
    db: &crate::SqliteConn,
    device: &str,
    host: &str,
    task_id: &str,
) -> Result<Option<ChapterBinding>, String> {
    let legacy =
        (super::hlc::normalize_device_hex16(host) == device).then(|| format!("d:{device}"));
    let rows=db.query_cached(
            "SELECT json_extract(t.record_json,'$.provider'),json_extract(t.record_json,'$.session_id'),
                    json_extract(t.facets_json,'$.\"vapor.native_session\".id'),
                    json_extract(t.facets_json,'$.\"vapor.native_session\".provider'),
                    json_extract(t.record_json,'$.host_id'), json_extract(t.record_json,'$.project')
             FROM core_tasks t WHERE t.id=?1 AND t.deleted=0 AND EXISTS(
               SELECT 1 FROM task_history_origins o WHERE o.task_rowid=t.rowid AND o.origin IN (?2,?3))",
            &[task_id.into(),format!("h:{host}").into(),legacy.into()])?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.get_opt_string(4).as_deref().is_some_and(|h| h != host) {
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
    /// Read neither the prompt nor a transcript path. An imported record cannot
    /// select a local native conversation by copying another host's task ID.
    pub fn task_chapter_binding(
        &self,
        host: &str,
        task_id: &str,
    ) -> Result<Option<ChapterBinding>, String> {
        let db = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        chapter_binding_from(&db.conn, db.clock.device_hex16(), host, task_id)
    }
    pub fn task_history(
        &self,
        host: &str,
        include_legacy_owner: bool,
        before: Option<&HistoryCursor>,
        limit: usize,
        terms: &[String],
        matches: impl Fn(&TaskRecord) -> bool,
    ) -> Result<HistoryPage, String> {
        if !(1..=50).contains(&limit) {
            return Err("invalid history limit".into());
        }
        let db = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        let _snapshot = db.conn.read_snapshot()?;
        let device = db.clock.device_hex16();
        let legacy = (include_legacy_owner && super::hlc::normalize_device_hex16(host) == device)
            .then(|| format!("d:{device}"));
        let mut params = vec![
            SqlVal::from(format!("h:{host}")),
            SqlVal::from(legacy),
            SqlVal::from((WINDOW + 1) as i64),
        ];
        let seek = if let Some(cursor) = before {
            params.push(SqlVal::from(
                cursor
                    .updated_at_secs
                    .parse::<i64>()
                    .map_err(|_| "invalid cursor")?,
            ));
            params.push(SqlVal::from(cursor.id.as_str()));
            " AND (updated_at_secs,id)<(?4,?5)"
        } else {
            ""
        };
        // SQLite merges two ordered origin-index seeks. Neither unrelated rows nor their
        // IDs enter the page window, even when the complete record exceeds the read budget.
        let select = "SELECT updated_at_secs,id,task_rowid FROM task_history_origins WHERE origin=";
        let sql = format!(
            "{select}?1{seek} UNION ALL {select}?2{seek} ORDER BY updated_at_secs DESC,id DESC LIMIT ?3"
        );
        let rows = db.conn.query(&sql, &params)?;
        let mut page = HistoryPage::default();
        let mut source = 0;
        let mut wire = 0;
        for (index, row) in rows.iter().take(WINDOW).enumerate() {
            let id = row.get_string(1);
            let rowid = row.get_i64(2);
            // sqlite3_blob_bytes reads the size from the B-tree payload header. Never decode a large historical record or facet on the browsing path.
            let raw = db
                .conn
                .read_column("core_tasks", "record_json", rowid)?
                .len()
                + db.conn
                    .read_column("core_tasks", "facets_json", rowid)?
                    .len();
            let abbreviated = raw > FULL_ROW;
            let charge = if abbreviated { PREVIEW_BYTES } else { raw };
            if source + charge > SOURCE_BUDGET {
                break;
            }
            source += charge;
            let item = if abbreviated {
                let mut abbreviated = preview(&db.conn, &id, row.get_u64(0))?;
                abbreviated["host_id"] = Value::from(host);
                let content = ["title", "prompt", "project", "id"]
                    .map(|k| abbreviated[k].as_str().unwrap_or(""))
                    .join("\n")
                    .to_lowercase();
                terms
                    .iter()
                    .all(|term| content.contains(term))
                    .then_some(abbreviated)
            } else {
                get_task_locked(&db.conn, &id)?
                    .filter(&matches)
                    .map(serde_json::to_value)
                    .transpose()
                    .map_err(|e| e.to_string())?
            };
            if let Some(item) = item {
                let mut size = serde_json::to_vec(&item).map_err(|e| e.to_string())?.len();
                if abbreviated {
                    size += serde_json::to_vec(&id).map_err(|e| e.to_string())?.len();
                }
                if wire + size > WIRE_BUDGET {
                    break;
                }
                wire += size;
                page.tasks.push(item);
                if abbreviated {
                    page.preview_ids.push(id.clone());
                }
            }
            page.next_cursor = if index + 1 == rows.len() {
                None
            } else {
                Some(HistoryCursor {
                    updated_at_secs: row.get_i64(0).to_string(),
                    id,
                })
            };
            if page.tasks.len() == limit {
                break;
            }
        }
        Ok(page)
    }
}
