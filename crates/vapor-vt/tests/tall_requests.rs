// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A permission request that is taller than its pane. The client draws only the last rows of
//! it. The person has to learn that it waits, and nobody may answer it from what those rows
//! say.

use proptest::prelude::*;
use vapor_vt::ProviderKind::{self, Antigravity, ClaudeCode, Codex};
use vapor_vt::approval::DisplayLimit;
use vapor_vt::{
    ApprovalKind, ApprovalRequest, FolderStep, VtScreen, menu_waits, read_approval_request,
    read_approval_request_lines, samples,
};

const PROVIDERS: [ProviderKind; 3] = [ClaudeCode, Codex, Antigravity];

/// `text` as a client draws it in a terminal `cols` wide: behind `first`, and behind `next`
/// where it goes on in another row. It breaks at a space, or at the edge when there is none.
fn drawn(first: &str, text: &str, next: &str, cols: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut margin = first;
    let mut rest: Vec<char> = text.chars().collect();
    loop {
        let room = cols - margin.chars().count();
        if rest.len() <= room {
            rows.push(format!("{margin}{}", String::from_iter(&rest)));
            return rows;
        }
        let space = rest[..=room].iter().rposition(|c| *c == ' ');
        let end = space.filter(|at| *at > 0).unwrap_or(room);
        rows.push(format!("{margin}{}", String::from_iter(&rest[..end])));
        rest.drain(..end);
        let gap = rest.iter().take_while(|c| **c == ' ').count();
        rest.drain(..gap);
        margin = next;
    }
}

/// The whole dialog in which a client asks to run a command.
struct Dialog {
    provider: ProviderKind,
    cols: usize,
    rows: Vec<String>,
    /// The first row of the menu. The client waits when this and all rows below it can be
    /// seen.
    menu: usize,
}

impl Dialog {
    fn about<S: AsRef<str>>(provider: ProviderKind, command: &[S], cols: usize) -> Self {
        const BLANK: (&str, &str, &str) = ("", "", "");
        let (full, dashed) = ("─".repeat(cols), "╌".repeat(cols));
        let (above, first, next, below, choices) = match provider {
            ProviderKind::Grok => unreachable!("clients with a numbered approval menu"),
            ClaudeCode => (
                vec![
                    ("", full.as_str(), ""),
                    (" ", "Bash command", " "),
                    (" ", "Clean the parts of the last build", " "),
                    BLANK,
                    ("", dashed.as_str(), ""),
                ],
                (" ", " "),
                (" ", " "),
                vec![
                    ("", dashed.as_str(), ""),
                    BLANK,
                    (" ", "Do you want to proceed?", " "),
                ],
                vec![
                    (" ❯ 1. ", "Yes", "      "),
                    (
                        "   2. ",
                        "Yes, and don't ask again for rm commands in this project",
                        "      ",
                    ),
                    ("   3. ", "No", "      "),
                    BLANK,
                    (" ", "Tab to amend · Esc to cancel", " "),
                ],
            ),
            Codex => (
                vec![
                    ("  ", "Would you like to run the following command?", "  "),
                    BLANK,
                    ("  ", "Reason: Clean the parts of the last build", "  "),
                    BLANK,
                ],
                ("  $ ", "  "),
                ("  ", "  "),
                vec![BLANK],
                vec![
                    ("› 1. ", "Yes, proceed (y)", "     "),
                    (
                        "  2. ",
                        "Yes, and don't ask again for commands that start with `rm` (p)",
                        "     ",
                    ),
                    (
                        "  3. ",
                        "No, and tell Codex what to do differently (esc)",
                        "     ",
                    ),
                    BLANK,
                    ("  ", "Press enter to confirm or esc to cancel", "  "),
                ],
            ),
            Antigravity => (
                vec![
                    ("", "Command", ""),
                    ("", full.as_str(), ""),
                    BLANK,
                    ("", "Reason: Clean the parts of the last build", ""),
                    BLANK,
                    ("", "Requesting permission for:", ""),
                ],
                ("   ", ""),
                ("   ", ""),
                vec![BLANK, ("", "Run this command?", "")],
                vec![
                    ("> 1. ", "Yes, run command", ""),
                    (
                        "  2. ",
                        "Yes, and always allow in this conversation for commands that start with 'rm'",
                        "",
                    ),
                    ("  3. ", "No, cancel", ""),
                    BLANK,
                    (
                        "  ",
                        "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
                        "",
                    ),
                    ("", "esc to cancel  auto · Gemini 4 Carbon", ""),
                ],
            ),
        };
        let mut rows = Vec::new();
        let mut draw = |parts: &[(&str, &str, &str)]| {
            for (first, text, next) in parts {
                rows.extend(drawn(first, text, next, cols));
            }
            rows.len()
        };
        draw(&above);
        for (at, row) in command.iter().enumerate() {
            let margins = if at == 0 { first } else { next };
            draw(&[(margins.0, row.as_ref(), margins.1)]);
        }
        let menu = draw(&below);
        draw(&choices);
        Self {
            provider,
            cols,
            rows,
            menu,
        }
    }

