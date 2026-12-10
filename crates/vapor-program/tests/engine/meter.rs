// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The deciding limits count the engine's own work: the same program and input give the
//! same polls, peak bytes, kind, and output in every run, in fresh runtimes, and after any
//! number of runtimes kept alive before them.

use std::time::Duration;

use vapor_program::{Engine, Function, Limits, Request, Run, RunKind, StepKind};

use super::PLAIN_INPUT;

/// The review's example: an honest loop that only CPU time limits made flaky.
const LOOP: &str = "function step(state) {\n  let h = 0;\n  for (let i = 0; i < 1500000; i++) h = (h * 31 + i) | 0;\n  return { state: { ...state, h }, effects: [] };\n}";
/// A fifteenth of that loop, which fits the scaled meter.
const SHORT_LOOP: &str = "function step(state) {\n  let h = 0;\n  for (let i = 0; i < 100000; i++) h = (h * 31 + i) | 0;\n  return { state: { ...state, h }, effects: [] };\n}";
/// Objects into an array and a Map, then a sort and a serialization.
const BUILD: &str = "function step(state) {\n  const items = [];\n  const byKey = new Map();\n  for (let i = 0; i < 2000; i++) {\n    const item = { id: 'k' + ((i * 7919) % 2000), n: i };\n    items.push(item);\n    byKey.set(item.id, item);\n  }\n  items.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));\n  return { state: { first: items[0].id, size: byKey.size }, effects: [] };\n}";
/// Towards the scaled heap limit: four arrays of 65,536 items kept live, each built by
/// spreading, which copies without a charge.
const NEAR_HEAP: &str = "function step(state) {\n  const keep = [];\n  for (let i = 0; i < 4; i++) { let a = [0]; for (let j = 0; j < 16; j++) a = [...a, ...a]; keep.push(a); }\n  return { state: { n: keep.length }, effects: [] };\n}";

fn request(source: &str) -> Request<'_> {
    Request {
        source,
        function: Function::Step,
        input: PLAIN_INPUT,
    }
}

