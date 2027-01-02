// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Property tests for the screen readers on rows no client ever drew.

use proptest::prelude::*;
use vapor_vt::{
    AntigravityState, ClaudeCodeState, ClaudePanel, CodexState, LimitedModel, ProviderKind,
    ScreenClassification, VtScreen, classify, classify_antigravity_lines,
    classify_claude_code_lines, classify_codex_lines, claude_limited_model_lines, claude_panel,
    claude_reported_panel, claude_side_question_open, has_empty_working_composer, menu_waits,
    question::{Control, read_live_question, read_question},
    read_account_copy_question, read_account_copy_question_lines, read_approval_request,
    read_approval_request_lines, read_folder_question, read_folder_question_lines,
};

const RULE: &str = "────────────────────────────────────────────────────────────────────────";

/// Rows of the dialogs, notices and composers the readers look for, and rows near them.
const FRAGMENTS: &[&str] = &[
    "",
    RULE,
    "────────────",
    "╭──────────────╮",
    "│ ❯            │",
    "╰──────────────╯",
    "❯ ",
    "❯ fix the build",
    "› ",
    "› Ask Codex to do anything",
    "› fix the build",
    ">",
    "> fix the build",
    "  ? for shortcuts",
    "? for shortcuts                  auto · Gemini 4 Carbon · medium",
    "esc to cancel                    auto · Gemini 4 Carbon · medium",
    "  esc to interrupt",
    "  GPT-6.2-Astra high · ~/work",
    "  ← for agents · ? for shortcuts",
    "  ⏵⏵ auto mode on (shift+tab to cycle)",
    "✽ Thinking… (12s · ↓ 1.2k tokens · esc to interrupt)",
    "✻ Cooked for 42m",
    "• Working (12s • esc to interrupt)",
    "• Done.",
    "⏺ Done.",
    "⣷  Generating...",
    "You've hit your usage limit",
    "■ You've hit your usage limit. Try again at 3:13 PM.",
    "■ You’ve hit your usage limit. Try again later.",
    "You've reached your usage limit for today.",
    "5-hour limit reached. Upgrade to continue.",
    "  ⚠ Usage limit reached · limit resets 10pm",
    "    Continuing automatically at 10pm · Esc to cancel",
    "limit resets 10pm",
    "Waiting for reset...",
    " You've hit your limit for this model.",
    "  You've hit your Fable limit",
    " ❯ 1. Stop and wait for limit to reset",
    "   1. Stop and wait for limit to reset",
    "   2. Wait here, then continue automatically at 10pm",
    "   3. Switch to usage credits",
    "   2. Switch to usage credits (pay-as-you-go)",
    " Enter to confirm · Esc to cancel",
    "▔▔▔▔▔▔▔▔▔▔▔▔",
    "❯ /btw Which input failed?",
    "  /btw Which input failed?",
    "  c to copy · f to fork · esc to close",
    "  esc to close",
    "Background update waiting while this panel is open",
    "3 background updates waiting while this pa…",
    "  Settings  Status   Config   Usage   Stats",
    "  Settings Error",
    "  Auto mode can't check actions in",
    "  this session",
    "❯ Press up to edit queued messages",
    "❯ Press up to edit queued mes…",
    "❯ Message @reviewer…",
    "❯ Message …",
    "  Now using usage credits",
    "Do you trust the files in this folder?",
    " ❯ 1. Yes, proceed",
    "   2. No, exit",
    " Accessing workspace:",
    " /tmp/vapor-fixture/project",
    " Quick safety check: Is this a project you created or one you trust?",
    " ❯ No, exit",
    "   No, exit",
    "   Yes, I trust this folder",
    " ❯ Yes, I trust this folder",
    "  Folder access",
    "  /tmp/vapor-fixture/project",
    "  Trust this folder? Codex can read, edit, and run files.",
    "› 1. Trust and continue",
    "  1. Trust and continue",
    "  2. Back to Agent Command Center",
    "  enter continue · esc back",
    "Accessing workspace:",
    "/tmp/vapor-fixture/project",
    "Do you trust the contents of this project?",
    "> Yes, I trust this folder",
    "  No, exit",
    "  ↑/↓ Navigate · enter Confirm",
    "Approve command? Yes / No",
    "Requesting permission for:",
    "Run this command?",
    "> 1. Yes, run command",
    "  2. Yes, and always allow in this conversation",
    "  3. Yes, and always allow for commands that start with 'cargo'",
    "  4. No, cancel",
    "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
    "esc to cancel",
    "Usage limit reached",
    "Request a limit increase from your owner to continue using codex. Request increase?",
    "› 1. Yes (y)",
    "  2. No (default) (n)",
    "  enter select · esc back",
    "Approaching rate limits",
    "Switch to gpt-6.2-mini for lower credit usage?",
    "› 1. Switch to gpt-6.2-mini",
    "  2. Keep current model",
    "  3. Keep current model (never show again)",
    " Bash command",
    " Create file",
    " notes.txt",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    " echo vapor-ok > /tmp/x",
    " Do you want to proceed?",
    " Do you want to create notes.txt?",
    " ❯ 1. Yes",
    "   1. Yes",
    "   2. Yes, and always allow access to /tmp from this project",
    "   3. No",
    " Tab to amend · ctrl+x r to report unwanted prompt · Esc to cancel",
    "  Would you like to run the following command?",
    "  Reason: Allow this exact command?",
    "  $ echo vapor-ok > /tmp/x",
    "› 1. Yes, proceed (y)",
    "  2. Yes, and don't ask again for commands that start with `echo` (p)",
    "  3. No, and tell Codex what to do differently (esc)",
    "  Press enter to confirm or esc to cancel",
    "Reason: The command sends an HTTP POST request.",
    "   curl -s -X POST https://example.com",
    COPY_RULE,
    "  This session belongs to another account",
    "  Started as    another account",
    "  Logged in as  user@example.com",
    "  ❯ Exit Claude Code",
    "    Exit Claude Code",
    "    Change login",
    "  ❯ Change login",
    "    Copy to user@example.com and continue",
    "  ❯ Copy to user@example.com and continue",
    "  Enter to confirm · Esc to exit",
    "  Copy this session to user@example.com?",
    "  Continuing this conversation in a new account shares its history.",
    "    Continue",
    "  ❯ Continue",
    "    Go Back",
    "  ❯ Go Back",
    "  Enter to confirm · Esc to cancel",
    "  Ask · Parser",
    "  Which parser should stay?",
    "  │ Which parser should stay?",
    "  │",
    "  ❯ 1. Old",
    "    1. Old",
    "       Use the old one",
    "    2. Type something else",
    "  ❯ 2. Type something else",
    "  ↑/↓ to navigate · enter to select · esc to cancel",
    "  enter to select · esc to cancel",
];

