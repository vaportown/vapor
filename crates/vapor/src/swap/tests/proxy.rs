// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Use the same terminal client and account on both sides of a managed launch.
use super::*;

#[test]
fn codex_task_proxy_matches_the_shell_after_an_explicit_save() {
    const CHILD: &str = "VAPOR_TEST_PANE_NETWORK";
    let Some(mode) = std::env::var_os(CHILD) else {
        let tmp = tempfile::tempdir().unwrap();
        for mode in ["direct", "shell", "mission", "interactive", "clear"] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.env_clear()
                .env(CHILD, mode)
                .env("HOME", tmp.path())
                .env("TMPDIR", tmp.path())
                .env("PATH", "/usr/bin:/bin")
                .env("DO_NOT_TRACK", "1");
            if mode == "shell" {
                cmd.env("HTTPS_PROXY", "http://proxy.invalid:8123")
                    .env("no_proxy", "localhost,internal.invalid");
            }
            let out = cmd
                .args([
                    "--exact",
                    "swap::tests::proxy::codex_task_proxy_matches_the_shell_after_an_explicit_save",
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{mode:?} {out:?}"
            );
        }
        return;
    };
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    use vapor_providers::proxy::{Action, configure};
    if mode == "shell" {
        configure(&home, Action::Save).unwrap();
    } else if mode == "clear" {
        configure(&home, Action::Clear).unwrap();
    }
    let path = home.join("stand-in");
    vapor_test_support::write_executable(
        &path,
        r#"#!/bin/sh
if [ "$HTTPS_PROXY" = http://proxy.invalid:8123 ] && [ "$no_proxy" = localhost,internal.invalid ]; then
  echo via-proxy
elif [ -z "$HTTPS_PROXY$no_proxy" ]; then
  echo direct-connection
else
  echo incomplete
fi
"#,
        0o700,
    );
    let account = codex_account("codex:example", "codex:example", &home, false);
    let mut spec = SpawnSpec {
        program: path.to_string_lossy().into_owned(),
        argv: Vec::new(),
        env: Vec::new(),
        cwd: home.to_string_lossy().into_owned(),
        initial_prompt_via_queue: false,
    };
    let program = SessionProgram::prepare(&account, &mut spec).unwrap();
    let mut pty = LivePty::spawn(
        &spec,
        program,
        account,
        TermSize { rows: 24, cols: 80 },
        ClientIdentity {
            session: "launch",
            daemon_task: mode != "interactive" && mode != "shell",
            ..Default::default()
        },
    )
    .unwrap();
    let mut wire = Vec::new();
    while let PtyEvent::Output(chunk) = pty.rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        wire.extend(chunk);
    }
    pty.kill_and_reap();
    let expected = if mode == "shell" || mode == "mission" {
        "via-proxy"
    } else {
        "direct-connection"
    };
    assert_eq!(String::from_utf8_lossy(&wire).trim(), expected);
    assert!(spec.env.is_empty() && spec.argv.is_empty());
}
