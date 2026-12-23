// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Claude Code 2.1.357 in its classic renderer, which the client also chooses by itself after
//! two starts that ended early. In a session with a title it leaves a rule with that title
//! directly under every dialog, as the last row of the screen.
//!
//! The screens were recorded in a terminal of 40 rows against a stand-in service with made-up
//! names. One title is short and the other fills its rule.

use vapor_vt::{
    ApprovalKind, ClaudeCodeState, ClientDialog, LimitMenu, LimitedModel, ProviderKind, VtScreen,
    classify_claude_code, claude_limited_model, client_dialog_lines, has_empty_working_composer,
    menu_waits, offers_paid_usage, read_account_copy_question, read_approval_request,
    read_claude_limit_menu, read_folder_question, samples, shows_draft,
};

const CLAUDE: ProviderKind = ProviderKind::ClaudeCode;

/// A title, the width of the terminal, and its screens.
const RECORDED: [(&str, usize, &str); 6] = [
    ("short", 80, include_str!("fixtures/classic/short-80.txt")),
    ("short", 104, include_str!("fixtures/classic/short-104.txt")),
    ("short", 156, include_str!("fixtures/classic/short-156.txt")),
    ("long", 80, include_str!("fixtures/classic/long-80.txt")),
    ("long", 104, include_str!("fixtures/classic/long-104.txt")),
    ("long", 156, include_str!("fixtures/classic/long-156.txt")),
];

fn drawn<T: AsRef<str>>(rows: &[T], cols: usize) -> VtScreen {
    let mut screen = VtScreen::new(48, cols, 0);
    for (at, row) in rows.iter().enumerate() {
        screen.feed(format!("\x1b[{};1H{}", at + 1, row.as_ref()).as_bytes());
    }
    screen
}

/// What every reader of Claude Code's screens says about one.
#[derive(Clone, Debug, PartialEq)]
struct Reading {
    state: ClaudeCodeState,
    draft: bool,
    working: bool,
    /// A menu holds the keyboard.
    waits: bool,
    dialog: Option<ClientDialog>,
    limit: Option<LimitMenu>,
    model: Option<LimitedModel>,
    paid: bool,
    /// What can be allowed once, by its first line, or why nothing can.
    request: Option<Result<(ApprovalKind, String), String>>,
    folder: bool,
    copy: bool,
}

fn read(screen: &VtScreen) -> Reading {
    let lines = screen.visible_lines();
    Reading {
        state: classify_claude_code(screen),
        draft: shows_draft(CLAUDE, screen),
        working: has_empty_working_composer(CLAUDE, screen),
        waits: menu_waits(CLAUDE, &lines, screen.cols()),
        dialog: client_dialog_lines(CLAUDE, &lines),
        limit: read_claude_limit_menu(screen),
        model: claude_limited_model(screen),
        paid: offers_paid_usage(screen),
        request: read_approval_request(CLAUDE, screen).map(|request| match request.unclear {
            Some(why) => Err(why.to_string()),
            None => Ok((
                request.kind,
                request.summary.lines().next().unwrap_or_default().into(),
            )),
        }),
        folder: read_folder_question(CLAUDE, screen).is_some(),
        copy: read_account_copy_question(screen).is_some(),
    }
}

