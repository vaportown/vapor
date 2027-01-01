// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Regression tests for states read from wording alone.
//!
//! The first classifiers looked for phrases anywhere on the screen. A conversation that
//! quoted "You've hit your usage limit", a pasted transcript of the folder question or a log
//! with "limit resets 10pm" in it then read as a limit or a dialog, and a session got
//! rotated or sent a key it never asked for. Every screen here has such text above a live
//! composer, and none may read as a dialog or a limit.

use vapor_vt::{
    AntigravityState, ClaudeCodeState, CodexState, ProviderKind, ScreenClassification, VtScreen,
    classify, classify_antigravity_lines, classify_claude_code_lines, classify_codex_lines,
    menu_waits, read_approval_request, read_folder_question, read_folder_question_lines,
};

const RULE: &str = "────────────────────────────────────────────────────────────────────────";
const DASHED: &str = "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌";

/// Text a conversation can show, at the column a tool's output or a pasted transcript
/// would put it.
const QUOTES: &[(&str, &[&str])] = &[
    (
        "the usage limit sentence",
        &[
            "You've hit your usage limit",
            "You’ve hit your usage limit. Try again later.",
            "You've reached your usage limit for today.",
            "5-hour limit reached. Upgrade to continue.",
        ],
    ),
    (
        "codex's usage limit notice",
        &["■ You've hit your usage limit. Try again at 3:13 PM."],
    ),
    (
        "claude code's limit notice",
        &[
            "  ⚠ Usage limit reached · limit resets 10pm",
            "    Continuing automatically at 10pm · Esc to cancel",
            "limit resets 10pm",
            "Waiting for reset...",
            "Resets at 4:00 PM UTC",
        ],
    ),
    (
        "claude code's limit menu",
        &[
            " You've hit your limit for this model.",
            "",
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue automatically at 10pm",
            "   3. Switch to usage credits",
            "",
            " Enter to confirm · Esc to cancel",
        ],
    ),
    (
        "the older folder question",
        &[
            "Do you trust the files in this folder?",
            "❯ 1. Yes, proceed",
            "  2. No, exit",
        ],
    ),
    (
        "claude code's whole folder question",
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
    ),
    (
        "codex's whole folder question",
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
    ),
    (
        "antigravity's whole folder question",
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
    ),
    (
        "a command approval",
        &[
            "Approve command? Yes / No",
            "[Approve] [Always allow] [Deny]",
        ],
    ),
    (
        "antigravity's whole command approval",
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
    ),
    (
        "the end of antigravity's command approval",
        &[
            "   cargo test --test last",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            "esc to cancel  auto · Gemini 4 Carbon · medium",
        ],
    ),
    (
        "claude code's whole permission request",
        &[
            RULE,
            " Bash command",
            " Run the tests",
            DASHED,
            " cargo test",
            DASHED,
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
            "",
            " Tab to amend · Esc to cancel",
        ],
    ),
    (
        "the end of claude code's permission request",
        &[
            " cargo test --test last",
            DASHED,
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
            "",
            " Tab to amend · Esc to cancel",
        ],
    ),
    (
        "claude code's permission request with no first",
        &[
            " Do you want to proceed?",
            " ❯ No",
            "   Yes",
            "",
            " tab to amend · esc to cancel",
        ],
    ),
    (
        "the end of claude code's plan approval",
        &[
            "   Would you like to proceed?",
            "",
            "   ❯ 1. Yes, and use auto mode",
            "     2. No, keep planning",
        ],
    ),
    (
        "codex's whole permission request",
        &[
            "  Would you like to run the following command?",
            "",
            "  $ cargo test",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ],
    ),
    (
        "the end of codex's permission request",
        &[
            "  cargo test --test last",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ],
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Live {
    Idle,
    Working,
    Draft,
}

/// The rows a client draws at the bottom of its screen under a conversation: the end of its
/// last reply, a turn's status when one runs, and its composer.
fn composer(provider: ProviderKind, live: Live) -> Vec<&'static str> {
    let working = live == Live::Working;
    let draft = live == Live::Draft;
    match provider {
        ProviderKind::Grok => vapor_vt::samples::grok_composer(working, draft),
        ProviderKind::ClaudeCode => {
            let mut rows = vec!["⏺ That is the whole file.", ""];
            if working {
                rows.extend(["✽ Thinking… (12s · ↓ 1.2k tokens · esc to interrupt)", ""]);
            }
            rows.extend([
                RULE,
                if draft { "❯ fix the build" } else { "❯ " },
                RULE,
                "  ? for shortcuts",
            ]);
            rows
        }
        ProviderKind::Codex => {
            let mut rows = vec!["• That is the whole file.", ""];
            if working {
                rows.extend(["• Working (12s • esc to interrupt)", ""]);
            }
            rows.extend([
                if draft {
                    "› fix the build"
                } else {
                    "› Ask Codex to do anything"
                },
                "",
                "  GPT-6.2-Astra high · ~/work",
                "  ← for agents · ? for shortcuts",
            ]);
            rows
        }
        ProviderKind::Antigravity => {
            let mut rows = vec!["  That is the whole file.", ""];
            if working {
                rows.push("⣷  Generating...");
            }
            rows.extend([
                RULE,
                if draft { "> fix the build" } else { ">" },
                RULE,
                if working {
                    "esc to cancel                    auto · Gemini 4 Carbon · medium"
                } else {
                    "? for shortcuts                  auto · Gemini 4 Carbon · medium"
                },
            ]);
            rows
        }
    }
}

fn expected(provider: ProviderKind, live: Live) -> ScreenClassification {
    match (provider, live) {
        (ProviderKind::Grok, live) => ScreenClassification::Grok(match live {
            Live::Idle => vapor_vt::GrokState::EmptyInputBox,
            Live::Working => vapor_vt::GrokState::Working,
            Live::Draft => vapor_vt::GrokState::Unknown,
        }),
        (ProviderKind::ClaudeCode, Live::Idle) => {
            ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox)
        }
        (ProviderKind::ClaudeCode, Live::Working) => {
            ScreenClassification::ClaudeCode(ClaudeCodeState::Working)
        }
        (ProviderKind::ClaudeCode, Live::Draft) => {
            ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
        }
        (ProviderKind::Codex, Live::Idle) => ScreenClassification::Codex(CodexState::EmptyInputBox),
        (ProviderKind::Codex, Live::Working) => ScreenClassification::Codex(CodexState::Working),
        (ProviderKind::Codex, Live::Draft) => ScreenClassification::Codex(CodexState::Unknown),
        (ProviderKind::Antigravity, Live::Idle) => {
            ScreenClassification::Antigravity(AntigravityState::EmptyInputBox)
        }
        (ProviderKind::Antigravity, Live::Working) => {
            ScreenClassification::Antigravity(AntigravityState::Working)
        }
        (ProviderKind::Antigravity, Live::Draft) => {
            ScreenClassification::Antigravity(AntigravityState::Unknown)
        }
    }
}

