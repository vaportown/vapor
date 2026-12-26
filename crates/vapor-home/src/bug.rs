// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local preview and the GitHub URL use the same text. Only build facts go in it.
use std::env::consts::{ARCH, OS};

pub const SECURITY_URL: &str = "https://github.com/vaportown/vapor/security/policy";

pub fn body() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        "<!-- Public issue. Leave out private text, paths, logs, and credentials. -->\n\
         Vapor {version} on {OS} ({ARCH})\n\n## Steps to reproduce\n\n1. \n\n## Expected\n\n\n## Actual\n\n"
    )
}
