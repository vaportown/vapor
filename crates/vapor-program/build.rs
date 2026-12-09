//! Passes two facts about the build to the build id. Cargo gives a build script its
//! package's optimisation level in `OPT_LEVEL`; there is no `cfg` for it. And the C
//! compiler the engine's sources are built with: `cc` reads `CC` (or a `CC_` variable
//! for the target, or `TARGET_CC`) and `CFLAGS` the same way, and runs `cc` otherwise.
//! This script reads those variables and the compiler's `--version` line. Nothing else.

use std::env;
use std::process::Command;

fn main() {
    let level = env::var("OPT_LEVEL").unwrap_or_else(|_| "unknown".to_owned());
    println!("cargo:rustc-env=VAPOR_PROGRAM_OPT_LEVEL={level}");

    let mut set: Vec<(String, String)> = env::vars()
        .filter(|(name, _)| {
            name == "CC"
                || name == "TARGET_CC"
                || name.starts_with("CC_")
                || name.contains("CFLAGS")
        })
        .collect();
    set.sort();
    let compiler = set
        .iter()
        .find(|(name, _)| name.starts_with("CC_"))
        .or_else(|| set.iter().find(|(name, _)| name == "TARGET_CC"))
        .or_else(|| set.iter().find(|(name, _)| name == "CC"))
        .map_or_else(|| "cc".to_owned(), |(_, value)| value.clone());
    let version = Command::new(compiler.split_whitespace().next().unwrap_or("cc"))
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.lines().next().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned());
    let vars: Vec<String> = set.iter().map(|(n, v)| format!("{n}={v}")).collect();
    let identity = format!("{compiler}: {version}; {}", vars.join(" "));
    println!(
        "cargo:rustc-env=VAPOR_PROGRAM_CC={}",
        identity.replace('\n', " ")
    );

    for name in ["CC", "TARGET_CC", "CFLAGS", "TARGET_CFLAGS"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
