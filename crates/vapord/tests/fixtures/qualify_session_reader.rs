// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The compiled CLI and the production TCP router, using only a disposable home and task.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use vapor_core::RoutingPolicy;
use vapor_proto::{AccountId, AdoptSessionRequest, HostId, ProviderKind, SessionId};
use vapord::http::serve_tcp_with_auth_and_shutdown;
use vapord::state::DaemonState;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let cli_path = PathBuf::from(args.next().expect("pass the compiled vapor CLI path"))
        .canonicalize()
        .unwrap();
    let helper =
        cli_path.with_file_name(format!("vapor-plugin-host{}", std::env::consts::EXE_SUFFIX));
    assert!(helper.is_file(), "the packaged network helper is required");
    if let Some(home) = args.next() {
        assert!(args.next().is_none());
        assert_eq!(Some(home.clone()), std::env::var_os("HOME"));
        assert_eq!(
            Path::new(&home).canonicalize().unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
        exercise(&cli_path);
    } else {
        // Isolate daemon discovery as well as the CLI's local fallback and telemetry.
        let home = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.env_clear();
        for key in ["SystemRoot", "WINDIR", "PATH"] {
            if let Some(value) = std::env::var_os(key) {
                child.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMPDIR",
            "TEMP",
            "TMP",
        ] {
            child.env(key, home.path());
        }
        let status = child
            .current_dir(home.path())
            .env("VAPOR_TELEMETRY_DISABLED", "1")
            .arg(cli_path)
            .arg(home.path())
            .status()
            .unwrap();
        assert!(status.success(), "isolated session reader fixture failed");
    }
}

// spec[verify ui.terminal.parity]
// No local token exists in the fixture. Every case stops before a request.
async fn check_history_profile(cli_path: &Path) {
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let preferred = profile.join("chosen home");
    let scoped = "requires the person's local client";
    let scoped_home = (!cfg!(windows)).then_some(&profile);
    let missing = "Could not read the daemon's local token at";
    for (home, extra, expected) in [
        (
            None,
            None,
            if cfg!(windows) {
                missing
            } else {
                "HOME is not set"
            },
        ),
        (Some(&preferred), None, missing),
        (scoped_home, Some(("VAPOR_SESSION_ID", "session")), scoped),
        (scoped_home, Some(("VAPOR_AUTH_TOKEN", "fixture")), scoped),
        (scoped_home, Some(("VAPOR_CLOUD_TOKEN", "fixture")), scoped),
    ] {
        let mut cli = tokio::process::Command::new(cli_path);
        cli.args(["history", "auto-summaries", "status"])
            .env_remove("HOME")
            .kill_on_drop(true);
        if let Some(home) = home {
            cli.env("HOME", home);
        }
        if let Some((key, value)) = extra {
            cli.env(key, value);
        }
        let output = tokio::time::timeout(Duration::from_secs(10), cli.output())
            .await
            .unwrap()
            .unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(error.contains(expected), "{error}");
        if expected == missing {
            let file = home
                .unwrap_or(&profile)
                .join(".local/share/vapor/local-token");
            assert!(error.contains(&file.display().to_string()), "{error}");
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn exercise(cli_path: &Path) {
    check_history_profile(cli_path).await;
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_host_id(HostId("reader-fixture-host".into()));
    let task = state
        .adopt_session(AdoptSessionRequest {
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("reader-fixture".into()),
            account_id: AccountId("fixture-account".into()),
            provider: ProviderKind::Codex,
            cwd: std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(serve_tcp_with_auth_and_shutdown(
        listener,
        state,
        Some("fixture-reader-bearer".into()),
        async {
            let _ = stopped.await;
        },
    ));
    for (token, authorized) in [
        (None, false),
        (Some("wrong-fixture-bearer"), false),
        (Some("fixture-reader-bearer"), true),
    ] {
        let mut cli = tokio::process::Command::new(cli_path);
        cli.arg("sessions")
            .env("VAPOR_DAEMON_URL", &url)
            .kill_on_drop(true);
        if let Some(token) = token {
            cli.env("VAPOR_AUTH_TOKEN", token);
        }
        let output = tokio::time::timeout(Duration::from_secs(10), cli.output())
            .await
            .unwrap()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.success(), authorized);
        assert_eq!(stdout.contains(&task.id), authorized, "{stdout}");
        if !authorized {
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("401"), "{stderr}");
        }
    }
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    println!(
        "Authenticated vapor sessions returned the fixture session; missing and incorrect bearers returned 401."
    );
}
