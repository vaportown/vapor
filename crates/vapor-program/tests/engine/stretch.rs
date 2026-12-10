// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! CPU time against the meter: what a charged step costs next to a step of plain
//! bytecode, and how the work the meter does not count grows with its operand. Both
//! measure wall time, so both run after the timed run. Neither asserts on one sample:
//! each time is the least of several runs (noise only adds time), and what they assert
//! is a ratio of two times measured in the same process, so it holds on any machine.

use std::io::Write;
use std::time::Instant;

use vapor_program::{Engine, Function, Limits, Request, Run};

use super::PLAIN_INPUT;

/// The steps between two polls of QuickJS's interrupt counter.
const POLL_INTERVAL: f64 = 10_000.0;

/// How many times each program runs; its time is the least of them.
const REPEATS: usize = 5;

/// A step that runs `setup` and then `work`.
fn program(setup: &str, work: &str) -> String {
    format!(
        "function step(st) {{\n{setup}\n  let z = 0;\n  {work}\n  return {{ state: {{ z: typeof z }}, effects: [] }};\n}}"
    )
}

/// Runs each of `sources` [`REPEATS`] times, taking turns so a burst of load on the
/// machine falls on all of them alike, and returns for each the least wall time in
/// seconds with its last run.
fn least_times(sources: &[String]) -> Vec<(f64, Run)> {
    let mut engine = Engine::new(Limits::PRODUCTION);
    let mut best: Vec<(f64, Option<Run>)> = sources.iter().map(|_| (f64::MAX, None)).collect();
    for _ in 0..REPEATS {
        for (source, slot) in sources.iter().zip(best.iter_mut()) {
            let start = Instant::now();
            let run = engine.run_once(&Request {
                source,
                function: Function::Step,
                input: PLAIN_INPUT,
            });
            slot.0 = slot.0.min(start.elapsed().as_secs_f64());
            slot.1 = Some(run);
        }
    }
    best.into_iter()
        .map(|(time, run)| (time, run.unwrap()))
        .collect()
}

