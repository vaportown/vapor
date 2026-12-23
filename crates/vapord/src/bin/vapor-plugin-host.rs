// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The helper that the old terminal starts: for its live feed, and for the TLS
//! connection to a host on another machine. It ships until the old terminal is gone.
//! It runs no plugins.
#[path = "workspace/relay_stream.rs"]
mod relay_stream;
#[path = "workspace/surface_session.rs"]
mod surface_session;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["--surface-session"] => surface_session::run(None),
        ["--surface-session", resource] => surface_session::run(Some(resource)),
        ["--relay-stream"] => relay_stream::run(),
        _ => Err("Vapor starts this program itself. Run vapor instead.".into()),
    }
}