/// What the readers have to say about a screen that shows `what`.
fn expected(what: &str, cols: usize) -> Reading {
    let editor = |state| Reading {
        state,
        draft: false,
        working: false,
        waits: false,
        dialog: None,
        limit: None,
        model: None,
        paid: false,
        request: None,
        folder: false,
        copy: false,
    };
    let menu = Reading {
        waits: true,
        ..editor(ClaudeCodeState::Unknown)
    };
    let request = |kind, text: &str| Reading {
        request: Some(Ok((kind, text.into()))),
        ..menu.clone()
    };
    let limit = |selected| Reading {
        limit: Some(LimitMenu { selected, wait: 1 }),
        paid: true,
        waits: true,
        ..editor(ClaudeCodeState::LimitDialog)
    };
    match what {
        "empty" | "after-turn" => editor(ClaudeCodeState::EmptyInputBox),
        "draft" | "waits-draft" => Reading {
            draft: true,
            ..editor(ClaudeCodeState::Unknown)
        },
        "working" => Reading {
            working: true,
            ..editor(ClaudeCodeState::Working)
        },
        "command" => request(ApprovalKind::Command, "wc -l menu.txt > lines.txt"),
        "write" => request(ApprovalKind::Edit, "prices.txt"),
        "edit" => request(ApprovalKind::Edit, "menu.txt"),
        "fetch" => request(ApprovalKind::Fetch, "https://example.com/menu"),
        "long-command" if cols == 156 => request(ApprovalKind::Command, "python3 - <<'EOF'"),
        // Its top doesn't fit on the screen.
        "long-command" => Reading {
            request: Some(Err("Vapor can't see where the request starts.".into())),
            ..menu
        },
        "question" => Reading {
            dialog: Some(ClientDialog::Question),
            ..menu
        },
        "plan" => menu,
        "limit-menu" => limit(0),
        "limit-menu-second" => limit(1),
        "opus-menu" => Reading {
            model: Some(LimitedModel::Named("Opus".into())),
            ..limit(0)
        },
        "waits" => editor(ClaudeCodeState::ClientResetWait),
        _ => panic!("no reading is known for {what}"),
    }
}

#[test]
fn every_reader_knows_the_classic_screens_of_a_session_with_a_title() {
    let mut wrong = String::new();
    for (title, cols, text) in RECORDED {
        for screen in text.split("=== ").skip(1) {
            let (what, rows) = screen.split_once('\n').unwrap();
            let rows: Vec<&str> = rows.lines().collect();
            let got = read(&drawn(&rows, cols));
            let want = expected(what, cols);
            if got != want {
                wrong +=
                    &format!("\n{what}, {title} title, {cols} columns\n  {got:?}\nnot {want:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same dialog reads the same in both renderers: a title under it says nothing.
#[test]
fn a_title_under_a_dialog_changes_no_reading() {
    let recorded = [
        &include_bytes!("fixtures/claude-ask-user-question-120x40.raw")[..],
        include_bytes!("fixtures/claude-bash-approval-120x40.raw"),
        include_bytes!("fixtures/claude-edit-file-approval-120x40.raw"),
        include_bytes!("fixtures/claude-exit-plan-question-120x40.raw"),
        include_bytes!("fixtures/claude-fetch-approval-120x40.raw"),
        include_bytes!("fixtures/claude-folder-question-120x40.raw"),
        include_bytes!("fixtures/claude-mcp-tool-approval-120x40.raw"),
        include_bytes!("fixtures/limits/claude-menu-no-first.raw"),
        include_bytes!("fixtures/limits/claude-opus-limit.raw"),
        samples::CLAUDE_LIMIT_MENU.as_bytes(),
    ];
    for (at, bytes) in recorded.into_iter().enumerate() {
        let mut screen = VtScreen::new(40, 120, 0);
        screen.feed(bytes);
        let mut rows = screen.visible_lines();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        let plain = read(&drawn(&rows, 120));
        assert!(plain.waits || plain.folder, "recording {at}: {plain:?}");
        for title in [
            "Dinner plans",
            "esc to cancel",
            "1. Yes",
            "Upgrade the ☕ credits page",
            &"Dinner plans ".repeat(9),
        ] {
            let dashes = 117 - title.chars().count();
            let rule = format!("{} {title} ─", "─".repeat(dashes));
            let titled: Vec<&str> = rows.iter().map(String::as_str).chain([&*rule]).collect();
            assert_eq!(
                read(&drawn(&titled, 120)),
                plain,
                "{title:?} under recording {at}"
            );
        }
    }
}
