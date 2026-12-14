// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Release archive limits and the lifetime of the programs shipped together.

use std::collections::BTreeSet;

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

#[test]
fn release_table_matches_the_enforced_limits() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../budgets.json")).unwrap();
    let guide = include_str!("../../../docs/mission-delivery.md");
    let labels = [
        ("x86_64-unknown-linux-gnu", "Linux x86-64 (GNU)"),
        ("x86_64-unknown-linux-musl", "Linux x86-64 (musl)"),
        ("aarch64-unknown-linux-musl", "Linux ARM64 (musl)"),
        ("aarch64-apple-darwin", "Apple silicon Mac"),
    ];
    let targets = config["releaseTargets"].as_object().unwrap();
    assert_eq!(targets.len(), labels.len(), "name each release target");
    let expected: BTreeSet<_> = labels
        .map(|(target, label)| {
            let image = targets[target]["imageMiB"].as_f64().unwrap();
            let total = targets[target]["executablesMiB"].as_f64().unwrap();
            format!("| {label} | {image} | {total} |")
        })
        .into_iter()
        .collect();

    let header = "| Release target | Runtime (MiB) | Runtime and plugin host (MiB) |";
    let mut table = guide.lines().skip_while(|line| *line != header);
    assert_eq!(table.next(), Some(header));
    let rows: Vec<_> = table
        .skip(1)
        .take_while(|line| line.starts_with('|'))
        .collect();
    assert_eq!(rows.len(), labels.len());
    assert_eq!(
        rows.into_iter().map(str::to_owned).collect::<BTreeSet<_>>(),
        expected
    );

    let trail = config["trailExecutableMiB"].as_f64().unwrap();
    assert!(guide.contains(&format!("Trail's separate {trail} MiB limit")));
}
