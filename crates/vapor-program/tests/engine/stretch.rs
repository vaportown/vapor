// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! CPU time against the meter: what a charged step costs next to a step of plain
//! bytecode, and how the work the meter does not count grows with its operand.
//! Each comparison uses the least of several runs. Both tests run after the timed suite.

use std::io::Write;
use std::time::{Duration, Instant};

use vapor_program::{Engine, Function, Limits, Request, Run};

use super::PLAIN_INPUT;

/// The steps between two polls of QuickJS's interrupt counter.
const POLL_INTERVAL: f64 = 10_000.0;

/// How many times each program runs; its time is the least of them.
const REPEATS: usize = 3;
// One run would let a single burst of load decide a time.
const _: () = assert!(REPEATS >= 3, "each time must be the least of several runs");

/// A step that runs `setup` and then `work`.
fn program(setup: &str, work: &str) -> String {
    format!(
        "function step(st) {{\n{setup}\n  let z = 0;\n  {work}\n  return {{ state: {{ z: typeof z }}, effects: [] }};\n}}"
    )
}

/// Runs each of `sources` [`REPEATS`] times, taking turns so a burst of load on the
/// machine falls on all of them alike, and returns for each the least time in
/// seconds with its last run.
fn least_times(sources: &[String]) -> Vec<(f64, Run)> {
    least_times_of(REPEATS, sources)
}

/// QuickJS runs synchronously on this thread. Use the engine's CPU clock so
/// descheduling one sample cannot inflate its cost relative to another.
fn sample_duration(wall: Duration, before: Option<Duration>, after: Option<Duration>) -> Duration {
    match (before, after) {
        (Some(start), Some(end)) => end - start,
        (None, None) => wall,
        _ => panic!("The thread CPU clock changed availability during a sample"),
    }
}

#[test]
fn time_while_the_engine_thread_is_descheduled_does_not_count_as_work() {
    let before = Some(Duration::from_secs(7));
    let after = Some(Duration::from_millis(7_050));
    for elapsed in [50, 500, 5_000] {
        assert_eq!(
            sample_duration(Duration::from_millis(elapsed), before, after),
            Duration::from_millis(50)
        );
    }
    let wall = Duration::from_secs(2);
    assert_eq!(sample_duration(wall, None, None), wall);
}

/// [`least_times`] with `repeats` runs of each.
fn least_times_of(repeats: usize, sources: &[String]) -> Vec<(f64, Run)> {
    let mut engine = Engine::new(Limits::PRODUCTION);
    let mut best: Vec<(f64, Option<Run>)> = sources.iter().map(|_| (f64::MAX, None)).collect();
    for _ in 0..repeats {
        for (source, slot) in sources.iter().zip(best.iter_mut()) {
            let start = Instant::now();
            let before = vapor_os::process::thread_cpu_time();
            let run = engine.run_once(&Request {
                source,
                function: Function::Step,
                input: PLAIN_INPUT,
            });
            let after = vapor_os::process::thread_cpu_time();
            let elapsed = sample_duration(start.elapsed(), before, after);
            slot.0 = slot.0.min(elapsed.as_secs_f64());
            slot.1 = Some(run);
        }
    }
    best.into_iter()
        .map(|(time, run)| (time, run.unwrap()))
        .collect()
}

/// The least time of a step that runs `setup` and then `work`, in seconds, and the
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
    // spec[verify program.charge.operand-length]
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

