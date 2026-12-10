// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The release image is installed under two names. Both use the same entry
//! points as their standalone Cargo binaries. Plugin code runs in its own executable.

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let invoked = std::env::args_os().next();
    match invoked
        .as_deref()
        .and_then(|name| Path::new(name).file_name())
        .and_then(|name| name.to_str())
    {
        Some("vapor") => vapor::run_from_env(),
        Some("vapord") => vapord::run_from_env(),
        _ => {
            eprintln!("Install this executable as vapor or vapord.");
            ExitCode::from(2)
        }
    }
}
