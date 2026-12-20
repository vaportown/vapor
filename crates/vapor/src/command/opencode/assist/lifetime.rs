// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::io::Write;

// This fixture runs in a disposable subprocess. Check both the direct
// parent and its expected pid before asking that subprocess to terminate.
fn interrupt_this_fixture() -> io::Result<()> {
    let status = Command::new("/bin/sh")
        .env_clear()
        .args(["-c", r#"[ "$PPID" = "$1" ] && kill -TERM "$1""#, "fixture"])
        .arg(std::process::id().to_string())
        .status()?;
    assert!(status.success());
    Ok(())
}

// Only the isolated test child installs a handler or receives a signal.
// Its desktop substitute never reads or runs the generated command.
#[tokio::test]
async fn terminal_stage_lifetime() {
    if !matches!(Platform::current(), Platform::MacOs | Platform::Linux) {
        return;
    }
    const CASE: &str = "VAPOR_TEST_TERMINAL_STAGE";
    let Ok(case) = std::env::var(CASE) else {
        // Compare with a fresh process's actual SIGTERM exit on this host.
        let mut control = tokio::process::Command::new("/bin/sh");
        control
            .env_clear()
            .args(["-c", "kill -TERM $$"])
            .kill_on_drop(true);
        let terminated = tokio::time::timeout(Duration::from_secs(6), control.status())
            .await
            .unwrap()
            .unwrap();
        assert!(terminated.code().is_none());
        for case in ["requested", "unknown", "interrupted", "after"] {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("project");
            fs::create_dir(&project).unwrap();
            fs::write(project.join("work"), b"unchanged").unwrap();
            let other = root.path().join("vapor-unrelated");
            fs::create_dir(&other).unwrap();
            fs::write(other.join(SCRIPT), b"unrelated").unwrap();

            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .env_clear()
                .env("HOME", root.path())
                .env("TMPDIR", root.path())
                .env(CASE, case)
                .current_dir(&project)
                .args([
                    "--exact",
                    "command::opencode::assist::lifetime::terminal_stage_lifetime",
                ])
                .kill_on_drop(true);
            let status = tokio::time::timeout(Duration::from_secs(6), child.status())
                .await
                .unwrap()
                .unwrap();
            if matches!(case, "interrupted" | "after") {
                assert_eq!(status, terminated);
            } else {
                assert!(status.success(), "{case}");
            }
            let stage = fs::read_to_string(root.path().join("stage")).unwrap();
            assert!(
                !root.path().join(stage).exists(),
                "{case} left its private stage"
            );
            assert_eq!(fs::read(project.join("work")).unwrap(), b"unchanged");
            assert_eq!(fs::read(other.join(SCRIPT)).unwrap(), b"unrelated");
        }
        return;
    };
    let project = std::env::current_dir().unwrap();
    let base = project.parent().unwrap();
    assert_eq!(
        Path::new(&std::env::var_os("TMPDIR").unwrap())
            .canonicalize()
            .unwrap(),
        base
    );
    let ready = matches!(case.as_str(), "requested" | "after");
    let status = present_in(base, Page::Local, project_id(&project).unwrap(), |script| {
        let stage = script.parent().unwrap();
        assert!(script.is_file());
        assert!(stage.join("client").is_symlink());
        assert_eq!(stage.join("project").canonicalize()?, project);
        fs::File::create_new(base.join("stage"))?
            .write_all(stage.file_name().unwrap().as_encoded_bytes())?;
        if ready {
            fs::create_dir(stage.join("ready"))?;
        }
        let child = Command::new("/bin/sh")
            .env_clear()
            .args([
                "-c",
                if case == "unknown" {
                    "exit 1"
                } else {
                    "exit 0"
                },
            ])
            .spawn()?;
        if case == "interrupted" {
            interrupt_this_fixture()?;
        }
        Ok(child)
    })
    .unwrap();
    assert_eq!(
        status,
        if ready {
            Status::Requested
        } else {
            Status::Unconfirmed
        }
    );
    if case == "after" {
        interrupt_this_fixture().unwrap();
        panic!("SIGTERM ignored after the handoff");
    }
}
