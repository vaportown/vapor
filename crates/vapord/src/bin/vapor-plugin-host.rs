// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Nothing starts this program. It ships because an installed Vapor from before 0.8 refuses
//! a release without it.

use std::process::ExitCode;

fn main() -> ExitCode {
    eprintln!("Vapor doesn't use this program. Run vapor instead.");
    ExitCode::FAILURE
}
