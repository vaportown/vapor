// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

fn cells(text: &str) -> usize {
    let wide = |c: char| 1 + usize::from(c >= '\u{1100}');
    text.chars().map(wide).sum()
}

#[test]
fn a_file_shows_without_its_folder() {
    let shows = |path| file("Editing", path);
    assert_eq!(
        shows(Some("/Users/alice/acme/src/usage.rs")),
        "Editing usage.rs"
    );
    assert_eq!(shows(Some("usage.rs")), "Editing usage.rs");
    assert_eq!(shows(Some("/Users/alice")), "Editing a file");
    assert_eq!(shows(None), "Editing a file");
}

#[test]
fn a_command_shows_its_programs_only() {
    assert_eq!(command("cargo test -p acme"), "cargo test");
    assert_eq!(command("$TOOL --token abc"), "Running a command");
}

#[test]
fn a_tool_of_a_server_shows_the_server() {
    let shows = |tool| server(tool);
    assert_eq!(
        shows("mcp__tracker__find_issue").as_deref(),
        Some("Using tracker")
    );
    assert_eq!(
        shows("mcp__claude_ai_Big_Notes__read").as_deref(),
        Some("Using Big Notes")
    );
    assert_eq!(shows("AskUserQuestion"), None);
    assert_eq!(shows("mcp____x"), None);
}

#[test]
fn a_name_with_a_key_in_it_shows_no_key() {
    let key = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    let labels = [
        file("Reading", Some(&format!("/work/{key}"))),
        file("Reading", Some(&format!("/work/{key}.txt"))),
        command(&format!("{key} --all")),
        command(&format!("git {key}")),
        server(&format!("mcp__{key}__find")).unwrap(),
    ];
    for label in labels {
        assert!(!label.contains("0123"), "{label}");
    }
}

#[test]
fn a_long_name_is_cut_where_the_line_ends() {
    let wide = file(
        "Reading",
        Some(&format!("/work/{}.md", "\u{6f22}".repeat(80))),
    );
    assert!(wide.ends_with('…') && cells(&wide) <= CELLS, "{wide}");
    let fits = "x".repeat(CELLS - "Reading ".len());
    assert_eq!(short(&format!("Reading {fits}")), format!("Reading {fits}"));
}

proptest! {
    #[test]
    fn no_name_can_act_on_the_screen(name in "\\PC*|[\\x00-\\x20a-c./\u{202e}\u{200f}\u{6f22}]{0,99}") {
        let tool = format!("mcp__{name}__find");
        for text in [Some(file("Reading", Some(&name))), Some(command(&name)), server(&tool)] {
            let text = text.unwrap_or_default();
            prop_assert!(!text.chars().any(acts) && cells(&text) <= CELLS, "{:?}", text);
        }
    }
}
