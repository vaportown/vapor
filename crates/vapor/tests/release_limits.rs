// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep the programs shipped together available for the lifetime of a session.

#[cfg(unix)]
#[test]
fn a_wrapper_keeps_its_helpers_until_the_session_ends() {
    use std::path::Path;
    use std::process::Command;

    let source = Path::new(env!("CARGO_BIN_EXE_vapor"));
    let home = tempfile::tempdir_in(source.parent().unwrap()).unwrap();
    let data = home.path().join(".local/share/vapor");
    let release = data.join("versions").join(env!("CARGO_PKG_VERSION"));
    let next = data.join("versions/next");
    for dir in [&release, &next] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::hard_link(source, dir.join("vapor")).unwrap();
    }
    let current = data.join("current");
    std::os::unix::fs::symlink(&release, &current).unwrap();
    let cli = current.join("vapor");
    vapor_test_support::write_executable(
        next.join("vapor-plugin-host"),
        "#!/bin/sh\nexit 1\n",
        0o755,
    );
    // Interrupt launch in the sibling transport before any network or provider access.
    vapor_test_support::write_executable(
        release.join("vapor-plugin-host"),
        r#"#!/bin/sh
cd -P "${0%/*}" || exit 1
test -f ".running.$PPID" || exit 1
if test -f called; then
    : > reported
else
    : > called
    /bin/ln -sfn versions/next ../../current
fi
exit 1
"#,
        0o755,
    );
    let child = Command::new(cli)
        .args(["codex", "--session", "example"])
        .env_clear()
        .env("HOME", home.path())
        .env("DO_NOT_TRACK", "1")
        .env("VAPOR_DAEMON_URL", "https://127.0.0.1:1")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let marker = release.join(format!(".running.{}", child.id()));
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(release.join("called").exists(), "{output:?}");
    assert_eq!(
        current.canonicalize().unwrap(),
        next.canonicalize().unwrap()
    );
    // Reporting the failed launch must use the same transport, even after an update.
    assert!(release.join("reported").exists(), "{output:?}");
    assert!(!marker.exists());
}
