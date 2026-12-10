// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The compile ceiling ends the process. Run in a child, which must abort before the
//! run returns.

use vapor_program::{
    Engine, Function, Limits, MAX_SOURCE_BYTES, MIN_COMPILE_CEILING_BYTES, Request,
};

use super::PLAIN_INPUT;

/// Past the compile ceiling the process ends: it never refuses inside the compiler and
/// never returns. The child compiles regular expressions with a large compiled size,
/// which need far more than the smallest ceiling; they use much memory and nothing else.
#[cfg(unix)]
#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn a_compile_past_the_ceiling_ends_the_process() {
    const CHILD: &str = "VAPOR_PROGRAM_COMPILE_CEILING_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let limits = Limits::SCALED
            .with_compile_ceiling_bytes(MIN_COMPILE_CEILING_BYTES)
            .unwrap();
        let unit = "/\\p{L}/ui;\n";
        let source = unit.repeat(MAX_SOURCE_BYTES / unit.len());
        let run = Engine::new(limits).run_once(&Request {
            source: &source,
            function: Function::Step,
            input: PLAIN_INPUT,
        });
        // A code of its own, so a child that returned cannot pass.
        eprintln!("returned {:?}", run.summary());
        std::process::exit(42);
    }
    // Through `sh`, only to turn off a core file for the abort; `exec` keeps the signal.
    let out = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "ulimit -c 0; exec \"$0\" \"$@\"",
            &std::env::current_exe().unwrap().to_string_lossy(),
            "--exact",
            "ceiling::a_compile_past_the_ceiling_ends_the_process",
            "--include-ignored",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Ended by a signal (the abort), not by an exit code.
    assert_eq!(out.status.code(), None, "{stderr}");
    assert!(
        stderr.contains(&format!(
            "past the compile ceiling of {MIN_COMPILE_CEILING_BYTES}; ending the process"
        )),
        "{stderr}"
    );
}
