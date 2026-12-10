// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! JSON patterns over an event's `data`, in the form AWS EventBridge uses: a pattern
//! is data, every pattern is checked before it is stored, and matching always ends.
//!
//! A pattern is an object. Each key names a field of the data. Its value is either a
//! nested object, which every one of its keys must match (AND), or a list, which
//! matches when any item does (OR). A list item is a literal (string, number, `true`,
//! `false`, `null`) or an object holding one operator:
//!
//! | Operator | Matches |
//! | --- | --- |
//! | `{"prefix": "s"}`, `{"suffix": "s"}` | A string that starts or ends with `s` |
//! | `{"glob": "a*b"}` | A string where each `*` stands for any run of characters |
//! | `{"exists": true}` | A field that is present (any value); `false` matches one that is absent |
//! | `{"numeric": [">", 0, "<=", 5]}` | A number for which every comparison holds |
//! | `{"anything-but": [1, "x"]}` | A present value equal to none of the literals |
//!
//! When the field holds a list, the pattern matches when any element does.

use serde_json::{Map, Value};

/// The deepest a pattern may nest.
pub const MAX_DEPTH: usize = 8;
/// The most list items a pattern may hold in all, `anything-but` lists included.
pub const MAX_ITEMS: usize = 256;
/// The longest string a pattern may hold, in bytes, so matching one event costs at
/// most a constant whatever the definition's size.
pub const MAX_STRING: usize = 256;

const OPERATORS: &[&str] = &[
    "prefix",
    "suffix",
    "glob",
    "exists",
    "numeric",
    "anything-but",
];

/// Checks that `pattern` is a pattern this module can match. The error names the
/// field and what is wrong with it.
pub fn check(pattern: &Value) -> Result<(), String> {
    let Value::Object(map) = pattern else {
        return Err("a data pattern must be an object of fields".into());
    };
    let mut items = 0;
    check_object(map, "data", 1, &mut items)
}

fn check_object(
    map: &Map<String, Value>,
    at: &str,
    depth: usize,
    items: &mut usize,
) -> Result<(), String> {
    if map.is_empty() {
        return Err(format!("{at} is an empty pattern; name at least one field"));
    }
    if depth > MAX_DEPTH {
        return Err(format!("{at} nests deeper than {MAX_DEPTH} levels"));
    }
    for (key, value) in map {
        let here = format!("{at}.{key}");
        match value {
            Value::Object(inner) => check_object(inner, &here, depth + 1, items)?,
            Value::Array(list) if !list.is_empty() => {
                *items += list.len();
                if *items > MAX_ITEMS {
                    return Err(format!("a pattern holds at most {MAX_ITEMS} list items"));
                }
                for item in list {
                    check_item(item, &here, items)?;
                }
            }
            _ => {
                return Err(format!(
                    "{here} must be a list of values to match, as in [\"opened\"], or a nested object"
                ));
            }
        }
    }
    Ok(())
}

fn check_item(item: &Value, at: &str, items: &mut usize) -> Result<(), String> {
    let short = |v: &Value| v.as_str().is_none_or(|s| s.len() <= MAX_STRING);
    let Value::Object(op) = item else {
        return if short(item) {
            Ok(())
        } else {
            Err(format!(
                "{at}: a pattern string is at most {MAX_STRING} bytes"
            ))
        };
    };
    let mut entries = op.iter();
    let (Some((name, arg)), None) = (entries.next(), entries.next()) else {
        return Err(format!(
            "{at}: an operator object holds exactly one operator"
        ));
    };
    let ok = match name.as_str() {
        "prefix" | "suffix" | "glob" => arg
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= MAX_STRING),
        "exists" => arg.is_boolean(),
        "numeric" => numeric_terms(arg).is_some(),
        "anything-but" => match arg {
            Value::Array(list) => {
                *items += list.len();
                if *items > MAX_ITEMS {
                    return Err(format!("a pattern holds at most {MAX_ITEMS} list items"));
                }
                !list.is_empty() && list.iter().all(|v| is_literal(v) && short(v))
            }
            other => is_literal(other) && short(other),
        },
        other => {
            return Err(format!(
                "{at}: unknown operator {other:?}; use one of {}",
                OPERATORS.join(", ")
            ));
        }
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{at}: the {name} operator has a value of the wrong form"
        ))
    }
}

fn is_literal(value: &Value) -> bool {
    !matches!(value, Value::Object(_) | Value::Array(_))
}

/// The comparisons of a `numeric` operator: one or two pairs of an operator and a
/// number, as in `[">", 0, "<=", 5]`.
fn numeric_terms(arg: &Value) -> Option<Vec<(&str, f64)>> {
    let list = arg.as_array()?;
    if !matches!(list.len(), 2 | 4) {
        return None;
    }
    list.chunks(2)
        .map(|pair| {
            let op = pair[0]
                .as_str()
                .filter(|op| matches!(*op, "=" | "<" | "<=" | ">" | ">="))?;
            Some((op, pair[1].as_f64()?))
        })
        .collect()
}