/// The work the meter does not count, each at two operand sizes `RATIO` apart. Ordering
/// costs as comparing does, and a `Map` key as a `Set` key (the docs give one figure for
/// each pair), so each pair has one row. Strings
/// grow by doubling ropes, so a 2^`bits` rope costs no heap to speak of; the plain-loop
/// family grows its loop body instead. Each row: (family, the small and large setups,
/// one operation, the larger size's stated seconds per poll interval, the iterations a
/// first trial runs at the small and the large size, the size ratio). Each measured
/// loop is sized from that trial to run about [`LOOP_SECONDS`] on the machine at hand. The stated figures are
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
        iterations: (3200, 200),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string as a Set key",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = S.has(a);",
        stated: 4.5,
        iterations: (800, 50),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string as a property key",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        // A fresh key each time: the engine keeps the last one it made from a string.
        operation: "z = (a + i) in o;",
        stated: 3.6,
        iterations: (16000, 1000),
        ratio: 16.0,
    },
    Family {
        name: "a 4 Mi-unit string to a number",
        small: Setup::Ropes(18),
        large: Setup::Ropes(22),
        operation: "z = +a;",
        stated: 11.0,
        iterations: (320, 20),
        ratio: 16.0,
    },
    Family {
        name: "comparing two 256 Mi-unit strings",
        small: Setup::Ropes(22),
        large: Setup::Ropes(28),
        operation: "z = a === b;",
        stated: 70.0,
        iterations: (256, 4),
        ratio: 64.0,
    },
    Family {
        name: "a 256 Mi-unit string as a Set key",
        small: Setup::Ropes(22),
        large: Setup::Ropes(28),
        operation: "z = S.has(a);",
        stated: 280.0,
        iterations: (128, 2),
        ratio: 64.0,
    },
    Family {
        name: "3,600 additions, about the most a 64 KiB loop body holds",
        small: Setup::Additions(225),
        large: Setup::Additions(3600),
        operation: "",
        stated: 0.4,
        iterations: (6400, 400),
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

/// How long each measured loop runs, in seconds, whatever the machine: long enough that
/// one burst of scheduling cannot dominate it.
const LOOP_SECONDS: f64 = 0.1;

/// How many times a row that fails is measured in all; it fails only if every
/// measurement does. Noise only adds time, so a real change fails each one.
const ATTEMPTS: usize = 3;

/// The seconds `body` adds to `setup` over `n` iterations, the least of two runs, for
/// sizing.
fn trial(setup: &str, body: &str, n: u32) -> f64 {
    let times = least_times_of(
        2,
        &[
            program(setup, &looped(body, 0)),
            program(setup, &looped(body, n)),
        ],
    );
    times[1].0 - times[0].0
}

fn looped(body: &str, n: u32) -> String {
    format!("for (let i = 0; i < {n}; i++) {{ {body} }}")
}

/// Iterations that make `body` run about [`LOOP_SECONDS`], starting from a trial of
/// `first` and doubling it until the trial is long enough to scale from.
fn iterations_for(setup: &str, body: &str, first: u32) -> u32 {
    let mut n = first.max(1);
    loop {
        let time = trial(setup, body, n);
        if time >= LOOP_SECONDS / 5.0 || n >= 1 << 24 {
            return ((f64::from(n) * LOOP_SECONDS / time.max(1e-6)).ceil() as u32).max(1);
        }
        n *= 2;
    }
}

/// The seconds one iteration of `body` takes after `setup`: the least of [`REPEATS`] runs
/// of a loop of `n` iterations (sized by [`iterations_for`]), less the same source with no iteration (so
/// neither the setup nor compiling counts), and that loop's length in seconds.
fn per_iteration(name: &str, setup: &str, body: &str, n: u32) -> (f64, f64) {
    let times = least_times(&[
        program(setup, &looped(body, 0)),
        program(setup, &looped(body, n)),
    ]);
    for (_, run) in &times {
        assert!(run.error.is_none(), "{name}: {:?}", run.error);
    }
    let loop_time = times[1].0 - times[0].0;
    ((loop_time / f64::from(n)).max(1e-9), loop_time)
}

/// One family measured: its cost per operation at each size, the cost's growth, one
/// poll interval (10,000 iterations) of the larger size in seconds, and each measured
/// loop's length.
#[derive(Clone, Copy)]
struct Measured {
    small: f64,
    growth: f64,
    interval: f64,
    loops: (f64, f64),
}

/// The iterations of `family`'s loops at each size, each about [`LOOP_SECONDS`] here.
fn sized(family: &Family) -> (u32, u32) {
    let (small_first, large_first) = family.iterations;
    (
        iterations_for(
            &family.small.setup(),
            &family.small.body(family.operation),
            small_first,
        ),
        iterations_for(
            &family.large.setup(),
            &family.large.body(family.operation),
            large_first,
        ),
    )
}

/// Measures `family` at both sizes, with loops of `n` iterations.
fn measure(family: &Family, n: (u32, u32)) -> Measured {
    let (small, small_loop) = per_iteration(
        family.name,
        &family.small.setup(),
        &family.small.body(family.operation),
        n.0,
    );
    let (large, large_loop) = per_iteration(
        family.name,
        &family.large.setup(),
        &family.large.body(family.operation),
        n.1,
    );
    Measured {
        small,
        growth: large / small,
        interval: large * POLL_INTERVAL,
        loops: (small_loop, large_loop),
    }
}

/// Measures `family`'s larger size with its operation repeated `slowed` times, as if its
/// cost grew that much faster, against the smaller size measured in `real`.
fn measure_slowed(family: &Family, real: &Measured, slowed: usize, n: u32) -> Measured {
    let body = family.large.body(family.operation).repeat(slowed);
    let (large, large_loop) = per_iteration(family.name, &family.large.setup(), &body, n);
    Measured {
        small: real.small,
        growth: large / real.small,
        interval: large * POLL_INTERVAL,
        loops: (real.loops.0, large_loop),
    }
}

/// Why a measure fails the guard.
#[derive(Debug, PartialEq)]
enum Failure {
    /// The cost grew faster than the operand.
    Growth(String),
    /// One poll interval passed the backstop.
    Backstop(String),
}

fn verdict(family: &Family, measured: &Measured) -> Option<Failure> {
    if measured.growth > family.ratio * GROWTH_SLACK {
        return Some(Failure::Growth(format!(
            "cost grew {:.1} times for {} times the operand (limit {})",
            measured.growth,
            family.ratio,
            family.ratio * GROWTH_SLACK
        )));
    }
    if measured.interval > family.stated * BACKSTOP {
        return Some(Failure::Backstop(format!(
            "{:.1} s a poll interval, past {} times the stated {} s",
            measured.interval, BACKSTOP, family.stated
        )));
    }
    None
}

/// Measures up to [`ATTEMPTS`] times, stopping at the first measure that passes, and
/// returns every attempt with its verdict: the row fails only if the last one failed.
fn judged(
    family: &Family,
    mut measure_once: impl FnMut() -> Measured,
) -> Vec<(Measured, Option<Failure>)> {
    let mut attempts = Vec::new();
    for _ in 0..ATTEMPTS {
        let measured = measure_once();
        let failure = verdict(family, &measured);
        let passed = failure.is_none();
        attempts.push((measured, failure));
        if passed {
            break;
        }
    }
    attempts
}

fn describe(
    family: &Family,
    attempt: usize,
    measured: &Measured,
    failure: &Option<Failure>,
) -> String {
    format!(
        "{} (attempt {}): {:.2} s a poll interval (stated {} s), cost x{:.1} for x{} the operand, loops {:.0} and {:.0} ms{}",
        family.name,
        attempt + 1,
        measured.interval,
        family.stated,
        measured.growth,
        family.ratio,
        measured.loops.0 * 1e3,
        measured.loops.1 * 1e3,
        match failure {
            Some(Failure::Growth(why) | Failure::Backstop(why)) => format!(": FAILS, {why}"),
            None => String::new(),
        }
    )
}

/// Each operation the meter does not count grows no faster than its operand, measured
/// as a ratio within this process, and stays under a wide backstop. One poll interval of
/// each, at the size `docs/programs.md` states, is printed as a report, with its ratio to
/// the plain-loop row measured in the same run. None of these is bounded by the meter,
/// only by the worker's wall-clock kill. (`BigInt` is not part of the language, so it has
/// no row.)
///
/// The guard checks itself in the same test: a 16 times and a 64 times row, with the
/// larger size's operation repeated 16 times (as if its cost grew a power faster), must
/// fail for growth in every attempt; and a measure whose stated figure is put at a
/// thirtieth of its interval must fail the backstop.
#[test]
#[ignore = "long run: scripts/long-tests.sh runs it after the timed run"]
fn each_uncounted_operation_grows_no_faster_than_its_operand() {
    const SLOWED: usize = 16;
    let start = Instant::now();
    let mut report = Vec::new();
    let mut failed = Vec::new();
    let mut measured_rows = Vec::new();
    for family in FAMILIES {
        let n = sized(family);
        let attempts = judged(family, || measure(family, n));
        for (i, (measured, failure)) in attempts.iter().enumerate() {
            report.push(describe(family, i, measured, failure));
        }
        let (last, failure) = attempts.last().unwrap();
        if let Some(Failure::Growth(why) | Failure::Backstop(why)) = failure {
            failed.push(format!(
                "{}: {why}, in all {} attempts",
                family.name,
                attempts.len()
            ));
        }
        measured_rows.push(*last);
    }
    // A report only: each row against the plain-loop row of this run.
    let plain = measured_rows.last().unwrap().interval;
    for (family, measured) in FAMILIES.iter().zip(&measured_rows) {
        report.push(format!(
            "{}: {:.1} times the plain loop (stated {:.1})",
            family.name,
            measured.interval / plain,
            family.stated / FAMILIES.last().unwrap().stated
        ));
    }
    // The self-check of the growth limit, on a 16 times row and a 64 times row.
    let wide = FAMILIES.iter().position(|f| f.ratio == 64.0).unwrap();
    for index in [0, wide] {
        let (family, real) = (&FAMILIES[index], &measured_rows[index]);
        let body = family.large.body(family.operation).repeat(SLOWED);
        let first = (family.iterations.1 / SLOWED as u32).max(1);
        let n = iterations_for(&family.large.setup(), &body, first);
        let attempts = judged(family, || measure_slowed(family, real, SLOWED, n));
        for (i, (measured, failure)) in attempts.iter().enumerate() {
            report.push(format!(
                "self-check, slowed {SLOWED} times: {}",
                describe(family, i, measured, failure)
            ));
        }
        let every_growth = attempts.len() == ATTEMPTS
            && attempts
                .iter()
                .all(|(_, failure)| matches!(failure, Some(Failure::Growth(_))));
        assert!(
            every_growth,
            "the guard passed a slowed operation, or failed it for another reason: {report:#?}"
        );
    }
    // The self-check of the backstop: a measure that passes the growth limit, against a
    // stated figure a thirtieth of its interval.
    let (family, real) = (&FAMILIES[0], &measured_rows[0]);
    let forced = Family {
        stated: real.interval / 30.0,
        ..*family
    };
    let backstop = verdict(&forced, real);
    assert!(
        matches!(backstop, Some(Failure::Backstop(_))),
        "the backstop passed an interval 30 times its stated figure: {backstop:?}"
    );
    report.push(format!(
        "self-check of the backstop: {backstop:?}; measured in {:.1} s",
        start.elapsed().as_secs_f64()
    ));
    print_report("uncounted operations, one poll interval each", &report);
    assert!(failed.is_empty(), "{failed:#?}\n{report:#?}");
}
