// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor carries its macOS helper programs inside itself: `vapor-voice` (dictation) and
//! `vapor-guide` (non-blocking setup walkthroughs). `scripts/build-voice.sh` and
//! `scripts/build-guide.sh` compile them on a Mac, and `VAPOR_VOICE` / `VAPOR_GUIDE` name the
//! files during the build. Without them a build is still complete, and the helpers stay empty.

fn embed(env_name: &str, out_name: &str, cfg_name: &str) {
    println!("cargo:rerun-if-env-changed={env_name}");
    println!("cargo:rustc-check-cfg=cfg({cfg_name})");
    let folder = std::env::var_os("OUT_DIR").expect("cargo names the folder");
    let inside = std::path::Path::new(&folder).join(out_name);
    let program = match std::env::var_os(env_name) {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            println!("cargo:rustc-cfg={cfg_name}");
            let program = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{env_name} names a readable file: {e}"));
            assert!(!program.is_empty(), "{env_name} names an empty file");
            program
        }
        None => Vec::new(),
    };
    std::fs::write(inside, program).expect("the build folder takes the file");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    embed("VAPOR_VOICE", "vapor-voice", "voice_inside");
    embed("VAPOR_GUIDE", "vapor-guide", "guide_inside");
}
