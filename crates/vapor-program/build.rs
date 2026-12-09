//! Passes two facts about the build to the build id, and nothing else.
//!
//! - This crate's optimisation level: Cargo gives a build script its package's level in
//!   `OPT_LEVEL`, and there is no `cfg` for it.
//! - A hash of the C compiler the engine's sources are built with. The C build reads
//!   `CC` and `CFLAGS` in four forms (with the target triple, with it in underscores,
//!   with a `TARGET_` or `HOST_` prefix, and plain) and runs `cc` from `PATH` otherwise.
//!   This script reads the same variables and the compiler's `--version` line, hashes
//!   them, and passes on only the 12-character hash: no path or flag reaches the binary.
//!
//! It asks Cargo to rerun when any variable it reads changes, so the hash cannot go stale
//! when the engine's C is rebuilt.

use std::env;
use std::process::Command;

/// Wrappers the C build looks through to the compiler they run.
const WRAPPERS: &[&str] = &["sccache", "ccache", "distcc", "cachepot"];

fn main() {
    let level = env::var("OPT_LEVEL").unwrap_or_else(|_| "unknown".to_owned());
    println!("cargo:rustc-env=VAPOR_PROGRAM_OPT_LEVEL={level}");

    let target = vapor_os::process::build_script_target().unwrap_or_default();
    let mut names = vec!["PATH".to_owned()];
    for kind in ["CC", "CFLAGS"] {
        names.push(format!("{kind}_{target}"));
        names.push(format!("{kind}_{}", target.replace('-', "_")));
        names.push(format!("TARGET_{kind}"));
        names.push(format!("HOST_{kind}"));
        names.push(kind.to_owned());
    }
    for name in &names {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=build.rs");

    // The compiler, in the order the C build looks for it.
    let compiler = names[1..=5]
        .iter()
        .find_map(|name| env::var(name).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "cc".to_owned());
    let mut words = compiler.split_whitespace();
    let mut program = words.next().unwrap_or("cc");
    if WRAPPERS.iter().any(|w| program.ends_with(w)) {
        program = words.next().unwrap_or(program);
    }
    let version = Command::new(program)
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.lines().next().map(str::to_owned))
        .unwrap_or_default();

    let mut identity = format!("{program}\n{version}\n");
    for name in &names[1..] {
        if let Ok(value) = env::var(name) {
            identity.push_str(&format!("{name}={value}\n"));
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