/// Whether `data` matches `pattern`. `pattern` must have passed [`check`]; a part
/// that did not pass never matches.
pub fn matches(pattern: &Value, data: &Value) -> bool {
    match pattern {
        Value::Object(map) => object_matches(map, Some(data)),
        _ => false,
    }
}

fn object_matches(pattern: &Map<String, Value>, value: Option<&Value>) -> bool {
    if let Some(Value::Array(list)) = value {
        return list.iter().any(|v| object_matches(pattern, Some(v)));
    }
    let fields = value.and_then(Value::as_object);
    pattern.iter().all(|(key, want)| {
        let field = fields.and_then(|f| f.get(key));
        match want {
            Value::Object(inner) => field.is_some() && object_matches(inner, field),
            Value::Array(items) => items.iter().any(|item| item_matches(item, field)),
            _ => false,
        }
    })
}

fn item_matches(item: &Value, field: Option<&Value>) -> bool {
    if let Some(Value::Bool(wanted)) = item.get("exists") {
        return field.is_some() == *wanted;
    }
    match field {
        None => false,
        Some(Value::Array(list)) => list.iter().any(|v| scalar_matches(item, v)),
        Some(value) => scalar_matches(item, value),
    }
}

fn literal_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn scalar_matches(item: &Value, value: &Value) -> bool {
    let Value::Object(op) = item else {
        return literal_eq(item, value);
    };
    let Some((name, arg)) = op.iter().next() else {
        return false;
    };
    let text = value.as_str();
    match name.as_str() {
        "prefix" => text
            .zip(arg.as_str())
            .is_some_and(|(t, p)| t.starts_with(p)),
        "suffix" => text.zip(arg.as_str()).is_some_and(|(t, s)| t.ends_with(s)),
        "glob" => text.zip(arg.as_str()).is_some_and(|(t, g)| glob(g, t)),
        "numeric" => match (value.as_f64(), numeric_terms(arg)) {
            (Some(n), Some(terms)) => terms.iter().all(|(op, bound)| match *op {
                "=" => n == *bound,
                "<" => n < *bound,
                "<=" => n <= *bound,
                ">" => n > *bound,
                _ => n >= *bound,
            }),
            _ => false,
        },
        "anything-but" => match arg {
            Value::Array(list) => !list.iter().any(|l| literal_eq(l, value)),
            other => !literal_eq(other, value),
        },
        _ => false,
    }
}

