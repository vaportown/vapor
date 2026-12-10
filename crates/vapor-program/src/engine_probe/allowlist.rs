// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Everything a program can reach from its globals and its syntax, compared with a
//! reviewed snapshot. An engine upgrade or a prelude change that adds, removes, or
//! reshapes anything reachable fails this test. After reviewing the difference, write the
//! new snapshot with `VAPOR_PROGRAM_UPDATE_ALLOWLIST=1 cargo test -p vapor-program`.

use std::path::Path;

use crate::{Engine, Function, Limits, Request, RunKind, StepKind};

const WALK: &str = include_str!("../../tests/programs/allowlist_walk.js");
const SNAPSHOT: &str = "tests/allowlist.snapshot";

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn everything_a_program_can_reach_matches_the_reviewed_snapshot() {
    // The walk is a program like any other; it needs more meter than a step.
    let limits = Limits::PRODUCTION.with_polls(1_000).unwrap();
    let outcome = Engine::new(limits).with_wrapper_probe().run_step(&Request {
        source: WALK,
        function: Function::Step,
        input: super::PLAIN_INPUT,
    });
    assert_eq!(
        outcome.kind,
        StepKind::Run(RunKind::Ok),
        "{:?}",
        outcome.runs[0].summary()
    );
    let output: serde_json::Value = serde_json::from_str(outcome.output().unwrap()).unwrap();
    let mut actual = String::new();
    for line in output["state"]["lines"].as_array().unwrap() {
        actual.push_str(line.as_str().unwrap());
        actual.push('\n');
    }
    // Every built-in the prelude replaced is out of reach: only its wrapper is listed.
    let reached: Vec<&str> = actual.lines().filter(|l| l.contains("ORIGINAL")).collect();
    assert!(
        reached.is_empty(),
        "a program can reach a replaced built-in: {reached:#?}"
    );
    assert!(actual.contains(" wrapped"), "the walk marks no wrapper");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT);
    if std::env::var_os("VAPOR_PROGRAM_UPDATE_ALLOWLIST").is_some() {
        std::fs::write(&path, &actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    if actual != expected {
        let old: std::collections::BTreeSet<&str> = expected.lines().collect();
        let new: std::collections::BTreeSet<&str> = actual.lines().collect();
        let added: Vec<_> = new.difference(&old).take(40).collect();
        let removed: Vec<_> = old.difference(&new).take(40).collect();
        panic!(
            "what a program can reach changed.\nadded: {added:#?}\nremoved: {removed:#?}\n\
             Review it, then run with VAPOR_PROGRAM_UPDATE_ALLOWLIST=1."
        );
    }
}

#[test]
fn the_snapshot_holds_no_clock_randomness_compiler_or_host_object() {
    let snapshot =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT)).unwrap();
    let snapshot = snapshot.as_str();
    let globals: Vec<&str> = snapshot
        .lines()
        .filter_map(|l| l.strip_prefix("globalThis."))
        .filter_map(|l| l.split([' ', '.']).next())
        .collect();
    for absent in [
        "eval",
        "Date",
        "performance",
        "WeakRef",
        "WeakMap",
        "WeakSet",
        "FinalizationRegistry",
        "Atomics",
        "SharedArrayBuffer",
        "Proxy",
        "setTimeout",
        "queueMicrotask",
        "require",
        "process",
        "console",
        "print",
        "DOMException",
        "atob",
        "btoa",
        "ArrayBuffer",
        "Intl",
        "escape",
        "unescape",
        "InternalError",
        "DisposableStack",
        "BigInt",
        "BigInt64Array",
        "BigUint64Array",
    ] {
        assert!(!globals.contains(&absent), "{absent} is reachable");
    }
    assert!(!snapshot.contains(".random "), "Math.random is reachable");
    // The host's reads of program values run no code only because there is no Proxy.
    assert!(!snapshot.contains("Proxy"), "a Proxy is reachable");
    assert!(snapshot.contains("globalThis.Function data w-c undefined undefined\n"));
    for hook in ["prepareStackTrace", "captureStackTrace", "stackTraceLimit"] {
        assert!(
            snapshot.contains(&format!(
                "globalThis.Error.{hook} data --- undefined undefined\n"
            )),
            "{hook} is not closed"
        );
    }
    // A BigInt literal still has a prototype, but nothing leads from it to a constructor.
    assert!(snapshot.contains("%BigInt.prototype%.constructor data --- undefined undefined\n"));
    for proto in [
        "%GeneratorFunction.prototype%",
        "%AsyncFunction.prototype%",
        "%AsyncGeneratorFunction.prototype%",
    ] {
        assert!(snapshot.contains(&format!(
            "{proto}.constructor data --- undefined undefined\n"
        )));
    }
}

#[test]
fn author_declarations_match_the_live_prelude_globals() {
    use std::collections::BTreeMap;

    let source = r#"function step() {
        const names = {};
        for (const name of Object.getOwnPropertyNames(globalThis)) {
            if (name !== "step") names[name] = typeof globalThis[name];
        }
        return { state: names, effects: [] };
    }"#;
    let result = Engine::new(Limits::SCALED).run_step(&Request {
        source,
        function: Function::Step,
        input: super::PLAIN_INPUT,
    });
    assert_eq!(
        result.kind,
        StepKind::Run(RunKind::Ok),
        "{:?}",
        result.runs[0].summary()
    );
    let output: serde_json::Value = serde_json::from_str(result.output().unwrap()).unwrap();
    let mut remaining: BTreeMap<String, String> =
        serde_json::from_value(output["state"].clone()).unwrap();
    let language = crate::LANGUAGE_ID.replace('/', "-");
    let declarations = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(
        format!("../vapor-vocab/programs/vapor-program-{language}.d.ts"),
    ))
    .unwrap();
    for line in declarations.lines() {
        let declared = line
            .strip_prefix("declare const ")
            .or_else(|| line.strip_prefix("declare function "));
        let item = declared
            .or_else(|| line.strip_prefix("// @intrinsic "))
            .or_else(|| line.strip_prefix("// @hidden "));
        if let Some(item) = item {
            let name = item.split([':', '(', ' ']).next().unwrap();
            let kind = remaining
                .remove(name)
                .unwrap_or_else(|| panic!("{name} is absent from the worker or duplicated"));
            if declared.is_some() {
                assert_ne!(kind, "undefined", "{name} is unavailable to programs");
            }
        }
    }
    assert!(
        remaining.is_empty(),
        "unaccounted worker globals: {remaining:?}"
    );
}