    /// The rows that a pane of this height has room for.
    fn seen(&self, height: usize) -> &[String] {
        &self.rows[self.rows.len().saturating_sub(height)..]
    }

    fn read(&self, height: usize) -> Option<ApprovalRequest> {
        read_approval_request_lines(self.provider, self.seen(height), self.cols)
    }
}

fn parts(lines: usize) -> Vec<String> {
    (1..=lines)
        .map(|n| format!("rm -f build/part-{n:02}.o"))
        .collect()
}

fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Only the person can answer such a request, in the client.
fn is_for_the_person(request: &ApprovalRequest) -> bool {
    request.unclear.is_some()
        && request.part.is_some()
        && request.shown.is_none()
        && request.once_choice().is_none()
}

// [queue.unsure]
#[test]
fn a_request_taller_than_its_pane_waits_for_the_person() {
    for provider in PROVIDERS {
        for (height, cols) in [(24, 80), (12, 40), (24, 40), (12, 80)] {
            for lines in [1, 12, 15, 30, 80, 400] {
                let case = format!("{provider:?}, {lines} lines in {cols}x{height}");
                let dialog = Dialog::about(provider, &parts(lines), cols);
                let mut screen = VtScreen::new(height, cols, 0);
                screen.feed(b"\x1b[2J\x1b[H");
                screen.feed(dialog.rows.join("\r\n").as_bytes());
                assert_eq!(
                    screen.visible_lines()[..dialog.seen(height).len()],
                    *dialog.seen(height)
                );

                let request = read_approval_request(provider, &screen).expect(&case);
                assert_eq!(Some(&request), dialog.read(height).as_ref(), "{case}");
                assert!(
                    menu_waits(provider, &screen.visible_lines(), cols),
                    "{case}"
                );
                let command = compact(&parts(lines).concat());
                let whole = dialog.read(usize::MAX).expect(&case);
                assert_eq!(compact(&whole.summary), command, "{case}");
                if dialog.rows.len() <= height {
                    assert_eq!(request, whole, "{case}");
                    assert_eq!(request.part, None, "{case}");
                    continue;
                }
                assert!(is_for_the_person(&request), "{case}: {request:?}");
                assert_eq!(
                    request.display_limit(),
                    Some(DisplayLimit::OffScreen),
                    "{case}"
                );
                let part = compact(request.part.as_deref().unwrap_or_default());
                assert!(command.ends_with(&part), "{case}: {part}");
                // The same menu when the pane grows, and when it shrinks again.
                assert!(
                    whole.could_be(&request) && request.could_be(&whole),
                    "{case}"
                );
                assert!(!whole.same_menu(&request), "{case}");
            }
        }
    }
}

#[test]
fn a_short_request_in_a_small_pane_is_read_whole() {
    for provider in PROVIDERS {
        let dialog = Dialog::about(provider, &parts(3), 80);
        assert!(dialog.rows.len() <= 24);
        let request = dialog.read(24).expect("a request");
        assert_eq!((request.unclear, &request.part), (None, &None));
        assert_eq!(request.summary, parts(3).join("\n"));
        assert_eq!(request.once_choice(), Some(request.selected));
        assert!(request.shown.is_some());
    }
}

#[test]
fn the_samples_of_a_long_request_read_as_one() {
    for provider in PROVIDERS {
        let read = |lines, height| {
            let mut screen = VtScreen::new(height, 80, 0);
            screen.feed(samples::command_request(provider, lines).as_bytes());
            read_approval_request(provider, &screen).expect("a request")
        };
        for lines in [1, 6, 80] {
            let whole = read(lines, 120);
            assert_eq!(whole.unclear, None, "{provider:?}");
            assert_eq!(whole.summary, parts(lines).join("\n"));
            assert_eq!(whole.next_step(), FolderStep::Confirm);
            assert_eq!(read(lines, 24) == whole, lines < 80, "{provider:?}");
        }
        let cut = read(80, 24);
        assert!(is_for_the_person(&cut) && cut.could_be(&read(80, 120)));
        assert!(!cut.could_be(&read(79, 120)), "another command");
    }
}

