// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Unit tests the timed run leaves out, as libtest leaves out an ignored test. Each one
//! waits on something outside the daemon's own code: a script runtime it starts, a timeout
//! or a poll on processes it starts, or this test binary run again as a child. They run
//! after the timed run, in the same required CI job: `scripts/long-tests.sh` names them in
//! `VAPORD_LONG_RUN` and runs them with `--ignored --exact`.
//!
//! The guard below fails while an ignored test is missing from that list, a name there
//! has no ignored test, or the script no longer runs the list (the command must be the
//! whole line, so nothing can make its failure pass).
//!
//! One list serves Linux and macOS, so it can hold only tests both have. A test ignored on
//! one system only would fail this guard on the other whether it is listed or not; none
//! exists today. Adding one needs a second list for that system, with its own command in
//! the script and a `cfg` on its half of this guard.

use std::collections::BTreeSet;
use std::path::Path;

/// The command in `scripts/long-tests.sh` that runs the list, as the whole line. It selects
/// the libraries of the run before it, so nothing is built again; the exact names keep the
/// other libraries' ignored tests out.
const RUN_LINE: &str = "cargo test --manifest-path \"$ROOT_DIR/Cargo.toml\" \"${tested[@]}\" --lib --quiet -- --ignored --exact \"${VAPORD_LONG_RUN[@]}\"";

/// These need an installed Rex, a signed-in client, or a local model outside CI.
const BY_HAND: &[&str] = &[
    "missions::desk::tests::a_real_client_takes_a_turn",
    "prompt_history::automatic::opencode::question_model::tests::bench_glimmer",
    "rex_link::tests::two_hundred_jumps_on_a_rex_server",
];

/// The names between `VAPORD_LONG_RUN=(` and `)` in the script.
fn listed(script: &str) -> Vec<String> {
    script
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "VAPORD_LONG_RUN=(")
        .skip(1)
        .take_while(|line| *line != ")")
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_unit_test_left_out_of_the_timed_run_is_named_and_still_runs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = std::fs::read_to_string(root.join("../../scripts/long-tests.sh")).unwrap();
    let names = listed(&script);
    let unique: BTreeSet<String> = names.iter().cloned().collect();
    assert!(
        !names.is_empty(),
        "VAPORD_LONG_RUN is missing from the script"
    );
    assert_eq!(unique.len(), names.len(), "a name is listed twice");
    assert!(
        script.lines().any(|line| line.trim() == RUN_LINE),
        "scripts/long-tests.sh no longer runs VAPORD_LONG_RUN ({RUN_LINE})"
    );
    let listed_out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--list", "--ignored"])
        .output()
        .unwrap();
    assert!(listed_out.status.success());
    let ignored: BTreeSet<String> = String::from_utf8(listed_out.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_owned)
        .collect();
    let mut expected = unique;
    expected.extend(BY_HAND.iter().map(|name| (*name).to_owned()));
    assert_eq!(
        ignored, expected,
        "the ignored unit tests and VAPORD_LONG_RUN differ: name each ignored test there, and ignore each one named"
    );
}
