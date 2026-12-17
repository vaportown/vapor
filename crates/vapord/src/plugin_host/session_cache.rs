// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Reuse at most one batch of small, successful built-in session icons.
//! Every call still sends the full input and current grants to a new helper.
use super::{RenderAction, invoke};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use vapor_proto::UiSlotId;
use vapor_store::VaporStore;

type Fingerprint = [u8; 32];
const VISUAL: &str = UiSlotId::SESSION_ROW_LEADING_VISUAL;

#[derive(Default)]
struct Snapshot {
    renderer: String,
    slots: Vec<String>,
    icons: HashMap<Fingerprint, Value>,
}

/// One per workspace router. Concurrent renders hold their own immutable
/// snapshot. A slow reply can only evict newer hits.
#[derive(Clone, Default)]
pub struct SessionSlotCache(Arc<Mutex<Arc<Snapshot>>>);

#[derive(Serialize, Deserialize)]
pub struct SessionHints {
    /// Opaque to the daemon. A replaced helper must confirm this version.
    pub renderer: String,
    /// Positions in this request after missing tasks have been removed.
    pub unchanged: Vec<usize>,
}

impl SessionSlotCache {
    pub fn render(
        &self,
        db: &VaporStore,
        slots: Vec<String>,
        ids: Vec<String>,
    ) -> Result<Value, String> {
        // A router serves one host. Bind each icon to the exact ID, task
        // bytes and slot list. Never retain the task or prompt after a read.
        let previous = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut keys = Vec::with_capacity(ids.len());
        let mut rows = Vec::with_capacity(ids.len() + 1);
        let mut unchanged = Vec::new();
        let same_slots = previous.slots == slots;
        let mut eligible = (2..=128).contains(&ids.len()) && slots.iter().any(|s| s == VISUAL);
        for id in ids {
            // Single cards, drafts and slots without an icon never need a
            // revision. Keep their original read and serialization path.
            let task = if eligible {
                let Some((task, digest)) = db.get_task_with_revision(&id)? else {
                    continue;
                };
                // Leave room for the renderer identifier on normal rows.
                if let Some(art) = task.facets.get("session-art") {
                    eligible = serde_json::to_vec(art).is_ok_and(|s| s.len() <= 1024);
                }
                if same_slots && previous.icons.contains_key(&digest) {
                    unchanged.push(rows.len());
                }
                keys.push((id.clone(), digest));
                task
            } else {
                let Some(task) = db.get_task(&id)? else {
                    continue;
                };
                task
            };
            rows.push((id, serde_json::to_value(task).map_err(|e| e.to_string())?));
        }
        if slots.iter().any(|s| s.starts_with("composer.")) {
            rows.push((String::new(), serde_json::json!({"new_draft":true})));
        }
        if !eligible || !(2..=128).contains(&keys.len()) {
            return super::session_slots(db, slots, rows);
        }
        let reuse = Some(SessionHints {
            renderer: previous.renderer.clone(),
            unchanged,
        });
        let mut reply = invoke(
            db,
            RenderAction::SessionSlots {
                slots: slots.clone(),
                rows,
                reuse,
            },
        )?;
        // Old helpers and custom presenters return the complete map.
        let Value::Array(pair) = &mut reply else {
            return Ok(reply);
        };
        let [Value::String(renderer), Value::Object(projected)] = pair.as_mut_slice() else {
            return Err("invalid session slot reply".into());
        };
        let mut next = Snapshot {
            renderer: renderer.clone(),
            slots,
            ..Snapshot::default()
        };
        for (id, digest) in keys {
            let icon = match projected.entry(id) {
                serde_json::map::Entry::Occupied(entry) => entry.into_mut(),
                serde_json::map::Entry::Vacant(entry) => {
                    let cached = previous
                        .icons
                        .get(&digest)
                        .filter(|_| *renderer == previous.renderer && next.slots == previous.slots)
                        .ok_or("incomplete session slot reply")?;
                    entry.insert(cached.clone())
                }
            };
            if icon[VISUAL]["kind"] == "icon_tile"
                && serde_json::to_vec(icon).is_ok_and(|s| s.len() <= 1024)
            {
                next.icons.insert(digest, icon.clone());
            }
        }
        // Apply the original helper output limit to the combined map too.
        if serde_json::to_vec(projected)
            .map_err(|e| e.to_string())?
            .len()
            > 1024 * 1024
        {
            return Err("session slot output exceeds 1 MiB".into());
        }
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
        Ok(Value::Object(std::mem::take(projected)))
    }
}
