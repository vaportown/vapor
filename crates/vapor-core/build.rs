// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "blood")]
    build_policy();
}

#[cfg(feature = "blood")]
fn build_policy() {
    use std::{env, fs, path::PathBuf, process::Command};

    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../blood/policy");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let header = out.join("vapor_policy.h");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=BLOOD");
    let compiler = env::var_os("BLOOD").unwrap_or_else(|| "blood".into());
    let status = Command::new(compiler)
        .current_dir(&source)
        .env("BLOOD_TOOLCHAIN_AUTO", "0")
        .env("BLOOD_OFFLINE", "1")
        .env("BLOOD_CPU", "none")
        .args([
            "--frozen",
            "build",
            "vaporpolicy",
            "--release",
            "--emit",
            "staticlib",
        ])
        .args([
            "--rt-prefix",
            "vaporpolicy_rt",
            "--target",
            &env::var("TARGET").unwrap(),
        ])
        .arg("--emit-header")
        .arg(&header)
        .arg("-o")
        .arg(out.join("libvapor_policy.a"))
        .status()
        .expect("Install the pinned Blood compiler and fetch blood/policy dependencies.");
    assert!(status.success(), "Blood policy build failed");
    let declarations = fs::read_to_string(header).unwrap();
    for required in [
        "extern uint8_t vapor_held_v1(uint64_t first, uint64_t at);",
        "extern uint8_t vapor_observe_v1(uint8_t flags, uint64_t reserve, uint64_t recover, uint64_t prior, uint64_t current);",
        "extern int32_t vaporpolicy_rt_last_trap_code(void);",
    ] {
        assert!(
            declarations.lines().any(|line| line == required),
            "Unexpected Blood ABI. Check {required}"
        );
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=vapor_policy");
}
