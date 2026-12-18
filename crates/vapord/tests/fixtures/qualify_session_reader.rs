// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The compiled CLI and the production TCP router, using only a disposable home and task.

mod mixed_reply;
mod wrapped_reply;

use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use vapor_core::RoutingPolicy;
use vapor_proto::{AccountId, AdoptSessionRequest, HostId, ProviderKind, SessionId};
use vapord::http::serve_tcp_with_auth_and_shutdown;
use vapord::state::DaemonState;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if wrapped_reply::provider().await {
        return;
    }
    let mut args = std::env::args_os().skip(1).peekable();
    let cli_path = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let binaries = std::env::var_os("VAPOR_TERMINAL_BINARIES")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("target/debug"));
            binaries.join(format!("vapor{}", std::env::consts::EXE_SUFFIX))
        })
        .canonicalize()
        .expect("build vapor and vapor-plugin-host or pass a staged CLI");
    let helper =
        cli_path.with_file_name(format!("vapor-plugin-host{}", std::env::consts::EXE_SUFFIX));
    assert!(helper.is_file(), "the packaged network helper is required");
    if args.next_if(|arg| arg == "--profile-wrapper").is_some() {
        assert!(args.next().is_none());
        exercise_terminal(&cli_path, "http://127.0.0.1:7845", Terminal::Wrapper);
        println!(
            "The packaged wrapper renewed a session link, rejected another session, and delivered Unicode and a key at 48 columns."
        );
        return;
    }
    let native = args.next_if(|arg| arg == "--native-mixed").is_some();
    let mixed = native || args.next_if(|arg| arg == "--mixed-reply").is_some();
    if let Some(home) = args.next() {
        assert!(args.next().is_none());
        assert_eq!(Some(home.clone()), std::env::var_os("HOME"));
        assert_eq!(
            Path::new(&home).canonicalize().unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
        if mixed {
            assert_eq!(
                std::fs::read_to_string(".isolated-terminal-test").unwrap(),
                "mixed"
            );
        }
        exercise(&cli_path).await;
        if mixed {
            mixed_reply::exercise(&cli_path, native).await;
        }
    } else {
        // Isolate daemon discovery as well as the CLI's local fallback and telemetry.
        let home = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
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
        child
            .kill_on_drop(true)
            .current_dir(home.path())
            .env("VAPOR_TELEMETRY_DISABLED", "1")
            .arg(cli_path);
        if mixed {
            std::fs::write(home.path().join(".isolated-terminal-test"), "mixed").unwrap();
            child.arg(if native {
                "--native-mixed"
            } else {
                "--mixed-reply"
            });
        }
        child.arg(home.path());
        let status = tokio::time::timeout(Duration::from_secs(120), child.status())
            .await
            .expect("terminal qualification timed out")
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
    let binary = cli_path.to_path_buf();
    tokio::task::spawn_blocking(move || exercise_terminal(&binary, &url, Terminal::Reader))
        .await
        .unwrap();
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

#[derive(PartialEq)]
enum Terminal {
    Reader,
    Mixed,
    Wrapper,
}

// spec[ref ui.terminal.parity]
// spec[verify platform.launch.mvp]
// Native PTYs catch platform input and raw-mode failures that rendering
// to an in-memory buffer cannot detect. The parent clears the environment
// and points profile folders at a temporary directory.
fn exercise_terminal(binary: &Path, url: &str, case: Terminal) {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::Instant;

    let wide = PtySize {
        rows: 30,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system().openpty(wide).unwrap();
    let mut command = CommandBuilder::new(binary);
    command.cwd(std::env::current_dir().unwrap());
    command.env_clear();
    for (key, value) in std::env::vars_os() {
        command.env(key, value);
    }
    command.env("TERM", "xterm-256color");
    command.env("VAPOR_DAEMON_URL", url);
    if case == Terminal::Wrapper {
        wrapped_reply::configure(&mut command, binary);
    } else {
        command.args(["tui", "--no-graphics"]);
        if case == Terminal::Reader {
            command.env("VAPOR_AUTH_TOKEN", "fixture-reader-bearer");
        }
    }
    let mut input = pair.master.take_writer().unwrap();
    let mut output = pair.master.try_clone_reader().unwrap();
    let (send, receive) = mpsc::sync_channel(16);
    let (closed, done) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = [0; 8192];
        let mut watching = true;
        while let Ok(n) = output.read(&mut bytes) {
            if n == 0 {
                break;
            }
            // ConPTY can wait for its final output during close. Drain the
            // rest of the stream even after a failed assertion ends the read.
            if watching {
                watching = send.send(bytes[..n].to_vec()).is_ok();
            }
        }
        let _ = closed.send(());
    });
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let deadline = Instant::now() + Duration::from_secs(20);
    let wait_for = |input: &mut dyn Write, expected: &str| {
        let mut recent = Vec::new();
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let Ok(bytes) = receive.recv_timeout(remaining) else {
                break;
            };
            recent.extend(bytes);
            // portable-pty starts ConPTY with INHERIT_CURSOR. A terminal
            // must answer its position request before the child can paint.
            if !answer_cursor(&mut recent, input) {
                return false;
            }
            if recent
                .windows(expected.len())
                .any(|text| text == expected.as_bytes())
            {
                return true;
            }
            let consumed = recent.len().saturating_sub(512);
            recent.drain(..consumed);
        }
        if case != Terminal::Wrapper {
            eprintln!(
                "Last bytes from the isolated terminal: {:?}",
                String::from_utf8_lossy(&recent)
            );
        }
        false
    };
    let result = (|| -> Result<(), &'static str> {
        if case == Terminal::Wrapper {
            if !wait_for(&mut input, wrapped_reply::REPLY) {
                return Err("No Unicode reply from the enrolled session");
            }
            pair.master
                .resize(PtySize { cols: 48, ..wide })
                .map_err(|_| "resize wrapper")?;
            if !wait_for(&mut input, wrapped_reply::NARROW) {
                return Err("The resize did not reach the client");
            }
            // ConPTY must forward one unbuffered key without an Enter.
            let key: &[u8] = if cfg!(windows) { b"k" } else { b"k\r" };
            input
                .write_all(key)
                .and_then(|()| input.flush())
                .map_err(|_| "send key")?;
            if !wait_for(&mut input, wrapped_reply::TYPED) {
                return Err("The key did not reach the client");
            }
        } else if case == Terminal::Mixed {
            mixed_reply::read(&*pair.master, &mut input, &receive, deadline)?;
            input.write_all(b"q").map_err(|_| "quit chapters")?;
        } else {
            // The terminal opens on Sessions. ConPTY can deliver the entire
            // first frame, including the header and reader, in one read.
            if !wait_for(&mut input, "Session detail") {
                return Err("The session reader did not appear in a wide terminal");
            }
            pair.master
                .resize(PtySize { cols: 48, ..wide })
                .map_err(|_| "resize terminal")?;
            if pair
                .master
                .get_size()
                .map_err(|_| "read terminal size")?
                .cols
                != 48
            {
                return Err("The terminal did not shrink to 48 columns");
            }
            // A resize acknowledgement only reports the PTY dimensions. Wait
            // for the compact-only Enter shortcut before sending the next key.
            // The key and its "detail" label have different terminal styles.
            if !wait_for(&mut input, "Enter") {
                return Err("The compact session shortcuts did not appear");
            }
            input.write_all(b"/").map_err(|_| "start search")?;
            if !wait_for(&mut input, "Search sessions") {
                return Err("The compact terminal did not enter search");
            }
            input
                .write_all(b"\rq")
                .map_err(|_| "finish search and quit")?;
        }
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().map_err(|_| "read terminal exit status")? {
                return if status.success() {
                    Ok(())
                } else {
                    Err("The terminal exited unsuccessfully")
                };
            }
            let _ = receive.recv_timeout(Duration::from_millis(25));
        }
        Err("The terminal did not quit")
    })();
    drop(receive);
    drop(input);
    if result.is_err() {
        let _ = child.kill();
    }
    drop(pair.master);
    done.recv_timeout(Duration::from_secs(5))
        .expect("terminal output did not close");
    result.expect("terminal interaction failed");
    if case == Terminal::Reader {
        println!(
            "The packaged terminal opened a session reader, entered search at 48 columns, and quit."
        );
    }
}

fn answer_cursor(recent: &mut [u8], input: &mut dyn std::io::Write) -> bool {
    const REQUEST: &[u8] = b"\x1b[6n";
    while let Some(start) = recent.windows(REQUEST.len()).position(|w| w == REQUEST) {
        if input
            .write_all(b"\x1b[1;1R")
            .and_then(|_| input.flush())
            .is_err()
        {
            return false;
        }
        recent[start] = 0;
    }
    true
}

#[test]
fn respond_once_to_a_fragmented_cursor_request() {
    let mut response = Vec::new();
    let mut frame = b"\x1b[6".to_vec();
    assert!(answer_cursor(&mut frame, &mut response));
    assert!(response.is_empty());
    frame.extend_from_slice(b"nSession detail");
    assert!(answer_cursor(&mut frame, &mut response));
    assert!(answer_cursor(&mut frame, &mut response));
    assert_eq!(response, b"\x1b[1;1R");
    assert!(frame.ends_with(b"Session detail"));
}