/// The rule Claude Code draws over its question about another account's conversation.
const COPY_RULE: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔";

fn row() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => prop::sample::select(FRAGMENTS).prop_map(str::to_owned),
        // A fragment at another column, as a quote or a tool's output would put it.
        2 => (0usize..6, prop::sample::select(FRAGMENTS))
            .prop_map(|(indent, row)| format!("{}{row}", " ".repeat(indent))),
        1 => "[ -~]{0,60}",
        // Anything at all: wide, combining, invisible and lookalike characters.
        1 => "\\PC{0,40}",
        1 => any::<String>(),
    ]
}

/// Whole screens' worth of rows in the order a client draws them: on their own, each of
/// these is a dialog, a limit or a composer.
const BLOCKS: &[&[&str]] = &[
    // Claude Code: the folder question, its older layout, both limit menus, and a composer
    // waiting at the limit.
    &[
        RULE,
        " Accessing workspace:",
        "",
        " /tmp/vapor-fixture/project",
        "",
        " Quick safety check: Is this a project you created or one you trust?",
        "",
        " ❯ No, exit",
        "   Yes, I trust this folder",
        "",
        " Enter to confirm · Esc to cancel",
    ],
    &[
        RULE,
        " Do you trust the files in this folder?",
        "",
        " /tmp/vapor-fixture/project",
        "",
        " ❯ 1. Yes, proceed",
        "   2. No, exit",
        "",
        " Enter to confirm · Esc to cancel",
    ],
    &[
        " You've hit your limit for this model.",
        "",
        " ❯ 1. Stop and wait for limit to reset",
        "   2. Wait here, then continue automatically at 10pm",
        "   3. Switch to usage credits",
        "",
        " Enter to confirm · Esc to cancel",
    ],
    &[
        " ❯ 1. Stop and wait for limit to reset",
        "   2. Switch to usage credits (pay-as-you-go)",
        "   3. Upgrade your plan",
    ],
    &[
        RULE,
        "❯ ",
        RULE,
        "  ⚠ Usage limit reached · limit resets 10pm",
        "    Continuing automatically at 10pm · Esc to cancel",
    ],
    // Claude Code's two questions about a conversation another account started.
    &[
        COPY_RULE,
        "  This session belongs to another account",
        "",
        "  Started as    another account",
        "  Logged in as  user@example.com",
        "",
        "  ❯ Exit Claude Code",
        "    Change login",
        "    Copy to user@example.com and continue",
        "",
        "",
        "  Enter to confirm · Esc to exit",
    ],
    &[
        COPY_RULE,
        "  Copy this session to user@example.com?",
        "",
        "  Continuing this conversation in a new account shares its history.",
        "",
        "    Continue",
        "  ❯ Go Back",
        "",
        "",
        "  Enter to confirm · Esc to cancel",
    ],
    // Claude Code's own question.
    &[
        RULE,
        "  Ask · Parser",
        "",
        "  Which parser should stay?",
        "  ❯ 1. Old",
        "       Use the old one",
        "    2. Type something else",
        "",
        "  ↑/↓ to navigate · enter to select · esc to cancel",
    ],
    // Codex: the folder question, the refusal above an editor, and both limit pickers.
    &[
        "  Folder access",
        "  /tmp/vapor-fixture/project",
        "",
        "  Trust this folder? Codex can read, edit, and run files.",
        "",
        "› 1. Trust and continue",
        "  2. Back to Agent Command Center",
        "",
        "  enter continue · esc back",
    ],
    &[
        "■ You’ve hit your usage limit. Try again at 3:13 PM.",
        "",
        "› Ask Codex to do anything",
        "",
        "  GPT-6.2-Astra high · ~/work",
    ],
    &[
        "Usage limit reached",
        "Request a limit increase from your owner to continue using codex. Request increase?",
        "",
        "› 1. Yes (y)",
        "  2. No (default) (n)",
        "",
        "  enter select · esc back",
    ],
    &[
        "■ You've hit your usage limit. Try again at 3:13 PM.",
        "",
        "  Approaching rate limits",
        "  Switch to gpt-6.2-mini for lower credit usage?",
        "",
        "› 1. Switch to gpt-6.2-mini",
        "  2. Keep current model",
        "  3. Keep current model (never show again)",
        "",
        "  enter select · esc back",
    ],
    // Antigravity: the quota notice, folder question, and command approval.
    &[
        "⚠ Individual quota reached. Please upgrade your",
        "subscription to increase your limits. Resets in 3m.",
        "Error ID: 11111111-2222-4333-8444-555555555555-1234",
        "",
        RULE,
        ">",
        RULE,
        "? for shortcuts",
    ],
    &[
        "Accessing workspace:",
        "",
        "/tmp/vapor-fixture/project",
        "",
        "Do you trust the contents of this project?",
        "",
        "> Yes, I trust this folder",
        "  No, exit",
        "",
        "  ↑/↓ Navigate · enter Confirm",
    ],
    &[
        "Requesting permission for:",
        "   cargo test",
        "",
        "Run this command?",
        "> 1. Yes, run command",
        "  2. Yes, and always allow in this conversation",
        "  3. Yes, and always allow for commands that start with 'cargo'",
        "  4. No, cancel",
        "",
        "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
        "esc to cancel",
    ],
];

