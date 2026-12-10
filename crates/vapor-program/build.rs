// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Passes two facts about the build to the build id, and nothing else.
//!
//! - This crate's optimisation level: Cargo gives a build script its package's level in
//!   `OPT_LEVEL`, and there is no `cfg` for it.
//! - A hash of the C compiler the engine's sources are built with. The engine's C is
//!   built by the `cc` crate, so this script asks the same crate which compiler and flags
//!   it would use: the variables it reads (`CC` and `CFLAGS` in every form it knows, with
//!   or without the target triple) and its wrapper rules are exactly the C build's. The
//!   script hashes that compiler, its `--version` line, its flags and its environment,
//!   and passes on only the 12-character hash: no path or flag reaches the binary.
//!
//! `cc` prints `rerun-if-env-changed` for every variable it reads, so the hash cannot go
//! stale when the engine's C is rebuilt.

use std::env;
use std::fmt::Write as _;
use std::process::Command;

fn main() {
    let level = env::var("OPT_LEVEL").unwrap_or_else(|_| "unknown".to_owned());
    println!("cargo:rustc-env=VAPOR_PROGRAM_OPT_LEVEL={level}");
    println!("cargo:rerun-if-changed=build.rs");

    let mut identity = String::new();
    match cc::Build::new().try_get_compiler() {
        Ok(tool) => {
            let version = Command::new(tool.path())
                .arg("--version")
                .output()
                .ok()
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .and_then(|text| text.lines().next().map(str::to_owned))
                .unwrap_or_default();
            let _ = writeln!(identity, "{}\n{version}", tool.path().display());
            for arg in tool.args() {
                let _ = writeln!(identity, "{}", arg.to_string_lossy());
            }
            for (name, value) in tool.get_envs() {
                let _ = writeln!(
                    identity,
                    "{}={}",
                    name.to_string_lossy(),
                    value.to_string_lossy()
                );
            }
        }
        Err(error) => {
            let _ = writeln!(identity, "no compiler: {error}");
        }
    }
    println!(
        "cargo:rustc-env=VAPOR_PROGRAM_CC_HASH={}",
        hash12(&identity)
    );
}

/// FNV-1a over the text, kept to 48 bits: 12 hexadecimal characters. A fingerprint, not
/// a secret.
fn hash12(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:012x}", hash & 0xffff_ffff_ffff)
}