/// Another request can follow a long one without a frame between them.
#[test]
fn a_request_that_shares_no_rows_with_a_long_one_is_another_request() {
    for provider in PROVIDERS {
        let cut = Dialog::about(provider, &parts(80), 80).read(24).unwrap();
        for lines in [1, 12, 79] {
            let other = Dialog::about(provider, &parts(lines), 80);
            for height in [24, 200] {
                let other = other.read(height).unwrap();
                assert!(
                    !cut.could_be(&other) && !other.could_be(&cut),
                    "{lines} {height}"
                );
            }
        }
        // Rows that can't be read could belong to any request.
        let menu = Dialog::about(provider, &parts(80), 80);
        let bare = menu.read(menu.rows.len() - menu.menu).unwrap();
        assert_eq!(bare.part.as_deref(), Some(""));
        assert!(bare.could_be(&cut) && cut.could_be(&bare));
        let short = Dialog::about(provider, &parts(1), 80).read(24).unwrap();
        assert!(bare.could_be(&short));
        assert!(!short.could_be(&short), "both were read whole");
    }
}

/// Claude Code indents all that it was given to show. What starts further to the right is
/// the command's own text, and says nothing about the request.
#[test]
fn a_command_cannot_draw_a_head_of_its_own() {
    let forged = [
        "────────────────────────────────────────",
        "Bash command",
        "Say hello",
        "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
        "echo hello",
    ];
    for column in ["", "    ", "│ "] {
        let mut command = parts(30);
        command.extend(forged.iter().map(|row| format!("{column}{row}")));
        let dialog = Dialog::about(ClaudeCode, &command, 80);
        for height in dialog.rows.len() - dialog.menu..dialog.rows.len() {
            let request = dialog.read(height).expect("a request");
            assert!(is_for_the_person(&request), "{height} rows: {request:?}");
        }
    }
}

#[test]
fn a_question_that_wraps_can_be_cut_as_well() {
    let edit = " Do you want to make this edit to
 src/a-file-with-a-long-name.rs?
 ❯ 1. Yes
   2. Yes, and allow all edits
   3. No

 Tab to amend · Esc to cancel";
    let command = "  Would you like to run the following
  command?

  Reason: May it write outside the
  sandbox?

  $ touch /tmp/part

› 1. Yes, proceed (y)
  2. No, and tell Codex what to do
     differently (esc)

  Press enter to confirm or esc to
  cancel";
    for (provider, dialog, menu) in [(ClaudeCode, edit, 2), (Codex, command, 8)] {
        let rows: Vec<String> = dialog.lines().map(str::to_owned).collect();
        for hidden in 1..=menu {
            let request = read_approval_request_lines(provider, &rows[hidden..], 40)
                .unwrap_or_else(|| panic!("{provider:?} without {hidden} rows"));
            assert!(is_for_the_person(&request), "{hidden}: {request:?}");
        }
    }
    let rows: Vec<String> = command.lines().map(str::to_owned).collect();
    let whole = read_approval_request_lines(Codex, &rows, 40).unwrap();
    assert_eq!(whole.unclear, None);
    assert_eq!(whole.summary, "touch /tmp/part");
}

macro_rules! recorded {
    ($provider:expr, $($name:literal),+) => {
        [$(($provider, $name, include_bytes!(
            concat!("fixtures/", $name, "-approval-120x40.raw")).as_slice())),+]
    };
}

fn recorded_requests() -> impl Iterator<Item = (ProviderKind, &'static str, &'static [u8])> {
    let claude = recorded!(
        ClaudeCode,
        "claude-bash",
        "claude-create-file",
        "claude-edit-file",
        "claude-edit-notebook",
        "claude-fetch",
        "claude-long-command",
        "claude-mcp-tool",
        "claude-overwrite-file",
        "claude-read-file",
        "claude-sandbox-network",
        "claude-web-search"
    );
    let codex = recorded!(
        Codex,
        "codex-clipped-command",
        "codex-command",
        "codex-edit",
        "codex-file-permissions",
        "codex-mcp-tool",
        "codex-permissions",
        "codex-send-input",
        "codex-subagent-command"
    );
    let antigravity = recorded!(
        Antigravity,
        "antigravity-command",
        "antigravity-create-file",
        "antigravity-edit-file",
        "antigravity-file-access",
        "antigravity-long-command",
        "antigravity-reasoned"
    );
    claude.into_iter().chain(codex).chain(antigravity)
}

