// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Arbitrary JSON state and entry never panic the host and always end in a classified,
//! deterministic outcome.

use proptest::prelude::*;
use serde_json::Value;
use vapor_program::{Engine, Function, Limits, Request, StepKind};

/// Programs that read their input in different ways: echo it, walk it, and use it as
/// numbers and strings.
const PROGRAMS: &[&str] = &[
    "function step(state, entry) { return { state: { ...state, last: entry }, effects: [] }; }",
    "function walk(v, d) { if (d > 70) return 0; if (Array.isArray(v)) return v.reduce((n, x) => n + walk(x, d + 1), 1); \
     if (v && typeof v === 'object') return Object.keys(v).sort().reduce((n, k) => n + walk(v[k], d + 1), 1); return 1; } \
     function step(state, entry) { return { state: { n: walk(state, 0) + walk(entry, 0) }, effects: [] }; }",
    "function step(state, entry) { const t = String(entry && entry.kind); \
     return { state: { len: t.length, sum: Object.values(state || {}).reduce((a, x) => a + Number(x), 0) }, \
     effects: entry && entry.kind ? [{ command: 'notify@1', args: { text: t } }] : [] }; }",
];

fn json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<f64>()
            .prop_filter("finite", |f| f.is_finite())
            .prop_map(Value::from),
        ".{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(5, 40, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::btree_map(".{0,8}", inner, 0..6)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    #[test]
    #[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
    fn arbitrary_state_and_entry_give_a_classified_deterministic_outcome(
        state in json(), entry in json(), which in 0..PROGRAMS.len()
    ) {
        let input = serde_json::to_string(&Value::Array(vec![state, entry, Value::Null])).unwrap();
        let outcome = Engine::new(Limits::SCALED).run_step(&Request {
            source: PROGRAMS[which],
            function: Function::Step,
            input: &input,
        });
        prop_assert_ne!(outcome.kind, StepKind::Nondeterministic);
        prop_assert_eq!(&outcome.runs[0], &outcome.runs[1]);
        if let Some(output) = outcome.output() {
            prop_assert!(serde_json::from_str::<Value>(output).is_ok());
        }
    }
}
