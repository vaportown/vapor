// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Plugin, TsPluginEngine, TsSandboxLimits, run};
use serde_json::Value;
use vapor_proto::{UiSlotId, ViewNode};

const VISUAL: &str = UiSlotId::SESSION_ROW_LEADING_VISUAL;
const BATCH: usize = 16;

// Only the shipped, stateless renderer can share a context across rows. Keep
// the ordinary invocation limits. On any error, evaluate the rows separately
// so a malformed task cannot suppress another task's icon.
fn visuals(plugin: &Plugin, rows: &[(String, Value)]) -> Option<Vec<ViewNode>> {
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
        "(() => {const s=__plugin.slots[__key];return __arg.map(task=>[s.mode ?? 'around',s.render(task,{slotId:__key})])})()",
        &Value::Array(tasks),
        VISUAL,
    ).ok()? else { return None };
    (outputs.len() == rows.len()).then(|| {
        outputs
            .into_iter()
            .map(|out| plugin.apply_slot(out, ViewNode::DefaultSlot))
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
        for chunk in rows.chunks(BATCH) {
            let icons = renderer
                .filter(|_| chunk.len() > 1)
                .and_then(|p| visuals(p, chunk));
            for (index, (id, entity)) in chunk.iter().enumerate() {
                let mut lenses = serde_json::Map::new();
                for slot in slots {
                    if id.is_empty() && !slot.starts_with("composer.") {
                        continue;
                    }
                    let node = match &icons {
                        Some(icons) if slot == VISUAL => icons[index].clone(),
                        _ => self.evaluate_slot(slot, entity, ViewNode::DefaultSlot)?,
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
mod tests {
    use super::*;
    use crate::BONSAI_NAMER_TS;
    use serde_json::json;

    const NAMER: &str = "@vapor/bonsai-namer";

    fn row(id: &str) -> (String, Value) {
        (id.to_owned(), json!({"id":id}))
    }

    // spec[verify plugin.region.compose-data]
    #[test]
    fn repeated_builtin_visuals_use_bounded_evaluations_with_identical_results() {
        let mut engine = TsPluginEngine::new();
        engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
        let mut rows: Vec<_> = (0..100)
            .map(|i| {
                let id = format!("session-{i}");
                let mut task = json!({"id":id});
                if i % 2 == 0 {
                    task["facets"] =
                        json!({"session-art":{"fallback_glyph":"S","accent_hex":"#ff00aa"}});
                }
                (id, task)
            })
            .collect();
        let mut expected = serde_json::Map::new();
        for (id, task) in &rows {
            let node = engine
                .evaluate_slot(VISUAL, task, ViewNode::DefaultSlot)
                .unwrap();
            expected.insert(id.clone(), json!({(VISUAL):node}));
        }
        rows.push((String::new(), json!({"new_draft":true})));
        expected.insert(String::new(), json!({}));
        let slots = UiSlotId::SESSION_SLOTS.map(String::from);
        let before = super::super::EVALUATIONS.get();
        let actual = engine.evaluate_session_slots(&slots, rows).unwrap();
        let runs = super::super::EVALUATIONS.get() - before;
        assert_eq!(actual, Value::Object(expected));
        assert!(runs <= 7, "100 icons needed {runs} QuickJS evaluations");
    }

    #[test]
    fn a_failed_batch_still_renders_the_other_rows() {
        let mut engine = TsPluginEngine::new();
        engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
        let rows = vec![
            row("first"),
            ("bad".into(), json!({"id":"x".repeat(4097)})),
            row("last"),
        ];
        let result = engine
            .evaluate_session_slots(&[VISUAL.into()], rows)
            .unwrap();
        assert_eq!(result["first"][VISUAL]["kind"], "icon_tile");
        assert_eq!(result["bad"], json!({}));
        assert_eq!(result["last"][VISUAL]["kind"], "icon_tile");
        assert_ne!(
            result["first"][VISUAL]["icon_sha256"],
            result["last"][VISUAL]["icon_sha256"]
        );
    }

    #[test]
    fn edited_namer_starts_fresh_for_each_row_even_with_the_same_id() {
        let mut engine = TsPluginEngine::new();
        engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
        let edited = format!(
            "let calls = 0;\n{}",
            BONSAI_NAMER_TS.replace("size_pt: 18", "size_pt: 21 + calls++")
        );
        engine.register_ts_plugin(NAMER, &edited).unwrap();
        assert!(!engine.uses_bundled_session_slots());
        let result = engine
            .evaluate_session_slots(&[VISUAL.into()], vec![row("first"), row("last")])
            .unwrap();
        assert_eq!(result["first"][VISUAL]["size_pt"], 21);
        assert_eq!(result["last"][VISUAL]["size_pt"], 21);
    }

    // spec[verify plugin.permission.scopes]
    #[test]
    fn custom_limits_grants_and_advice_keep_the_ordinary_path() {
        let mut engine = TsPluginEngine::new();
        let limits = TsSandboxLimits {
            max_fuel: 30_000,
            ..TsSandboxLimits::default()
        };
        engine
            .register_ts_plugin_with_limits(NAMER, BONSAI_NAMER_TS, limits)
            .unwrap();
        assert!(engine.bundled_visual().is_none());
        engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
        engine.plugins[0].permissions = Some(vapor_proto::PluginPermissions {
            ui_slots: vec![VISUAL.into()],
            ..Default::default()
        });
        let mut task = row("one");
        task.1["facets"] = json!({"session-art":{"fallback_glyph":"private"}});
        let result = engine
            .evaluate_session_slots(&[VISUAL.into()], vec![task, row("two")])
            .unwrap();
        assert!(result["one"][VISUAL]["fallback_glyph"].is_string());
        assert_ne!(result["one"][VISUAL]["fallback_glyph"], "private");
        engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
        engine
            .register_ts_plugin("another", &BONSAI_NAMER_TS.replace(NAMER, "another"))
            .unwrap();
        let result = engine
            .evaluate_session_slots(&[VISUAL.into()], vec![row("one"), row("two")])
            .unwrap();
        assert_eq!(result["two"][VISUAL]["child"]["kind"], "icon_tile");
    }

    #[test]
    fn session_batch_still_validates_rows_and_slots_before_rendering() {
        let engine = TsPluginEngine::new();
        assert!(
            engine
                .evaluate_session_slots(&[VISUAL.into()], vec![row("row"); 130])
                .is_err()
        );
        assert!(
            engine
                .evaluate_session_slots(&["unknown".into()], Vec::new())
                .is_err()
        );
        let slots = vec![VISUAL.to_owned(); UiSlotId::SESSION_SLOTS.len() + 1];
        assert!(engine.evaluate_session_slots(&slots, Vec::new()).is_err());
        assert_eq!(
            engine
                .evaluate_session_slots(&[], vec![row("row")])
                .unwrap(),
            json!({"row":{}})
        );
    }
}
