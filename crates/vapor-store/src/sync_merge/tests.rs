use super::*;
use proptest::prelude::*;
use serde_json::json;
use sha2::{Digest, Sha256};

const FIXTURE: &[u8] = include_bytes!("../../../vapor-proto/fixtures/sync-merge-v1.json");
/// The same bytes live in `vaportown/vaportown` at `tests/fixtures/sync-merge-v1.json`, where
/// they are generated; that repository pins the same digest.
const FIXTURE_SHA256: &str = "9a0c63064da650569fb34fedcf5fc5c657c7b0332109af506ff9fa9bd175494d";

#[test]
fn the_merge_fixture_is_the_pinned_copy() {
    assert_eq!(crate::hex_encode(&Sha256::digest(FIXTURE)), FIXTURE_SHA256);
}

/// Reads JSON as JavaScript does. `serde_json` without `float_roundtrip` reads some numbers one
/// step off (999999999999999900000 becomes 1e21), and turning that feature on for tests would
/// change other crates' test builds, so numbers here go through `str::parse`, which rounds
/// correctly. Strings, objects, and arrays are read as usual.
fn read_json(text: &str) -> Value {
    fn value(b: &[u8], i: &mut usize, text: &str) -> Value {
        while b[*i].is_ascii_whitespace() {
            *i += 1;
        }
        match b[*i] {
            b'{' | b'[' => {
                let object = b[*i] == b'{';
                let close = if object { b'}' } else { b']' };
                *i += 1;
                let (mut map, mut list) = (Map::new(), Vec::new());
                loop {
                    while b[*i].is_ascii_whitespace() || b[*i] == b',' {
                        *i += 1;
                    }
                    if b[*i] == close {
                        *i += 1;
                        break;
                    }
                    if object {
                        let Value::String(key) = value(b, i, text) else {
                            panic!("object key")
                        };
                        while b[*i] != b':' {
                            *i += 1;
                        }
                        *i += 1;
                        map.insert(key, value(b, i, text));
                    } else {
                        list.push(value(b, i, text));
                    }
                }
                if object {
                    Value::Object(map)
                } else {
                    Value::Array(list)
                }
            }
            b'"' => {
                let start = *i;
                *i += 1;
                while b[*i] != b'"' {
                    *i += if b[*i] == b'\\' { 2 } else { 1 };
                }
                *i += 1;
                serde_json::from_str(&text[start..*i]).unwrap()
            }
            _ => {
                let start = *i;
                while *i < b.len() && !b",]} \n".contains(&b[*i]) {
                    *i += 1;
                }
                let token = &text[start..*i];
                match token {
                    "null" | "true" | "false" => serde_json::from_str(token).unwrap(),
                    _ => token
                        .parse::<u64>()
                        .map(Value::from)
                        .or_else(|_| token.parse::<i64>().map(Value::from))
                        .unwrap_or_else(|_| Value::from(token.parse::<f64>().unwrap())),
                }
            }
        }
    }
    value(text.as_bytes(), &mut 0, text)
}

#[test]
fn the_fixture_reader_matches_serde_json_apart_from_number_rounding() {
    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => {
                let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
                x == y || ((x - y) / x).abs() < 1e-15
            }
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
            }
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
            }
            _ => a == b,
        }
    }
    let ours = read_json(std::str::from_utf8(FIXTURE).unwrap());
    let theirs: Value = serde_json::from_slice(FIXTURE).unwrap();
    assert!(same(&ours, &theirs));
    assert_ne!(
        ours, theirs,
        "serde_json reads 999999999999999900000 as 1e21"
    );
}

#[test]
fn every_merge_fixture_case_passes() {
    let fixture = read_json(std::str::from_utf8(FIXTURE).unwrap());
    assert_eq!(fixture["format"], "sync-merge-v1");
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() > 700);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let stored: Option<EntityState> = serde_json::from_value(case["stored"].clone()).unwrap();
        let change: EntityChange = serde_json::from_value(case["change"].clone()).unwrap();
        let outcome = merge_entity(stored.as_ref(), &change);
        let mut actual = json!({ "applied": outcome.applied });
        if let Some(reason) = outcome.reason {
            actual["reason"] = serde_json::to_value(reason).unwrap();
        }
        actual["state"] = serde_json::to_value(&outcome.state).unwrap();
        assert_eq!(actual, case["expect"], "{name}");
    }
}

#[test]
fn numbers_are_written_as_javascript_writes_them() {
    for (x, text) in [
        (1e21, "1e+21"),
        (999_999_999_999_999_900_000.0, "999999999999999900000"),
        (0.1 + 0.2, "0.30000000000000004"),
        (1e-7, "1e-7"),
        (0.000_001, "0.000001"),
        (-0.0, "0"),
        (5e-324, "5e-324"),
        (-1.5, "-1.5"),
        (1.234_567_890_123_456_8e21, "1.2345678901234568e+21"),
        (100.0, "100"),
        (f64::MAX, "1.7976931348623157e+308"),
    ] {
        assert_eq!(js_number(x), text);
    }
}

