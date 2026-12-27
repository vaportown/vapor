// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Store one compressed copy of the migrations. An up-to-date database
//! needs only the digest, so opening it requires no decompression.
use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

#[path = "src/schema_scripts.rs"]
mod schema_scripts;

fn main() {
    use schema_scripts::SCRIPTS;
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // Preserve the previous schema mark byte for byte, including the
    // opt-in summary queue but excluding the migration separators.
    let mut hash = Sha256::new();
    for script in SCRIPTS {
        assert!(!script.contains('\0'));
        hash.update(script.as_bytes());
    }
    hash.update(include_bytes!("src/automatic_summaries.sql"));
    println!("cargo:rustc-env=VAPOR_SCHEMA_DIGEST={:x}", hash.finalize());

    let source = SCRIPTS.join("\0");
    let bytes = miniz_oxide::deflate::compress_to_vec_zlib(source.as_bytes(), 9);
    fs::write(out.join("schema.z"), bytes).unwrap();
    fs::write(out.join("schema.len"), source.len().to_string()).unwrap();
}
