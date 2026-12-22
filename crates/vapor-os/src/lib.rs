// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The one place Vapor's host code asks the operating system a question.
//!
//! Every platform conditional the host needs lives in this crate, behind one portable
//! interface per module. `scripts/check-platform-cfg.py` counts the conditionals left in
//! other crates, and `platform-ledger.json` lets that count only fall.
//!
//! - [`host`]: the operating system's version and the administrator's managed settings.
//! - [`paths`]: the folders Vapor keeps its configuration, data, state, and caches in.
//! - [`peer`]: which local process is on the other end of a connection, and whose
//!   descendant it is.
//! - `presence` (feature `presence`): whether the person at the console is away, typing,
//!   on a call, sharing the screen, or watching video, as raw readings.
//! - [`terminal`]: the terminal a full-screen program draws in, the time on the wall, and a
//!   drawing thread's priority.
//! - [`terminal_input`]: waiting for keys and detecting a terminal hangup.
//! - [`private_file`]: files and folders only the person running Vapor can read.
//! - [`process`]: whether a process is alive and how old it is, process groups, waiting
//!   on a child's output, and the watchdog that ends a helper past its limits.
//! - `pty_handover` (feature `pty-handover`): handing a wrapped client's terminal to a
//!   newer copy of this program across `exec`.
//! - [`sandbox`]: confining a helper under a named profile before it runs.
//! - `secrets` (feature `secrets`): the connection store and the type that holds a
//!   secret in memory.
//! - [`update`]: the release target of this build, links swapped in one step, and
//!   replacing this process with a new program.
//!
//! A function that cannot answer on a platform says so (`None`, or an
//! [`std::io::ErrorKind::Unsupported`] error); it never guesses.

/// SQLite for this host, with the native library selected in this crate's manifest.
#[cfg(feature = "sqlite")]
pub use rusqlite;

/// SQLite can retain an unlinked DB on Unix. Check the open files against their paths
/// before a scoped reader discloses anything. Windows SQLite opens DBs without delete sharing.
#[cfg(feature = "sqlite")]
pub fn sqlite_files_current(
    conn: &rusqlite::Connection,
    schemas: &[&std::ffi::CStr],
) -> rusqlite::Result<bool> {
    #[cfg(unix)]
    if conn.path().is_some_and(|p| !p.is_empty()) {
        for schema in schemas {
            let mut moved = 0;
            conn.file_control(Some(*schema), rusqlite::FileControl::HasMoved(&mut moved))?;
            if moved != 0 {
                return Ok(false);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (conn, schemas);
    Ok(true)
}

#[cfg(feature = "paired-browser")]
pub mod browser_channel;
#[cfg(feature = "local-reply")]
pub mod codex;
pub mod command_output;
#[cfg(not(unix))]
pub mod console;
pub mod embedding_power;
pub mod host;
#[cfg(feature = "host-health")]
pub mod host_health;
pub mod import_file;
pub mod keep_awake;
#[cfg(feature = "local-reply")]
pub mod local_reply;
pub mod object_dir;
pub mod paths;
pub mod peer;
#[cfg(feature = "presence")]
pub mod presence;
pub mod private_file;
pub mod process;
#[cfg(feature = "pty-handover")]
pub mod pty_handover;
pub mod sandbox;
#[cfg(any(test, feature = "secrets"))]
pub mod secrets;
pub mod service;
pub mod terminal;
pub mod terminal_input;
pub mod unix_http;
pub mod update;
#[cfg(feature = "vapor-view")]
pub mod watch;

/// Runs a descriptor ownership fixture without other tests forking while it owns
/// a socket or a lock. A child can inherit both until exec closes its descriptors.
#[cfg(all(test, unix))]
fn isolated_ownership_test(fixture: impl FnOnce()) {
    const CHILD: &str = "VAPOR_OS_OWNERSHIP_TEST";
    const COMPLETED: i32 = 42;
    let thread = std::thread::current();
    let name = thread.name().expect("libtest names its test threads");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        fixture();
        std::process::exit(COMPLETED);
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env(CHILD, name)
        .output()
        .unwrap();
    // A libtest invocation matching zero tests exits successfully as well.
    assert_eq!(
        output.status.code(),
        Some(COMPLETED),
        "{name} did not complete: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The error every interface returns where this platform has no answer.
#[cfg_attr(unix, allow(dead_code))]
pub(crate) fn unsupported(what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("{what} is not supported on this platform"),
    )
}
