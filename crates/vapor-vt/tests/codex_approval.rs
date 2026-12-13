// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Inert Codex frames, including the menu shown in a different thread.

use proptest::prelude::*;
use vapor_vt::{
    ApprovalRequest, FolderStep, ProviderKind::Codex, VtScreen, read_approval_request,
    read_approval_request_lines,
};

const MENU: &str = concat!(
    "  Would you like to run the following command?\r\n\r\n",
    "  Thread: /root/price_check\r\n\r\n",
    "  Environment: local\r\n\r\n",
    "  Reason: Read the price table.\r\n\r\n",
    "  $ cat fixtures/prices.txt\r\n\r\n",
    "› 1. Yes, proceed (y)\r\n",
    "  2. Yes, and don't ask again for commands that start with\r\n",
    "     `cat fixtures/prices.txt` (p)\r\n",
    "  3. No, and tell Codex what to do differently (esc)\r\n\r\n",
    "  Press enter to confirm or esc to cancel or o to open thread",
);

fn frame(text: &str) -> String {
    format!("\x1b[?2026h\x1b[2J\x1b[H{text}\x1b[?2026l")
}

fn read(text: &str, cols: usize) -> Option<ApprovalRequest> {
    let mut screen = VtScreen::new(40, cols, 0);
    screen.feed(frame(text).as_bytes());
    read_approval_request(Codex, &screen)
}

// spec[verify approval-request.reread]
#[test]
fn a_verdict_belongs_to_one_thread_and_environment() {
    let first = read(MENU, 96).unwrap();
    assert_eq!(first.unclear, None);
    assert_eq!(first.reason.as_deref(), Some("Read the price table."));
    assert_eq!(first.summary, "cat fixtures/prices.txt");
    assert_eq!(first.next_step(), FolderStep::Confirm);
    for changed in [
        MENU.replace("price_check", "other_check"),
        MENU.replace("local", "remote"),
        MENU.replace("local", "Local"),
        MENU.replace(" or o to open thread", ""),
        MENU.replace("Environment: local", ""),
    ] {
        let next = read(&changed, 96).unwrap();
        assert!(!first.same_request(&next));
        assert_ne!(first, next);
    }
    let moved = MENU.replace("› 1.", "  1.").replace("2. Yes", "› 2. Yes");
    let second = read(&moved, 96).unwrap();
    assert!(first.same_request(&second));
    assert_eq!(second.next_step(), FolderStep::MoveUp);
}

// spec[verify approval-request.reread]
#[test]
fn terminal_input_keeps_the_destination_distinct_from_a_command() {
    for threaded in [false, true] {
        let command = if threaded {
            MENU.to_owned()
        } else {
            MENU.replace(
                "  Thread: /root/price_check\r\n\r\n  Environment: local\r\n\r\n",
                "",
            )
            .replace(" or o to open thread", "")
        };
        let input = command
            .replace("run the following command?", "send input to terminal 3?")
            .replace(
                "$ cat fixtures/prices.txt",
                r#"Input: "cat fixtures/prices.txt""#,
            );
        let first = read(&input, 96).unwrap();
        assert_eq!(first.unclear, None);
        assert_eq!(first.summary, "cat fixtures/prices.txt");
        assert!(!format!("{first:?}").contains("terminal 3"));
        assert_eq!(first, read(&narrow(&input), 48).unwrap());
        for next in [input.replace("terminal 3", "terminal 4"), command] {
            let other = read(&next, 96).unwrap();
            assert_eq!(other, read(&narrow(&next), 48).unwrap());
            assert_eq!(first.summary, other.summary);
            assert!(!first.same_request(&other));
            assert_ne!(first, other);
        }
        let oversized = input.replace("terminal 3", &"A".repeat(16_385));
        let lines: Vec<_> = oversized.lines().map(str::to_owned).collect();
        assert!(
            read_approval_request_lines(Codex, &lines, 18_000).is_none_or(|r| r.unclear.is_some())
        );
        let moved = input.replace("› 1.", "  1.").replace("2. Yes", "› 2. Yes");
        assert!(first.same_request(&read(&moved, 96).unwrap()));
        for target in ["", "  ", "term\u{200b}inal 3"] {
            let changed = input.replace("terminal 3", target);
            assert!(read(&changed, 96).is_none_or(|r| r.unclear.is_some()));
        }
    }
}

fn narrow(menu: &str) -> String {
    menu.replace(
        "commands that start with",
        "commands\r\n     that start with",
    )
    .replace("differently (esc)", "differently\r\n     (esc)")
    .replace("cancel or o", "cancel or\r\n  o")
}

// spec[verify approval-request.detected]
#[test]
fn a_narrow_menu_needs_the_whole_refusal_and_key_hint() {
    let full = narrow(MENU);
    let request = read(&full, 48).expect("complete menu");
    assert_eq!(request, read(MENU, 96).unwrap());
    for changed in [
        full.replace("     (esc)", "     (y)"),
        full.replace("  o to open", "  o to change"),
        full.replace("  o to open", "\r\n  o to open"),
        full.replace("›", ">"),
        full.replace("3. No", "› 3. No"),
    ] {
        assert!(read(&changed, 48).is_none_or(|r| r.unclear.is_some()));
    }
}

#[test]
fn ambiguous_or_hidden_context_never_suffices_for_an_answer() {
    for changed in [
        MENU.replace("Thread: /root/price_check", ""),
        MENU.replace("Thread:", "Thread: /root/other\r\n  Thread:"),
        MENU.replace("local", "local\r\n  Environment: remote"),
        MENU.replace("local", "local\r\n  environment: remote"),
        MENU.replace("local", "local\r\n  Environment:"),
        MENU.replace("price_check", "price\u{202e}check"),
        MENU.replace("local", "lo\u{202c}cal"),
        MENU.replace(
            "prices.txt\r\n",
            "prices.txt\r\n  [… 3 lines] ⌃g view all\r\n",
        ),
    ] {
        assert!(read(&changed, 96).is_none_or(|r| r.unclear.is_some()));
    }
}

