// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor carries the program that listens inside itself. `scripts/build-voice.sh` compiles it on
//! a Mac, and `VAPOR_VOICE` names the file. Without that a build is complete, and F2 says that
//! this one has no voice. The test that uses the real program exists only with it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=VAPOR_VOICE");
    println!("cargo:rustc-check-cfg=cfg(voice_inside)");
    let folder = std::env::var_os("OUT_DIR").expect("cargo names the folder");
    let inside = std::path::Path::new(&folder).join("vapor-voice");
    let program = match std::env::var_os("VAPOR_VOICE") {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            println!("cargo:rustc-cfg=voice_inside");
            let program = std::fs::read(&path).expect("VAPOR_VOICE names a file");
            assert!(!program.is_empty(), "VAPOR_VOICE names an empty file");
            program
        }
        None => Vec::new(),
    };
    std::fs::write(inside, program).expect("the build folder takes the file");
}
