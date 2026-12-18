// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::{Value, json};

fn sample() -> Value {
    serde_json::from_str(include_str!("../../../fixtures/mission-edit-v1.json")).unwrap()
}

// spec[verify mission.edit.chat]
#[test]
fn wire_keeps_prompt_and_confirmation_separate() {
    let wire = sample();
    assert_eq!(capabilities(), wire["capabilities"]);
    for (request, key) in [("preview", "proposal"), ("apply", "applied")] {
        let action: Request = serde_json::from_value(wire[request].clone()).unwrap();
        assert!(action.valid());
        assert_eq!(json!(action), wire[request]);
        for name in [key, "stale", "unavailable", "unsure"] {
            let answer: Reply = serde_json::from_value(wire[name].clone()).unwrap();
            assert_eq!(json!(answer), wire[name]);
            assert!(answer.valid_for(&action));
        }
        for (k, v) in [
            ("action", json!("set")),
            ("proposal_id", json!("m")),
            ("prompt", json!("")),
            ("revision", json!(-1)),
            ("wake", json!(true)),
        ] {
            let mut bad = wire[request].clone();
            bad[k] = v;
            assert!(
                serde_json::from_value::<Request>(bad)
                    .ok()
                    .is_none_or(|r| !r.valid()),
                "{request} {k}"
            );
        }
    }
}

#[test]
fn refuse_hidden_edits_or_unaffordable_and_stale_answers() {
    let wire = sample();
    let preview: Request = serde_json::from_value(wire["preview"].clone()).unwrap();
    for (pointer, val) in [
        ("/request_id", json!("0".repeat(32))),
        ("/revision", json!(3)),
        ("/host", json!("other")),
        ("/id", json!("other")),
        ("/proposal_id", json!("")),
        ("/changes/0/field", json!("wake")),
        ("/changes/0/after", json!("\u{1b}clear")),
        ("/changes/1/after", json!("+900")),
        ("/changes/1/after", json!("12.3")),
        ("/schedule/time_zone", json!("local")),
        ("/schedule/runs", json!(true)),
        ("/status", json!("ended")),
        ("/microfuel", json!(3_000_001)),
        ("/changes/0", wire["proposal"]["changes"][1].clone()),
    ] {
        let mut bad = wire["proposal"].clone();
        *bad.pointer_mut(pointer).unwrap() = val;
        assert!(
            serde_json::from_value::<Reply>(bad)
                .ok()
                .is_none_or(|r| !r.valid_for(&preview)),
            "{pointer}"
        );
    }
}
