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
//! - [`private_file`]: files and folders only the person running Vapor can read.
//! - [`process`]: whether a process is alive and how old it is, process groups, waiting
//!   on a child's output, and the watchdog that ends a helper past its limits.
//! - [`sandbox`]: confining a helper under a named profile before it runs.
//! - `secrets` (feature `secrets`): the connection store and the type that holds a
//!   secret in memory.
//! - [`update`]: the release target of this build, links swapped in one step, and
//!   replacing this process with a new program.
//!
//! A function that cannot answer on a platform says so (`None`, or an
//! [`std::io::ErrorKind::Unsupported`] error); it never guesses.

pub mod host;
pub mod paths;
pub mod peer;
pub mod private_file;
pub mod process;
pub mod sandbox;
#[cfg(any(test, feature = "secrets"))]
pub mod secrets;
pub mod update;

/// The error every interface returns where this platform has no answer.
#[cfg_attr(unix, allow(dead_code))]
pub(crate) fn unsupported(what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("{what} is not supported on this platform"),
    )
}