/// Rows in sequence: single rows, and whole blocks in the order a client draws them.
fn rows(most: usize) -> impl Strategy<Value = Vec<String>> {
    let chunk = prop_oneof![
        3 => row().prop_map(|row| vec![row]),
        1 => prop::sample::select(BLOCKS)
            .prop_map(|block| block.iter().map(|row| (*row).to_owned()).collect()),
    ];
    prop::collection::vec(chunk, 0..=most / 3)
        .prop_map(|chunks| chunks.into_iter().flatten().collect())
}

const PROVIDERS: [ProviderKind; 4] = [
    ProviderKind::Grok,
    ProviderKind::ClaudeCode,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Live {
    Idle,
    Working,
    Draft,
}

/// The bottom of a client's screen: a turn's status when one runs, and its composer.
fn composer(provider: ProviderKind, live: Live) -> Vec<&'static str> {
    let working = live == Live::Working;
    let draft = live == Live::Draft;
    let mut bottom = Vec::new();
    match provider {
        ProviderKind::Grok => return vapor_vt::samples::grok_composer(working, draft),
        ProviderKind::ClaudeCode => {
            if working {
                bottom.extend(["✽ Thinking… (12s · ↓ 1.2k tokens · esc to interrupt)", ""]);
            }
            bottom.extend([
                RULE,
                if draft { "❯ fix the build" } else { "❯ " },
                RULE,
                "  ? for shortcuts",
            ]);
        }
        ProviderKind::Codex => {
            if working {
                bottom.extend(["• Working (12s • esc to interrupt)", ""]);
            }
            bottom.extend([
                if draft {
                    "› fix the build"
                } else {
                    "› Ask Codex to do anything"
                },
                "",
                "  GPT-6.2-Astra high · ~/work",
                "  ← for agents · ? for shortcuts",
            ]);
        }
        ProviderKind::Antigravity => {
            if working {
                bottom.push("⣷  Generating...");
            }
            bottom.extend([
                RULE,
                if draft { "> fix the build" } else { ">" },
                RULE,
                if working {
                    "esc to cancel                    auto · Gemini 4 Carbon · medium"
                } else {
                    "? for shortcuts                  auto · Gemini 4 Carbon · medium"
                },
            ]);
        }
    }
    bottom
}

