// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Size the relay row in UTF-8 after JSON escaping, then replace large columns with
//! immutable references. The client's original row stays in the outbox.
use crate::{VaporStore, hex_encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vapor_proto::SyncOp;

pub const MAX_BLOB: usize = 8 * 1024 * 1024;
const MAX_INLINE: usize = 8192;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct JsonBlob {
    pub sha256: String,
    pub bytes: usize,
    pub mime: String,
}

impl JsonBlob {
    pub fn from_value(value: &Value) -> Result<Option<Self>, String> {
        let Some(object) = value.as_object() else {
            return Ok(None);
        };
        let Some(raw) = object.get("_vapor_blob") else {
            return Ok(None);
        };
        if object.len() != 1 {
            return Ok(None);
        }
        let reference: Self =
            serde_json::from_value(raw.clone()).map_err(|_| "invalid JSON blob")?;
        if reference.bytes > MAX_BLOB
            || reference.mime != "application/json"
            || reference.sha256.len() != 64
            || !reference
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("invalid JSON blob reference".into());
        }
        Ok(Some(reference))
    }
}

/// Returns false when the row cannot be represented within the relay's limits.
pub fn externalize(db: &VaporStore, op: &mut SyncOp, now: u64) -> Result<bool, String> {
    externalize_row(db, op, now, false)
}

/// A relay may carry a sibling field that this client has never seen. On a 413,
/// retry with every eligible column that shrinks the row.
pub(crate) fn externalize_row(
    db: &VaporStore,
    op: &mut SyncOp,
    now: u64,
    compact: bool,
) -> Result<bool, String> {
    if op.op == "delete" {
        return Ok(true);
    }
    let Some(columns) = op.envelope.as_object() else {
        return Ok(false);
    };
    // The merge stores clocks separately. Changed values take precedence, including
    // an explicit null for an optional field absent from the envelope.
    let mut fields = columns
        .iter()
        .chain(&op.changed_cols)
        .collect::<std::collections::BTreeMap<_, _>>();
    fields.retain(|key, _| {
        !matches!(key.as_str(), "_col_hlcs" | "__deleted") && !key.starts_with("~u:")
    });
    let mut size = serde_json::to_vec(&fields)
        .map_err(|e| e.to_string())?
        .len();
    if !compact && size <= MAX_INLINE {
        return Ok(true);
    }
    let mut candidates = Vec::new();
    for (key, value) in fields {
        // The relay validates and blanks the session's bag as an object. Sending a
        // reference in its place would erase the bag and hide the icon digest.
        // spec[impl sync.facets.relay-same]
        if (op.namespace == "core" && op.table == "core_tasks" && key == "facets")
            || matches!(
                key.as_str(),
                "id" | "answer_revision_id"
                    | "answer_selection"
                    | "question_id"
                    | "promoted_decision_id"
            )
            || JsonBlob::from_value(value)?.is_some()
        {
            continue;
        }
        let raw = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        if raw.len() > MAX_BLOB {
            return Ok(false);
        }
        if raw.len() > 64 {
            candidates.push((key.clone(), raw));
        }
    }
    // Sorting a stable input by size gives identical bytes on a retry. Prefer
    // changed columns at equal sizes, so an older sibling clock cannot undo it.
    candidates.sort_by_key(|(key, raw)| {
        std::cmp::Reverse((raw.len(), op.changed_cols.contains_key(key)))
    });
    for (key, raw) in candidates {
        if !compact && size <= MAX_INLINE {
            break;
        }
        let sha = hex_encode(&Sha256::digest(&raw));
        let reference = serde_json::json!({"_vapor_blob":JsonBlob{sha256:sha.clone(),bytes:raw.len(),mime:"application/json".into()}});
        let Some(saved) = raw.len().checked_sub(reference.to_string().len()) else {
            continue;
        };
        if saved == 0 {
            continue;
        }
        if db.get_blob(&sha)?.is_none() {
            db.put_blob("application/json", &raw, now)?;
        }
        size -= saved;
        op.envelope[&key] = reference.clone();
        if let Some(changed) = op.changed_cols.get_mut(&key) {
            *changed = reference;
        }
    }
    Ok(size <= MAX_INLINE)
}

pub fn column_refs(envelope: &Value) -> Result<Vec<JsonBlob>, String> {
    envelope
        .as_object()
        .into_iter()
        .flat_map(|obj| obj.values())
        .filter_map(|v| JsonBlob::from_value(v).transpose())
        .collect()
}
