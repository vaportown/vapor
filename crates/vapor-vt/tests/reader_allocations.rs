// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Screen reading stays light: a session classifies its screen after every burst of output.
//!
//! Reading rows that are already in hand allocates nothing for the screens a session spends
//! its life on (an idle or working composer under a conversation), and a bounded number for
//! a dialog. The global allocator counts calls on the reader's thread.

#[path = "../../vapor-test-support/allocations.rs"]
mod allocations;

use allocations::allocations;
use vapor_vt::{
    ProviderKind, classify_antigravity_lines, classify_claude_code_lines, classify_codex_lines,
    claude_panel, claude_side_question_open, menu_waits, question::read_question,
    read_folder_question_lines, samples,
};

#[test]
fn measurement_excludes_other_threads_and_counts_the_reader() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let start = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !start.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            drop(std::hint::black_box(Box::new(7_u32)));
            done.store(true, Ordering::Release);
        });
        let count = allocations(|| {
            start.store(true, Ordering::Release);
            while !done.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
        });
        assert_eq!(count, 0);
    });
    assert_eq!(
        allocations(|| drop(std::hint::black_box(Box::new(7_u32)))),
        1
    );
}

/// A sample frame's rows under forty rows of conversation.
fn rows(frame: &str) -> Vec<String> {
    let conversation = (0..40).map(|n| format!("  line {n} of a long reply, with (parentheses)"));
    conversation
        .chain(
            frame
                .trim_start_matches("\x1b[2J\x1b[H")
                .split("\r\n")
                .map(str::to_owned),
        )
        .collect()
}

#[test]
fn reading_a_screen_allocates_next_to_nothing() {
    let providers = [
        ProviderKind::ClaudeCode,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ];
    // The screens a session spends its life on.
    for (client, frame) in [
        (ProviderKind::ClaudeCode, samples::CLAUDE_IDLE),
        (ProviderKind::ClaudeCode, samples::CLAUDE_WORKING),
        (ProviderKind::Codex, samples::CODEX_IDLE),
        (ProviderKind::Codex, samples::CODEX_WORKING),
        (ProviderKind::Antigravity, samples::ANTIGRAVITY_IDLE),
        (ProviderKind::Antigravity, samples::ANTIGRAVITY_WORKING),
        (ProviderKind::Antigravity, samples::ANTIGRAVITY_USAGE_LIMIT),
    ] {
        let lines = rows(frame);
        let counted = allocations(|| {
            std::hint::black_box(menu_waits(client, &lines, 120));
            std::hint::black_box(claude_side_question_open(&lines));
            std::hint::black_box(claude_panel(&lines, 120));
            std::hint::black_box(read_question(client, &lines).is_some());
            std::hint::black_box(classify_claude_code_lines(&lines));
            std::hint::black_box(classify_codex_lines(&lines));
            std::hint::black_box(classify_antigravity_lines(&lines));
            for provider in providers {
                std::hint::black_box(read_folder_question_lines(provider, &lines, 120));
            }
        });
        assert_eq!(counted, 0, "{frame}");
    }
    // Dialogs and limits are read once in a while. They copy out a folder's name.
    for frame in [
        samples::CLAUDE_FOLDER_QUESTION,
        samples::CLAUDE_LIMIT_WAIT,
        samples::CLAUDE_LIMIT_MENU,
        samples::CODEX_FOLDER_QUESTION,
        samples::CODEX_USAGE_LIMIT,
        samples::ANTIGRAVITY_FOLDER_QUESTION,
        samples::ANTIGRAVITY_COMMAND_APPROVAL,
    ] {
        let lines: Vec<String> = frame
            .trim_start_matches("\x1b[2J\x1b[H")
            .split("\r\n")
            .map(str::to_owned)
            .collect();
        let counted = allocations(|| {
            std::hint::black_box(claude_panel(&lines, 120));
            std::hint::black_box(classify_claude_code_lines(&lines));
            std::hint::black_box(classify_codex_lines(&lines));
            std::hint::black_box(classify_antigravity_lines(&lines));
            for provider in providers {
                std::hint::black_box(menu_waits(provider, &lines, 120));
                std::hint::black_box(read_folder_question_lines(provider, &lines, 120));
            }
        });
        assert!(counted <= 64, "{counted} allocations for {frame}");
    }
}