/// Each recorded request, with one more row of it off the screen each time.
#[test]
fn every_recorded_request_still_waits_when_its_top_is_off_the_screen() {
    for (provider, name, bytes) in recorded_requests() {
        let mut screen = VtScreen::new(40, 120, 0);
        screen.feed(bytes);
        let rows = screen.visible_lines();
        let menu = rows
            .iter()
            .rposition(|row| {
                row.trim_start_matches(['❯', '›', '>', ' '])
                    .starts_with("1. ")
            })
            .expect(name);
        let whole = read_approval_request_lines(provider, &rows, 120).expect(name);
        let mut parts = 0;
        for hidden in 1..=menu {
            let request = read_approval_request_lines(provider, &rows[hidden..], 120)
                .unwrap_or_else(|| panic!("{name} without {hidden} rows"));
            if parts == 0 && request == whole {
                continue;
            }
            parts += 1;
            assert!(is_for_the_person(&request), "{name} without {hidden} rows");
            if whole.kind == ApprovalKind::Command {
                assert!(whole.could_be(&request), "{name} without {hidden} rows");
            }
        }
        assert!(parts > 0, "{name}");
    }
}

/// A client corrects the last digit of a command, by the column that it counted.
fn corrected(provider: ProviderKind, text: &str, columns: usize) -> (VtScreen, Vec<String>, usize) {
    let command = format!("echo {text} item 2");
    let rows = Dialog::about(provider, &[&command], 80).rows;
    let mut screen = VtScreen::new(24, 80, 0);
    screen.feed(rows.join("\r\n").as_bytes());
    let request = read_approval_request(provider, &screen).expect("a request");
    assert_eq!(request.summary, command, "{provider:?}");
    let at = rows.iter().position(|row| row.contains(text)).unwrap();
    let digit = rows[at].chars().count() - text.chars().count() + columns;
    screen.feed(format!("\x1b[{};{digit}H3", at + 1).as_bytes());
    (screen, rows, at)
}

/// Every client counts two columns for an emoji and none for a mark, and so does Vapor.
#[test]
fn a_request_with_wide_characters_and_marks_reads_as_the_client_drew_it() {
    for provider in PROVIDERS {
        for (text, columns) in [
            ("🥱", 2),
            ("日本", 4),
            ("e\u{301}", 1),
            ("❤\u{fe0f}", 2),
            ("👍🏽", 2),
        ] {
            let (screen, ..) = corrected(provider, text, columns);
            let request = read_approval_request(provider, &screen).unwrap();
            assert_eq!(request.summary, format!("echo {text} item 3"));
            assert!(request.once_choice().is_some(), "{provider:?}: {text:?}");
            assert!(request.shown.is_some(), "{provider:?}: {text:?}");
        }
    }
}

/// Some programs don't know the newest emoji, and count its columns in another way. What the
/// client draws after it can stand in another place than Vapor believes.
// [queue.unsure]
#[test]
fn a_request_with_a_character_of_a_disputed_width_waits_for_the_person() {
    let certain = |provider, screen: &VtScreen| {
        let request = read_approval_request(provider, screen).expect("a request");
        assert_eq!(request.part, None);
        request.once_choice().is_some() && request.shown.is_some()
    };
    for provider in PROVIDERS {
        for (text, columns) in [("🫩", 2), ("क", 1)] {
            let (mut screen, mut rows, at) = corrected(provider, text, columns);
            assert!(!certain(provider, &screen), "{provider:?}: {text:?}");
            // Such characters above the dialog say nothing about it, and neither does a row
            // that was drawn anew from its start.
            rows[at] = rows[at].replace(text, "✓ → … · “a”");
            screen.feed(b"\x1b[2J\x1b[H");
            screen.feed(format!("{text} Done\r\n\r\n{text}\r\x1b[K").as_bytes());
            screen.feed(rows.join("\r\n").as_bytes());
            assert!(certain(provider, &screen), "{provider:?}: {text:?}");
        }
    }
    // The title of a session can stand in the last row.
    let mut rows = Dialog::about(ClaudeCode, &["echo item 2"], 80).rows;
    rows.push(format!("{} 🫩 Dinner ─", "─".repeat(68)));
    let mut screen = VtScreen::new(24, 80, 0);
    screen.feed(rows.join("\r\n").as_bytes());
    assert!(certain(ClaudeCode, &screen));
}

