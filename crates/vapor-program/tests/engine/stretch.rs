// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! CPU time against the meter: what a charged step costs next to a step of plain
//! bytecode, and how long the work the meter does not count can run between two polls.
//! Both measure wall time, so both run after the timed run.

use std::time::Instant;

use vapor_program::{Engine, Function, Limits, Request, Run};

use super::PLAIN_INPUT;

/// The steps between two polls of QuickJS's interrupt counter.
const POLL_INTERVAL: f64 = 10_000.0;

/// The best of three runs of a step that runs `setup` and then `work`: its wall time in
/// seconds and the meter steps it used (polls x the interval), with the run.
fn timed(setup: &str, work: &str) -> (f64, f64, Run) {
    let source = format!(
        "function step(st) {{\n{setup}\n  let z = 0;\n  {work}\n  return {{ state: {{ z: typeof z }}, effects: [] }};\n}}"
    );
    let mut engine = Engine::new(Limits::PRODUCTION);
    let mut best = f64::MAX;
    let mut last = None;
    for _ in 0..3 {
        let start = Instant::now();
        let run = engine.run_once(&Request {
            source: &source,
            function: Function::Step,
            input: PLAIN_INPUT,
        });
        best = best.min(start.elapsed().as_secs_f64());
        last = Some(run);
    }
    let run = last.unwrap();
    (best, f64::from(run.polls) * POLL_INTERVAL, run)
}

/// Nanoseconds per meter step that `work` adds to `setup`.
fn per_step(setup: &str, work: &str) -> f64 {
    let (base, base_steps, _) = timed(setup, "");
    let (time, steps, run) = timed(setup, work);
    assert!(
        steps > base_steps,
        "{work}: no steps counted ({:?})",
        run.kind
    );
    (time - base) / (steps - base_steps) * 1e9
}

/// A rope of 2^`bits` units named `name`, made by doubling, so it costs no charge.
fn rope(name: &str, bits: u32) -> String {
    format!("  let {name} = 'x'; for (let j = 0; j < {bits}; j++) {name} = {name} + {name};\n")
}

/// Every charged built-in whose work per unit is the largest, on operands under the
/// production meter: long items compared by array search and the default sort, a
/// replacement string applied to many matches, sparse arrays and array-like objects,
/// normalizing, writing JSON, and listing properties. The time per meter step of each
/// (charged steps and counted ones together) stays within `FACTOR` times a step of a
/// plain loop, so the meter's step limit bounds their CPU time as it bounds bytecode's.
/// Measured worst: 1.8 to 2.7 times, on an Apple M5 Max and in an independent run (a
/// replacement string with a `$` pattern on every second unit).
#[test]
#[ignore = "long run: scripts/long-tests.sh runs it after the timed run"]
fn a_charged_step_costs_about_as_much_as_a_step_of_bytecode() {
    const FACTOR: f64 = 4.0;
    let reference = per_step(
        "  const o = { k: 'abc' };",
        "for (let i = 0; i < 500000; i++) z += o.k.length + (i & 7);",
    );
    let long = format!(
        "{}{}  a = a + 'z'; b = b + 'y';\n",
        rope("a", 20),
        rope("b", 20)
    );
    let sixteen = "[a, a, a, a, a, a, a, a, a, a, a, a, a, a, a, a]";
    let cases: Vec<(String, String)> = vec![
        (long.clone(), format!("z = {sixteen}.includes(b);")),
        (long.clone(), format!("z = {sixteen}.indexOf(b);")),
        (long.clone(), format!("z = {sixteen}.lastIndexOf(b);")),
        (
            format!(
                "{}  const xs = [a + 'h', a + 'g', a + 'f', a + 'e', a + 'd', a + 'c', a + 'b', a + 'a'];",
                rope("a", 20)
            ),
            "z = xs.sort();".into(),
        ),
        (
            format!(
                "{}  let r = '$9'; for (let j = 0; j < 11; j++) r = r + r;\n  const xs = x.slice(0, 400);",
                rope("x", 9)
            ),
            "z = xs.replace(/x/g, r);".into(),
        ),
        (rope("x", 10), "z = x.replace(/x/g, \"$'\");".into()),
        (rope("a", 18), "z = a.normalize('NFD');".into()),
        (
            "  const o = Array.from({ length: 12000 }, (_, i) => ({ k: 'v' + i }));".into(),
            "z = JSON.stringify(o);".into(),
        ),
        (
            "  const o = {}; for (let i = 0; i < 20000; i++) o['k' + i] = i;".into(),
            "z = Object.entries(o);".into(),
        ),
        (
            "  const s = []; s.length = 500000;".into(),
            "z = s.indexOf(1);".into(),
        ),
        (
            "  const s = []; s.length = 100000;".into(),
            "z = s.copyWithin(0, 1);".into(),
        ),
        (
            "  const s = { length: 100000 };".into(),
            "z = Array.from(s);".into(),
        ),
        (
            "  const s = Array.from({ length: 2000 }, (_, i) => (i * 7919) % 2000);".into(),
            "z = s.sort();".into(),
        ),
    ];
    let mut report = vec![format!("reference: {reference:.1} ns a step")];
    let mut worst = 0.0f64;
    for (setup, work) in &cases {
        let ns = per_step(setup, work);
        worst = worst.max(ns / reference);
        report.push(format!(
            "{work}: {ns:.1} ns a step, {:.2} x",
            ns / reference
        ));
    }
    eprintln!("{report:#?}");
    assert!(worst <= FACTOR, "{report:#?}");
}

