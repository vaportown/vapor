// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Tests the timed run leaves out, as libtest leaves out an ignored test. Each one spends
//! most of its time on other processes or on real rename pauses, not on the daemon's own
//! code. They run after the timed run, in the same required CI job (`scripts/long-tests.sh`,
//! with `--ignored`).
//!
//! The guard below fails while an ignored test is missing from [`LONG_RUN`], a name there
//! has no ignored test, or `scripts/long-tests.sh` no longer runs them (the
//! command must be the whole line, so nothing can make its failure pass).

use std::collections::BTreeSet;
use std::path::Path;

/// Every test of this binary the timed run leaves out, by its libtest name.
const LONG_RUN: &[&str] = &[
    "account_fixture_rejects_an_external_home_before_writing",
    "import_accounts_is_insert_only_and_preserves_existing_state",
    "reviewed_sessions::packaged_reader_finds_a_moved_row_and_withholds_a_retired_revision",
    "the_first_terminal_topic_names_the_session_and_its_pane",
];

/// The command in `scripts/long-tests.sh` that runs them, as the whole line.
const RUN_LINE: &str = "cargo test --manifest-path \"$ROOT_DIR/Cargo.toml\" --workspace --exclude vapor-view-peers --test daemon_api --quiet -- --ignored";

/// The ignored tests of the running test binary, as libtest lists them.
fn ignored_tests() -> BTreeSet<String> {
    let listed = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--list", "--ignored"])
        .output()
        .unwrap();
    assert!(listed.status.success());
    String::from_utf8(listed.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_test_left_out_of_the_timed_run_is_named_and_still_runs() {
    let listed: BTreeSet<String> = LONG_RUN.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(listed.len(), LONG_RUN.len(), "a name is listed twice");
    assert_eq!(
        ignored_tests(),
        listed,
        "the ignored tests and LONG_RUN differ: name each ignored test there, and ignore each one named"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = std::fs::read_to_string(root.join("../../scripts/long-tests.sh")).unwrap();
    assert!(
        script.lines().any(|line| line.trim() == RUN_LINE),
        "scripts/long-tests.sh no longer runs daemon_api's ignored tests ({RUN_LINE})"
    );
}
