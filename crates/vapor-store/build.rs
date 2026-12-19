// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::{env, fs, path::Path, path::PathBuf};

#[path = "src/schema_inputs.rs"]
mod inputs;

include!("src/schema_groups.rs");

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
    macro_rules! pack {
        ($name:ident, $ty:ident, $($field:ident => $file:literal,)+) => {{
            let files = [$(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/", $file))),+];
            assert!(files.iter().all(|s| !s.is_empty() && !s.contains('\0')));
            let data = files.join("\0");
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(data.as_bytes(), 9);
            fs::write(out.join(concat!(stringify!($name), ".z")), packed).unwrap();
        }};
    }
    schema_groups!(pack);
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(sql.as_bytes(), 9);
    fs::write(out.join("schema.z"), packed).unwrap();
    fs::write(out.join("schema.len"), sql.len().to_string()).unwrap();
    fs::write(out.join("schema.build"), source_fingerprint()).unwrap();
}

/// Names this crate's sources: every file under `src/`, by path and contents, with the
/// enabled features. A store this build migrated records it, so a later open can skip
/// the schema scripts. Any edit to the crate changes it, which only costs one full
/// migration on the next open. The target is left out: platform code lives in vapor-os,
/// so it cannot change what these migrations do. This script emits no
/// `rerun-if-changed`, so Cargo reruns it whenever a file in the package changes;
/// adding one for some files would leave edits to the others out of the fingerprint.
fn source_fingerprint() -> String {
    let mut files = Vec::new();
    collect(Path::new("src"), &mut files);
    files.sort();
    let mut features: Vec<String> = env::vars()
        .filter_map(|(key, _)| key.strip_prefix("CARGO_FEATURE_").map(str::to_owned))
        .collect();
    features.sort();
    // FNV-1a, twice with different offsets for 128 bits. It needs no dependency, and a
    // collision could only skip a migration between two builds of this same crate.
    let mut hashes = [0xcbf2_9ce4_8422_2325_u64, 0x6c62_272e_07bb_0142];
    let mut feed = |chunk: &[u8]| {
        for byte in chunk.iter().chain([&0]) {
            for hash in &mut hashes {
                *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    };
    feed(features.join(",").as_bytes());
    for path in &files {
        feed(path.to_string_lossy().replace('\\', "/").as_bytes());
        feed(&fs::read(path).unwrap());
    }
    format!(
        "{}-{:016x}{:016x}",
        env::var("CARGO_PKG_VERSION").unwrap(),
        hashes[0],
        hashes[1]
    )
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            files.push(path);
        }
    }
}
