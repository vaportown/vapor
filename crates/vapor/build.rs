// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::{env, fs, path::PathBuf};

#[path = "src/completions.rs"]
pub mod completions;
#[path = "src/help.rs"]
mod help;

fn main() {
    use completions::{Shell, generate};

    // Generate static CLI output once. Ship the scripts without the command
    // table and its per-string relocations in the release executable.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let pack = |asset: &str, text: &str| {
        let bytes = miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 9);
        fs::write(out.join(asset), bytes).unwrap();
    };
    println!("cargo:rerun-if-changed=src/help.rs");
    println!("cargo:rerun-if-changed=src/completions.rs");
    for (name, text) in [
        ("help", help::help_text()),
        ("bash", generate(Shell::Bash)),
        ("zsh", generate(Shell::Zsh)),
        ("fish", generate(Shell::Fish)),
    ] {
        pack(&format!("{name}.z"), &text);
        fs::write(out.join(format!("{name}.len")), text.len().to_string()).unwrap();
    }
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
        pack(asset, &text);
    }
}