/// The least wall time of a step that runs `setup` and then `work`, in seconds, and the
/// meter steps it used (polls x the interval), with the run.
fn timed(setup: &str, work: &str) -> (f64, f64, Run) {
    let (time, run) = least_times(&[program(setup, work)]).pop().unwrap();
    (time, f64::from(run.polls) * POLL_INTERVAL, run)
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

/// Writes `report` to the process's standard error directly, past libtest's capture, so
/// the figures appear in every run's log, passing or not.
fn print_report(title: &str, report: &[String]) {
    let mut text = format!("{title}:\n");
    for line in report {
        text.push_str("  ");
        text.push_str(line);
        text.push('\n');
    }
    let _ = std::io::stderr().write_all(text.as_bytes());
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
    print_report("charged steps against a plain loop", &report);
    assert!(worst <= FACTOR, "{report:#?}");
}

/// The work the meter does not count, each at two operand sizes `RATIO` apart. Strings
/// grow by doubling ropes, so a 2^`bits` rope costs no heap to speak of; the plain-loop
/// family grows its loop body instead. Each row: (family, the small and large setups,
/// one operation, the larger size's stated seconds per poll interval, iterations
/// measured at the small and the large size, the size ratio). The stated figures are
/// those of `docs/programs.md`, measured on an Apple M5 Max; they are printed as a
/// report, not asserted, beyond the wide backstop below.
struct Family {
    name: &'static str,
    small: Setup,
    large: Setup,
    operation: &'static str,
    stated: f64,
    iterations: (u32, u32),
    ratio: f64,
}

#[derive(Clone, Copy)]
enum Setup {
    /// Two ropes `a` and `b` of 2^n units that differ in their last unit, with an empty
    /// `Set`, `Map`, and object.
    Ropes(u32),
    /// A loop body of n additions.
    Additions(u32),
}

impl Setup {
    fn setup(self) -> String {
        match self {
            Setup::Ropes(bits) => format!(
                "{}{}  a = a + 'z'; b = b + 'y';\n  const S = new Set(); const M = new Map(); const o = {{}};\n",
                rope("a", bits),
                rope("b", bits)
            ),
            Setup::Additions(_) => String::new(),
        }
    }

    fn body(self, operation: &str) -> String {
        match self {
            Setup::Ropes(_) => operation.to_owned(),
            Setup::Additions(n) => "z = (z + 1) | 0; ".repeat(n as usize),
        }
    }
}

const FAMILIES: &[Family] = &[
    Family {
        name: "comparing two 4 Mi-unit strings",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = a === b;",
        stated: 1.0,
        iterations: (1600, 100),
        ratio: 16.0,
    },
    Family {
        name: "ordering two 4 Mi-unit strings",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = a < b;",
        stated: 1.0,
        iterations: (1600, 100),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string as a Set key",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = S.has(a);",
        stated: 4.5,
        iterations: (400, 25),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string as a Map key",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = M.get(a);",
        stated: 4.5,
        iterations: (400, 25),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string as a property key",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        // A fresh key each time: the engine keeps the last one it made from a string.
        operation: "z = (a + i) in o;",
        stated: 3.6,
        iterations: (8000, 500),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string to a number",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = +a;",
        stated: 11.0,
        iterations: (160, 10),
        ratio: 16.0,
    },
    Family {
        name: "comparing two 256 Mi-unit strings",
        small: Setup::Ropes(22),
        large: Setup::Ropes(28),
        operation: "z = a === b;",
        stated: 70.0,
        iterations: (128, 2),
        ratio: 64.0,
    },
    Family {
        name: "a 256 Mi-unit string as a Set key",
        small: Setup::Ropes(22),
        large: Setup::Ropes(28),
        operation: "z = S.has(a);",
        stated: 280.0,
        iterations: (64, 1),
        ratio: 64.0,
    },
    Family {
        name: "3,600 additions, about the most a 64 KiB loop body holds",
        small: Setup::Additions(225),
        large: Setup::Additions(3600),
        operation: "",
        stated: 0.4,
        iterations: (3200, 200),
        ratio: 16.0,
    },
];

/// How much faster than its operand an operation's cost may grow before the guard
/// fails: linear growth gives the size ratio, and caches and noise were measured to add
/// at most about 2 times; growth one power faster (quadratic) gives the ratio squared,
/// at least 16 times the ratio here.
const GROWTH_SLACK: f64 = 4.0;

/// The wide backstop on one poll interval, as a multiple of the stated figure. The worst
/// single samples seen on shared CI runners were 4.3 times the stated figure (a string
/// to a number, 46.6 s against 11 s, on an AMD EPYC 9V74), 3.8 times (a `Map` key, 17.3 s
/// against 4.5 s, on the same) and 3.4 times (a string to a number on an Intel Xeon
/// 6973P-C); the least of several runs can only be lower. 25 times is nearly six times
/// the worst of them, so only an operation that became far slower trips it.
const BACKSTOP: f64 = 25.0;

/// One family measured: its cost per operation at each size, and one poll interval
/// (10,000 iterations) of the larger, in seconds.
struct Measured {
    growth: f64,
    interval: f64,
}

/// Measures `family`, with the larger size's operation repeated `slowed` times (1 for
/// the real measure; the self-check slows it).
fn measure(family: &Family, slowed: usize) -> Measured {
    let (small_n, large_n) = family.iterations;
    let small_body = family.small.body(family.operation);
    let large_body = family.large.body(family.operation).repeat(slowed);
    let looped = |body: &str, n: u32| format!("for (let i = 0; i < {n}; i++) {{ {body} }}");
    let (small_setup, large_setup) = (family.small.setup(), family.large.setup());
    // Each size also runs with no iteration, the same source otherwise, so neither the
    // setup nor compiling is counted.
    let times = least_times(&[
        program(&small_setup, &looped(&small_body, 0)),
        program(&small_setup, &looped(&small_body, small_n)),
        program(&large_setup, &looped(&large_body, 0)),
        program(&large_setup, &looped(&large_body, large_n)),
    ]);
    for (_, run) in &times {
        assert!(run.error.is_none(), "{}: {:?}", family.name, run.error);
    }
    let small = ((times[1].0 - times[0].0) / f64::from(small_n)).max(1e-9);
    let large = ((times[3].0 - times[2].0) / f64::from(large_n)).max(1e-9);
    Measured {
        growth: large / small,
        interval: large * POLL_INTERVAL,
    }
}

/// Why `measured` fails the guard for `family`, if it does.
fn verdict(family: &Family, measured: &Measured) -> Option<String> {
    if measured.growth > family.ratio * GROWTH_SLACK {
        return Some(format!(
            "cost grew {:.1} times for {} times the operand (limit {})",
            measured.growth,
            family.ratio,
            family.ratio * GROWTH_SLACK
        ));
    }
    if measured.interval > family.stated * BACKSTOP {
        return Some(format!(
            "{:.1} s a poll interval, past {} times the stated {} s",
            measured.interval, BACKSTOP, family.stated
        ));
    }
    None
}

/// Each operation the meter does not count grows no faster than its operand, measured
/// as a ratio within this process, and stays under a wide backstop. One poll interval of
/// each, at the size `docs/programs.md` states, is printed as a report. None of these is
/// bounded by the meter, only by the worker's wall-clock kill. (`BigInt` is not part of
/// the language, so it has no row.)
///
/// The guard checks itself first: the same measure with the larger size's operation
/// repeated 16 times (as if its cost had become quadratic) must fail it.
#[test]
#[ignore = "long run: scripts/long-tests.sh runs it after the timed run"]
fn each_uncounted_operation_grows_no_faster_than_its_operand() {
    let start = Instant::now();
    let probe = &FAMILIES[0];
    let slowed = measure(probe, 16);
    assert!(
        verdict(probe, &slowed).is_some(),
        "the guard passed a slowed operation: growth {:.1}, limit {}",
        slowed.growth,
        probe.ratio * GROWTH_SLACK
    );
    let mut report = Vec::new();
    let mut failed = Vec::new();
    for family in FAMILIES {
        let measured = measure(family, 1);
        report.push(format!(
            "{}: {:.2} s a poll interval (stated {} s), cost x{:.1} for x{} the operand",
            family.name, measured.interval, family.stated, measured.growth, family.ratio
        ));
        if let Some(why) = verdict(family, &measured) {
            failed.push(format!("{}: {why}", family.name));
        }
    }
    report.push(format!(
        "self-check: the slowed operation grew x{:.1} (limit {}); measured in {:.1} s",
        slowed.growth,
        probe.ratio * GROWTH_SLACK,
        start.elapsed().as_secs_f64()
    ));
    print_report("uncounted operations, one poll interval each", &report);
    assert!(failed.is_empty(), "{failed:#?}\n{report:#?}");
}
