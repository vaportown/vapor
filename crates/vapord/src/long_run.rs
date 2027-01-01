// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Unit tests the timed run leaves out, as libtest leaves out an ignored test. Each one
//! waits on something outside the daemon's own code: a script runtime it starts, a timeout
//! or a poll on processes it starts, or this test binary run again as a child. After the
//! timed run, the same required CI job runs the Git observer alone and the remaining
//! tests together. Both commands in `scripts/long-tests.sh` use `--ignored --exact`.
//!
//! The guard below fails while an ignored test is missing, a name has no ignored
//! test, or the script no longer runs either list (the command must be the
//! whole line, so nothing can make its failure pass).
//!
//! Linux and macOS share both lists. A test ignored on one system only would need a
//! separate command and a `cfg` on its part of this guard.

use std::collections::BTreeSet;
use std::path::Path;

/// Select the same libraries as the timed run. Exact names keep other
/// libraries' ignored tests out.
const RUN: &str = r#"cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --lib --quiet -- --ignored --exact"#;

/// These need an installed Rex, a signed-in client, or a local model outside CI.
const BY_HAND: &[&str] = &[
    "missions::desk::tests::a_real_client_takes_a_turn",
    "prompt_history::automatic::opencode::question_model::tests::bench_glimmer",
    "rex_link::tests::two_hundred_jumps_on_a_rex_server",
];

/// Each list must have its own invocation. A trailing `|| true` would hide a failure.
fn listed(script: &str, group: &str) -> Vec<String> {
    let start = format!("{group}=(");
    let command = format!(r#"{RUN} "${{{group}[@]}}""#);
    assert_eq!(
        script.lines().filter(|line| line.trim() == command).count(),
        1,
        "expected one complete line in scripts/long-tests.sh for {command}"
    );
    script
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != start)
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
    let mut names = listed(&script, "VAPORD_LONG_RUN");
    assert!(
        !names.is_empty(),
        "VAPORD_LONG_RUN is missing from the script"
    );
    let probe = listed(&script, "VAPORD_GIT_PROBE");
    assert_eq!(
        probe,
        [
            "missions::observe::tests::git_uses_only_project_refs_and_never_treats_a_ref_as_an_option"
        ]
    );
    names.extend(probe);
    let unique: BTreeSet<String> = names.iter().cloned().collect();
    assert_eq!(unique.len(), names.len(), "a name is listed twice");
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
        "name each ignored test in exactly one test group and ignore each test named"
    );
}
