// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// Run under the same sibling-helper layout as a released daemon. Cargo can place an
// integration executable in deps/ or build/<crate>/<hash>/out, depending on the toolchain.
#[allow(dead_code)]
pub fn rerun_in_installed_layout(test: &str) -> bool {
    rerun_tests_in_installed_layout(&[test])
}

/// Whether this test binary runs in the installed layout, as `vapord` beside its
/// helper.
#[allow(dead_code)]
pub fn in_installed_layout() -> bool {
    let exe = std::env::current_exe().unwrap();
    exe.file_name().and_then(|name| name.to_str()) == Some("vapord")
}

/// Runs `tests` in one copy of this binary in the installed layout, so tests that
/// need it share one process. Returns `false` inside that copy.
#[allow(dead_code)]
pub fn rerun_tests_in_installed_layout(tests: &[&str]) -> bool {
    if in_installed_layout() {
        return false;
    }
    if let Err(failed) = installed_copy(tests) {
        panic!("{failed}");
    }
    true
}

/// Runs `tests` in one copy of this binary in the installed layout and fails
/// unless each of them ran there and passed. The error holds the copy's output.
#[allow(dead_code)]
pub fn installed_copy(tests: &[&str]) -> Result<(), String> {
    let exe = std::env::current_exe().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "vapor-installed-test-{}-{}",
        std::process::id(),
        tests[0].replace("::", "-")
    ));
    std::fs::create_dir(&dir).unwrap();
    let installed = dir.join("vapord");
    let helper = std::path::Path::new(env!("CARGO_BIN_EXE_vapor-plugin-host"));
    for (source, target) in [
        (exe.as_path(), installed.clone()),
        (helper, dir.join("vapor-plugin-host")),
    ] {
        if std::fs::hard_link(source, &target).is_err() {
            vapor_test_support::copy_executable(source, target);
        }
    }
    // Those tests are ignored, so the copy names ignored tests too.
    let output = std::process::Command::new(installed)
        .args(["--exact", "--include-ignored"])
        .args(tests)
        .output()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let missing: Vec<&&str> = tests
        .iter()
        .filter(|test| !stdout.contains(&format!("test {test} ... ok")))
        .collect();
    if output.status.success() && missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the installed copy did not run and pass {missing:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    ))
}