fn reading(run: &Run) -> (RunKind, u32, usize, Option<String>) {
    (
        run.kind,
        run.polls,
        run.peak_bytes,
        run.output_sha256.clone(),
    )
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn polls_and_peak_bytes_are_identical_across_repeated_runs() {
    let kinds = [RunKind::StepLimit, RunKind::Ok, RunKind::Ok, RunKind::Ok];
    // One thread per program, to keep the timed run short; each thread is its own engine.
    std::thread::scope(|scope| {
        for (source, kind) in [LOOP, SHORT_LOOP, BUILD, NEAR_HEAP].into_iter().zip(kinds) {
            scope.spawn(move || {
                let mut engine = Engine::new(Limits::SCALED);
                let first = reading(&engine.run_once(&request(source)));
                assert_eq!(first.0, kind);
                for _ in 0..2 {
                    assert_eq!(reading(&engine.run_once(&request(source))), first);
                }
                // A fresh engine reads the same.
                assert_eq!(
                    reading(&Engine::new(Limits::SCALED).run_once(&request(source))),
                    first
                );
            });
        }
    });
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn the_review_loop_stops_one_poll_past_the_limit_every_time() {
    let outcome = super::step(LOOP, PLAIN_INPUT);
    assert_eq!(outcome.kind, StepKind::Run(RunKind::StepLimit));
    for run in &outcome.runs {
        assert_eq!(run.polls, Limits::SCALED.polls() + 1);
    }
}

/// Recurses until the C stack limit, catches the overflow, and returns how deep it got.
const NEAR_STACK: &str = "let depth = 0;\nfunction down(n) { depth = n; return down(n + 1) + 1; }\n\
    function step(s) { try { down(0); } catch (e) {} return { state: { depth }, effects: [] }; }";

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn a_second_run_after_many_kept_runtimes_reads_like_the_first() {
    let mut engine = Engine::new(Limits::SCALED);
    let heap_first = reading(&engine.run_once(&request(NEAR_HEAP)));
    let stack_first = reading(&engine.run_once(&request(NEAR_STACK)));
    assert_eq!((heap_first.0, stack_first.0), (RunKind::Ok, RunKind::Ok));
    for _ in 0..52 {
        engine.run_once(&request(
            "function step(s) { return { state: s, effects: [] }; }",
        ));
    }
    let kept = engine.retained();
    assert_eq!(kept.runtimes, 54);
    // About as much as a worker keeps before it exits (8 MiB), and more than the heap
    // limit: a counter shared across runtimes would have refused the runs below.
    assert!(kept.bytes > Limits::SCALED.heap_bytes() as u64, "{kept:?}");
    for (source, first) in [(NEAR_HEAP, &heap_first), (NEAR_STACK, &stack_first)] {
        let later = engine.run_step(&request(source));
        assert_eq!(later.kind, StepKind::Run(RunKind::Ok));
        assert_eq!(&reading(&later.runs[0]), first);
        assert_eq!(&reading(&later.runs[1]), first);
    }
    assert_eq!(engine.retained().runtimes, 58);
}

#[test]
fn retained_bytes_are_what_each_runtime_keeps_after_collection() {
    let mut engine = Engine::new(Limits::SCALED);
    let run = engine.run_once(&request(BUILD));
    assert!(
        run.retained_bytes > 0 && run.retained_bytes < run.peak_bytes,
        "{run:?}"
    );
    assert_eq!(engine.retained().bytes, run.retained_bytes as u64);
}

#[test]
fn a_regular_expression_spends_the_meter_too() {
    let source = "function step(s) { return { state: { m: /^(a|aa)+$/.test('a'.repeat(22) + 'b') }, effects: [] }; }";
    let outcome = super::step_with(
        Limits::SCALED.with_polls(10_000).unwrap(),
        source,
        PLAIN_INPUT,
    );
    assert_eq!(outcome.kind, StepKind::Run(RunKind::Ok));
    assert!(outcome.runs[0].polls > 1, "{:?}", outcome.runs[0]);
    assert_eq!(outcome.runs[0].polls, outcome.runs[1].polls);
}

#[test]
fn the_stack_limit_is_measured_from_the_same_depth_whatever_the_caller_depth() {
    let source = "let depth = 0; function down(n) { depth = n; return down(n + 1) + 1; }\n\
                  function step(s) { try { down(0); } catch (e) {} return { state: { depth }, effects: [] }; }";
    let shallow = super::step(source, PLAIN_INPUT);
    let deep = deep_call(200, source);
    let depth = super::ok_output(&shallow)["state"]["depth"]
        .as_u64()
        .unwrap();
    assert!(depth > 100, "{depth}");
    assert_eq!(
        super::ok_output(&deep)["state"]["depth"].as_u64(),
        Some(depth)
    );
}

#[inline(never)]
fn deep_call(levels: u32, source: &str) -> vapor_program::StepOutcome {
    let pad = std::hint::black_box([levels as u8; 512]);
    if levels == 0 {
        return super::step(source, PLAIN_INPUT);
    }
    let outcome = deep_call(levels - 1, source);
    std::hint::black_box(pad);
    outcome
}

thread_local! {
    static CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static STILL_FOR: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}

/// A CPU clock that stands still for `STILL_FOR` readings, then jumps a second a reading.
fn stalling_clock() -> Option<Duration> {
    let calls = CALLS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    let still = STILL_FOR.with(|s| s.get());
    Some(Duration::from_secs(calls.saturating_sub(still)))
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn a_backstop_in_either_run_is_a_backstop_and_never_nondeterministic() {
    // The clock is read once when a run starts and once at every poll, the host's
    // included, so one run of this program reads it `1 + polls + host_polls` times; the
    // meter makes that count exact.
    let probe = Engine::new(Limits::SCALED)
        .with_cpu_clock(stalling_clock)
        .run_once(&request(LOOP));
    assert_eq!(probe.kind, RunKind::StepLimit);
    CALLS.with(|c| c.set(0));
    STILL_FOR.with(|s| s.set(1 + u64::from(probe.polls) + u64::from(probe.host_polls)));
    let outcome = Engine::new(Limits::SCALED)
        .with_cpu_clock(stalling_clock)
        .run_step(&request(LOOP));
    STILL_FOR.with(|s| s.set(u64::MAX));
    assert_eq!(
        outcome.runs[0].kind,
        RunKind::StepLimit,
        "{:?}",
        outcome.runs[0]
    );
    assert_eq!(
        outcome.runs[1].kind,
        RunKind::Backstop,
        "{:?}",
        outcome.runs[1]
    );
    assert_eq!(outcome.kind, StepKind::Run(RunKind::Backstop));
    assert!(outcome.output().is_none());
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn without_a_cpu_backstop_no_clock_is_read() {
    fn never() -> Option<Duration> {
        panic!("the clock was read")
    }
    let limits = Limits::SCALED.with_cpu_backstop(None);
    let outcome = Engine::new(limits)
        .with_cpu_clock(never)
        .run_step(&request(LOOP));
    assert_eq!(outcome.kind, StepKind::Run(RunKind::StepLimit));
}

/// The costliest results to check per byte (many empty objects, or many small numbers)
/// would fill the output limit within half the host's budget. Checking costs the same per
/// item, so a sixteenth of the limit is measured and scaled up.
#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn the_largest_results_are_written_within_half_the_hosts_budget() {
    let sources = [
        "function step(s) { const a = []; for (let i = 0; i < 5500; i++) a.push({}); return { state: { a }, effects: [] }; }",
        "function step(s) { return { state: { a: new Array(8150).fill(0) }, effects: [] }; }",
    ];
    for source in sources {
        let run = Engine::new(Limits::PRODUCTION).run_once(&request(source));
        assert_eq!(run.kind, RunKind::Ok, "{:?}", run.summary());
        let scale =
            vapor_program::MAX_OUTPUT_BYTES as f64 / run.output.as_ref().unwrap().len() as f64;
        assert!(scale < 17.0, "{scale}");
        assert!(
            f64::from(run.host_polls) * scale <= f64::from(vapor_program::HOST_POLLS / 2),
            "{} host polls for a sixteenth of the limit",
            run.host_polls
        );
    }
}
