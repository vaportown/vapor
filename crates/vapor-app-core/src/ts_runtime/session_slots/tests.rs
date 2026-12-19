// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
    let before = super::super::EVALUATIONS.get();
    let mut expected = serde_json::Map::new();
    for (id, task) in &rows {
        let node = engine
            .evaluate_slot(VISUAL, task, ViewNode::DefaultSlot)
            .unwrap();
        expected.insert(id.clone(), json!({(VISUAL):node}));
    }
    let reference = super::super::EVALUATIONS.get() - before;
    rows.push((String::new(), json!({"new_draft":true})));
    expected.insert(String::new(), json!({}));
    let mut broken = rows.clone();
    let (bad_id, bad_task) = &mut broken[15];
    bad_task["id"] = json!("x".repeat(4097));
    assert_eq!(
        engine
            .evaluate_slot(VISUAL, bad_task, ViewNode::DefaultSlot)
            .unwrap(),
        ViewNode::DefaultSlot,
    );
    let bad_id = bad_id.clone();
    let slots = UiSlotId::SESSION_SLOTS.map(String::from);
    let before = super::super::EVALUATIONS.get();
    let actual = engine.evaluate_session_slots(&slots, rows).unwrap();
    let runs = super::super::EVALUATIONS.get() - before;
    assert_eq!(actual.as_object().unwrap(), &expected);
    assert_eq!(reference, 100);

    let before = super::super::EVALUATIONS.get();
    let recovered = engine.evaluate_session_slots(&slots, broken).unwrap();
    let retries = super::super::EVALUATIONS.get() - before;
    expected.insert(bad_id.clone(), json!({}));
    assert_eq!(recovered.as_object().unwrap(), &expected);
    let case: Value = serde_json::from_str(include_str!(
        "../../../../../specs/observations/plugin.region.compose-data.json"
    ))
    .unwrap();
    let cost = json!({"quickjs_calls":runs, "bad_row_quickjs_calls":retries});
    for (key, limit) in case["max_cost"].as_object().unwrap() {
        assert!(
            cost[key].as_u64().unwrap() <= limit.as_u64().unwrap(),
            "{key} used {} calls, limit {limit}",
            cost[key]
        );
    }

    // Same ID, single source edit. The result must follow this edit.
    let edited = BONSAI_NAMER_TS.replace("size_pt: 18", "size_pt: 21");
    engine.register_ts_plugin(NAMER, &edited).unwrap();
    let before = super::super::EVALUATIONS.get();
    let changed = engine
        .evaluate_session_slots(&slots, vec![row("edit")])
        .unwrap();
    let dynamic = super::super::EVALUATIONS.get() - before;
    assert_eq!(changed["edit"][VISUAL]["size_pt"], 21);
    assert_eq!(dynamic, 1);
    let observations = json!({
        "builtin": {"icons": actual.as_object().unwrap().values().filter(|v| v[VISUAL]["kind"] == "icon_tile").count(),
                    "reference_calls": reference},
        "recovery": {"icons": recovered.as_object().unwrap().values().filter(|v| v[VISUAL]["kind"] == "icon_tile").count(),
                     "invalid_row_empty": recovered[&bad_id] == json!({})},
        "cost": cost,
        "edited": {"size_pt": changed["edit"][VISUAL]["size_pt"], "quickjs_calls": dynamic},
    });
    println!("observation {observations}");
}

#[test]
fn session_art_matches_the_interpreter_at_input_boundaries() {
    let mut engine = TsPluginEngine::new();
    engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
    let mut rows = vec![
        row("é\0👋"),
        row(&"x".repeat(4096)),
        row(&"x".repeat(4097)),
        ("absent".into(), json!({})),
        ("number".into(), json!({"id": 17})),
        ("empty".into(), json!({"id": ""})),
    ];
    for art in [
        Value::Null,
        json!(false),
        json!({}),
        json!({"fallback_glyph":null, "accent_hex":null, "icon_sha256":null}),
        json!({"fallback_glyph":"", "accent_hex":"", "icon_sha256":""}),
        json!({"fallback_glyph":"e\u{301}", "accent_hex":"#000", "icon_sha256":"x"}),
        json!({"fallback_glyph":42}),
        json!({"icon_sha256":["not a digest"]}),
        json!({"accent_hex":"x".repeat(4097)}),
    ] {
        let id = format!("art-{}", rows.len());
        rows.push((id.clone(), json!({"id":id, "facets":{"session-art":art}})));
    }
    let batch = engine
        .evaluate_session_slots(&[VISUAL.into()], rows.clone())
        .unwrap();
    for (id, task) in rows {
        let node = engine
            .evaluate_slot(VISUAL, &task, ViewNode::DefaultSlot)
            .unwrap();
        let expected = if node == ViewNode::DefaultSlot {
            json!({})
        } else {
            json!({(VISUAL):node})
        };
        assert_eq!(batch[&id], expected);
    }
}

// spec[verify plugin.region.compose-data]
#[test]
fn a_large_combined_result_retries_in_smaller_groups() {
    let mut engine = TsPluginEngine::new();
    engine.register_ts_plugin(NAMER, BONSAI_NAMER_TS).unwrap();
    // Each tile fits on its own. The whole reply exceeds the evaluation's 512 KiB limit.
    let glyph = "g".repeat(24 * 1024);
    let rows = (0..24)
        .map(|i| {
            let id = format!("tile-{i}");
            (
                id.clone(),
                json!({"id":id, "facets":{"session-art":{"fallback_glyph":glyph}}}),
            )
        })
        .collect();
    let before = super::super::EVALUATIONS.get();
    let result = engine
        .evaluate_session_slots(&[VISUAL.into()], rows)
        .unwrap();
    let calls = super::super::EVALUATIONS.get() - before;
    for i in 0..24 {
        assert!(result[format!("tile-{i}")][VISUAL]["fallback_glyph"] == glyph);
    }
    assert!(calls <= 3, "24 large tiles needed {calls} evaluations");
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