/// Whether `lines` read as a dialog or a limit, and whether they read as an empty composer.
fn read(provider: ProviderKind, lines: &[String]) -> (bool, bool) {
    match provider {
        ProviderKind::ClaudeCode => {
            let state = classify_claude_code_lines(lines);
            (
                matches!(
                    state,
                    ClaudeCodeState::FolderTrustDialog
                        | ClaudeCodeState::LimitDialog
                        | ClaudeCodeState::ClientResetWait
                ),
                state == ClaudeCodeState::EmptyInputBox,
            )
        }
        ProviderKind::Codex => {
            let state = classify_codex_lines(lines);
            (
                matches!(
                    state,
                    CodexState::UsageLimitRefusal | CodexState::RateLimitWarning
                ),
                state == CodexState::EmptyInputBox,
            )
        }
        ProviderKind::Grok => {
            use vapor_vt::{GrokState, ScreenClassification::Grok};
            let state = vapor_vt::classify_lines(provider, lines, None, None);
            (
                matches!(
                    state,
                    Grok(GrokState::CommandApprovalPrompt | GrokState::UsageLimitRefusal)
                ),
                state == Grok(GrokState::EmptyInputBox),
            )
        }
        ProviderKind::Antigravity => {
            let state = classify_antigravity_lines(lines);
            (
                matches!(
                    state,
                    AntigravityState::WorkspaceTrustDialog
                        | AntigravityState::CommandApprovalPrompt
                        | AntigravityState::UsageLimitRefusal
                ),
                state == AntigravityState::EmptyInputBox,
            )
        }
    }
}

