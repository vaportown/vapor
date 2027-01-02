// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A local person saves the route once. A fresh process sees names only.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn proxy(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vapor"));
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("DO_NOT_TRACK", "1")
        .args(["daemon", "proxy"]);
    cmd
}

// [usage.actions]
#[test]
fn settings_are_private_opt_in_and_reversible_without_restarting_a_service() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let file = home.join(".config/vapor/managed-proxy.json");
    let show = || {
        let o = proxy(home).output().unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    };
    let before = show();
    assert!(before.contains("No saved proxy") && !file.exists());
    let ok = proxy(home)
        .env("https_proxy", "http://service.invalid:8123")
        .env("NO_PROXY", "localhost,.excluded.invalid,127.0.0.1")
        .env("UNRELATED", "leave out")
        .arg("--save")
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let saved = fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("UNRELATED") && !saved.contains("leave out"));
    let names = show();
    assert!(names.contains("NO_PROXY") && names.contains("https_proxy"));
    assert_eq!(ok.stdout.as_slice(), names.as_bytes());
    assert!(!names.contains("invalid") && !format!("{ok:?}").contains("invalid"));

    for key in [
        "VAPOR_SESSION_ID",
        "VAPOR_TASK_ID",
        "VAPOR_ACCOUNT_ID",
        "VAPOR_AUTH_TOKEN",
    ] {
        for action in ["--save", "--clear"] {
            let out = proxy(home)
                .env(key, "test")
                .env("http_proxy", "http://other.invalid")
                .arg(action)
                .output()
                .unwrap();
            assert!(!out.status.success(), "{key} {action}");
        }
    }
    for args in [
        &["--save"][..],
        &["--save", "--clear"],
        &["--clear", "must-not-echo.invalid"],
    ] {
        let out = proxy(home)
            .env("HTTP_PROXY", "http://name:example@must-not-echo.invalid")
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!format!("{out:?}").contains("must-not-echo"));
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), saved);
    for _ in 0..2 {
        let out = proxy(home).arg("--clear").output().unwrap();
        assert!(out.status.success() && !file.exists(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), before);
        assert_eq!(show(), before);
    }
}

// [usage.actions] Each writer confirms its own edit even if another writer
// replaces it before the CLI prints its answer.
#[test]
fn simultaneous_edits_each_confirm_their_own_names() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let names = ["HTTP_PROXY", "https_proxy", "ALL_PROXY", "http_proxy"];
    std::thread::scope(|scope| {
        for key in names {
            scope.spawn(move || {
                let out = proxy(home)
                    .env(key, "http://service.invalid:8123")
                    .arg("--save")
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{out:?}");
                let words = String::from_utf8(out.stdout).unwrap();
                assert!(words.contains(key) && !words.contains("invalid"));
                assert!(!names.iter().any(|&k| k != key && words.contains(k)));
            });
        }
        let out = proxy(home).arg("--clear").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("No saved proxy")
        );
    });
}
