// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor's readers find on a screen of Claude Code, in one line.
//! `scripts/check-clients.py` runs it every day on what the newest version draws:
//! `cargo run -p vapor-vt --example read_screen -- COLUMNS ROWS < output-of-the-client`

use std::io::Read;
use vapor_vt::{
    ClaudePanel,
    ProviderKind::ClaudeCode,
    VtScreen,
    approval::read_visible_approval,
    claude_panel, claude_side_question_open, client_rows,
    question::{Control, read_live_question},
    read_folder_question_lines,
};

fn main() {
    let size: Vec<usize> = std::env::args()
        .skip(1)
        .map(|size| size.parse().expect("a number"))
        .collect();
    let [cols, rows] = size[..] else {
        panic!("read_screen COLUMNS ROWS");
    };
    let mut output = Vec::new();
    std::io::stdin()
        .read_to_end(&mut output)
        .expect("the client's output");
    let mut screen = VtScreen::new(rows, cols, 256);
    screen.feed(&output);
    let lines = client_rows(ClaudeCode, &screen);
    // Like a session, this looks for the next kind only when the screen has none of the one before.
    if let Some(question) = read_folder_question_lines(ClaudeCode, &lines, cols) {
        println!("folder {}", question.folder.unwrap_or_default());
    } else if let Some(request) = read_visible_approval(ClaudeCode, &screen, &lines) {
        if request.answerable().is_some() {
            let summary = request.summary.replace('\n', " / ");
            println!("request {:?} {summary}", request.kind);
        } else {
            let why = request.unclear.unwrap_or("only the terminal can answer it");
            println!("unclear request: {why}");
        }
    } else if let Some(question) = read_live_question(ClaudeCode, &screen, &lines) {
        if let Control::Choices { labels, .. }
        | Control::Native(vapor_vt::question::Native {
            labels,
            checks: None,
            ..
        }) = question.control
        {
            println!("question {}", labels.join(" | "));
        }
    } else if claude_side_question_open(&lines) {
        println!("side question");
    } else if let Some(ClaudePanel::Opened(title) | ClaudePanel::Titled(title)) =
        claude_panel(&lines, cols)
    {
        println!("panel {title}");
    }
}
