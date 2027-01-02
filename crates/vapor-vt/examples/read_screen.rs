// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor's readers find on a client's screen, in one line.
//! `scripts/check-clients.py` runs it every day on what the newest version draws:
//! `cargo run -p vapor-vt --example read_screen -- COLUMNS ROWS [claude|codex|agy] < output-of-the-client`

use std::io::Read;
use vapor_vt::{
    ClaudePanel,
    ProviderKind::{Antigravity, ClaudeCode, Codex},
    VtScreen,
    approval::read_visible_approval,
    claude_panel, claude_side_question_open, client_prompts, client_rows,
    question::{Control, Recovery, codex_prompt, read_live_question},
    read_folder_question_lines,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let cols = args.next().expect("columns").parse().expect("a number");
    let rows = args.next().expect("rows").parse().expect("a number");
    let client = match args.next().as_deref() {
        None | Some("claude") => ClaudeCode,
        Some("agy") => Antigravity,
        Some("codex") => Codex,
        _ => panic!("read_screen COLUMNS ROWS [claude|codex|agy]"),
    };
    let mut output = Vec::new();
    std::io::stdin()
        .read_to_end(&mut output)
        .expect("the client's output");
    let mut screen = VtScreen::new(rows, cols, 256);
    screen.feed(&output);
    let lines = client_rows(client, &screen);
    // Like a session, this looks for the next kind only when the screen has none of the one before.
    if let Some(question) = read_folder_question_lines(client, &lines, cols) {
        println!("folder {}", question.folder.unwrap_or_default());
    } else if let Some(request) = read_visible_approval(client, &screen, &lines) {
        if request.answerable().is_some() {
            let summary = request.summary.replace('\n', " / ");
            println!("request {:?} {summary}", request.kind);
        } else {
            let why = request.unclear.unwrap_or("only the terminal can answer it");
            println!("unclear request: {why}");
        }
    } else if let Some(question) = read_live_question(client, &screen, &lines) {
        let prompts = client_prompts(client, &lines);
        if !prompts.working_question && prompts.dialog != Some(vapor_vt::ClientDialog::Question) {
            return;
        }
        let text = if client == Codex {
            codex_prompt(&question.original)
        } else {
            &question.original
        };
        let prompt = text.lines().next().unwrap_or_default();
        match question.control {
            Control::Choices { labels, .. } => {
                println!("question {prompt} | {}", labels.join(" | "))
            }
            Control::Preview | Control::QueuedDraft => println!("preview {prompt}"),
            Control::Reveal => println!("queued {prompt}"),
            Control::Text => println!("text {prompt}"),
            Control::Notes { selected } => println!("notes {selected} {prompt}"),
            Control::Recover(Recovery::Expand)
                if question.kind == vapor_vt::question::Kind::Request =>
            {
                println!("expand {prompt}")
            }
            _ => {}
        }
    } else if client == ClaudeCode && claude_side_question_open(&lines) {
        println!("side question");
    } else if client == ClaudeCode
        && let Some(ClaudePanel::Opened(title) | ClaudePanel::Titled(title)) =
            claude_panel(&lines, cols)
    {
        println!("panel {title}");
    }
}
