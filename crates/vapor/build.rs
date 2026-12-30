// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::{env, fs, path::PathBuf};

#[path = "src/completions.rs"]
pub mod completions;
#[path = "src/help.rs"]
mod help;
#[path = "../vapor-home/src/sample.rs"]
pub mod sample;

fn main() {
    use completions::{Shell, generate};

    // Generate static CLI output once. Ship the scripts without the command
    // table and its per-string relocations in the release executable.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let pack = |name: &str, text: &str| {
        let bytes = miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 9);
        fs::write(out.join(format!("{name}.z")), bytes).unwrap();
        fs::write(out.join(format!("{name}.len")), text.len().to_string()).unwrap();
    };
    println!("cargo:rerun-if-changed=src/help.rs");
    println!("cargo:rerun-if-changed=src/completions.rs");
    println!("cargo:rerun-if-changed=src/command/desktop.py");
    pack("desktop", include_str!("src/command/desktop.py"));
    // The sample is data. Keep the day generator and all its constructors out
    // of the installed binary, and keep the UI and the CLI on one fixture.
    println!("cargo:rerun-if-changed=../vapor-home/src/sample.rs");
    pack("sessions", &serde_json::to_string(&sample::busy()).unwrap());

    // The guide, help, and completions repeat commands and flags. Compress
    // them together and compile each command's byte range into its reader.
    let mut reference = String::new();
    for (name, text) in [
        ("guide", include_str!("src/guide.md").into()),
        (
            "connections_help",
            include_str!("src/connections_help.txt").into(),
        ),
        (
            "opencode_help",
            include_str!("src/opencode_help.txt").into(),
        ),
        ("mission_help", include_str!("src/mission_help.txt").into()),
        ("work_help", include_str!("src/work_help.txt").into()),
        (
            "shepherd_help",
            include_str!("src/shepherd_help.txt").into(),
        ),
        ("land_help", include_str!("src/land_help.txt").into()),
        ("msg_help", include_str!("src/msg_help.txt").into()),
        ("prs_help", include_str!("src/prs_help.txt").into()),
        ("monitor_help", include_str!("src/monitor_help.txt").into()),
        ("help", help::help_text()),
        ("bash", generate(Shell::Bash)),
        ("zsh", generate(Shell::Zsh)),
        ("fish", generate(Shell::Fish)),
    ] {
        if name.ends_with("_help") {
            println!("cargo:rerun-if-changed=src/{name}.txt");
        }
        let start = reference.len();
        reference.push_str(&text);
        let range = format!("{start}..{}", reference.len());
        fs::write(out.join(format!("{name}.range")), range).unwrap();
    }
    println!("cargo:rerun-if-changed=src/guide.md");
    pack("reference", &reference);
}
