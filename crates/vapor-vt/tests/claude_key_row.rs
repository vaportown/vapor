// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Under a request, Claude Code 2.1.357 names only the keys that fit the choice with the
//! pointer. "tab to amend" goes with "Yes" and "No", and is missing on the choices between
//! them. A refusal from outside walks past those, so each must read as the same request.

use vapor_vt::{
    ApprovalKind, ApprovalRequest, FolderStep, ProviderKind::ClaudeCode,
    read_approval_request_lines,
};

const CHOICES: [&str; 4] = [
    "1. Yes",
    "2. Yes, and don’t ask again for: curl *",
    "3. Yes, and switch to auto mode · auto mode handles these prompts for you",
    "4. No",
];
const REPORT: &str = "ctrl+x r to report unwanted prompt · ";

/// The request with its pointer on a choice, and these rows of keys under it.
fn read(pointer: usize, keys: &[&str]) -> Option<ApprovalRequest> {
    let mut rows = vec!["─".repeat(80), " Bash command".into(), " Get a page".into()];
    rows.extend(["".into(), "╌".repeat(80)]);
    rows.extend([" curl https://example.test/x".into(), "╌".repeat(80)]);
    rows.extend(["".into(), " Do you want to proceed?".into()]);
    for (at, choice) in CHOICES.iter().enumerate() {
        let mark = if at == pointer { '❯' } else { ' ' };
        rows.push(format!(" {mark} {choice}"));
    }
    rows.push("".into());
    rows.extend(keys.iter().map(|row| format!(" {row}")));
    read_approval_request_lines(ClaudeCode, &rows, 80)
}

/// The keys that the client names for a choice. A feature flag of its own adds the report.
fn keys(pointer: usize, report: bool) -> String {
    let amend = matches!(pointer, 0 | 3).then_some("tab to amend · ");
    let report = report.then_some(REPORT);
    format!(
        "{}{}esc to cancel",
        amend.unwrap_or(""),
        report.unwrap_or("")
    )
}

#[test]
fn every_choice_of_a_request_reads_as_the_same_menu() {
    for report in [true, false] {
        let first = read(0, &[&keys(0, report)]).expect("the first choice");
        assert_eq!(first.kind, ApprovalKind::Command);
        assert_eq!(first.summary, "curl https://example.test/x");
        assert_eq!(first.unclear, None);
        for pointer in 0..CHOICES.len() {
            let keys = keys(pointer, report);
            let here = read(pointer, &[&keys]).unwrap_or_else(|| panic!("{pointer}: {keys}"));
            assert_eq!((here.selected, here.choice_count), (pointer, 4), "{keys}");
            assert_eq!(here.unclear, None, "{keys}");
            assert!(here.same_menu(&first), "{keys}");
            let step = here.step_to(here.reject());
            let refuse = if pointer == 3 {
                FolderStep::Confirm
            } else {
                FolderStep::MoveDown
            };
            assert_eq!(step, refuse, "{keys}");
        }
    }
}

/// Rows of keys can wrap between any two words. The last of them alone can look like the short
/// form, and those above it are still no part of the last choice.
#[test]
fn keys_that_wrap_are_read_whole() {
    for (pointer, report) in [(0, true), (0, false), (1, true), (1, false), (3, true)] {
        let keys = keys(pointer, report);
        let whole = read(pointer, &[&keys]).expect("one row of keys");
        let breaks: Vec<usize> = keys.match_indices(' ').map(|(at, _)| at).collect();
        for (nth, &one) in breaks.iter().enumerate() {
            let here = read(pointer, &[&keys[..one], &keys[one + 1..]]);
            assert_eq!(here.as_ref(), Some(&whole), "{keys} at {one}");
            for &two in &breaks[nth + 1..] {
                let rows = [&keys[..one], &keys[one + 1..two], &keys[two + 1..]];
                assert_eq!(read(pointer, &rows).as_ref(), Some(&whole), "{rows:?}");
            }
        }
    }
}

/// A command's own words stand in the choice that would always allow it. They can look like
/// the start of the keys, and don't move the menu's end above the choices.
#[test]
fn a_choice_that_quotes_the_keys_stays_a_choice() {
    let mut rows = vec!["─".repeat(40), " Bash command".into(), "╌".repeat(40)];
    rows.extend([" enter to confirm".into(), "╌".repeat(40)]);
    rows.extend(["", " Do you want to proceed?", " ❯ 1. Yes"].map(String::from));
    rows.extend(
        [
            "   2. Yes, and don’t ask again for:",
            "      enter to confirm *",
        ]
        .map(String::from),
    );
    rows.extend(["   3. No", "", " esc to cancel"].map(String::from));
    let request = read_approval_request_lines(ClaudeCode, &rows, 40).expect("a request");
    assert_eq!((request.selected, request.choice_count), (0, 3));
    assert_eq!(request.summary, "enter to confirm");
    assert_eq!(request.unclear, None);
}

/// The short form is a whole row of keys, not the end of a sentence.
#[test]
fn other_rows_that_end_like_the_keys_are_not_keys() {
    for row in [
        "press esc to cancel",
        "to report unwanted prompt · esc to cancel",
        "a note · esc to cancel",
        "ctrl+x r to report unwanted prompt",
        "esc to cancel · a note",
    ] {
        assert_eq!(read(1, &[row]), None, "{row}");
    }
}
