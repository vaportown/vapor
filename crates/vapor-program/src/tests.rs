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
