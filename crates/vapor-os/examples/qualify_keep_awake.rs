// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A private, short-lived process for inspecting the OS request from another process.
use std::io::{self, BufRead, Write};
use vapor_os::keep_awake::IdleInhibitor;

fn main() -> io::Result<()> {
    let mut guard = IdleInhibitor::acquire()?;
    if !guard.is_held() {
        return Err(io::Error::other("idle request immediately lost"));
    }
    println!("held");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(())
}