/// The generator has teeth: every block, alone on a screen, is read as a dialog or a limit
/// by one of the readers. The property below is that none is once a composer is under it.
#[test]
fn every_block_alone_is_a_dialog_or_a_limit() {
    for block in BLOCKS {
        let lines: Vec<String> = block.iter().map(|row| (*row).to_owned()).collect();
        let read_by_some = read_account_copy_question_lines(&lines, 200).is_some()
            || read_question(ProviderKind::ClaudeCode, &lines).is_some()
            || PROVIDERS.iter().any(|provider| {
                read(*provider, &lines).0
                    || read_folder_question_lines(*provider, &lines, 200).is_some()
            });
        assert!(read_by_some, "{block:#?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn antigravity_quota_survives_byte_chunks(
        chunk in 1..=96usize, hours in 0..=168u8, minutes in 0..60u8, seconds in 0..60u8,
        step in 1..=99999u32,
    ) {
        let frame = vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT
            .replace("21h4m32s", &format!("{hours}h{minutes}m{seconds}s"))
            .replace("-1234", &format!("-{step}"));
        let mut screen = VtScreen::new(12, 54, 0);
        for bytes in frame.as_bytes().chunks(chunk) {
            screen.feed(bytes);
        }
        prop_assert_eq!(vapor_vt::classify_antigravity(&screen), AntigravityState::UsageLimitRefusal);
        prop_assert_eq!(
            vapor_vt::antigravity_limit_id(&screen),
            Some(format!("11111111-2222-4333-8444-555555555555-{step}"))
        );
    }

    #[test]
    fn antigravity_pro_quota_survives_byte_chunks(
        chunk in 1..=96usize, hour in 1..=12u8, minute in 0..60u8, am in any::<bool>(),
        step in 1..=99999u32, layout in 0..3u8, dated in any::<bool>(),
    ) {
        let period = if am { "AM" } else { "PM" };
        let date = if dated { "Oct 15 at " } else { "" };
        let (frame, cols) = match layout {
            0 => (vapor_vt::samples::ANTIGRAVITY_PRO_LIMIT.to_owned(), 54),
            1 => (vapor_vt::samples::antigravity_pro_picker(), 54),
            _ => (vapor_vt::samples::ANTIGRAVITY_PRO_UPGRADE_MENU.to_owned(), 80),
        };
        let frame = frame
            .replace("9:05 PM", &format!("{date}{hour}:{minute:02} {period}"))
            .replace("-1234", &format!("-{step}"));
        let mut screen = VtScreen::new(32, cols, 0);
        for bytes in frame.as_bytes().chunks(chunk) {
            screen.feed(bytes);
        }
        prop_assert_eq!(
            vapor_vt::antigravity_limit_id(&screen),
            Some(format!("11111111-2222-4333-8444-555555555555-{step}"))
        );
    }

    #[test]
    fn readers_never_panic_on_arbitrary_rows(lines in rows(48), cols in 0usize..=160) {
        // A model is named only where the screen is Claude's limit menu, and only in words.
        match claude_limited_model_lines(&lines) {
            Some(LimitedModel::Named(name)) => {
                prop_assert_eq!(classify_claude_code_lines(&lines), ClaudeCodeState::LimitDialog);
                prop_assert!(!name.is_empty() && name.chars().count() <= 24);
                prop_assert!(!name.chars().any(char::is_control));
            }
            Some(LimitedModel::Unnamed) => {
                prop_assert_eq!(classify_claude_code_lines(&lines), ClaudeCodeState::LimitDialog);
            }
            None => {}
        }
        if let Some(question) = read_account_copy_question_lines(&lines, cols) {
            prop_assert!(question.selected < question.choice_count);
            prop_assert!(question.accept < question.choice_count);
            prop_assert_eq!(question.login.matches('@').count(), 1);
            prop_assert!(question.copies_to(&question.login.to_uppercase()));
            let _ = question.next_step().key_bytes();
            // Width only ever takes a reading away, and the dialog is never another state.
            let wide = read_account_copy_question_lines(&lines, usize::MAX);
            prop_assert_eq!(wide.as_ref(), Some(&question));
            prop_assert_eq!(classify_claude_code_lines(&lines), ClaudeCodeState::Unknown);
        }
        // Vapor moves the pointer to the choice with the number that the person picks.
        if let Some(question) = read_question(ProviderKind::ClaudeCode, &lines) {
            match question.control {
                Control::Choices { labels, selected } => {
                    prop_assert!((1..=labels.len()).contains(&selected));
                }
                _ => prop_assert!(false, "{:#?}", lines),
            }
            prop_assert_eq!(classify_claude_code_lines(&lines), ClaudeCodeState::Unknown);
        }
        // A side question has the keyboard, so there is no editor and no menu to answer.
        let panel = claude_panel(&lines, cols);
        if claude_side_question_open(&lines) {
            prop_assert_eq!(classify_claude_code_lines(&lines), ClaudeCodeState::Unknown);
            prop_assert!(!menu_waits(ProviderKind::ClaudeCode, &lines, cols));
            prop_assert_eq!(&panel, &Some(ClaudePanel::Opened("/btw".into())));
        }
        let reported = claude_reported_panel(&lines, cols);
        for panel in [panel, reported] {
            if let Some(ClaudePanel::Opened(title) | ClaudePanel::Titled(title)) = panel {
                // What stays of a command is one word.
                prop_assert!(!title.starts_with('/') || !title.contains(' '), "{:?}", title);
                prop_assert!(title.starts_with(|ch: char| ch == '/' || ch.is_alphanumeric()));
            }
        }
        for provider in PROVIDERS {
            let _ = read(provider, &lines);
            let _ = menu_waits(provider, &lines, cols);
            if let Some(question) = read_folder_question_lines(provider, &lines, cols) {
                prop_assert!(question.selected < question.choice_count);
                prop_assert!(question.accept < question.choice_count);
                let _ = question.next_step().key_bytes();
                let _ = question.names_only(&lines, &lines);
                // Width only ever takes a reading away.
                let wide = read_folder_question_lines(provider, &lines, usize::MAX);
                prop_assert_eq!(wide.as_ref(), Some(&question));
            }
            if let Some(request) = read_approval_request_lines(provider, &lines, cols) {
                prop_assert!(request.selected < request.choice_count);
                prop_assert_eq!(request.approve_once, 0);
                prop_assert!(!request.summary.trim().is_empty());
                let _ = request.next_step().key_bytes();
            }
        }
    }

    /// Bytes no client wrote never make a reader panic, and any request read from them
    /// keeps its indices in range.
    #[test]
    fn approval_readers_never_panic_on_arbitrary_bytes(
        bytes in prop::collection::vec(any::<u8>(), 0..2048),
        rows in 1usize..=48,
        cols in 1usize..=160,
    ) {
        let mut screen = VtScreen::new(rows, cols, 0);
        screen.feed(&bytes);
        let _ = screen.claude_writes_elsewhere();
        for provider in PROVIDERS {
            let _ = menu_waits(provider, &screen.visible_lines(), cols);
            let _ = claude_side_question_open(&screen.visible_lines());
            let _ = claude_panel(&screen.visible_lines(), cols);
            let _ = claude_reported_panel(&screen.visible_lines(), cols);
            let _ = read_live_question(provider, &screen, &screen.visible_lines());
            if let Some(request) = read_approval_request(provider, &screen) {
                prop_assert!(request.selected < request.choice_count);
            }
        }
    }

    /// Whatever stands above it, an editor that writes to an open agent or to the person's team
    /// never reads as the empty editor of the conversation. The cursor can be in the list of agents.
    /// A session at its limit can go on elsewhere from both, unless the agent works.
    #[test]
    fn an_editor_for_an_agent_or_the_team_never_reads_as_the_conversations_own(
        above in rows(40),
        hint in prop::sample::select(vec![
            "Message @reviewer…", "Message @re…", "Message …", "Message the team in builds…",
        ]),
        below in prop::sample::select(vec![
            "  ? for shortcuts",
            "  esc to interrupt",
            "  ⚠ Usage limit reached · limit resets 10pm",
            "  ◯ main",
        ]),
        listed in any::<bool>(),
    ) {
        let claude = ProviderKind::ClaudeCode;
        let cursor = if listed {
            "\r\n\r\n  ◯ main\r\n❯ ⏺ reviewer  Look for empty input\r"
        } else {
            "\x1b[35;3H"
        };
        let above = above.join("\r\n");
        let mut screen = VtScreen::new(40, 72, 0);
        screen.feed(
            format!(
                "{above}\x1b[34;1H\x1b[J{RULE}\r\n❯\u{a0}\x1b[2m{hint}\x1b[22m\r\n{RULE}\r\n{below}{cursor}"
            )
            .as_bytes(),
        );
        let lines = screen.visible_lines();
        prop_assert!(screen.claude_writes_elsewhere(), "{:#?}", lines);
        prop_assert_eq!(screen.claude_lists_agents(), listed, "{:#?}", lines);
        let ScreenClassification::ClaudeCode(state) = classify(claude, &screen) else {
            unreachable!()
        };
        prop_assert_ne!(state, ClaudeCodeState::EmptyInputBox, "{:#?}", lines);
        let limited = matches!(state, ClaudeCodeState::ClientResetWait | ClaudeCodeState::Working);
        prop_assert!(limited || !below.contains("Usage limit"), "{:?}: {:#?}", state, lines);
        prop_assert!(!has_empty_working_composer(claude, &screen), "{:#?}", lines);
    }

    /// Text above a live composer is conversation: whatever it says, the screen is not a
    /// dialog and not a limit, and a typed draft is never an empty composer.
    #[test]
    fn rows_above_a_live_composer_never_read_as_a_dialog_or_a_limit(
        above in rows(40),
        live in prop::sample::select(vec![Live::Idle, Live::Working, Live::Draft]),
        indent in 1usize..=4,
        drawn in any::<bool>(),
    ) {
        for provider in PROVIDERS {
            let mut lines = above.clone();
            match provider {
                // Claude Code and Antigravity: any rows at all, right above the composer.
                ProviderKind::ClaudeCode | ProviderKind::Antigravity | ProviderKind::Grok => {}
                // Codex draws its own refusal from the first column directly above its
                // editor, and that row there is its limit state by design. Codex indents
                // everything it quotes, or the client's next block follows.
                ProviderKind::Codex if drawn => {
                    lines.extend(["• That is the whole file.".to_owned(), String::new()]);
                }
                ProviderKind::Codex => {
                    for line in &mut lines {
                        line.insert_str(0, &" ".repeat(indent));
                    }
                }
            }
            lines.extend(composer(provider, live).iter().map(|row| (*row).to_owned()));

            let (dialog_or_limit, empty) = read(provider, &lines);
            prop_assert!(!dialog_or_limit, "{:?} {:?}: {:#?}", provider, live, lines);
            prop_assert!(!(live == Live::Draft && empty), "{:?}: {:#?}", provider, lines);
            prop_assert_eq!(read_account_copy_question_lines(&lines, 200), None);
            prop_assert!(!claude_side_question_open(&lines), "{:?}: {:#?}", provider, lines);
            prop_assert!(!menu_waits(provider, &lines, 200), "{:?}: {:#?}", provider, lines);
            for reader in PROVIDERS {
                prop_assert_eq!(read_folder_question_lines(reader, &lines, 200), None);
                prop_assert_eq!(read_approval_request_lines(reader, &lines, 200), None);
            }
            if provider == ProviderKind::ClaudeCode {
                prop_assert_eq!(claude_panel(&lines, 200), None, "{:?}: {:#?}", live, lines);
                prop_assert!(read_question(provider, &lines).is_none(), "{:?}: {:#?}", live, lines);
            }

            // The same rows drawn on a terminal, where long ones wrap.
            let mut screen = VtScreen::new(lines.len() + 8, 100, 0);
            screen.feed(lines.join("\r\n").as_bytes());
            let shown = screen.visible_lines();
            let (dialog_or_limit, empty) = read(provider, &shown);
            prop_assert!(!dialog_or_limit, "{:?} {:?} drawn: {:#?}", provider, live, lines);
            prop_assert!(!(live == Live::Draft && empty), "{:?} drawn: {:#?}", provider, lines);
            prop_assert!(!menu_waits(provider, &shown, 100), "{:?} drawn: {:#?}", provider, lines);
            prop_assert_eq!(read_folder_question(provider, &screen), None);
            prop_assert_eq!(read_approval_request(provider, &screen), None);
            prop_assert_eq!(read_account_copy_question(&screen), None);
            if provider == ProviderKind::ClaudeCode {
                prop_assert_eq!(claude_panel(&shown, 100), None, "{:?} drawn: {:#?}", live, lines);
                let question = read_live_question(provider, &screen, &shown);
                prop_assert!(question.is_none(), "{:?} drawn: {:#?}", live, lines);
                prop_assert_eq!(vapor_vt::read_resume_question(&screen), None);
                prop_assert_eq!(vapor_vt::read_imports_question(&screen), None);
                prop_assert_eq!(vapor_vt::read_added_folder(&screen), None);
            }
            prop_assert_eq!(claude_limited_model_lines(&lines), None);
            let _ = classify(provider, &screen);
        }
    }
}
