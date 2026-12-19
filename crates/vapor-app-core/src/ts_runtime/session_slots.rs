// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Plugin, TsPluginEngine, TsSandboxLimits, run};
use serde_json::Value;
use vapor_proto::{UiSlotId, ViewNode};

const VISUAL: &str = UiSlotId::SESSION_ROW_LEADING_VISUAL;
const BATCH: usize = 32;
const RETRY_BATCH: usize = 16;

// Only the shipped, stateless renderer can share a context across rows.
// A thrown render returns null for that row. Retry it in a fresh interpreter.
// A failed invocation leaves the whole group for the caller to retry.
fn visuals(plugin: &Plugin, rows: &[(String, Value)]) -> Option<Vec<Option<ViewNode>>> {
    let tasks = rows
        .iter()
        .map(|(id, task)| {
            if id.is_empty() {
                Value::Null
            } else {
                task.clone()
            }
        })
        .collect();
    let Value::Array(outputs) = run(
        plugin.limits,
        Some(&plugin.js),
        "(() => {
            const s = __plugin.slots[__key]
            return __arg.map(task => {
                try {
                    return [s.mode ?? 'around', s.render(task, {slotId: __key})]
                } catch {
                    return null
                }
            })
        })()",
        &Value::Array(tasks),
        VISUAL,
    )
    .ok()?
    else {
        return None;
    };
    (outputs.len() == rows.len()).then(|| {
        outputs
            .into_iter()
            .map(|out| (!out.is_null()).then(|| plugin.apply_slot(out, ViewNode::DefaultSlot)))
            .collect()
    })
}

impl TsPluginEngine {
    /// True only for the unmodified, stateless session renderer with its
    /// original limits and no other active session slots.
    pub fn uses_bundled_session_slots(&self) -> bool {
        self.bundled_visual().is_some()
            && UiSlotId::SESSION_SLOTS
                .iter()
                .all(|&slot| slot == VISUAL || !self.plugins.iter().any(|p| p.handles(slot)))
    }

    // spec[ref plugin.permission.scopes]
    fn bundled_visual(&self) -> Option<&Plugin> {
        let mut active = self.plugins.iter().filter(|p| p.handles(VISUAL));
        let only = active.next()?;
        (active.next().is_none()
            && only.bundled_namer
            && only.permissions.is_none()
            && only.limits == TsSandboxLimits::default())
        .then_some(only)
    }

    /// Project up to 128 session rows and the optional draft in one host request.
    // spec[impl plugin.region.compose-data]
    pub fn evaluate_session_slots(
        &self,
        slots: &[String],
        rows: Vec<(String, Value)>,
    ) -> Result<Value, String> {
        if rows.len() > 129
            || slots.len() > UiSlotId::SESSION_SLOTS.len()
            || slots
                .iter()
                .any(|s| !UiSlotId::SESSION_SLOTS.contains(&s.as_str()))
        {
            return Err("invalid session slot batch".into());
        }
        let renderer = self
            .bundled_visual()
            .filter(|_| slots.iter().any(|s| s == VISUAL));
        let mut projected = serde_json::Map::new();
        let mut rows = rows.as_slice();
        let mut batch_size = BATCH;
        while !rows.is_empty() {
            let (chunk, rest) = rows.split_at(rows.len().min(batch_size));
            let icons = renderer
                .filter(|_| chunk.len() > 1)
                .and_then(|p| visuals(p, chunk));
            // Large tiles can exceed the result limit together. Shrink once
            // for this request before falling back to individual calls.
            if renderer.is_some() && icons.is_none() && chunk.len() > RETRY_BATCH {
                batch_size = RETRY_BATCH;
                continue;
            }
            rows = rest;
            for (index, (id, entity)) in chunk.iter().enumerate() {
                let mut lenses = serde_json::Map::new();
                for slot in slots {
                    if id.is_empty() && !slot.starts_with("composer.") {
                        continue;
                    }
                    let node = if slot == VISUAL
                        && let Some(icon) = icons.as_ref().and_then(|icons| icons[index].as_ref())
                    {
                        icon.clone()
                    } else {
                        self.evaluate_slot(slot, entity, ViewNode::DefaultSlot)?
                    };
                    if node != ViewNode::DefaultSlot {
                        lenses.insert(
                            slot.clone(),
                            serde_json::to_value(node).map_err(|e| e.to_string())?,
                        );
                    }
                }
                projected.insert(id.clone(), lenses.into());
            }
        }
        Ok(projected.into())
    }
}

#[cfg(test)]
mod tests;
