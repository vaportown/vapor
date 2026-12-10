// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Tests the timed run leaves out, as libtest leaves out an ignored test. Each one costs
//! more than about 20 ms of CPU: the whole hostile corpus, the meter's repeated runs, the
//! allowlist walk, full-size compiles, the property tests, every built-in run to the step
//! limit, the time each costly operation takes, and the child that the compile ceiling
//! aborts. They run after the timed run, in the same required CI job
//! (`scripts/check-budgets.sh` runs `scripts/long-tests.sh`, with `--ignored`). A small
//! subset still runs in the timed run, so a broken engine fails early.
//!
//! The guard below fails while an ignored test is missing from [`LONG_RUN`] (or, for the
//! unit tests that need the test probe, [`LONG_RUN_PROBE`]), a name
//! there has no ignored test, or `scripts/long-tests.sh` no longer runs them
//! (the command must be the whole line, so nothing can make its failure pass).

use std::collections::BTreeSet;
use std::path::Path;

/// Every test the timed run leaves out, by its libtest name.
const LONG_RUN: &[&str] = &[
    "corpus::every_hostile_case_ends_as_its_kind_in_both_runs",
    "meter::polls_and_peak_bytes_are_identical_across_repeated_runs",
    "meter::the_largest_results_are_written_within_half_the_hosts_budget",
    "corpus::full_size_programs_of_ordinary_shapes_compile_under_the_production_heap",
    "corpus::a_compile_past_the_heap_but_under_the_ceiling_ends_as_memory_limit",
    "ceiling::a_compile_past_the_ceiling_ends_the_process",
    "props::arbitrary_state_and_entry_give_a_classified_deterministic_outcome",
    "meter::the_review_loop_stops_one_poll_past_the_limit_every_time",
    "meter::a_second_run_after_many_kept_runtimes_reads_like_the_first",
    "meter::a_backstop_in_either_run_is_a_backstop_and_never_nondeterministic",
    "meter::without_a_cpu_backstop_no_clock_is_read",
    "stack::each_recorded_depth_is_what_a_program_observes",
    "stretch::a_charged_step_costs_about_as_much_as_a_step_of_bytecode",
    "stretch::each_uncounted_operation_stays_within_its_stated_time_between_polls",
];

/// The command in `scripts/long-tests.sh` that runs them, as the whole line.
const RUN_LINE: &str = "cargo test --manifest-path \"$ROOT_DIR/Cargo.toml\" --workspace --exclude vapor-view-peers --test engine --quiet -- --ignored";

/// The unit tests that need the engine's test probe (`src/engine_probe`) and that the
/// timed run leaves out, by their libtest names.
const LONG_RUN_PROBE: &[&str] = &[
    "engine_probe::allowlist::everything_a_program_can_reach_matches_the_reviewed_snapshot",
    "engine_probe::charges::a_few_built_ins_end_at_the_step_limit_on_long_operands",
    "engine_probe::charges::every_wrapped_built_in_ends_at_the_step_limit_on_long_operands",
    "engine_probe::charges::charges_are_the_same_whatever_the_threads_stack",
    "engine_probe::charges::total_charge_never_falls_as_an_operand_grows",
];

/// The command in `scripts/long-tests.sh` that runs those, as the whole line. The
/// filter matches only this crate's probe tests, so no other crate's ignored unit test
/// runs.
const PROBE_RUN_LINE: &str = "cargo test --manifest-path \"$ROOT_DIR/Cargo.toml\" --workspace --exclude vapor-view-peers --lib --quiet -- --ignored engine_probe::";

/// `module::name` for every test marked `#[ignore` in the `.rs` files of `dir`.
fn ignored_in(dir: &Path, module_of: impl Fn(&str) -> String) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut pending = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with(concat!("#[", "ignore")) {
                pending = true;
            } else if pending && let Some(rest) = line.strip_prefix("fn ") {
                let name = rest.split('(').next().unwrap_or_default();
                found.insert(format!("{}::{name}", module_of(&stem)));
                pending = false;
            }
        }
    }
    found
}

#[test]
fn every_test_left_out_of_the_timed_run_is_named_and_still_runs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let listed: BTreeSet<String> = LONG_RUN.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(listed.len(), LONG_RUN.len(), "a name is listed twice");
    let ignored = ignored_in(&root.join("tests/engine"), str::to_owned);
    assert_eq!(
        ignored, listed,
        "the ignored tests and LONG_RUN differ: name each ignored test there, and ignore each one named"
    );
    // Of the crate's own unit tests, only the probe tests run after the timed run.
    let unit = ignored_in(&root.join("src"), |_| "src".to_owned());
    assert!(unit.is_empty(), "{unit:?} would never run in CI");
    let probe: BTreeSet<String> = LONG_RUN_PROBE
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let ignored = ignored_in(&root.join("src/engine_probe"), |stem| {
        format!("engine_probe::{stem}")
    });
    assert_eq!(
        ignored, probe,
        "the ignored probe tests and LONG_RUN_PROBE differ: name each ignored test there, and ignore each one named"
    );
    let script = std::fs::read_to_string(root.join("../../scripts/long-tests.sh")).unwrap();
    assert!(
        script.lines().any(|line| line.trim() == RUN_LINE),
        "scripts/long-tests.sh no longer runs the engine's ignored tests ({RUN_LINE})"
    );
    assert!(
        script.lines().any(|line| line.trim() == PROBE_RUN_LINE),
        "scripts/long-tests.sh no longer runs the probe's ignored tests ({PROBE_RUN_LINE})"
    );
}
