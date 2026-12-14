// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::{env, fs, path::PathBuf};

fn main() {
    let source = "src/managed_codex.mjs";
    println!("cargo:rerun-if-changed={source}");
    let script = fs::read_to_string(source).unwrap();
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(script.as_bytes(), 9);
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("managed_codex.z"), compressed).unwrap();
}
