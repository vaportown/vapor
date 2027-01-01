// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Perturbation-invariance and adversarial false-positive property tests for all provider
//! screen readers.
//!
//! Real CLI releases regularly drift on benign typographic surface details (such as Claude
//! Code v2.1.345 lowercasing `Enter to confirm · Esc to cancel`), while user messages,
//! agent replies, and pasted transcripts can contain arbitrary quoted dialogs.
//!
//! These tests enforce both invariants simultaneously across Claude Code, Codex, and
//! Antigravity:
//! 1. **Resilience:** random combinations of benign UI drift (ASCII casing, straight vs curly
//!    apostrophes and quotes, hint separator glyphs `·`/`•`/`|`/`∙`/`⋅`, and whitespace/NBSP)
//!    preserve the exact reading of every live dialog, limit screen, and composer.
//! 2. **Zero false positives:** the same drifted dialogs embedded in conversation, drafts,
//!    or above shell prompts (or spoofed with homoglyphs, prose clauses, missing/duplicate
//!    pointers, or broadened grants) never trigger any reader.

use proptest::prelude::*;
use vapor_vt::{
    AccountCopyStage, AntigravityState, ApprovalKind, ClaudeCodeState, CodexState, FolderStep,
    LimitMenu, LimitedModel, ProviderKind, VtScreen, classify_antigravity_lines,
    classify_claude_code_lines, classify_codex_lines, claude_limited_model_lines,
    read_account_copy_question_lines, read_approval_request_lines, read_claude_limit_menu,
    read_folder_question_lines,
};

const RULE: &str = "────────────────────────────────────────────────────────────────────────";
const COPY_RULE: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔";
const DASH: &str = "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌";

#[derive(Debug, Clone, Copy)]
enum CaseDrift {
    Original,
    Lower,
    Upper,
    Title,
}

#[derive(Debug, Clone, Copy)]
struct UiDrift {
    case: CaseDrift,
    separator: char,
    curly_apostrophe: bool,
    curly_quotes: bool,
    nbsp: bool,
}

fn ui_drift() -> impl Strategy<Value = UiDrift> {
    (
        prop::sample::select(vec![
            CaseDrift::Original,
            CaseDrift::Lower,
            CaseDrift::Upper,
            CaseDrift::Title,
        ]),
        prop::sample::select(vec!['·', '•', '|', '∙', '⋅']),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(case, separator, curly_apostrophe, curly_quotes, nbsp)| UiDrift {
                case,
                separator,
                curly_apostrophe,
                curly_quotes,
                nbsp,
            },
        )
}

fn apply_case(text: &str, drift: CaseDrift) -> String {
    match drift {
        CaseDrift::Original => text.to_string(),
        CaseDrift::Lower => text.to_ascii_lowercase(),
        CaseDrift::Upper => text.to_ascii_uppercase(),
        CaseDrift::Title => {
            let mut out = String::with_capacity(text.len());
            let mut start_of_word = true;
            for c in text.chars() {
                if c.is_ascii_alphabetic() {
                    if start_of_word {
                        out.push(c.to_ascii_uppercase());
                        start_of_word = false;
                    } else {
                        out.push(c.to_ascii_lowercase());
                    }
                } else {
                    out.push(c);
                    start_of_word = c.is_whitespace() || matches!(c, '·' | '•' | '|' | '/' | '-');
                }
            }
            out
        }
    }
}

/// Applies benign UI drift to a chrome/label string without altering leading indentation
/// (which structural readers intentionally verify).
fn drift_chrome(line: &str, drift: UiDrift) -> String {
    let lead_len = line.len() - line.trim_start_matches(' ').len();
    let (lead, body) = line.split_at(lead_len);
    let mut s = apply_case(body, drift.case);
    if drift.curly_apostrophe {
        s = s.replace('\'', "’");
    } else {
        s = s.replace('’', "'");
    }
    if drift.curly_quotes {
        let mut out = String::with_capacity(s.len() + 8);
        let mut open = true;
        for c in s.chars() {
            if c == '"' {
                out.push(if open { '“' } else { '”' });
                open = !open;
            } else {
                out.push(c);
            }
        }
        s = out;
    }
    // Only swap hint separator glyphs (`·`, `•`, `|`) that sit between spaces so leading
    // bullet markers (`• Working`) and box borders (`│`) keep their structural role.
    let sep = format!(" {} ", drift.separator);
    s = s
        .replace(" · ", &sep)
        .replace(" • ", &sep)
        .replace(" | ", &sep);
    if drift.nbsp {
        // Swap spaces inside prose/hints without breaking `1. ` or `❯ ` or column alignment.
        s = s.replace(" to ", "\u{a0}to\u{a0}");
    }
    format!("{lead}{s}")
}

/// Applies drift only to the rows at `chrome_indices`, preserving payload rows (paths,
/// commands, emails, model names) verbatim.
fn drift_rows(base: &[&str], chrome_indices: &[usize], drift: UiDrift) -> Vec<String> {
    base.iter()
        .enumerate()
        .map(|(i, row)| {
            if chrome_indices.contains(&i) {
                drift_chrome(row, drift)
            } else {
                (*row).to_string()
            }
        })
        .collect()
}