#[test]
fn canonical_text_orders_in_utf16_code_units() {
    // U+1F600 is the surrogate pair D83D DE00, which sorts below U+FF61 in UTF-16 and above
    // it in UTF-8 and in code points.
    assert_eq!(utf16_cmp("\u{1F600}", "\u{FF61}"), Ordering::Less);
    assert_eq!(
        canonical_json(Some(
            &json!({"\u{FF61}": 1, "\u{1F600}": [true, null, "a\u{1}\"\\"]})
        )),
        "{\"\u{1F600}\":[true,null,\"a\\u0001\\\"\\\\\"],\"\u{FF61}\":1}"
    );
}

// The property: a field changes only to a write that sorts later by fence, then stamp, then
// canonical value. Writes here stamp every field they carry, as every relay row does. A field
// written without its own stamp breaks it today, which the fixture pins instead (case
// `untracked/older-tracked-write-overwrites-later-untracked-value`).
const FIELDS: [&str; 3] = ["a", "b", "c"];

fn stamp(ms: u64) -> String {
    format!("{ms:013}0000-000000000000000a")
}

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(json!(null)),
        Just(json!(1)),
        Just(json!(1.5)),
        Just(json!("x")),
        Just(json!("\u{FF61}")),
        Just(json!("\u{1F600}")),
        Just(json!([1, "x"])),
        Just(json!({"k": false})),
    ]
}

fn write() -> impl Strategy<Value = EntityChange> {
    (
        any::<bool>(),
        0i64..3,
        1u64..6,
        prop::collection::btree_map(0usize..3, (value(), 0u64..3), 0..3),
    )
        .prop_map(|(delete, fence, ms, fields)| {
            let mut changed = Map::new();
            let mut clocks = Map::new();
            for (field, (value, back)) in fields {
                let name = FIELDS[field].to_owned();
                changed.insert(name.clone(), value);
                clocks.insert(name, json!(stamp(ms.saturating_sub(back).max(1))));
            }
            let mut envelope = changed.clone();
            envelope.insert(COL_HLCS.into(), Value::Object(clocks));
            EntityChange {
                table: "tasks".into(),
                op: if delete { "delete" } else { "upsert" }.into(),
                hlc: stamp(ms),
                fence: Some(fence),
                changed_cols: if delete { Map::new() } else { changed },
                envelope: if delete { Map::new() } else { envelope },
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_field_changes_only_to_a_write_that_sorts_later(
        history in prop::collection::vec(write(), 0..6),
        incoming in write(),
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
        let embedded = incoming.envelope.get(COL_HLCS).and_then(Value::as_object);
        for field in FIELDS {
            let old = before.envelope.get(field);
            let new = outcome.state.envelope.get(field);
            if old == new {
                continue;
            }
            if fence > before.fence {
                continue;
            }
            let old_stamp = before.col_hlcs.get(field);
            match new {
                Some(new) => {
                    // Only an upsert carrying this value can set it, and it must sort later.
                    prop_assert_eq!(incoming.op.as_str(), "upsert");
                    prop_assert_eq!(Some(new), incoming.changed_cols.get(field));
                    let at = stamp_of(embedded.and_then(|e| e.get(field))).unwrap_or(&incoming.hlc);
                    if let Some(old_stamp) = old_stamp {
                        prop_assert!(
                            at > old_stamp.as_str()
                                || (at == old_stamp.as_str()
                                    && utf16_cmp(&canonical_json(Some(new)), &canonical_json(old))
                                        == Ordering::Greater),
                            "{field}: {at} over {old_stamp}"
                        );
                    }
                }
                None => {
                    // Only a delete stamped at or after the field clears it. Today's function
                    // breaks this for one shape, kept as it is and pinned by the fixture case
                    // `delete-clock/older-delete-clears-field-written-below-the-clock`: a field
                    // that a higher fence wrote at or below the row's delete clock is cleared by
                    // any later delete at that fence, whatever its stamp.
                    prop_assert_eq!(incoming.op.as_str(), "delete");
                    let below_clock = before
                        .col_hlcs
                        .get(DELETED_KEY)
                        .is_some_and(|clock| old_stamp.is_some_and(|s| s <= clock));
                    if let Some(old_stamp) = old_stamp
                        && !below_clock
                    {
                        prop_assert!(incoming.hlc.as_str() >= old_stamp.as_str());
                    }
                }
            }
        }
    }
}
