// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::{env, fs, path::PathBuf};

fn main() {
    // Both texts ship inside the CLI. Keep their bytes out of the hot path.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for (source, asset) in [
        ("src/guide.md", "guide.z"),
        ("../../scripts/backfill-prompt-history.py", "import.z"),
    ] {
        println!("cargo:rerun-if-changed={source}");
        let mut text = fs::read_to_string(source).unwrap();
        if source == "src/guide.md" {
            println!("cargo:rerun-if-changed=src/guide-supervision.md");
            text.push('\n');
            text.push_str(include_str!("src/guide-supervision.md"));
        }
        let bytes = miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 9);
        fs::write(out.join(asset), bytes).unwrap();
    }
}
