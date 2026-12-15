// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::{env, fs, path::PathBuf};

#[path = "src/schema_inputs.rs"]
mod inputs;

fn main() {
    // SQLite scripts cannot contain NUL. One separates files and two mark
    // the boundaries where Rust must run a migration before the next file.
    let sql = inputs::STAGES
        .map(|files| {
            assert!(files.iter().all(|s| !s.is_empty() && !s.contains('\0')));
            files.join("\0")
        })
        .join("\0\0");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(sql.as_bytes(), 9);
    fs::write(out.join("schema.z"), packed).unwrap();
    fs::write(out.join("schema.len"), sql.len().to_string()).unwrap();
}