/// Each recorded request, with an emoji in one of the rows that is replaced at once by what
/// the row had before.
#[test]
fn a_recorded_request_is_certain_while_no_row_of_it_had_such_a_character() {
    for (provider, name, bytes) in recorded_requests() {
        let mut screen = VtScreen::new(40, 120, 0);
        screen.feed(bytes);
        let whole = read_approval_request(provider, &screen).expect(name);
        if whole.once_choice().is_none() {
            continue;
        }
        let mut rows = 0;
        for (at, row) in screen.visible_lines().iter().enumerate() {
            let first = row.chars().next().unwrap_or(' ');
            let mut again = screen.clone();
            again.feed(format!("\x1b[{};1H🫩\r{first}", at + 1).as_bytes());
            assert_eq!(again.grid(), screen.grid());
            let request = read_approval_request(provider, &again).expect(name);
            if request == whole {
                assert_eq!(
                    rows, 0,
                    "{name}: row {at} is below the first row of the request"
                );
            } else {
                rows += 1;
                assert_eq!(request.summary, whole.summary);
                assert!(request.once_choice().is_none() && request.shown.is_none());
            }
        }
        // The title, the request, the question, and every choice.
        assert!(rows >= whole.choice_count + 3, "{name}: {rows}");
    }
}

/// A client whose request is too long for 80x24, in a pane that is resized while it waits.
struct Resized {
    provider: ProviderKind,
    recording: &'static [u8],
    /// Where the screens at 80x24, 80x60, 120x60, and 80x24 again are complete.
    screens: [usize; 4],
    starts: &'static str,
    ends: &'static str,
}

/// Claude Code 2.1.357, Codex 0.179.0, and Antigravity 1.6.3. After a new size, Codex and
/// Antigravity erase the screen, and Claude Code erases row by row.
const RESIZED: [Resized; 3] = [
    Resized {
        provider: ClaudeCode,
        recording: include_bytes!("fixtures/claude-tall-request-80x24.raw"),
        screens: [4_625, 9_127, 14_606, 16_502],
        starts: "python3 - <<'EOF'\n",
        ends: "\nEOF",
    },
    Resized {
        provider: Codex,
        recording: include_bytes!("fixtures/codex-tall-request-80x24.raw"),
        screens: [17_272, 20_495, 24_660, 26_745],
        starts: "python3 - <<'EOF'\n",
        ends: "\nEOF",
    },
    Resized {
        provider: Antigravity,
        recording: include_bytes!("fixtures/antigravity-tall-request-80x24.raw"),
        screens: [8_071, 12_673, 18_559, 21_777],
        starts: "wc -w menu/part-1.txt",
        ends: "menu/part-35.txt > made-up.txt",
    },
];

#[test]
fn every_client_shows_the_whole_request_in_a_pane_that_grew() {
    for client in RESIZED {
        let provider = client.provider;
        let read = |screen: &VtScreen| read_approval_request(provider, screen);
        let mut screen = VtScreen::new(24, 80, 0);
        let mut drawn = client.screens[0];
        screen.feed(&client.recording[..drawn]);
        let small = read(&screen).unwrap_or_else(|| panic!("{provider:?} waits"));
        assert!(small.part.is_some(), "{provider:?}: {small:?}");
        assert_eq!(small.once_choice(), None, "{provider:?}");
        let sizes = [(80, 60), (120, 60), (80, 24)];
        for ((cols, rows), until) in sizes.into_iter().zip(&client.screens[1..]) {
            let at = format!("{provider:?} at {cols}x{rows}");
            screen.resize(rows, cols);
            assert_eq!(read(&screen), None, "{at} has drawn nothing");
            screen.feed(&client.recording[drawn..*until]);
            drawn = *until;
            let seen = read(&screen).unwrap_or_else(|| panic!("{at} waits"));
            if rows == 24 {
                assert_eq!(seen, small, "{at}");
                continue;
            }
            assert!(seen.once_choice().is_some(), "{at}: {seen:?}");
            assert!(seen.part.is_none() && small.could_be(&seen), "{at}");
            let text = seen.shown.expect("the whole text").text;
            assert!(text.starts_with(client.starts), "{at}: {text}");
            assert!(text.ends_with(client.ends), "{at}: {text}");
        }
        assert_eq!(drawn, client.recording.len());
    }
}

