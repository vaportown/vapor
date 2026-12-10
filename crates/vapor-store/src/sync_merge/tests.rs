// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use sha2::{Digest, Sha256};

const FIXTURE: &[u8] = include_bytes!("../../../vapor-proto/fixtures/sync-merge-v1.json");
/// The same bytes live in `vaportown/vaportown` at `tests/fixtures/sync-merge-v1.json`, where
/// they are generated; that repository pins the same digest.
const FIXTURE_SHA256: &str = "1e334cd36d72eaccce62f906468c91522c2611a9b9629fb29ed4e84a8908f5b4";

fn fixture() -> Json {
    Json::parse(std::str::from_utf8(FIXTURE).unwrap()).unwrap()
}

fn get<'a>(value: &'a Json, key: &str) -> &'a Json {
    value
        .as_object()
        .and_then(|o| o.get(&Utf16::new(key)))
        .unwrap_or(&Json::Null)
}

fn text(value: &Json) -> String {
    match value {
        Json::String(s) => s.to_string_lossless().unwrap(),
        _ => String::new(),
    }
}

#[test]
fn the_merge_fixture_is_the_pinned_copy() {
    assert_eq!(crate::hex_encode(&Sha256::digest(FIXTURE)), FIXTURE_SHA256);
}

// Every case goes through `merge_json_text`, the entry real code calls, with the stored row and
// the change as JSON text. Only cases marked `prototype-field-name` may differ: there the cloud
// function throws or skips the field and this function merges it.
#[test]
fn every_merge_fixture_case_passes_through_the_text_entry() {
    let fixture = fixture();
    assert_eq!(text(get(&fixture, "format")), "sync-merge-v1");
    let Json::Array(cases) = get(&fixture, "cases") else {
        panic!("cases")
    };
    assert!(cases.len() > 800);
    let mut differ = Vec::new();
    for case in cases {
        let name = text(get(case, "name"));
        let stored = match get(case, "stored") {
            Json::Null => None,
            row => Some(row.to_text()),
        };
        let outcome = merge_json_text(stored.as_deref(), &get(case, "change").to_text())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if outcome.to_json() != *get(case, "expect") {
            assert_eq!(
                text(get(case, "knownDefect")),
                "prototype-field-name",
                "{name}"
            );
            differ.push(name);
        }
    }
    assert!(differ.len() >= 4, "{differ:?}");
}