fn shown(rows: &[&str]) -> VtScreen {
    let mut screen = VtScreen::new(rows.len() + 1, 100, 0);
    screen.feed(rows.join("\r\n").as_bytes());
    screen
}

fn by_lines(provider: ProviderKind, lines: &[String]) -> ScreenClassification {
    match provider {
        ProviderKind::ClaudeCode => {
            ScreenClassification::ClaudeCode(classify_claude_code_lines(lines))
        }
        ProviderKind::Grok => vapor_vt::classify_lines(provider, lines, None, None),
        ProviderKind::Codex => ScreenClassification::Codex(classify_codex_lines(lines)),
        ProviderKind::Antigravity => {
            ScreenClassification::Antigravity(classify_antigravity_lines(lines))
        }
    }
}

const PROVIDERS: [ProviderKind; 4] = [
    ProviderKind::Grok,
    ProviderKind::ClaudeCode,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

#[test]
fn text_quoted_above_a_live_composer_is_conversation_whatever_it_says() {
    for provider in PROVIDERS {
        for live in [Live::Idle, Live::Working, Live::Draft] {
            for (name, quote) in QUOTES {
                let rows = [
                    &["❯ show me the log", ""][..],
                    quote,
                    &[""],
                    &composer(provider, live),
                ]
                .concat();
                let screen = shown(&rows);
                let what = format!("{provider:?} {live:?} under {name}");
                assert_eq!(
                    classify(provider, &screen),
                    expected(provider, live),
                    "{what}"
                );
                assert_eq!(
                    by_lines(provider, &screen.visible_lines()),
                    expected(provider, live),
                    "{what}"
                );
                // No client's question is being asked, in any reader's eyes.
                assert!(
                    !menu_waits(provider, &screen.visible_lines(), 100),
                    "{what}"
                );
                assert_eq!(read_approval_request(provider, &screen), None, "{what}");
                for reader in PROVIDERS {
                    assert_eq!(read_folder_question(reader, &screen), None, "{what}");
                    assert_eq!(
                        read_folder_question_lines(reader, &screen.visible_lines(), 100),
                        None,
                        "{what}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_quote_at_once_is_still_conversation() {
    let all: Vec<&str> = QUOTES
        .iter()
        .flat_map(|(_, quote)| quote.iter().copied().chain([""]))
        .collect();
    for provider in PROVIDERS {
        for live in [Live::Idle, Live::Working, Live::Draft] {
            let rows = [&all[..], &composer(provider, live)].concat();
            let screen = shown(&rows);
            assert_eq!(
                classify(provider, &screen),
                expected(provider, live),
                "{provider:?} {live:?}"
            );
        }
    }
}

#[test]
fn quoted_text_with_a_shell_prompt_under_it_is_nobodys_screen() {
    // A transcript printed by `cat`, after the client has exited.
    for (name, quote) in QUOTES {
        let rows = [*quote, &["", "user@host project % "][..]].concat();
        let screen = shown(&rows);
        for provider in PROVIDERS {
            let unknown = match provider {
                ProviderKind::ClaudeCode => {
                    ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
                }
                ProviderKind::Grok => ScreenClassification::Grok(vapor_vt::GrokState::Unknown),
                ProviderKind::Codex => ScreenClassification::Codex(CodexState::Unknown),
                ProviderKind::Antigravity => {
                    ScreenClassification::Antigravity(AntigravityState::Unknown)
                }
            };
            assert_eq!(classify(provider, &screen), unknown, "{provider:?} {name}");
            assert_eq!(
                read_folder_question(provider, &screen),
                None,
                "{provider:?} {name}"
            );
        }
    }
}

#[test]
fn a_quote_directly_above_the_composer_never_reads_as_a_dialog_or_a_limit() {
    // With nothing of the client's own between the quote and the composer, a quote may
    // hold a screen at unknown (a dialog's rows next to an editor), and a quoted progress
    // row reads as a turn in progress. It still never reads as a dialog or a limit.
    //
    // The one exception is by design and is not tested here as a quote: Codex's own
    // `■ You've hit your usage limit` row, from the first column, directly above its empty
    // editor *is* its refusal. Codex indents everything it quotes, so only the client
    // itself draws that row there.
    for provider in PROVIDERS {
        for live in [Live::Idle, Live::Working, Live::Draft] {
            let bottom = composer(provider, live);
            // Without the end of the client's last reply.
            let bottom = &bottom[2..];
            for (name, quote) in QUOTES {
                let quote: Vec<String> = quote
                    .iter()
                    .map(|row| match provider {
                        // Codex indents what it quotes.
                        ProviderKind::Codex if !row.is_empty() => format!("  {row}"),
                        _ => (*row).to_string(),
                    })
                    .collect();
                let mut rows: Vec<&str> = quote.iter().map(String::as_str).collect();
                rows.push("");
                rows.extend_from_slice(bottom);
                let screen = shown(&rows);
                let what = format!("{provider:?} {live:?} under {name}");
                let state = classify(provider, &screen);
                assert!(
                    matches!(
                        state,
                        ScreenClassification::ClaudeCode(
                            ClaudeCodeState::EmptyInputBox
                                | ClaudeCodeState::Working
                                | ClaudeCodeState::Unknown
                        ) | ScreenClassification::Codex(
                            CodexState::EmptyInputBox | CodexState::Working | CodexState::Unknown
                        ) | ScreenClassification::Grok(
                            vapor_vt::GrokState::EmptyInputBox
                                | vapor_vt::GrokState::Working
                                | vapor_vt::GrokState::Unknown
                        ) | ScreenClassification::Antigravity(
                            AntigravityState::EmptyInputBox
                                | AntigravityState::Working
                                | AntigravityState::Unknown
                        )
                    ),
                    "{what}: {state:?}"
                );
                // A draft is never idle, and a turn in progress stays one.
                if live != Live::Idle {
                    assert_eq!(state, expected(provider, live), "{what}");
                }
                assert!(
                    !menu_waits(provider, &screen.visible_lines(), 100),
                    "{what}"
                );
                assert_eq!(read_approval_request(provider, &screen), None, "{what}");
                for reader in PROVIDERS {
                    assert_eq!(read_folder_question(reader, &screen), None, "{what}");
                }
            }
        }
    }
}

// [queue.first] [queue.changed] A pasted dialog must neither hide a
// live question nor change its prompt, controls, or keyboard ownership.
#[test]
fn a_quoted_screen_does_not_change_the_question_below_it() {
    use vapor_vt::ProviderKind::{Antigravity, ClaudeCode, Codex, Grok};
    use vapor_vt::{client_prompts, client_rows, question::read_live_question};

    let questions = [
        (
            Codex,
            "? Which build?\n\n• Working (11s • esc to interrupt)\n\n• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer\n\n› \x1b[2mAsk Codex to do anything\x1b[22m\n\n  GPT-6.3 Astra persistent · ~/demo",
        ),
        (
            Codex,
            "  Question 1/1 (1 unanswered)\n  Which build?\n\n  › 1. Desktop\n    2. Phone\n\n  tab to add notes | enter to submit answer | esc to interrupt",
        ),
        (
            ClaudeCode,
            "────────────────────────────────────────\n  Ask · Build\n\n  Which build?\n  ❯ 1. Desktop\n    2. Phone\n    3. Type something else\n\n  enter to select · esc to cancel",
        ),
        (
            Antigravity,
            "Question\n────────────────────────────────────────\n\nQuestion 1/2: Which build?\n\n> 1. Desktop\n  2. Phone\n  3. Write-in...\n\n  ↑/↓ navigate · enter next · esc skip\nesc to can  ⚑ 1 needs you · alt+[ agents",
        ),
    ];
    let recap = vapor_vt::samples::CODEX_RECAP_CARD;
    let quotes = QUOTES
        .iter()
        .map(|(_, rows)| rows.join("\n"))
        .chain([recap.lines().skip(1).collect::<Vec<_>>().join("\n")])
        .chain(
            questions
                .iter()
                .map(|(_, q)| q.replace("Which build?", "Old question?")),
        )
        .collect::<Vec<_>>();
    // Grok has no native question reader. An example from any of the
    // other clients cannot become a question or a way to approve a command.
    let permission = vapor_vt::samples::command_request(Grok, 1);
    for (_, form) in questions {
        for width in [40, 60, 80, 120] {
            for live in [
                "",
                vapor_vt::samples::GROK_IDLE,
                vapor_vt::samples::GROK_WORKING,
                &permission,
            ] {
                let mut screen = VtScreen::new(48, width, 0);
                screen.feed(form.replace('\n', "\r\n").as_bytes());
                screen.feed(b"\r\n\r\n");
                screen.feed(live.trim_start_matches("\x1b[2J\x1b[H").as_bytes());
                let lines = client_rows(Grok, &screen);
                let prompts = client_prompts(Grok, &lines);
                assert!(
                    !prompts.working_question
                        && prompts.dialog != Some(vapor_vt::ClientDialog::Question)
                );
                assert!(read_live_question(Grok, &screen, &lines).is_none());
                let menu = read_approval_request(Grok, &screen);
                assert!(menu.as_ref().and_then(|m| m.answerable()).is_none());
                if live == permission && width >= 100 {
                    assert!(menu.is_some());
                }
            }
        }
    }
    for (provider, form) in questions {
        for width in [40, 60, 80, 120] {
            let read = |history: &str| {
                let mut screen = VtScreen::new(48, width, 0);
                let frame = format!("{history}\n\n{form}").replace('\n', "\r\n");
                screen.feed(frame.as_bytes());
                let lines = client_rows(provider, &screen);
                let what = format!("{provider:?} at {width} below {history}");
                assert!(read_folder_question(provider, &screen).is_none(), "{what}");
                assert!(read_approval_request(provider, &screen).is_none(), "{what}");
                let prompts = client_prompts(provider, &lines);
                assert!(
                    prompts.working_question
                        || prompts.dialog == Some(vapor_vt::ClientDialog::Question),
                    "{what}"
                );
                let question = read_live_question(provider, &screen, &lines).expect(&what);
                assert!(question.original.contains("Which build?"), "{what}");
                (prompts, question)
            };
            let clean = read("");
            for quote in &quotes {
                assert!(
                    read(quote) == clean,
                    "{provider:?} at {width} below {quote}"
                );
            }
        }
    }
}