/// The work the meter does not count, run once per loop iteration on the longest
/// operand each test uses, and how long one poll interval of it takes (10,000
/// iterations), in seconds. The bounds are the figures `docs/programs.md` states,
/// measured on an Apple M5 Max; the test allows `SLACK` times them for slower runners.
/// Each scales with its strings' length, up to the engine's cap of 2^30 units, which
/// ropes reach with little heap: the 2^28-unit rows show it. None is bounded by the
/// meter, only by the worker's wall-clock kill. (`BigInt` is not part of the language,
/// so it has no row; the docs give its figure until the static check refuses literals.)
const FAMILIES: &[(&str, &str, &str, f64, u32)] = &[
    // (family, setup, one operation, seconds per poll interval, iterations measured)
    (
        "comparing two 4 Mi-unit strings",
        "ropes",
        "z = a === b;",
        1.0,
        20,
    ),
    (
        "ordering two 4 Mi-unit strings",
        "ropes",
        "z = a < b;",
        1.0,
        20,
    ),
    (
        "a 4 Mi-unit string as a Set key",
        "ropes",
        "z = S.has(a);",
        4.5,
        10,
    ),
    (
        "a 4 Mi-unit string as a Map key",
        "ropes",
        "z = M.get(a);",
        4.5,
        10,
    ),
    (
        "a 4 Mi-unit string as a property key",
        "ropes",
        "z = a in o;",
        0.2,
        20,
    ),
    (
        "a 4 Mi-unit string to a number",
        "ropes",
        "z = +a;",
        11.0,
        5,
    ),
    (
        "comparing two 256 Mi-unit strings",
        "ropes28",
        "z = a === b;",
        70.0,
        2,
    ),
    (
        "a 256 Mi-unit string as a Set key",
        "ropes28",
        "z = S.has(a);",
        280.0,
        2,
    ),
    (
        "3,600 additions, about the most a 64 KiB loop body holds",
        "",
        "PLAIN",
        0.4,
        20,
    ),
];

#[test]
#[ignore = "long run: scripts/long-tests.sh runs it after the timed run"]
fn each_uncounted_operation_stays_within_its_stated_time_between_polls() {
    const SLACK: f64 = 4.0;
    let ropes = format!(
        "{}{}  a = a + 'z'; b = b + 'y';\n  const S = new Set(); const M = new Map(); const o = {{}};\n",
        rope("a", 22),
        rope("b", 22)
    );
    let ropes28 = format!(
        "{}{}  a = a + 'z'; b = b + 'y';\n  const S = new Set();\n",
        rope("a", 28),
        rope("b", 28)
    );
    let plain = "z = (z + 1) | 0; ".repeat(3600);
    let mut report = Vec::new();
    let mut over = false;
    for (family, setup, operation, bound, iterations) in FAMILIES {
        let setup = match *setup {
            "ropes" => ropes.as_str(),
            "ropes28" => ropes28.as_str(),
            _ => "",
        };
        let operation = if *operation == "PLAIN" {
            plain.as_str()
        } else {
            operation
        };
        // The same source with no iteration, so compiling it is not counted.
        let looped = |n: u32| format!("for (let i = 0; i < {n}; i++) {{ {operation} }}");
        let (base, _, _) = timed(setup, &looped(0));
        let (time, _, run) = timed(setup, &looped(*iterations));
        assert!(run.error.is_none(), "{family}: {:?}", run.error);
        let interval = (time - base) / f64::from(*iterations) * POLL_INTERVAL;
        over |= interval > bound * SLACK;
        report.push(format!(
            "{family}: {interval:.2} s a poll interval (stated {bound} s)"
        ));
    }
    eprintln!("{report:#?}");
    assert!(!over, "{report:#?}");
}