#[test]
fn numbers_are_read_and_written_as_javascript_does() {
    // serde_json without float_roundtrip reads the first, third, and fifth of these one step
    // off, and the last as 0.
    for (input, output) in [
        ("999999999999999900000", "999999999999999900000"),
        ("123456789012345680000", "123456789012345680000"),
        ("1.2345678901234567e-300", "1.2345678901234568e-300"),
        ("7.038531e-26", "7.038531e-26"),
        ("2.4703282292062328e-324", "5e-324"),
        ("1e400", "null"),
        ("-0", "0"),
        ("1E+2", "100"),
        ("9007199254740993", "9007199254740992"),
        ("1e21", "1e+21"),
        ("0.30000000000000004", "0.30000000000000004"),
        ("1e-7", "1e-7"),
        ("1.7976931348623157e308", "1.7976931348623157e+308"),
    ] {
        assert_eq!(Json::parse(input).unwrap().to_text(), output, "{input}");
    }
    for bad in [
        "01",
        "1.",
        ".5",
        "+1",
        "1e",
        "-",
        "NaN",
        r#""\u+041""#,
        r#""\u-041""#,
        r#""\u 041""#,
        r#""\u041""#,
        r#""\u041 ""#,
    ] {
        assert!(Json::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn text_orders_and_escapes_in_utf16_code_units() {
    // U+1F600 is the surrogate pair D83D DE00, which sorts below U+FF61 in UTF-16 and above
    // it in UTF-8 and in code points.
    assert_eq!(utf16_cmp("\u{1F600}", "\u{FF61}"), Ordering::Less);
    let value =
        Json::parse(r#"{"｡":1,"😀":[true,null,"a\u0001\"\\\u2028\u007f"],"\udbff":"\ud800x"}"#)
            .unwrap();
    assert_eq!(
        value.to_text(),
        "{\"😀\":[true,null,\"a\\u0001\\\"\\\\\u{2028}\u{7f}\"],\"\\udbff\":\"\\ud800x\",\"｡\":1}"
    );
}

// The property: a field changes only to a write that sorts later by fence, then stamp, then
// canonical value; and a write that sorts later takes effect. Writes carry stamped, unstamped,
// and envelope-only fields, and `changedCols` may disagree with the envelope. Only the two
// copied defect shapes are left out: a field whose old clock was untracked
// (`untracked-clock-ignored`) and a field cleared from below the delete clock
// (`delete-clock-clears-later-field`).
const FIELDS: [&str; 3] = ["a", "b", "c"];

fn stamp(ms: u64) -> String {
    format!("{ms:013}0000-000000000000000a")
}

fn value() -> impl Strategy<Value = Json> {
    prop_oneof![
        Just(Json::Null),
        Just(Json::Number(1.0)),
        Just(Json::Number(1.5)),
        Just(Json::str("x")),
        Just(Json::str("\u{FF61}")),
        Just(Json::str("\u{1F600}")),
        Just(Json::Array(vec![Json::Number(1.0), Json::str("x")])),
    ]
}

#[derive(Debug, Clone)]
enum Shape {
    Disagree,
    EnvelopeOnly,
    EnvelopeStamped,
    Changed,
    ChangedStamped,
}

fn shape(untracked: bool) -> impl Strategy<Value = Shape> {
    prop_oneof![
        Just(Shape::Changed),
        Just(Shape::ChangedStamped),
        Just(Shape::EnvelopeStamped),
        Just(if untracked {
            Shape::EnvelopeOnly
        } else {
            Shape::Changed
        }),
        Just(Shape::Disagree),
    ]
}

fn write(fences: std::ops::Range<i64>, untracked: bool) -> impl Strategy<Value = EntityChange> {
    (
        any::<bool>(),
        fences,
        1u64..6,
        prop::collection::btree_map(
            0usize..3,
            (value(), value(), 0u64..3, shape(untracked)),
            0..3,
        ),
    )
        .prop_map(|(delete, fence, ms, fields)| {
            let mut changed = Object::new();
            let mut envelope = Object::new();
            let mut clocks = Object::new();
            for (field, (value, other, back, shape)) in fields {
                let name = Utf16::new(FIELDS[field]);
                let at = Json::str(&stamp(ms.saturating_sub(back).max(1)));
                match shape {
                    Shape::Changed => {
                        changed.insert(name.clone(), value.clone());
                        envelope.insert(name, value);
                    }
                    Shape::ChangedStamped => {
                        changed.insert(name.clone(), value.clone());
                        envelope.insert(name.clone(), value);
                        clocks.insert(name, at);
                    }
                    Shape::EnvelopeStamped => {
                        envelope.insert(name.clone(), value);
                        clocks.insert(name, at);
                    }
                    Shape::EnvelopeOnly => {
                        envelope.insert(name, value);
                    }
                    Shape::Disagree => {
                        changed.insert(name.clone(), value);
                        envelope.insert(name.clone(), other);
                        clocks.insert(name, at);
                    }
                }
            }
            envelope.insert(Utf16::new(COL_HLCS), Json::Object(clocks));
            EntityChange {
                namespace: "core".into(),
                table: "tasks".into(),
                op: if delete { "delete" } else { "upsert" }.into(),
                hlc: stamp(ms),
                fence: Some(fence),
                changed_cols: if delete { Object::new() } else { changed },
                envelope: if delete { Object::new() } else { envelope },
            }
        })
}

/// The stamp the change writes `field` at and the value it writes, as the merge reads them.
fn written(change: &EntityChange, field: &Utf16) -> Option<(String, Json, bool)> {
    let embedded = change
        .envelope
        .get(&Utf16::new(COL_HLCS))
        .and_then(Json::as_object)
        .and_then(|e| e.get(field));
    let stamped = stamp_text(embedded);
    if let Some(value) = change.changed_cols.get(field) {
        return Some((
            stamped.unwrap_or_else(|| change.hlc.clone()),
            value.clone(),
            true,
        ));
    }
    let value = change.envelope.get(field)?;
    Some(match stamped {
        Some(at) => (at, value.clone(), true),
        None => (change.hlc.clone(), value.clone(), false),
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_field_changes_only_to_a_write_that_sorts_later_and_such_a_write_takes_effect(
        history in prop::collection::vec(write(0..3, true), 0..6),
        incoming in write(0..3, true),
    ) {
        let mut stored: Option<EntityState> = None;
        for change in &history {
            stored = Some(merge_entity(stored.as_ref(), change).state);
        }
        let outcome = merge_entity(stored.as_ref(), &incoming);
        let fence = incoming.fence.unwrap_or(0);
        let Some(before) = stored else { return Ok(()) };
        if fence < before.fence {
            prop_assert_eq!(&outcome.state, &before);
            prop_assert!(!outcome.applied);
            return Ok(());
        }
        let delete_clock = before.col_hlcs.get(&Utf16::new(DELETED_KEY));
        for name in FIELDS {
            let field = Utf16::new(name);
            let untracked = before.col_hlcs.get(&Utf16::prefixed(UNTRACKED_PREFIX, &field));
            let tracked = before.col_hlcs.get(&field);
            let old_clock = tracked.or(untracked);
            let old = before.envelope.get(&field);
            let new = outcome.state.envelope.get(&field);
            let write = written(&incoming, &field);

            // Safety: a changed value comes from a write that sorts later.
            if old != new && fence == before.fence {
                match new {
                    Some(new) => {
                        prop_assert_eq!(incoming.op.as_str(), "upsert");
                        let (at, value, stamped) = write.clone().expect("a write sets the value");
                        prop_assert_eq!(&value, new);
                        let defect = stamped && tracked.is_none() && untracked.is_some();
                        if let Some(old_clock) = old_clock && !defect {
                            prop_assert!(
                                at > *old_clock
                                    || (at == *old_clock && new.canonical() > canonical_of(old)),
                                "{}: {} over {}", name, at, old_clock
                            );
                        }
                    }
                    None => {
                        prop_assert_eq!(incoming.op.as_str(), "delete");
                        let defect = old_clock.zip(delete_clock).is_some_and(|(o, d)| o <= d);
                        if let Some(old_clock) = old_clock && !defect {
                            prop_assert!(incoming.hlc >= *old_clock);
                        }
                    }
                }
            }

            // Progress: an upsert that sorts later takes effect.
            if incoming.op == "upsert"
                && let Some((at, value, stamped)) = write
            {
                let clock = if stamped { tracked } else { old_clock };
                let later = fence > before.fence && incoming.changed_cols.contains_key(&field)
                    || clock.is_none_or(|c| at > *c || (at == *c && value.canonical() >= canonical_of(old)));
                let above_delete = delete_clock.is_none_or(|d| at > *d)
                    && outcome.state.col_hlcs.get(&Utf16::new(DELETED_KEY)).is_none_or(|d| at > *d);
                let skipped_untracked = !stamped && tracked.is_some();
                if later && above_delete && !skipped_untracked && !outcome.state.deleted {
                    prop_assert_eq!(new, Some(&value), "{} at {}", name, at);
                }
            }
        }
    }

    // Two replicas that receive the same writes at one fence in either order agree. Unstamped
    // fields are left out: through `untracked-clock-ignored` they do not converge (a delete at
    // 2, a stamped write at 1, and an unstamped write at 3 end live in one order and deleted in
    // the other).
    #[test]
    fn writes_at_one_fence_converge_in_any_order(
        writes in prop::collection::vec(write(1..2, false), 1..6),
    ) {
        let apply = |order: &[EntityChange]| {
            order.iter().fold(None::<EntityState>, |row, change| {
                Some(merge_entity(row.as_ref(), change).state)
            })
        };
        let mut reversed = writes.clone();
        reversed.reverse();
        let (a, b) = (apply(&writes), apply(&reversed));
        prop_assert_eq!(a.map(|s| s.to_json().to_text()), b.map(|s| s.to_json().to_text()));
    }
}
