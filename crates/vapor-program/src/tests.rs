//! Tests that need the engine's test-only switches.

use crate::{Engine, Function, Limits, ProgramError, Request, Run, RunKind, StepKind, classify};

const INPUT: &str = "[{}, {}, {}]";

fn request(source: &str) -> Request<'_> {
    Request {
        source,
        function: Function::Step,
        input: INPUT,
    }
}

/// A program assigns the stack-trace hook, then raises errors: one it throws, and one the
/// engine raises. It returns how often the hook ran.
const ASSIGNS_THE_HOOK: &str = "let calls = 0;\n\
    Error.prepareStackTrace = function () { calls++; return ''; };\n\
    function step(s) {\n\
      try { throw new Error('x'); } catch (e) {}\n\
      try { null.x; } catch (e) {}\n\
      return { state: { calls }, effects: [] };\n\
    }";

#[test]
fn closing_the_stack_trace_hook_keeps_it_from_ever_running() {
    let closed = Engine::new(Limits::SCALED).run_step(&request(ASSIGNS_THE_HOOK));
    assert_eq!(
        closed.output(),
        Some(r#"{"state":{"calls":0},"effects":[]}"#)
    );

    let mut open = Engine::new(Limits::SCALED);
    open.open_stack_trace_hook = true;
    let open = open.run_step(&request(ASSIGNS_THE_HOOK));
    assert_eq!(open.output(), Some(r#"{"state":{"calls":2},"effects":[]}"#));
}

#[test]
fn a_real_source_of_nondeterminism_is_caught_by_the_second_run() {
    let mut engine = Engine::new(Limits::SCALED);
    engine.tick = true;
    let outcome = engine.run_step(&request(
        "function step(s) { return { state: { t: tick() }, effects: [] }; }",
    ));
    assert_eq!(outcome.kind, StepKind::Nondeterministic);
    assert!(outcome.output().is_none());
    // The same program without the source is ordinary.
    let honest = Engine::new(Limits::SCALED).run_step(&request(
        "function step(s) { return { state: { t: 1 }, effects: [] }; }",
    ));
    assert_eq!(honest.kind, StepKind::Run(RunKind::Ok));
}

#[test]
fn both_runs_of_a_step_start_from_the_same_native_frame() {
    let mut engine = Engine::new(Limits::SCALED);
    let outcome = engine.run_step(&request(
        "function step(s) { return { state: s, effects: [] }; }",
    ));
    assert_ne!(outcome.runs[0].stack_base, 0);
    assert_eq!(outcome.runs[0].stack_base, outcome.runs[1].stack_base);
}

fn run(kind: RunKind, output: Option<&str>) -> Run {
    Run {
        kind,
        output: output.map(str::to_owned),
        output_sha256: output.map(str::to_owned),
        error: (kind != RunKind::Ok).then(|| ProgramError {
            message: "m".to_owned(),
            line: Some(1),
            column: Some(1),
            stack: String::new(),
        }),
        polls: 1,
        host_polls: 0,
        peak_bytes: 1,
        retained_bytes: 1,
        stack_base: 1,
    }
}

#[test]
fn classification_follows_the_outcome_table_including_mixed_runs() {
    use RunKind::*;
    let ok = |o| run(Ok, Some(o));
    let cases = [
        (ok("a"), ok("a"), StepKind::Run(Ok)),
        (ok("a"), ok("b"), StepKind::Nondeterministic),
        (
            run(Exception, None),
            run(Exception, None),
            StepKind::Run(Exception),
        ),
        (
            run(StepLimit, None),
            run(StepLimit, None),
            StepKind::Run(StepLimit),
        ),
        (
            run(MemoryLimit, None),
            run(MemoryLimit, None),
            StepKind::Run(MemoryLimit),
        ),
        (
            run(StackLimit, None),
            run(StackLimit, None),
            StepKind::Run(StackLimit),
        ),
        (
            run(InvalidOutput, None),
            run(InvalidOutput, None),
            StepKind::Run(InvalidOutput),
        ),
        (run(Syntax, None), run(Syntax, None), StepKind::Run(Syntax)),
        (
            run(ProgramInput, None),
            run(ProgramInput, None),
            StepKind::Run(ProgramInput),
        ),
        // Two completed runs of different kinds.
        (ok("a"), run(StepLimit, None), StepKind::Nondeterministic),
        (
            run(MemoryLimit, None),
            run(Exception, None),
            StepKind::Nondeterministic,
        ),
        // A backstop in either run decides, whatever the other did.
        (ok("a"), run(Backstop, None), StepKind::Run(Backstop)),
        (run(Backstop, None), ok("a"), StepKind::Run(Backstop)),
        (
            run(Backstop, None),
            run(StepLimit, None),
            StepKind::Run(Backstop),
        ),
        (
            run(Backstop, None),
            run(Backstop, None),
            StepKind::Run(Backstop),
        ),
    ];
    for (first, second, expected) in cases {
        assert_eq!(
            classify(&first, &second),
            expected,
            "{:?} / {:?}",
            first.kind,
            second.kind
        );
    }
    // The same kind with a different error is a difference too.
    let mut other = run(Exception, None);
    other.error.as_mut().unwrap().message = "n".to_owned();
    assert_eq!(
        classify(&run(Exception, None), &other),
        StepKind::Nondeterministic
    );
}

#[test]
fn the_prelude_is_pinned_beside_the_language_id() {
    use sha2::{Digest, Sha256};
    let hash: String = Sha256::digest(crate::engine::PRELUDE.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let (id, pinned) = crate::PRELUDES.last().copied().unwrap();
    assert_eq!(
        (id, pinned),
        (crate::LANGUAGE_ID, hash.as_str()),
        "the prelude changed: its line numbers and behaviour are part of the language, so \
         append a new language id with this hash to PRELUDES"
    );
    for (i, (id, _)) in crate::PRELUDES.iter().enumerate() {
        assert!(
            crate::PRELUDES[..i].iter().all(|(other, _)| other != id),
            "{id} names two preludes"
        );
    }
}

#[test]
fn every_profile_builds_the_engine_at_the_level_the_build_id_names() {
    let manifest = include_str!("../../../Cargo.toml");
    let profiles: Vec<&str> = manifest
        .lines()
        .filter_map(|line| line.strip_prefix("[profile.")?.strip_suffix(']'))
        .filter(|name| !name.contains('.'))
        .collect();
    assert!(profiles.contains(&"dev") && profiles.contains(&"release"));
    for profile in ["dev", "release"].iter().chain(&profiles) {
        let header = format!("[profile.{profile}.package.rquickjs-sys]");
        let section: Vec<&str> = manifest
            .split(&header)
            .nth(1)
            .unwrap_or_else(|| panic!("{header} is missing"))
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .collect();
        assert!(
            section.contains(&format!("opt-level = \"{}\"", crate::ENGINE_OPT_LEVEL).as_str()),
            "{header} must set opt-level = \"{}\"",
            crate::ENGINE_OPT_LEVEL
        );
        assert!(
            section.contains(&"debug = false"),
            "{header} must set debug = false"
        );
    }
    assert!(crate::build_id().contains(std::env::consts::ARCH));
}

/// The build id names this crate's Rust profile as built, so a build with debug
/// assertions (dev) and one without (release) never share an id; and it names the depth a
/// caught overflow reaches, which is what a program observes.
#[test]
fn the_build_id_names_the_rust_profile_and_the_caught_overflow_depth() {
    let id = crate::build_id();
    let level = env!("VAPOR_PROGRAM_OPT_LEVEL");
    let profile = if cfg!(debug_assertions) {
        format!("/rust-opt-{level}-debug-assertions/")
    } else {
        format!("/rust-opt-{level}/")
    };
    assert!(id.contains(&profile), "{id}");

    let source = "function step(s) {\n  let d = 0;\n  const down = () => { d++; down(); };\n  try { down(); } catch (e) {}\n  return { state: { d }, effects: [] };\n}";
    let outcome =
        Engine::new(Limits::PRODUCTION.with_cpu_backstop(None)).run_step(&request(source));
    assert_eq!(outcome.build, id);
    let depth: serde_json::Value = serde_json::from_str(outcome.output().unwrap()).unwrap();
    let depth = depth["state"]["d"].as_u64().unwrap();
    assert!(depth > 100, "{depth}");
    assert!(
        id.ends_with(&format!("/stack-{depth}")),
        "{id} for depth {depth}"
    );
}

/// Past the compile ceiling the process ends; it never refuses inside the compiler and
/// never returns. Run in a child, which must abort before the run returns.
#[test]
fn a_compile_past_the_ceiling_ends_the_process() {
    const CHILD: &str = "VAPOR_PROGRAM_COMPILE_CEILING_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // Built directly, under the validated floor, so a program of an ordinary shape
        // passes it quickly: nested arrow functions compile to about 8.3 MB here.
        let limits = Limits {
            compile_ceiling_bytes: 4 * 1024 * 1024,
            ..Limits::SCALED
        };
        let unit = "()=>()=>()=>0;\n";
        let source = unit.repeat(crate::MAX_SOURCE_BYTES / unit.len());
        let run = Engine::new(limits).run_once(&request(&source));
        // A code of its own, so a child that returned cannot pass.
        eprintln!("returned {:?}", run.summary());
        std::process::exit(42);
    }
    // Through `sh`, only to turn off a core file for the abort; `exec` keeps the signal.
    let out = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "ulimit -c 0; exec \"$0\" \"$@\"",
            &std::env::current_exe().unwrap().to_string_lossy(),
            "--exact",
            "tests::a_compile_past_the_ceiling_ends_the_process",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Ended by a signal (the abort), not by an exit code.
    assert_eq!(out.status.code(), None, "{stderr}");
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("past the compile ceiling of 4194304; ending the process"),
        "{stderr}"
    );
}

#[test]
fn limits_are_refused_below_their_floors_and_the_built_in_ones_obey_them() {
    use crate::{LimitsError, MIN_HEAP_BYTES, MIN_POLLS, MIN_STACK_BYTES};
    let ok = Limits::new(MIN_POLLS, MIN_HEAP_BYTES, MIN_STACK_BYTES, None);
    assert!(ok.is_ok());
    assert_eq!(
        Limits::new(MIN_POLLS - 1, MIN_HEAP_BYTES, MIN_STACK_BYTES, None),
        Err(LimitsError::Polls)
    );
    assert_eq!(
        Limits::new(MIN_POLLS, MIN_HEAP_BYTES - 1, MIN_STACK_BYTES, None),
        Err(LimitsError::HeapBytes)
    );
    assert_eq!(
        Limits::new(MIN_POLLS, MIN_HEAP_BYTES, MIN_STACK_BYTES - 1, None),
        Err(LimitsError::StackBytes)
    );
    assert_eq!(
        Limits::SCALED.with_compile_ceiling_bytes(crate::MIN_COMPILE_CEILING_BYTES - 1),
        Err(LimitsError::CompileCeiling)
    );
    let big = Limits::SCALED
        .with_heap_bytes(crate::MAX_HEAP_BYTES)
        .unwrap();
    assert_eq!(
        big.compile_ceiling_bytes(),
        crate::MAX_COMPILE_CEILING_BYTES
    );
    assert_eq!(
        big.with_compile_ceiling_bytes(crate::MAX_HEAP_BYTES),
        Err(LimitsError::CompileCeiling)
    );
    assert_eq!(
        Limits::PRODUCTION.compile_ceiling_bytes(),
        crate::DEFAULT_COMPILE_CEILING_BYTES
    );
    let floor = Limits::PRODUCTION.worker_memory_floor(crate::Retained {
        runtimes: 1,
        bytes: 1000,
    });
    assert_eq!(
        floor,
        crate::DEFAULT_COMPILE_CEILING_BYTES as u64 + 1000 + crate::WORKER_RESERVE_BYTES
    );
    for limits in [Limits::PRODUCTION, Limits::SCALED] {
        assert_eq!(
            Limits::new(
                limits.polls(),
                limits.heap_bytes(),
                limits.stack_bytes(),
                limits.cpu_backstop()
            ),
            Ok(limits)
        );
    }
}

/// Programs that try to run code after their run has hit a limit, or while the host
/// reads their error or result: in `catch` and `finally`, in a promise job, and in
/// getters on prototypes the host's reads might walk. Each calls `tick()` there.
const TRAPS: &str = "\
    Object.defineProperty(Object.prototype, 'toJSON', { value() { tick(); return {}; } });\n\
    let engineError;\n\
    try { null.x; } catch (e) { engineError = Object.getPrototypeOf(e); }\n\
    Object.defineProperty(engineError, 'message', { get() { tick(); return 'm'; } });\n\
    Object.defineProperty(Error.prototype, 'name', { get() { tick(); return 'n'; } });\n\
    Promise.resolve().then(() => tick());\n\
    Object.defineProperty(Object.prototype, 'value', { get() { tick(); return 'v'; } });\n\
    Object.setPrototypeOf(Array.prototype, { get [Symbol.toStringTag]() { tick(); return undefined; } });\n";

fn ticks_after(engine: &mut Engine, body: &str) -> (Run, u32) {
    engine.tick = true;
    let source = format!("{TRAPS}{body}");
    let before = crate::engine::TICKS.with(|t| t.get());
    let run = engine.run_once(&request(&source));
    (run, crate::engine::TICKS.with(|t| t.get()) - before)
}

/// The traps here never run. In general, program code can run until the next poll at a
/// place the engine unwinds through, such as an iterator's `return`, but it cannot change
/// the outcome (see the corpus).
#[test]
fn after_a_step_limit_or_a_backstop_these_traps_never_run() {
    let body = "function step(s) {\n\
                  try { for (;;) {} } catch (e) { tick(); } finally { tick(); }\n\
                }";
    let (run, ticks) = ticks_after(&mut Engine::new(Limits::SCALED), body);
    assert_eq!(run.kind, RunKind::StepLimit, "{run:?}");
    assert_eq!(ticks, 0);
    assert_eq!(run.error.as_ref().unwrap().line, Some(9), "{run:?}");

    fn jumps() -> Option<std::time::Duration> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static READS: AtomicU64 = AtomicU64::new(0);
        Some(std::time::Duration::from_secs(
            READS.fetch_add(1, Ordering::Relaxed),
        ))
    }
    let mut engine = Engine::new(Limits::SCALED).with_cpu_clock(jumps);
    let (run, ticks) = ticks_after(&mut engine, body);
    assert_eq!(run.kind, RunKind::Backstop, "{run:?}");
    assert_eq!(ticks, 0);
}

#[test]
fn after_a_memory_limit_the_host_runs_no_program_code() {
    let body = "function step(s) { const a = []; for (;;) a.push('.'.repeat(1024).repeat(1024)); }";
    let (run, ticks) = ticks_after(&mut Engine::new(Limits::SCALED), body);
    assert_eq!(run.kind, RunKind::MemoryLimit, "{run:?}");
    assert_eq!(ticks, 0);
}

#[test]
fn after_a_refused_request_a_catch_block_runs_only_until_the_next_poll() {
    // The engine raises out of memory as an ordinary error, so a catch block can run;
    // without a change to the engine the host cannot stop it sooner than the next poll.
    // It ends there, and the run is still a memory limit.
    let body = "function step(s) {\n\
                  try { const a = []; for (;;) a.push('.'.repeat(1024).repeat(1024)); }\n\
                  catch (e) { for (;;) tick(); }\n\
                }";
    let (run, ticks) = ticks_after(&mut Engine::new(Limits::SCALED), body);
    assert_eq!(run.kind, RunKind::MemoryLimit, "{run:?}");
    assert!(ticks < 10_000, "{ticks}");
}

#[test]
fn describing_an_error_and_writing_a_result_run_no_program_code() {
    let mut engine = Engine::new(Limits::SCALED);
    let thrown = "function step(s) {\n\
                    const e = {};\n\
                    Object.defineProperty(e, 'name', { __proto__: null, get() { tick(); return 'n'; } });\n\
                    throw e;\n\
                  }";
    let (run, ticks) = ticks_after(&mut engine, thrown);
    assert_eq!(run.kind, RunKind::Exception, "{run:?}");
    assert_eq!(
        run.error.as_ref().unwrap().message,
        "a thrown object without a message"
    );
    assert_eq!(ticks, 0);

    let engine_error = "function step(s) { null.x; }";
    let (run, ticks) = ticks_after(&mut engine, engine_error);
    assert_eq!(run.kind, RunKind::Exception, "{run:?}");
    assert_eq!(ticks, 0);

    let overflow = "function down() { return down() + 1; }\nfunction step(s) { down(); }";
    let (run, ticks) = ticks_after(&mut engine, overflow);
    assert_eq!(run.kind, RunKind::StackLimit, "{run:?}");
    assert_eq!(ticks, 0);

    let written = "function step(s) { return { state: { a: [1, { b: 2 }] }, effects: [] }; }";
    let (run, ticks) = ticks_after(&mut engine, written);
    assert_eq!(run.kind, RunKind::Ok, "{run:?}");
    assert_eq!(
        run.output.as_deref(),
        Some(r#"{"state":{"a":[1,{"b":2}]},"effects":[]}"#)
    );
    assert_eq!(ticks, 0);

    let accessor = "function step(s) { const state = {}; Object.defineProperty(state, 'a', { __proto__: null, get() { tick(); return 1; }, enumerable: true }); return { state, effects: [] }; }";
    let (run, ticks) = ticks_after(&mut engine, accessor);
    assert_eq!(run.kind, RunKind::InvalidOutput, "{run:?}");
    assert_eq!(ticks, 0);
}
