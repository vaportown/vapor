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
    let exe = std::env::current_exe().unwrap();
    if in_installed_layout() {
        return false;
    }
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
            std::fs::copy(source, target).unwrap();
        }
    }
    let status = std::process::Command::new(installed)
        .arg("--exact")
        .args(tests)
        .arg("--nocapture")
        .status()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(status.success(), "installed page fixture failed");
    true
}
