// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The engine's tests: the hostile corpus, meter equality, the time work takes between
//! polls, the sample tasks, arbitrary input, and the compile ceiling. The allowlist
//! snapshot and the operand-length charges need the engine's test probe, so they are
//! unit tests (`src/engine_probe`).
//! One test binary, so the timed workspace run pays for one process. The costly tests run
//! after the timed run; see `long_run`.

mod ceiling;
mod corpus;
mod long_run;
mod meter;
mod props;
mod stack;
mod stretch;
mod tasks;

use vapor_program::{Engine, Function, Limits, Request, StepKind, StepOutcome};

/// An entry and context in the shapes a step receives, for tests that do not care.
pub const PLAIN_INPUT: &str = r#"[{"n":1},{"kind":"user.tick","key":"k1","lane":"main","subject":"mission/m1","count":1,"first_at":1000,"last_at":1000,"body":{}},{"vocabulary":[],"mission":{"id":"m1"},"planned":[]}]"#;

/// Runs `step` twice under the scaled limits.
pub fn step(source: &str, input: &str) -> StepOutcome {
    step_with(Limits::SCALED, source, input)
}

pub fn step_with(limits: Limits, source: &str, input: &str) -> StepOutcome {
    Engine::new(limits).run_step(&Request {
        source,
        function: Function::Step,
        input,
    })
}

/// The step's output parsed, asserting it is ok.
pub fn ok_output(outcome: &StepOutcome) -> serde_json::Value {
    assert_eq!(
        outcome.kind,
        StepKind::Run(vapor_program::RunKind::Ok),
        "{:?}",
        outcome.runs[0].summary()
    );
    serde_json::from_str(outcome.output().expect("an ok step has output")).expect("output is JSON")
}