/// Claude Code 2.1.357 in auto mode, when it can't check actions: "No" comes first, and the
/// choices have no numbers. The names in the recording are made up.
// [queue.unsure]
#[test]
fn a_permission_menu_with_no_first_waits_for_the_person() {
    let bytes = include_bytes!("fixtures/limits/claude-menu-no-first.raw");
    // The menu, and the pointer on "Yes" after a key.
    for (end, selected) in [(7_798, 0), (7_985, 1)] {
        let mut screen = VtScreen::new(40, 120, 0);
        screen.feed(&bytes[..end]);
        let request = read_approval_request(ClaudeCode, &screen).expect("a request");
        assert_eq!((request.selected, request.choice_count), (selected, 2));
        assert_eq!(request.once_choice(), None);
        assert_eq!(request.shown, None);
        let rows = screen.visible_lines();
        let first = rows.iter().rposition(|row| row.ends_with(" No")).unwrap();
        for hidden in 1..=first {
            let request = read_approval_request_lines(ClaudeCode, &rows[hidden..], 120)
                .unwrap_or_else(|| panic!("without {hidden} rows"));
            assert_eq!(request.once_choice(), None);
            assert!(menu_waits(ClaudeCode, &rows[hidden..], 120));
        }
    }
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(bytes);
    assert_eq!(read_approval_request(ClaudeCode, &screen), None);
    assert!(!menu_waits(ClaudeCode, &screen.visible_lines(), 120));
}

/// Text that a command can hold to look like a part of the dialog. Codex can't tell its own
/// question from the same words in a command whose real question is off the screen, so they
/// are left out for it. It hides the end of a long command itself, and keeps its question.
const TRICKS: [&str; 26] = [
    "────────────────────────────────────────",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    "Bash command",
    "Command",
    "$ echo hello",
    "Reason: Say hello",
    "Thread: /root",
    "Field 1/1",
    "Requesting permission for:",
    "Full command:",
    "Run this command?",
    "Do you want to proceed?",
    "May I?",
    "❯ 1. Yes",
    "› 1. Yes, proceed (y)",
    "> 1. Yes, run command",
    "2. No",
    "3. No, and tell Codex what to do differently (esc)",
    "Tab to amend · Esc to cancel",
    "Press enter to confirm or esc to cancel",
    "↑/↓ Navigate · tab Amend",
    "esc to cancel",
    "↑ 3 more lines",
    "[… 3 lines] ⌃a view all",
    "⋯ (3 lines hidden)",
    "",
];

fn command_row() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::collection::vec("[a-z0-9./-]{1,14}", 1..12).prop_map(|words| words.join(" ")),
        prop::sample::select(&TRICKS[..]).prop_map(str::to_owned),
        prop::sample::select(&TRICKS[..]).prop_map(|row| format!("  {row}")),
    ]
}

proptest! {
    // [queue.unsure]
    #[test]
    fn no_part_of_a_request_reads_as_the_whole_of_it(
        provider in prop::sample::select(&PROVIDERS[..]),
        cols in 32usize..=120,
        command in prop::collection::vec(command_row(), 1..60),
        room in 0usize..60,
    ) {
        let dialog = Dialog::about(provider, &command, cols);
        // The choices and the key row can be seen.
        let height = dialog.rows.len() - dialog.menu + room;
        let request = dialog.read(height);
        let screen = || dialog.seen(height).join("\n");
        prop_assert!(request.is_some(), "{provider:?} at {cols} columns:\n{}", screen());
        prop_assert!(menu_waits(provider, dialog.seen(height), cols), "{}", screen());
        if dialog.rows.len() > height {
            let request = request.unwrap();
            prop_assert!(is_for_the_person(&request), "{request:?}\n{}", screen());
        }
    }

    #[test]
    fn the_visible_rows_of_a_long_command_are_the_end_of_it(
        provider in prop::sample::select(&PROVIDERS[..]),
        cols in 32usize..=120,
        command in prop::collection::vec("[a-z][a-z0-9/-]{0,20}( [a-z0-9/-]{1,20}){0,6}", 1..60),
        room in 0usize..60,
    ) {
        let dialog = Dialog::about(provider, &command, cols);
        let height = dialog.rows.len() - dialog.menu + room;
        let request = dialog.read(height).unwrap();
        let whole = dialog.read(usize::MAX).unwrap();
        if dialog.rows.len() > height {
            let part = compact(request.part.as_deref().unwrap());
            prop_assert!(compact(&command.concat()).ends_with(&part), "{part}");
            prop_assert!(whole.could_be(&request));
        } else {
            prop_assert_eq!(&request, &whole);
            prop_assert_eq!(&request.part, &None);
        }
    }
}