fn as_screen(lines: &[String]) -> VtScreen {
    let mut screen = VtScreen::new(lines.len() + 4, 120, 0);
    screen.feed(lines.join("\r\n").as_bytes());
    screen
}

#[test]
fn a_right_aligned_dialog_below_the_draft_blocks_enter_in_every_client() {
    use vapor_vt::{prompt_echo, prompt_echo_while_working};
    let rule = "─".repeat(60);
    let prompt = "Vapor: Check the build.";
    for (provider, mark) in [
        (ProviderKind::Antigravity, ">"),
        (ProviderKind::ClaudeCode, "❯"),
        (ProviderKind::Codex, "»"),
    ] {
        for hint in [
            "Enter to confirm",
            "Enter\u{a0}to\u{a0}confirm",
            "Enter to select",
            "Enter  to  confirm",
            "(Enter to confirm)",
            "[Enter to select]",
            "Press [Enter] to confirm",
            "[⏎] approve",
            "↵ to select",
            "Press Return: proceed",
            "⚠Enter to confirm",
            "Enter to accept",
            "enter confirm",
            "enter Select",
            "Press Return to approve",
            "↑/↓ navigate · ⏎ choose",
            "? for shortcuts    Enter to accept",
        ] {
            let mut screen = VtScreen::new(10, 64, 0);
            let editor = format!("{rule}\r\n{mark} {prompt}\r\n{rule}\r\n{hint:>60}");
            screen.feed(editor.as_bytes());
            assert_eq!(
                prompt_echo(provider, &screen, prompt),
                None,
                "{provider:?} {hint:?}"
            );
            assert_eq!(
                prompt_echo_while_working(provider, &screen, prompt),
                None,
                "{provider:?} {hint:?}"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    // [approvals.judge] A wrap can split a word, retain the hyphen, or
    // replace a space. Keep every component of the worker's checkout.
    #[test]
    fn antigravity_checks_the_whole_wrapped_folder(
        width in 44usize..=120, room in 1usize..=12, chunk in 1usize..=67,
        join in prop::sample::select(vec!["", "-", " "]),
    ) {
        use vapor_vt::{read_folder_question, samples};
        let prefix = format!("/{}", "a".repeat(width - 1 - if join.is_empty() { 0 } else { room }));
        let tail = "worktrees/m-12345678/project-01234567-w6";
        let folder = format!("{prefix}{join}{tail}");
        let path = format!("{prefix}{}\r\n{tail}", join.trim_end());
        let frame = samples::ANTIGRAVITY_FOLDER_QUESTION.replace(samples::FOLDER, &path);
        let mut screen = VtScreen::new(24, width, 0);
        for part in frame.as_bytes().chunks(chunk) {
            screen.feed(part);
        }
        let question = read_folder_question(ProviderKind::Antigravity, &screen).unwrap();
        prop_assert_eq!(question.names_only(&[&folder], &[]), Some(true));
        prop_assert_eq!(question.names_only(&[&prefix], &[]), Some(false));
        prop_assert_eq!(question.names_only(&[&folder.replace("w6", "w7")], &[]), Some(false));
        if join == " " {
            prop_assert_eq!(question.names_only(&[&folder.replace(' ', "")], &[]), Some(false));
        }
    }

    // [sessions.open] A partial repaint, an extra word, or a missing tail
    // cannot authorize Enter. Each client must recognize the finished draft.
    #[test]
    fn the_same_wrapped_message_survives_redraws_in_every_client(
        width in 36usize..=144, chunk in 1usize..=97,
        repeats in 1usize..=14, busy in any::<bool>(),
        drift in ui_drift(),
    ) {
        use vapor_vt::{PromptEcho, prompt_echo, prompt_echo_while_working};
        let prefix = if busy { "/btw Vapor: " } else { "Vapor: " };
        let stem = format!("{prefix}Check {}", "package/build-".repeat(repeats));
        let prompt = format!("{stem}17. Review 测试.");
        let rule = "─".repeat(width);
        for (provider, mark, footer) in [
            (ProviderKind::ClaudeCode, "❯", if busy { "esc to interrupt" } else { "? for shortcuts" }),
            (ProviderKind::Codex, "»", if busy { "tab to queue message" } else { "⌃/ for side" }),
            (ProviderKind::Antigravity, ">", if busy { "esc to cancel" } else { "auto · Gemini 4" }),
        ] {
            let header = if busy && provider == ProviderKind::Codex {
                "• Working (1s • esc to interrupt)\r\n"
            } else { "" };
            let model = if provider == ProviderKind::Codex { "  GPT-6 high · ~/work\r\n" } else { "" };
            let footer = drift_chrome(footer, drift);
            let start = stem.as_bytes().chunks(width - 6)
                .map(|part| std::str::from_utf8(part).unwrap()).collect::<Vec<_>>().join("\r\n  ");
            let mut screen = VtScreen::new(20, width, 0);
            for (end, complete) in [("", false), ("17. Review 测试. edit", false), ("17. Review 测试.", true)] {
                let frame = format!("\x1b[2J\x1b[H{header}{rule}\r\n{mark} {start}\r\n  {end}\r\n{rule}\r\n{model}  {footer}");
                screen.feed(b"\x1b[?2026h");
                for bytes in frame.as_bytes().chunks(chunk) {
                    screen.feed(bytes);
                }
                prop_assert_eq!(prompt_echo_while_working(provider, &screen, &prompt), None);
                screen.feed(b"\x1b[?2026l");
                prop_assert_eq!(prompt_echo_while_working(provider, &screen, &prompt),
                    complete.then_some(PromptEcho::Complete), "{:?} {:?}", provider, frame);
                prop_assert_eq!(prompt_echo(provider, &screen, &prompt),
                    (complete && !busy).then_some(PromptEcho::Complete), "{:?} {:?}", provider, frame);
            }
        }
    }

    #[test]
    fn wrapped_main_badge_keeps_the_entire_draft_in_the_echo_check(
        word in "[a-z]{1,12}", chunk in 1usize..=96, width in 36usize..=100,
        hint in prop::sample::select(vec!["← for agents · ? for shortcuts", "⌃/ for side", "^/ for side"]),
        drift in ui_drift(), warnings in any::<bool>(),
        (first, last) in prop::sample::select(vec![
            (" · Test · Main", "[default]"),
            (" · Test ·", "Main [default]"),
            (" · Test", "· Main [default]"),
            (" ·", "Test · Main [default]"),
        ]),
    ) {
        let rule = "─".repeat(width);
        let prompt = "Check the build";
        let status = if warnings && !hint.starts_with('←') { "   ⚠ 1 · f2" } else { "" };
        let keys = drift_chrome(&format!("{hint}{status}"), drift);
        for (draft, badge, matches) in [
            (prompt.to_owned(), last.to_owned(), true),
            (format!("{prompt}\r\n  {word}"), last.to_owned(), false),
            (prompt.to_owned(), format!("{last} {word}…"), false),
        ] {
            let frame = format!("{rule}\r\n» {draft}\r\n{rule}\r\n  GPT-6 high · ~/work{first}\r\n  {badge}\r\n  {keys}");
            let mut screen = VtScreen::new(12, width, 0);
            for bytes in frame.as_bytes().chunks(chunk) {
                screen.feed(bytes);
            }
            prop_assert_eq!(vapor_vt::classify_codex(&screen), CodexState::Unknown);
            prop_assert_eq!(vapor_vt::prompt_echo(ProviderKind::Codex, &screen, prompt), matches.then_some(vapor_vt::PromptEcho::Complete));
        }
    }

    #[test]
    fn wraps_preserve_the_main_echo_but_focus_and_word_changes_withhold_enter(
        lead in "[a-z]{1,9}", end in "[a-z]{2,12}", at in 1usize..13,
        gap in 1usize..5, chunk in 1usize..33,
    ) {
        let prompt = format!("Check {lead} {end}");
        let split = at.min(end.len() - 1);
        let footer = "  GPT-6.2-Astra high · ~/work";
        for (first, right, matches) in [
            (format!("» Check{space}{lead} ", space=" ".repeat(gap)), "›", true),
            (format!("» Check{lead} "), "›", false),
            (format!("› Check {lead} "), "» Ask a follow-up question", false),
            (format!("» Check {lead} "), "› Other draft", false),
        ] {
            let shown = format!("{first}{}", &end[..split]);
            let last = format!("  {}", &end[split..]);
            let frame = format!("{:<44}│\r\n{shown:44}│{right}\r\n{last:44}│\r\n{:44}│\r\n{footer:44}│{footer}\r\n", "• Done.", "");
            let mut screen = VtScreen::new(16, 100, 0);
            for bytes in frame.as_bytes().chunks(chunk) {
                screen.feed(bytes);
            }
            prop_assert_eq!(vapor_vt::prompt_echo(ProviderKind::Codex, &screen, &prompt), matches.then_some(vapor_vt::PromptEcho::Complete));
        }
    }

    #[test]
    fn claude_readers_are_invariant_under_benign_ui_drift(
        drift in ui_drift(),
        hint_variant in 0usize..4,
    ) {
        let hint = match hint_variant {
            0 => " Enter to confirm · Esc to cancel",
            1 => " Enter to select · Esc to cancel",
            2 => " ↑/↓ to navigate · Enter to confirm · Esc to cancel",
            _ => " Enter to confirm · Tab to amend · Esc to cancel",
        };

        // 1. Claude Code limit menu + named model extraction.
        let limit_menu = [
            "  You've hit your Opus limit · resets Dec 14 at 7pm",
            "",
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue automatically at Dec 14 at 7pm",
            "   3. Switch to usage credits",
            "",
            hint,
        ];
        // Keep row 0's `Opus` uppercase while drifting its prefix/separator, and drift all
        // choice/hint rows.
        let mut limit_lines = drift_rows(&limit_menu, &[2, 3, 4, 6], drift);
        limit_lines[0] = format!(
            "  {}Opus {} resets Dec 14 at 7pm",
            drift_chrome("You've hit your ", drift),
            drift_chrome("limit ·", drift),
        );
        prop_assert_eq!(classify_claude_code_lines(&limit_lines), ClaudeCodeState::LimitDialog);
        prop_assert_eq!(
            claude_limited_model_lines(&limit_lines),
            Some(LimitedModel::Named("Opus".to_string()))
        );
        prop_assert_eq!(
            read_claude_limit_menu(&as_screen(&limit_lines)),
            Some(LimitMenu { selected: 0, wait: 1 })
        );

        // 2. Claude Code ClientResetWait notice under composer.
        let wait_notice = [
            "⏺ Done.",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ⚠ Usage limit reached · limit resets 10pm",
            "    Continuing automatically at 10pm · Esc to cancel · /usage-credits to continue now",
        ];
        let wait_lines = drift_rows(&wait_notice, &[5, 6], drift);
        prop_assert_eq!(
            classify_claude_code_lines(&wait_lines),
            ClaudeCodeState::ClientResetWait
        );

        // 3. Claude Code folder trust question.
        let folder = [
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
        ];
        let folder_lines = drift_rows(&folder, &[1, 5, 7, 8, 10], drift);
        let fq = read_folder_question_lines(ProviderKind::ClaudeCode, &folder_lines, 120);
        prop_assert!(fq.is_some(), "missed drifted Claude folder question: {folder_lines:#?}");
        let fq = fq.unwrap();
        prop_assert_eq!(fq.folder.as_deref(), Some("/tmp/vapor-fixture/project"));
        prop_assert!(fq.repository.is_none());
        prop_assert_eq!(fq.next_step(), FolderStep::MoveDown);
        prop_assert_eq!(
            classify_claude_code_lines(&folder_lines),
            ClaudeCodeState::FolderTrustDialog
        );

        // 4. Claude Code account copy stage 1 & stage 2.
        let copy1 = [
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
        ];
        let mut copy1_lines = drift_rows(&copy1, &[1, 6, 7, 11], drift);
        copy1_lines[4] = format!("  {}  user@example.com", apply_case("Logged in as", drift.case));
        copy1_lines[8] = format!(
            "    {} user@example.com {}",
            apply_case("Copy to", drift.case),
            apply_case("and continue", drift.case),
        );
        let q1 = read_account_copy_question_lines(&copy1_lines, 120);
        prop_assert!(q1.is_some(), "missed drifted account copy stage 1: {copy1_lines:#?}");
        let q1 = q1.unwrap();
        prop_assert_eq!(q1.stage, AccountCopyStage::OtherAccount);
        prop_assert!(q1.copies_to("user@example.com"));

        let copy2 = [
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
        ];
        let mut copy2_lines = drift_rows(&copy2, &[5, 6, 9], drift);
        copy2_lines[1] = format!(
            "  {} user@example.com?",
            apply_case("Copy this session to", drift.case)
        );
        let q2 = read_account_copy_question_lines(&copy2_lines, 120);
        prop_assert!(q2.is_some(), "missed drifted account copy stage 2: {copy2_lines:#?}");
        let q2 = q2.unwrap();
        prop_assert_eq!(q2.stage, AccountCopyStage::ConfirmCopy);
        prop_assert!(q2.copies_to("user@example.com"));

        // 5. Claude Code command approval.
        let approval = [
            "⏺ Checking files",
            RULE,
            " Bash command",
            DASH,
            " cargo test",
            DASH,
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
            hint,
        ];
        let approval_lines = drift_rows(&approval, &[2, 6, 7, 8, 9], drift);
        let req = read_approval_request_lines(ProviderKind::ClaudeCode, &approval_lines, 120);
        prop_assert!(req.is_some(), "missed drifted Claude approval: {approval_lines:#?}");
        let req = req.unwrap();
        prop_assert_eq!(req.kind, ApprovalKind::Command);
        prop_assert_eq!(req.summary, "cargo test");
        prop_assert_eq!(req.unclear, None);
    }

    #[test]
    fn codex_readers_are_invariant_under_benign_ui_drift(drift in ui_drift()) {
        // 1. Codex usage limit notice above empty editor (single-pane, with background-terminal
        //    status bar, and inside a side-by-side `│` split pane).
        let limit_notice = [
            "■ You've hit your usage limit. Try again at 3:13 PM.",
            "",
            "› Ask Codex to do anything",
            "",
            "  GPT-6.2-Astra high · ~/work",
        ];
        let notice_lines = drift_rows(&limit_notice, &[0, 2, 4], drift);
        prop_assert_eq!(
            classify_codex_lines(&notice_lines),
            CodexState::UsageLimitRefusal
        );

        let limit_with_bg = [
            "■ You've hit your usage limit. Try again at 3:13 PM.",
            "",
            "  1 background terminal running · /ps to view · /stop to close",
            "",
            "» Ask Codex to do anything",
            "",
            "  GPT-6.3-Astra persistent · ~/work · Main [default]",
        ];
        let bg_lines = drift_rows(&limit_with_bg, &[0, 2, 4, 6], drift);
        prop_assert_eq!(
            classify_codex_lines(&bg_lines),
            CodexState::UsageLimitRefusal
        );

        let right_side = [
            "  Worked for 5s • 10:41 PM",
            "",
            "",
            "",
            "›",
            "",
            "  GPT-6.3-Astra persistent · ~/work · Side",
        ];
        let right_lines = drift_rows(&right_side, &[0, 6], drift);
        let split_lines: Vec<String> = bg_lines
            .iter()
            .zip(right_lines.iter())
            .map(|(l, r)| {
                let pad = 68usize.saturating_sub(l.chars().count());
                format!("{l}{}│{r}", " ".repeat(pad))
            })
            .collect();
        prop_assert_eq!(
            classify_codex_lines(&split_lines),
            CodexState::UsageLimitRefusal
        );

        // 2. Codex workspace credit limit picker.
        let picker = [
            "  You've reached your workspace credit limit",
            "  Your workspace is out of credits. Ask your workspace owner to add more. Notify owner?",
            "",
            "› 1. Yes (y)",
            "  2. No (default) (n)",
            "",
            "  enter select · esc back",
        ];
        let picker_lines = drift_rows(&picker, &[0, 1, 3, 4, 6], drift);
        prop_assert_eq!(
            classify_codex_lines(&picker_lines),
            CodexState::UsageLimitRefusal
        );

        // 3. Codex model switch advice under limit notice.
        let advice = [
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
        ];
        let advice_lines = drift_rows(&advice, &[0, 2, 3, 5, 6, 7, 9], drift);
        prop_assert_eq!(
            classify_codex_lines(&advice_lines),
            CodexState::UsageLimitRefusal
        );
        prop_assert_eq!(
            classify_codex_lines(&advice_lines[2..]),
            CodexState::RateLimitWarning
        );

        // 4. Codex folder access question.
        let folder = [
            "  Folder access",
            "  /tmp/vapor-fixture/project",
            "",
            "  Trust this folder? Codex can read, edit, and run files.",
            "",
            "› 1. Trust and continue",
            "  2. Back to Agent Command Center",
            "",
            "  enter continue · esc back",
        ];
        let folder_lines = drift_rows(&folder, &[0, 3, 5, 8], drift);
        let fq = read_folder_question_lines(ProviderKind::Codex, &folder_lines, 120);
        prop_assert!(fq.is_some(), "missed drifted Codex folder question: {folder_lines:#?}");
        prop_assert_eq!(fq.unwrap().next_step(), FolderStep::Confirm);

        // 5. Codex command approval & MCP tool approval.
        let approval = [
            "  Would you like to run the following command?",
            "",
            "  Reason: Run tests",
            "",
            "  $ cargo test",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ];
        let approval_lines = drift_rows(&approval, &[0, 6, 7, 9], drift);
        let req = read_approval_request_lines(ProviderKind::Codex, &approval_lines, 120);
        prop_assert!(req.is_some(), "missed drifted Codex approval: {approval_lines:#?}");
        let req = req.unwrap();
        prop_assert_eq!(req.kind, ApprovalKind::Command);
        prop_assert_eq!(req.summary, "cargo test");
        prop_assert_eq!(req.unclear, None);

        let mcp = [
            "  Field 1/1",
            "  Allow the github MCP server to run tool \"list_issues\"?",
            "  repo: vaportown/vapor",
            "",
            "› 1. Allow  Run the tool and continue",
            "  2. Cancel  Cancel this tool call",
            "",
            "  enter to submit | esc to cancel",
        ];
        let mut mcp_lines = drift_rows(&mcp, &[0, 4, 5, 7], drift);
        let q = if drift.curly_quotes {
            "  Allow the github MCP server to run tool “list_issues”?"
        } else {
            "  Allow the github MCP server to run tool \"list_issues\"?"
        };
        mcp_lines[1] = q.to_string();
        let mcp_req = read_approval_request_lines(ProviderKind::Codex, &mcp_lines, 120);
        prop_assert!(mcp_req.is_some(), "missed drifted Codex MCP approval: {mcp_lines:#?}");
        prop_assert_eq!(mcp_req.unwrap().summary, "github - list_issues(repo: vaportown/vapor)");

        // 6. Codex working & idle screens under footer drift.
        let working = [
            "• Working (12s • esc to interrupt)",
            "",
            "› ",
            "  GPT-6.2-Astra high · ~/work",
        ];
        let working_lines = drift_rows(&working, &[0, 3], drift);
        prop_assert_eq!(classify_codex_lines(&working_lines), CodexState::Working);
    }

    #[test]
    fn antigravity_readers_are_invariant_under_benign_ui_drift(drift in ui_drift()) {
        // 1. Folder trust dialog.
        let folder = [
            "Accessing workspace:",
            "",
            "/tmp/vapor-fixture/project",
            "",
            "Do you trust the contents of this project?",
            "",
            "Antigravity CLI requires permission to read, edit, and execute files here.",
            "",
            "> Yes, I trust this folder",
            "  No, exit",
            "",
            "  ↑/↓ Navigate · enter Confirm",
        ];
        let folder_lines = drift_rows(&folder, &[0, 4, 8, 9, 11], drift);
        let fq = read_folder_question_lines(ProviderKind::Antigravity, &folder_lines, 120);
        prop_assert!(fq.is_some(), "missed drifted Antigravity folder question: {folder_lines:#?}");
        prop_assert_eq!(
            classify_antigravity_lines(&folder_lines),
            AntigravityState::WorkspaceTrustDialog
        );

        // 2. Command approval dialog.
        let approval = [
            "Command",
            RULE,
            "",
            "Requesting permission for:",
            "   cargo test",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'cargo'",
            "  3. Yes, and always allow for commands that start with 'cargo'",
            "  4. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            "esc to cancel                    auto · Gemini 4 Carbon · medium",
        ];
        let approval_lines = drift_rows(&approval, &[3, 6, 7, 8, 9, 10, 12, 13], drift);
        prop_assert_eq!(
            classify_antigravity_lines(&approval_lines),
            AntigravityState::CommandApprovalPrompt
        );
        let req = read_approval_request_lines(ProviderKind::Antigravity, &approval_lines, 120);
        prop_assert!(req.is_some(), "missed drifted Antigravity approval: {approval_lines:#?}");
        prop_assert_eq!(req.unwrap().summary, "cargo test");

        // 3. Empty composer with mode placeholder under drift.
        let idle = [
            RULE,
            "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
            RULE,
            "? for shortcuts                  auto · Gemini 4 Carbon · medium",
        ];
        let idle_lines = drift_rows(&idle, &[1, 3], drift);
        prop_assert_eq!(
            classify_antigravity_lines(&idle_lines),
            AntigravityState::EmptyInputBox
        );
    }

    /// Adversarial false-positive firewall: even when every dialog is drifted in arbitrary
    /// combinations of casing, separators, quotes, and NBSP, embedding it inside an agent
    /// reply, user draft, or above a shell prompt must NEVER trigger any reader.
    #[test]
    fn drifted_dialogs_in_conversation_drafts_or_shell_never_false_trigger(
        drift in ui_drift(),
        context in 0usize..4,
    ) {
        let dialogs: Vec<Vec<String>> = vec![
            drift_rows(
                &[
                    "  You've hit your Opus limit · resets Dec 14 at 7pm",
                    "",
                    " ❯ 1. Stop and wait for limit to reset",
                    "   2. Wait here, then continue automatically at Dec 14 at 7pm",
                    "   3. Switch to usage credits",
                    "",
                    " Enter to confirm · Esc to cancel",
                ],
                &[0, 2, 3, 4, 6],
                drift,
            ),
            drift_rows(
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
                &[0, 2, 3, 5, 6, 7, 9],
                drift,
            ),
            drift_rows(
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
                    "  Enter to confirm · Esc to exit",
                ],
                &[1, 4, 6, 7, 8, 10],
                drift,
            ),
            drift_rows(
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
                &[0, 4, 6, 7, 9],
                drift,
            ),
        ];

        for dialog in dialogs {
            let mut lines = match context {
                // 0: Above Claude Code idle composer (with drifted status row).
                0 => {
                    let mut v = vec!["⏺ Here is what the CLI showed:".to_string()];
                    v.extend(dialog);
                    v.extend([
                        String::new(),
                        RULE.to_string(),
                        "❯ ".to_string(),
                        RULE.to_string(),
                        drift_chrome("  ? for shortcuts", drift),
                    ]);
                    v
                }
                // 1: Above Codex idle composer (with indented quote or reply below).
                1 => {
                    let mut v: Vec<String> = dialog.into_iter().map(|r| format!("  {r}")).collect();
                    v.extend([
                        "• That was the log output.".to_string(),
                        String::new(),
                        drift_chrome("› Ask Codex to do anything", drift),
                        String::new(),
                        drift_chrome("  GPT-6.2-Astra high · ~/work", drift),
                    ]);
                    v
                }
                // 2: Above Antigravity idle composer.
                2 => {
                    let mut v = dialog;
                    v.extend([
                        String::new(),
                        RULE.to_string(),
                        ">".to_string(),
                        RULE.to_string(),
                        drift_chrome("? for shortcuts                  auto · Gemini 4 Carbon · medium", drift),
                    ]);
                    v
                }
                // 3: Printed above a shell prompt.
                _ => {
                    let mut v = dialog;
                    v.push("user@host ~/repo % ".to_string());
                    v
                }
            };

            // Normalize trailing empty row variance.
            lines.push(String::new());

            prop_assert_eq!(read_account_copy_question_lines(&lines, 120), None);
            prop_assert_eq!(claude_limited_model_lines(&lines), None);
            for provider in [
                ProviderKind::ClaudeCode,
                ProviderKind::Codex,
                ProviderKind::Antigravity,
            ] {
                prop_assert_eq!(read_folder_question_lines(provider, &lines, 120), None);
                prop_assert_eq!(read_approval_request_lines(provider, &lines, 120), None);
            }
            prop_assert!(!matches!(
                classify_claude_code_lines(&lines),
                ClaudeCodeState::LimitDialog
                    | ClaudeCodeState::ClientResetWait
                    | ClaudeCodeState::FolderTrustDialog
            ));
            prop_assert!(!matches!(classify_codex_lines(&lines),
                CodexState::UsageLimitRefusal | CodexState::RateLimitWarning));
            prop_assert!(!matches!(
                classify_antigravity_lines(&lines),
                AntigravityState::WorkspaceTrustDialog | AntigravityState::CommandApprovalPrompt
                    | AntigravityState::UsageLimitRefusal
            ));
        }
    }
}

/// Homoglyph lookalikes (e.g. Cyrillic 'е' U+0435, 'а' U+0430, 'о' U+043E) must NEVER be
/// silently normalized into ASCII letters, and prose tacked onto a hint must NEVER pass.
#[test]
fn homoglyphs_prose_clauses_and_broadened_grants_are_strictly_rejected() {
    // 1. Homoglyph in Claude limit menu choice & hint (`е` = Cyrillic U+0435).
    let spoofed_limit: Vec<String> = [
        " ❯ 1. Stop and wait for limit to r\u{0435}set",
        "   2. Wait here, then continue automatically at 10pm",
        "   3. Switch to usage credits",
        "",
        " enter to confirm · esc to cancel",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    assert_eq!(
        classify_claude_code_lines(&spoofed_limit),
        ClaudeCodeState::Unknown
    );

    // 2. Prose clause in Claude limit menu hint must fail.
    let prose_hint: Vec<String> = [
        " ❯ 1. Stop and wait for limit to reset",
        "   2. Wait here, then continue automatically at 10pm",
        "   3. Switch to usage credits",
        "",
        " enter to confirm · esc to cancel · hello from user message",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    assert_eq!(
        classify_claude_code_lines(&prose_hint),
        ClaudeCodeState::Unknown
    );

    // 3. Account copy stage 1 with stage 2's hint (`esc to cancel`) must fail.
    let wrong_stage_hint: Vec<String> = [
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
        "  enter to confirm | esc to cancel",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    assert_eq!(
        read_account_copy_question_lines(&wrong_stage_hint, 120),
        None
    );

    // 4. Claude limit notice with a trailing clause under another separator (`• wrapping up`).
    let wrapping_up: Vec<String> = [
        RULE,
        "❯ ",
        RULE,
        "  ⚠ usage limit reached • limit resets 10pm • wrapping up",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    assert_eq!(
        classify_claude_code_lines(&wrapping_up),
        ClaudeCodeState::EmptyInputBox
    );

    // 5. Homoglyph in Antigravity folder accept label.
    let spoofed_agy: Vec<String> = [
        "Accessing workspace:",
        "",
        "/tmp/vapor-fixture/project",
        "",
        "Do you trust the contents of this project?",
        "",
        "> Y\u{0435}s, I trust this folder",
        "  No, exit",
        "",
        "  ↑/↓ navigate • enter confirm",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    assert_eq!(
        read_folder_question_lines(ProviderKind::Antigravity, &spoofed_agy, 120),
        None
    );

    // 6. Codex `CODEX_NEVER` guard still catches uppercase/mixed-case never-answer prompts.
    let never_codex: Vec<String> = [
        "  Would you like to run the following command?",
        "",
        "  Reason: APPROACHING RATE LIMITS",
        "",
        "  $ echo hi",
        "",
        "› 1. Yes, proceed (y)",
        "  2. No, and tell Codex what to do differently (esc)",
        "",
        "  press enter to confirm or esc to cancel",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    let req = read_approval_request_lines(ProviderKind::Codex, &never_codex, 120)
        .expect("read for the person");
    assert!(
        req.unclear.is_some(),
        "case-shifted CODEX_NEVER must mark request unclear"
    );
}

/// Claude Code goes on past a limit when the account pays for more. The session never stops,
/// so these notices are all that shows it.
#[test]
fn a_session_that_spends_usage_credits_is_not_an_ordinary_prompt() {
    for notice in [
        "  You're now using usage credits · Your 5-hour limit resets 10pm",
        "  ⚠ Usage limit reached · brief included wrap-up, then usage credits",
    ] {
        let rows: Vec<String> = [RULE, "❯ ", RULE, notice]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_ne!(
            classify_claude_code_lines(&rows),
            ClaudeCodeState::EmptyInputBox,
            "{notice}"
        );
    }
}

#[test]
fn compare_the_whole_composer_even_across_paragraphs_and_indented_prompt_marks() {
    let rule = "─".repeat(64);
    for (provider, mark) in [
        (ProviderKind::Codex, "›"),
        (ProviderKind::ClaudeCode, "❯"),
        (ProviderKind::Antigravity, ">"),
    ] {
        for (draft, expected, agrees) in [
            (
                format!("Other text\r\n  {mark} Check the guide"),
                "Check the guide",
                false,
            ),
            (
                "Check the guide\r\n\r\n  Also change it".into(),
                "Check the guide",
                false,
            ),
            (
                "Check the guide\r\n  ──── keep going".into(),
                "Check the guide",
                false,
            ),
            (
                "Check the guide\r\n  Review the context left in the notes".into(),
                "Check the guide",
                false,
            ),
            ("Check the\r\n\r\n  guide".into(), "Check the guide", true),
            (
                format!("Check the\r\n  {mark} guide"),
                match provider {
                    ProviderKind::Codex => "Check the › guide",
                    ProviderKind::ClaudeCode => "Check the ❯ guide",
                    ProviderKind::Grok => "Check the ❯ guide",
                    ProviderKind::Antigravity => "Check the > guide",
                },
                true,
            ),
            (
                "A message with the same twenty four letters".into(),
                "A message with the same twenty four letters and a different ending",
                false,
            ),
        ] {
            let frame = if provider == ProviderKind::Codex {
                format!("{mark} {draft}\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n")
            } else {
                format!("{rule}\r\n{mark} {draft}\r\n{rule}\r\n  ? for shortcuts")
            };
            let mut screen = VtScreen::new(16, 100, 0);
            screen.feed(frame.as_bytes());
            assert_eq!(
                vapor_vt::prompt_echo(provider, &screen, expected),
                agrees.then_some(vapor_vt::PromptEcho::Complete),
                "{provider:?} {draft:?}"
            );
        }
    }
}

#[test]
fn clipped_text_needs_the_editor_edge_and_never_counts_as_complete() {
    use vapor_vt::PromptEcho::{AtEdge, Complete};
    let mut screen = VtScreen::new(16, 80, 0);
    screen.feed("› Check the guide\r\n\r\n  83% context left".as_bytes());
    assert_eq!(
        vapor_vt::prompt_echo(ProviderKind::Codex, &screen, "Check the guide"),
        Some(Complete)
    );
    let visible = "A message which reaches the end of the line";
    let width = visible.chars().count() + 2;
    let full = format!("{visible} and continues");
    for (kind, mark) in [
        (ProviderKind::Codex, "›"),
        (ProviderKind::ClaudeCode, "❯"),
        (ProviderKind::Antigravity, ">"),
    ] {
        for (cols, echo) in [(width, Some(AtEdge)), (width + 1, None)] {
            let rule = "─".repeat(cols);
            let frame = if kind == ProviderKind::Codex {
                format!("{mark} {visible}\r\n\r\n  GPT-6.2-Astra high · ~/work")
            } else {
                format!("{rule}\r\n{mark} {visible}\r\n{rule}\r\n  ? for shortcuts")
            };
            let mut screen = VtScreen::new(16, cols, 0);
            screen.feed(frame.as_bytes());
            assert_eq!(
                vapor_vt::prompt_echo(kind, &screen, &full),
                echo,
                "{kind:?}"
            );
            assert_eq!(
                vapor_vt::prompt_echo(kind, &screen, visible),
                Some(Complete)
            );
        }
    }
}

#[test]
fn a_footer_like_line_in_a_draft_keeps_the_words_after_it() {
    use vapor_vt::{PromptEcho::Complete, prompt_echo};
    for suffix in [
        "? for shortcuts after edits",
        "← for agents who need context",
        "? for shortcuts · another paragraph",
        "← for agents · ? for shortcuts with the first step",
        "← for agents · ? for shortcuts · another paragraph",
        "GPT-6.2-Astra high · Also edit the code",
        "Codex is high · Another instruction",
        "? for shortcuts",
        "83% context left",
        "tab to queue message",
        "⌃/ for side",
        "^/ for side   ∞ Persistent · ⚠ 2 · f2",
        "⚠ 1 warning · f2 to view",
    ] {
        let mut screen = VtScreen::new(16, 100, 0);
        screen.feed(format!("› Check the guide\r\n  {suffix}").as_bytes());
        let kind = ProviderKind::Codex;
        assert_eq!(
            prompt_echo(kind, &screen, "Check the guide"),
            None,
            "{suffix}"
        );
        screen.feed(
            "\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts".as_bytes(),
        );
        assert_eq!(
            prompt_echo(kind, &screen, "Check the guide"),
            None,
            "{suffix}"
        );
        assert_eq!(
            prompt_echo(kind, &screen, &format!("Check the guide {suffix}")),
            Some(Complete),
            "{suffix}"
        );
    }
}