/// `*` stands for any run of characters; everything else matches itself. Linear in
/// the text for each `*`, so a pattern cannot make matching slow.
fn glob(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn lists_are_or_objects_are_and_and_operators_do_what_they_say() {
        let data = json!({
            "action": "opened",
            "pr": { "draft": false, "number": 42, "labels": ["bug", "ui"] },
            "branch": "release/1.2",
            "code": 0
        });
        let yes = [
            json!({"action": ["closed", "opened"]}),
            json!({"pr": {"draft": [false], "number": [{"numeric": [">", 40, "<=", 42]}]}}),
            json!({"pr": {"labels": ["ui"]}}),
            json!({"branch": [{"prefix": "release/"}], "code": [0]}),
            json!({"branch": [{"glob": "rel*/1.*"}]}),
            json!({"branch": [{"suffix": ".2"}]}),
            json!({"missing": [{"exists": false}], "code": [{"exists": true}]}),
            json!({"code": [{"anything-but": [1, 2]}]}),
            json!({"code": [0.0]}),
        ];
        for pattern in yes {
            check(&pattern).unwrap();
            assert!(matches(&pattern, &data), "{pattern} should match");
        }
        let no = [
            json!({"action": ["closed"]}),
            json!({"pr": {"draft": [true], "number": [42]}}),
            json!({"missing": [{"anything-but": "x"}]}),
            json!({"code": [{"anything-but": 0}]}),
            json!({"branch": [{"glob": "main*"}]}),
            json!({"missing": {"inner": [{"exists": false}]}}),
            json!({"code": [{"numeric": ["<", 0]}]}),
        ];
        for pattern in no {
            check(&pattern).unwrap();
            assert!(!matches(&pattern, &data), "{pattern} should not match");
        }
    }

    #[test]
    fn malformed_patterns_are_refused_with_the_field_named() {
        for (pattern, says) in [
            (json!("opened"), "object"),
            (json!({}), "empty"),
            (json!({"action": "opened"}), "data.action"),
            (json!({"action": []}), "data.action"),
            (json!({"a": [{"regex": "x"}]}), "unknown operator"),
            (
                json!({"a": [{"prefix": "x", "suffix": "y"}]}),
                "exactly one",
            ),
            (json!({"a": [{"numeric": [">", "x"]}]}), "numeric"),
            (json!({"a": [{"anything-but": [[1]]}]}), "anything-but"),
            (
                json!({"a": {"b": {"c": {"d": {"e": {"f": {"g": {"h": {"i": [1]}}}}}}}}}),
                "deeper",
            ),
        ] {
            let err = check(&pattern).unwrap_err();
            assert!(err.contains(says), "{pattern}: {err}");
        }
        let wide = json!({ "a": vec![1; MAX_ITEMS + 1] });
        assert!(check(&wide).is_err());
        // Every string and every anything-but list counts toward the bounds, so
        // matching one event costs at most a constant.
        let long = "x".repeat(MAX_STRING + 1);
        for refused in [
            json!({"a": [{"prefix": long}]}),
            json!({"a": [{"glob": long}]}),
            json!({"a": [long]}),
            json!({"a": [{"anything-but": [long]}]}),
            json!({"a": [{"anything-but": vec![1; MAX_ITEMS]}]}),
        ] {
            assert!(check(&refused).is_err(), "{refused}");
        }
        assert!(check(&json!({"a": [{"prefix": "x".repeat(MAX_STRING)}]})).is_ok());
    }

    #[test]
    fn glob_handles_edges() {
        assert!(glob("*", ""));
        assert!(glob("a*", "a"));
        assert!(glob("*a", "ba"));
        assert!(!glob("ab*ba", "aba"));
        assert!(glob("a*b*c", "a-b-b-c"));
        assert!(!glob("abc", "abcd"));
    }

    fn scalar() -> impl Strategy<Value = Value> {
        prop_oneof![
            any::<bool>().prop_map(Value::Bool),
            (-1000i64..1000).prop_map(|n| json!(n)),
            "[a-c]{0,3}".prop_map(Value::String),
            Just(Value::Null),
        ]
    }

    fn data() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            scalar(),
            prop::collection::vec(scalar(), 0..3).prop_map(Value::Array)
        ];
        leaf.prop_recursive(3, 16, 4, |inner| {
            prop::collection::btree_map("[a-d]", inner, 1..4)
                .prop_map(|m| Value::Object(m.into_iter().collect()))
        })
        .prop_filter_map("data is an object", |v| v.is_object().then_some(v))
    }

    /// A pattern that names every scalar field of `data` with its own value.
    fn mirror(data: &Map<String, Value>) -> Option<Value> {
        let mut out = Map::new();
        for (key, value) in data {
            match value {
                Value::Object(inner) => {
                    if let Some(p) = mirror(inner) {
                        out.insert(key.clone(), p);
                    }
                }
                Value::Array(list) => {
                    if let Some(first) = list.iter().find(|v| is_literal(v)) {
                        out.insert(key.clone(), json!([first]));
                    }
                }
                literal => {
                    out.insert(key.clone(), json!([literal]));
                }
            }
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }

    fn operator() -> impl Strategy<Value = Value> {
        prop_oneof![
            scalar(),
            "[a-c]{1,2}".prop_map(|s| json!({"prefix": s})),
            "[a-c]{1,2}".prop_map(|s| json!({"suffix": s})),
            "[a-c*]{1,4}".prop_map(|s| json!({"glob": s})),
            any::<bool>().prop_map(|b| json!({"exists": b})),
            (-5i64..5).prop_map(|n| json!({"numeric": [">=", n]})),
            prop::collection::vec(scalar(), 1..3).prop_map(|l| json!({"anything-but": l})),
        ]
    }

    fn pattern() -> impl Strategy<Value = Value> {
        let leaf = prop::collection::vec(operator(), 1..4).prop_map(Value::Array);
        leaf.prop_recursive(3, 12, 3, |inner| {
            prop::collection::btree_map("[a-d]", inner, 1..3)
                .prop_map(|m| Value::Object(m.into_iter().collect()))
        })
        .prop_filter_map("pattern is an object", |v| v.is_object().then_some(v))
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

        // spec[verify trigger.match.patterns]
        #[test]
        fn data_matches_a_pattern_made_of_its_own_values(data in data()) {
            if let Some(pattern) = mirror(data.as_object().unwrap()) {
                check(&pattern).unwrap();
                prop_assert!(matches(&pattern, &data), "{pattern} against {data}");
            }
        }

        #[test]
        fn every_generated_pattern_checks_and_matching_is_total(p in pattern(), data in data()) {
            check(&p).unwrap();
            // An OR list matches exactly when one of its items matches alone.
            let any_alone = p.as_object().unwrap().iter().all(|(k, v)| match v {
                Value::Array(items) => items.iter().any(|item| matches(&json!({ k: [item] }), &data)),
                inner => matches(&json!({ k: inner }), &data),
            });
            prop_assert_eq!(matches(&p, &data), any_alone);
        }

        #[test]
        fn anything_but_is_the_complement_of_the_literal_list(
            list in prop::collection::vec(scalar(), 1..3),
            value in scalar(),
        ) {
            let data = json!({ "f": value });
            let plain = matches(&json!({ "f": list.clone() }), &data);
            let but = matches(&json!({ "f": [{ "anything-but": list }] }), &data);
            prop_assert_eq!(plain, !but);
        }
    }
}