#[test]
fn padding_does_not_change_a_label_or_expose_it_in_diagnostics() {
    let spaced = MENU
        .replace("Thread: ", "Thread :  ")
        .replace("Environment: ", "Environment:\u{a0}")
        .replace("enter to confirm", "Enter  to  confirm");
    let request = read(&spaced, 96).unwrap();
    assert_eq!(request, read(MENU, 96).unwrap());
    let context = request.codex_context.as_ref().unwrap();
    assert_eq!(context.thread.as_deref(), Some("/root/price_check"));
    assert_eq!(context.environment.as_deref(), Some("local"));
    assert!(context.open_thread);
    let debug = format!("{request:?}");
    assert!(!debug.contains("price_check") && !debug.contains("local"));
}

#[test]
fn a_parallel_menu_keeps_every_command_reading_or_marks_the_command_unclear() {
    let command = |breaks: usize| {
        let wrapped = format!("{}\r\n    ", "a".repeat(90)).repeat(breaks);
        read(&MENU.replace("$ cat", &format!("$ {wrapped}cat")), 96).unwrap()
    };
    let two = command(2);
    assert_eq!(two.unclear, None);
    assert_eq!(two.readings.len(), 4);
    assert!(two.summary.ends_with("\ncat fixtures/prices.txt"));
    assert_eq!(command(6).readings.len(), 64);
    assert_eq!(command(7).readings.len(), 128);
    assert!(command(11).unclear.is_some());
}

proptest! {
    #[test]
    fn a_thread_redraw_must_finish_before_its_request_is_read(
        chunks in prop::collection::vec(1usize..32, 1..20),
        name in "[a-z]{1,12}",
    ) {
        let prior = read(MENU, 96).unwrap();
        let mut screen = VtScreen::new(40, 96, 0);
        screen.feed(frame(MENU).as_bytes());
        let next = MENU.replace("price_check", &name);
        let redraw = frame(&next);
        let mut at = 0;
        for n in chunks.into_iter().cycle() {
            let end = (at + n).min(redraw.len());
            screen.feed(&redraw.as_bytes()[at..end]);
            at = end;
            if at == redraw.len() { break; }
            if at >= b"\x1b[?2026h".len() {
                prop_assert!(read_approval_request(Codex, &screen).is_none());
            }
        }
        let actual = read_approval_request(Codex, &screen).unwrap();
        let expected = read(&next, 96).unwrap();
        prop_assert_eq!(&actual, &expected);
        prop_assert!(!actual.same_request(&prior));
    }
}

fn wrapped(parts: &[String], cols: usize) -> ApprovalRequest {
    let menu = MENU.replace(
        "cat fixtures/prices.txt\r\n",
        &format!("{}\r\n", parts.join("\r\n    ")),
    );
    let rows: Vec<_> = menu.lines().map(String::from).collect();
    read_approval_request_lines(Codex, &rows, cols).unwrap()
}

// spec[verify approval-request.floor]
#[test]
fn a_wrap_budget_never_returns_partial_or_truncated_alternatives() {
    // Ten doubtful joins, at most 1,024 bytes each including all ten spaces.
    let mut parts = vec!["a".repeat(92); 11];
    parts[10].push_str("zz");
    let at_limit = wrapped(&parts, 100);
    assert_eq!(at_limit.unclear, None);
    assert_eq!(at_limit.readings.len(), 1024);
    assert!(at_limit.readings.contains(&parts.join(" ")));
    // Same number of characters, one more UTF-8 byte per reading.
    parts[10].replace_range(..1, "é");
    let over = wrapped(&parts, 100);
    assert!(over.unclear.is_some() && over.readings.is_empty());
    let excessive = wrapped(&vec!["a".repeat(92); 128], 100);
    assert!(excessive.unclear.is_some() && excessive.readings.is_empty());
    let prior = wrapped(&vec!["é".repeat(1500); 7], 1508);
    assert_eq!(prior.unclear, None);
    assert_eq!(prior.readings.len(), 64);
}

#[test]
fn a_space_between_rows_cannot_hide_the_final_character() {
    // The summary fits, but a possible space would cut off the last character.
    let cut = wrapped(&["x".repeat(8192), "y".repeat(8192)], 8192);
    assert!(cut.unclear.is_some() && cut.readings.is_empty());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]

    // spec[verify approval-request.detected]
    #[test]
    fn every_possible_join_is_preserved(
        breaks in 1..=10usize, position in 0..=10usize,
        marker in prop_oneof![Just('z'), Just('é'), Just('\u{202e}'), Just('\u{200b}')],
    ) {
        // Two short rows have a mandatory newline. Every later break
        // may wrap and must be considered both with and without a space.
        let mut parts = vec!["one".to_string(), "two".to_string()];
        parts.extend(std::iter::repeat_n("a".repeat(58), breaks));
        parts[2 + position % breaks].replace_range(5..6, &marker.to_string());
        let read = wrapped(&parts, 64);
        let hidden = matches!(marker, '\u{202e}' | '\u{200b}');
        prop_assert_eq!(read.unclear.is_some(), hidden);
        let mut expected = vec!["one\ntwo".to_string()];
        for part in &parts[2..] {
            expected = expected.into_iter().flat_map(|prev| [
                format!("{prev} {part}"), format!("{prev}{part}")
            ]).collect();
        }
        expected.sort_unstable();
        prop_assert!(read.readings == expected);
    }
}
