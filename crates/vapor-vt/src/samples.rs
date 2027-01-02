// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One canonical frame for each screen state the classifiers recognise.
//!
//! Simulators and mock CLIs need screens that classify the way the real clients' screens
//! do. Each constant here is a whole frame: clear the screen, home the cursor, then the rows
//! a client draws, separated by `\r\n`. Fed to a [`crate::VtScreen`] at least 60 columns
//! wide and 12 rows tall, each classifies as its name says; the crate's tests hold them to
//! that.
//!
//! The layouts are the clients' own, reduced to the rows a reading depends on. They are not
//! recordings.

use crate::ProviderKind;

/// Claude Code with an empty composer: `ClaudeCodeState::EmptyInputBox`.
pub const CLAUDE_IDLE: &str = "\x1b[2J\x1b[H⏺ Done.\r\n\r\n────────────────────────────────────────\r\n❯ \r\n────────────────────────────────────────\r\n  ? for shortcuts";

/// Claude Code with a turn in progress: `ClaudeCodeState::Working`.
pub const CLAUDE_WORKING: &str = "\x1b[2J\x1b[H✽ Thinking… (12s · ↓ 1.2k tokens)\r\n\r\n────────────────────────────────────────\r\n❯ \r\n────────────────────────────────────────\r\n  esc to interrupt";

/// Claude Code waiting at its usage limit under an empty composer:
/// `ClaudeCodeState::ClientResetWait`.
pub const CLAUDE_LIMIT_WAIT: &str = "\x1b[2J\x1b[H⏺ Done.\r\n\r\n────────────────────────────────────────\r\n❯ \r\n────────────────────────────────────────\r\n  ⚠ Usage limit reached · limit resets 10pm\r\n    Continuing automatically at 10pm · Esc to cancel";

/// A resumed Claude Code conversation can end with the previous login's
/// refusal. The same frame on the original client is a live limit.
pub const CLAUDE_LIMIT_HISTORY: &str = concat!(
    "\x1b[2J\x1b[H❯ Ship the patch.\r\n",
    "  ⎿  You've hit your weekly limit · resets 3pm\r\n\r\n",
    "────────────────────────────────────────\r\n❯ \r\n",
    "────────────────────────────────────────\r\n  ? for shortcuts"
);

/// Claude Code asking what to do at a model's limit: `ClaudeCodeState::LimitDialog`.
pub const CLAUDE_LIMIT_MENU: &str = "\x1b[2J\x1b[H You've hit your limit for this model.\r\n\r\n ❯ 1. Stop and wait for limit to reset\r\n   2. Wait here, then continue automatically at 10pm\r\n   3. Switch to usage credits\r\n\r\n Enter to confirm · Esc to cancel";

/// Claude Code's folder question about [`FOLDER`], pointer on "No, exit":
/// `ClaudeCodeState::FolderTrustDialog`. Accepting takes Down, then Enter.
pub const CLAUDE_FOLDER_QUESTION: &str = "\x1b[2J\x1b[H────────────────────────────────────────\r\n Accessing workspace:\r\n\r\n /tmp/vapor-fixture/project\r\n\r\n Quick safety check: Is this a project you trust?\r\n\r\n ❯ No, exit\r\n   Yes, I trust this folder\r\n\r\n Enter to confirm · Esc to cancel";

/// The worktree beside [`FOLDER`] that [`CLAUDE_REPOSITORY_QUESTION`] was opened from.
pub const WORKTREE: &str = "/tmp/vapor-fixture/worktree";

/// Claude Code's question about the repository at [`FOLDER`], asked in [`WORKTREE`], pointer
/// on "No, exit": `ClaudeCodeState::FolderTrustDialog`. In a folder below the root the row
/// "Opened from" is missing.
pub const CLAUDE_REPOSITORY_QUESTION: &str = "\x1b[2J\x1b[H────────────────────────────────────────\r\n Trust this repository?\r\n\r\n /tmp/vapor-fixture/project\r\n Opened from /tmp/vapor-fixture/worktree\r\n\r\n Files here can run code without asking. Learn more\r\n\r\n ❯ No, exit\r\n   Yes, I trust this repository\r\n\r\n Enter to confirm · Esc to cancel";

/// Claude Code's question about [`FOLDER`] when `--add-dir` names it and the login doesn't trust
/// it. The pointer starts on the no. Recorded in 2.1.357, with 120 columns.
pub const CLAUDE_ADDED_FOLDER_QUESTION: &str = concat!(
    "\x1b[2J\x1b[H────────────────────────────────────────\r\n",
    " Adding a new directory:\r\n\r\n /tmp/vapor-fixture/project\r\n\r\n",
    " This session hasn't worked here before. Is this a directory you created or one you trust?\r\n",
    " Claude Code'll be able to read, edit, and execute files here. Its skills, commands, and agents load and can run\r\n",
    " commands, and so can the git settings of its repository. Your answer holds for this session. Starting Claude Code in\r\n",
    " this directory and trusting it there lasts, and covers its whole repository or everything below it.\r\n\r\n",
    " Learn more: https://code.claude.com/docs/en/permissions\r\n\r\n",
    " ❯ No, start without it\r\n   Yes, add it\r\n\r\n enter to confirm · esc to exit"
);

/// [approvals.judge] Codex 0.180 confirming a ChatGPT sign-in on
/// the primary screen, after any sign-in choice.
pub const CODEX_CHATGPT_RECEIPT: &str = concat!(
    "\x1b[2J\x1b[H\x1b[?25l  Welcome to Codex, OpenAI's command-line coding agent\r\n\r\n",
    "✓ Signed in with your ChatGPT account\r\n\r\n",
    "  You're in control\r\n  Learn about permissions and approvals in the Codex docs\r\n\r\n",
    "  Codex can make mistakes\r\n  Review the code it writes and commands it runs\r\n\r\n",
    "  Included with your ChatGPT plan\r\n",
    "  Your plan's rate limits and training data preferences apply\r\n\r\n",
    "  Press enter to continue",
);

/// Codex with an empty editor: `CodexState::EmptyInputBox`.
pub const CODEX_IDLE: &str = "\x1b[2J\x1b[H• Done.\r\n\r\n› Ask Codex to do anything\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts";

/// Codex with a turn in progress: `CodexState::Working`.
pub const CODEX_WORKING: &str = "\x1b[2J\x1b[H• Working (12s • esc to interrupt)\r\n\r\n› Ask Codex to do anything\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts";

/// Codex offering a lower-cost model over a completed answer.
pub const CODEX_RATE_WARNING: &str = concat!(
    "\x1b[2J\x1b[H• Results available.\r\n\r\n  Approaching rate limits\r\n",
    "  Switch to gpt-6-luna for lower credit usage?\r\n\r\n\r\n",
    "› 1. Switch to gpt-6-luna\r\n  2. Keep current model\r\n",
    "  3. Keep current model (never show again)\r\n\r\n  enter select · esc back"
);

/// Codex refusing a turn at its usage limit: `CodexState::UsageLimitRefusal`.
pub const CODEX_USAGE_LIMIT: &str = "\x1b[2J\x1b[H■ You’ve hit your usage limit. Try again at 3:13 PM.\r\n\r\n› Ask Codex to do anything\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts";

/// Codex's yearly recap card over a fresh client's empty editor. Enter picks a choice;
/// [`crate::codex_recap_card_lines`] reads it as a dialog.
pub const CODEX_RECAP_CARD: &str = "\x1b[2J\x1b[H  >_ OpenAI Codex (v0.179.0)\r\n     ~/work\r\n\r\n  Your 2026 Codex Recap\r\n\r\n› Watch now\r\n  Don’t ask again for 2026\r\n\r\n  ↑↓ choose · enter select · esc dismiss · type to continue\r\n\r\n› Ask Codex to do anything\r\n\r\n  GPT-6.2-Astra high · ~/work";

/// Codex's folder question about [`FOLDER`], pointer on the accepting choice. `CodexState`
/// has no state for it (it classifies as `Unknown`); [`crate::read_folder_question`] reads
/// it. Accepting takes Enter.
pub const CODEX_FOLDER_QUESTION: &str = "\x1b[2J\x1b[H\r\n  Folder access\r\n  /tmp/vapor-fixture/project\r\n\r\n  Trust this folder? Codex can read, edit, and run files.\r\n\r\n› 1. Trust and continue\r\n  2. Back to Agent Command Center\r\n\r\n  enter continue · esc back · ⌃c quit";

/// Grok Build under a quoted reply.
pub fn grok_composer(working: bool, draft: bool) -> Vec<&'static str> {
    let mut rows = vec!["     That is the whole file.", ""];
    if working {
        rows.extend(["   ⠴ Waiting for response… 3.1s    3.1s [stop]", ""]);
    }
    rows.extend([
        "  ╭────────────────────────────────────────────╮",
        if draft {
            "  │ ❯ fix the build                            │"
        } else {
            "  │ ❯                                          │"
        },
        "  ╰────────────────────────────── Grok 5 Beta ─╯",
        "",
        if draft {
            "  Enter:send                           [unified]"
        } else {
            "  Shift+Tab:mode                       [unified]"
        },
    ]);
    rows
}

/// Unified Grok Build at 50 columns.
pub const GROK_IDLE: &str = concat!(
    "\x1b[2J\x1b[H",
    "  ╭────────────────────────────────────────────╮\r\n",
    "  │ ❯                                          │\r\n",
    "  ╰────────────────────────────── Grok 5 Beta ─╯\r\n",
    "\r\n",
    "  Shift+Tab:mode                       [unified]",
);

pub const GROK_WORKING: &str = concat!(
    "\x1b[2J\x1b[H",
    "   ⠴ Waiting for response… 3.1s    3.1s [stop]\r\n",
    "\r\n",
    "  ╭────────────────────────────────────────────╮\r\n",
    "  │ ❯                                          │\r\n",
    "  ╰────────────────────────────── Grok 5 Beta ─╯\r\n",
    "\r\n",
    "  Shift+Tab:mode  │  Ctrl+c:cancel     [unified]",
);

pub const GROK_USAGE_LIMIT: &str = concat!(
    "\x1b[2J\x1b[H",
    "  ┃  Retry failed: rate_limit_error: You have\r\n",
    "  ┃  reached your weekly usage limit.\r\n",
    "\r\n",
    "  ╭────────────────────────────────────────────╮\r\n",
    "  │ ❯                                          │\r\n",
    "  ╰────────────────────────────── Grok 5 Beta ─╯\r\n",
    "\r\n",
    "  Shift+Tab:mode                       [unified]",
);

/// Antigravity with an empty composer: `AntigravityState::EmptyInputBox`.
pub const ANTIGRAVITY_IDLE: &str = "\x1b[2J\x1b[H────────────────────────────────────────\r\n>\r\n────────────────────────────────────────\r\n? for shortcuts       auto · Gemini 4 Carbon · medium";

/// Antigravity's individual quota refusal in a 54-column pane.
pub const ANTIGRAVITY_USAGE_LIMIT: &str = concat!(
    "\x1b[2J\x1b[H⚠ Individual quota reached. Please upgrade your\r\n",
    "subscription to increase your limits. Resets in\r\n",
    "21h4m32s.\r\nError ID: 11111111-2222-4333-8444-555555555555-1234\r\n\r\n",
    "──────────────────────────────────────────────────────\r\n>\r\n",
    "──────────────────────────────────────────────────────\r\n",
    "? for shortcuts           auto · Gemini 4 Neon · xhigh"
);

/// Antigravity's Google AI Pro refusal in a 54-column pane.
pub const ANTIGRAVITY_PRO_LIMIT: &str = concat!(
    "\x1b[2J\x1b[H⚠ You've reached your Google AI Pro quota limit.\r\n",
    "Resets 9:05 PM.\r\nUpgrade to AI Ultra:\r\n",
    "https://antigravity.google/g1-upgrade?utm_campaign=\r\n",
    "argon_cli_limit\r\nError ID: 11111111-2222-4333-8444-555555555555-1234\r\n\r\n",
    "──────────────────────────────────────────────────────\r\n>\r\n",
    "──────────────────────────────────────────────────────\r\n",
    "? for shortcuts             Claude Opus 5.5 · medium"
);

/// The Pro notice with its quota choices open. Needs 26 rows.
pub fn antigravity_pro_picker() -> String {
    ANTIGRAVITY_PRO_LIMIT.replace(
        "? for shortcuts             Claude Opus 5.5 · medium",
        concat!(
            "Antigravity CLI  quota limit reached\r\nQuota limit reached  (Google AI Pro)\r\n\r\n",
            "> Upgrade to AI Ultra\r\n  Higher rate limits and faster quota refreshes\r\n",
            "  Add AI credits\r\n  Purchase top-up credits in your browser\r\n",
            "  Switch model\r\n  Continue with another available model (/model)\r\n",
            "  Not now\r\n  Wait until quota resets 9:05 PM\r\n\r\n",
            "Keyboard: ↑/↓ Navigate  enter Select  esc Close\r\n\r\n",
            "                    Claude Opus 5.5 · medium"
        ),
    )
}

/// Google AI Pro with the upgrade explanation in both the refusal and the menu.
pub const ANTIGRAVITY_PRO_UPGRADE_MENU: &str = concat!(
    "\x1b[2J\x1b[H⚠ You've reached your Google AI Pro quota limit. Resets 9:05 PM.\r\n",
    "You can upgrade to a Google AI Ultra plan to receive higher rate limits.\r\n",
    "Upgrade to AI Ultra:\r\n",
    "https://antigravity.google/g1-upgrade?utm_campaign=argon_cli_limit\r\n",
    "Error ID: 11111111-2222-4333-8444-555555555555-1234\r\n\r\n",
    "────────────────────────────────────────────────────────────────────────────────\r\n",
    "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\r\n",
    "────────────────────────────────────────────────────────────────────────────────\r\n",
    "Antigravity CLI  quota limit reached\r\nQuota limit reached  (Google AI Pro)\r\n\r\n",
    "> Upgrade to AI Ultra\r\n",
    "  You can upgrade to a Google AI Ultra plan to receive higher rate limits.\r\n",
    "  Add AI credits\r\n  Purchase top-up credits in your browser\r\n",
    "  Switch model\r\n  Continue with another available model (/model)\r\n",
    "  Not now\r\n  Wait until quota resets 9:05 PM\r\n\r\n",
    "Keyboard: ↑/↓ navigate  enter select  esc close\r\n\r\n",
    "                                                    auto · Gemini Neon · xhigh"
);

/// Antigravity with a turn in progress: `AntigravityState::Working`.
pub const ANTIGRAVITY_WORKING: &str = "\x1b[2J\x1b[H⣷  Generating...\r\n────────────────────────────────────────\r\n>\r\n────────────────────────────────────────\r\nesc to cancel         auto · Gemini 4 Carbon · medium";

/// Antigravity's folder question about [`FOLDER`], pointer on the accepting choice:
/// `AntigravityState::WorkspaceTrustDialog`. Accepting takes Enter.
pub const ANTIGRAVITY_FOLDER_QUESTION: &str = "\x1b[2J\x1b[HAccessing workspace:\r\n\r\n/tmp/vapor-fixture/project\r\n\r\nDo you trust the contents of this project?\r\n\r\n> Yes, I trust this folder\r\n  No, exit\r\n\r\n  ↑/↓ Navigate · enter Confirm";

/// Antigravity asking to run a command: `AntigravityState::CommandApprovalPrompt`.
pub const ANTIGRAVITY_COMMAND_APPROVAL: &str = "\x1b[2J\x1b[HCommand\r\n────────────────────────────────────────\r\nRequesting permission for:\r\n   ls\r\nRun this command?\r\n> 1. Yes, run command\r\n  2. Yes, and always allow in this conversation\r\n  3. Yes, and always allow for commands like 'ls'\r\n  4. No, cancel\r\n  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command\r\nesc to cancel         auto · Gemini 4 Carbon · medium";

/// Claude Code asking to run [`APPROVAL_COMMAND`], pointer on "Yes": read by
/// [`crate::read_approval_request`]. Allowing it once takes Enter.
pub const CLAUDE_COMMAND_APPROVAL: &str = "\x1b[2J\x1b[H────────────────────────────────────────\r\n Bash command\r\n Write a marker file\r\n╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌\r\n echo vapor-ok > /tmp/x\r\n╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. Yes, and always allow access to /tmp\r\n   3. No\r\n Tab to amend · Esc to cancel";

/// Claude Code asking about a resumed conversation another account started, signed in as
/// [`LOGIN`], pointer on "Exit Claude Code": read by [`crate::read_account_copy_question`].
/// Copying takes Down, Down, then Enter.
pub const CLAUDE_ACCOUNT_COPY_QUESTION: &str = "\x1b[2J\x1b[H▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\r\n  This session belongs to another account\r\n\r\n  Started as    another account\r\n  Logged in as  user@example.com\r\n\r\n  ❯ Exit Claude Code\r\n    Change login\r\n    Copy to user@example.com and continue\r\n\r\n  Enter to confirm · Esc to exit";

/// Claude Code asking to confirm the copy to [`LOGIN`], pointer on "Go Back": read by
/// [`crate::read_account_copy_question`]. Continuing takes Up, then Enter.
pub const CLAUDE_ACCOUNT_COPY_CONFIRM: &str = "\x1b[2J\x1b[H▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\r\n  Copy this session to user@example.com?\r\n\r\n  Continuing this conversation in a new account shares\r\n  its history, including the files that Claude read,\r\n  with that account.\r\n\r\n    Continue\r\n  ❯ Go Back\r\n\r\n  Enter to confirm · Esc to cancel";

/// `provider` asking to run a command of `lines` rows, from `rm -f build/part-01.o` on, with
/// the pointer on the choice that allows it once. A terminal without room for all of it keeps
/// the last rows, as the clients do.
pub fn command_request(provider: ProviderKind, lines: usize) -> String {
    let command = |first: &str, next: &str| {
        let rows = (1..=lines).map(|n| {
            let margin = if n == 1 { first } else { next };
            format!("{margin}rm -f build/part-{n:02}.o\r\n")
        });
        rows.collect::<String>()
    };
    let rule = |c: &str| c.repeat(60) + "\r\n";
    let dialog = match provider {
        ProviderKind::ClaudeCode => {
            rule("─")
                + " Bash command\r\n Clean the parts\r\n\r\n"
                + &rule("╌")
                + &command(" ", " ")
                + &rule("╌")
                + "\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. Yes, and don't ask again for rm commands\r\n   3. No\r\n\r\n Tab to amend · Esc to cancel"
        }
        ProviderKind::Codex => {
            String::from(
                "  Would you like to run the following command?\r\n\r\n  Reason: Clean the parts\r\n\r\n",
            ) + &command("  $ ", "  ")
                + "\r\n› 1. Yes, proceed (y)\r\n  2. No, and tell Codex what to do differently (esc)\r\n\r\n  Press enter to confirm or esc to cancel"
        }
        ProviderKind::Grok => {
            String::from("  ┃  ›  Clean the parts\r\n")
                + &command("  ┃  │ ", "  ┃  │ ")
                + "  ┃  → narrow scope · e edit pattern\r\n  ┃\r\n"
                + "  ┃  1 (○) Always allow: rm\r\n  ┃  3 (●) Yes, proceed\r\n"
                + "  ┃  4 (○) No, reject (type to add feedback)\r\n  ┃  5 (○) Never allow: rm\r\n"
                + "  ┃    (○) Yes, and don't ask again for anything (always-approve mode)\r\n  ┃\r\n\r\n"
                + "  1/5:select  │  Tab:next option  │  →:scope  │  e:edit pattern      [unified]"
        }
        ProviderKind::Antigravity => {
            String::from("Command\r\n")
                + &rule("─")
                + "\r\nRequesting permission for:\r\n"
                + &command("   ", "   ")
                + "\r\nRun this command?\r\n> 1. Yes, run command\r\n  2. Yes, and always allow for commands like 'rm'\r\n  3. No, cancel\r\n\r\n  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command\r\nesc to cancel         auto · Gemini 4 Carbon · medium"
        }
    };
    format!("\x1b[2J\x1b[H{dialog}")
}

/// The account the account-copy samples are signed in to.
pub const LOGIN: &str = "user@example.com";

/// The command [`CLAUDE_COMMAND_APPROVAL`] asks to run.
pub const APPROVAL_COMMAND: &str = "echo vapor-ok > /tmp/x";

/// The folder the folder-question samples name.
pub const FOLDER: &str = "/tmp/vapor-fixture/project";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AntigravityState, ClaudeCodeState, CodexState, FolderStep, ScreenClassification, VtScreen,
        classify, read_folder_question,
    };

    fn shown(frame: &str) -> VtScreen {
        // The smallest screen the samples promise to fit.
        let mut screen = VtScreen::new(12, 60, 0);
        screen.feed(frame.as_bytes());
        assert!(
            frame.split("\r\n").count() <= 12
                && frame
                    .trim_start_matches("\x1b[2J\x1b[H")
                    .split("\r\n")
                    .all(|row| row.chars().count() < 60),
            "a sample fits 60 columns by 12 rows"
        );
        screen
    }

    fn samples() -> [(ProviderKind, &'static str, ScreenClassification); 16] {
        use ScreenClassification::{Antigravity, ClaudeCode, Codex};
        [
            (
                ProviderKind::ClaudeCode,
                CLAUDE_IDLE,
                ClaudeCode(ClaudeCodeState::EmptyInputBox),
            ),
            (
                ProviderKind::ClaudeCode,
                CLAUDE_WORKING,
                ClaudeCode(ClaudeCodeState::Working),
            ),
            (
                ProviderKind::ClaudeCode,
                CLAUDE_LIMIT_WAIT,
                ClaudeCode(ClaudeCodeState::ClientResetWait),
            ),
            (
                ProviderKind::ClaudeCode,
                CLAUDE_LIMIT_HISTORY,
                ClaudeCode(ClaudeCodeState::ClientResetWait),
            ),
            (
                ProviderKind::ClaudeCode,
                CLAUDE_LIMIT_MENU,
                ClaudeCode(ClaudeCodeState::LimitDialog),
            ),
            (
                ProviderKind::ClaudeCode,
                CLAUDE_FOLDER_QUESTION,
                ClaudeCode(ClaudeCodeState::FolderTrustDialog),
            ),
            (
                ProviderKind::ClaudeCode,
                CLAUDE_REPOSITORY_QUESTION,
                ClaudeCode(ClaudeCodeState::FolderTrustDialog),
            ),
            (
                ProviderKind::Codex,
                CODEX_IDLE,
                Codex(CodexState::EmptyInputBox),
            ),
            (
                ProviderKind::Codex,
                CODEX_WORKING,
                Codex(CodexState::Working),
            ),
            (
                ProviderKind::Codex,
                CODEX_USAGE_LIMIT,
                Codex(CodexState::UsageLimitRefusal),
            ),
            (
                ProviderKind::Codex,
                CODEX_FOLDER_QUESTION,
                Codex(CodexState::Unknown),
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_IDLE,
                Antigravity(AntigravityState::EmptyInputBox),
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_USAGE_LIMIT,
                Antigravity(AntigravityState::UsageLimitRefusal),
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_WORKING,
                Antigravity(AntigravityState::Working),
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_FOLDER_QUESTION,
                Antigravity(AntigravityState::WorkspaceTrustDialog),
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_COMMAND_APPROVAL,
                Antigravity(AntigravityState::CommandApprovalPrompt),
            ),
        ]
    }

    #[test]
    fn the_approval_sample_reads_as_its_command_with_enter_next() {
        let request =
            crate::read_approval_request(ProviderKind::ClaudeCode, &shown(CLAUDE_COMMAND_APPROVAL))
                .expect("a request");
        assert_eq!(request.summary, APPROVAL_COMMAND);
        assert_eq!(request.next_step(), FolderStep::Confirm);
    }

    #[test]
    fn every_sample_classifies_as_its_name_says() {
        for (provider, frame, expected) in samples() {
            assert_eq!(classify(provider, &shown(frame)), expected, "{frame}");
        }
    }

    #[test]
    fn a_sample_replaces_whatever_was_drawn_however_its_bytes_arrive() {
        // A simulator feeds one frame after another to the same screen, in fragments.
        for (rows, cols) in [(12, 60), (40, 120)] {
            for (_, before, _) in samples() {
                for (provider, frame, expected) in samples() {
                    for chunk in [1, 3, 64] {
                        let mut screen = VtScreen::new(rows, cols, 16);
                        screen.feed(before.as_bytes());
                        for bytes in frame.as_bytes().chunks(chunk) {
                            screen.feed(bytes);
                        }
                        assert_eq!(
                            classify(provider, &screen),
                            expected,
                            "{frame} over {before} at {cols}x{rows}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_account_copy_samples_name_the_account_and_the_next_key() {
        use crate::{AccountCopyStage, offers_paid_usage, read_account_copy_question};
        for (frame, stage, step) in [
            (
                CLAUDE_ACCOUNT_COPY_QUESTION,
                AccountCopyStage::OtherAccount,
                FolderStep::MoveDown,
            ),
            (
                CLAUDE_ACCOUNT_COPY_CONFIRM,
                AccountCopyStage::ConfirmCopy,
                FolderStep::MoveUp,
            ),
        ] {
            let screen = shown(frame);
            let question = read_account_copy_question(&screen).expect(frame);
            assert_eq!(question.stage, stage);
            assert!(question.copies_to(LOGIN));
            assert_eq!(question.next_step(), step);
            // Neither is another state, a folder question or a paid menu.
            assert_eq!(
                classify(ProviderKind::ClaudeCode, &screen),
                ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
            );
            assert_eq!(
                read_folder_question(ProviderKind::ClaudeCode, &screen),
                None
            );
            assert!(!offers_paid_usage(&screen));
        }
        // No other sample is read as either question.
        for (_, frame, _) in samples() {
            assert_eq!(read_account_copy_question(&shown(frame)), None, "{frame}");
        }
    }

    #[test]
    fn the_folder_question_samples_name_the_folder_and_the_next_key() {
        for (provider, frame, step) in [
            (
                ProviderKind::ClaudeCode,
                CLAUDE_FOLDER_QUESTION,
                FolderStep::MoveDown,
            ),
            (
                ProviderKind::Codex,
                CODEX_FOLDER_QUESTION,
                FolderStep::Confirm,
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_FOLDER_QUESTION,
                FolderStep::Confirm,
            ),
        ] {
            let question = read_folder_question(provider, &shown(frame)).expect(frame);
            assert_eq!(question.names_only(&[FOLDER], &[]), Some(true), "{frame}");
            assert_eq!(question.next_step(), step, "{frame}");
            // No other provider's reader takes the question for its own.
            for other in [
                ProviderKind::ClaudeCode,
                ProviderKind::Codex,
                ProviderKind::Antigravity,
            ] {
                if other != provider {
                    assert_eq!(read_folder_question(other, &shown(frame)), None, "{frame}");
                }
            }
        }
    }
}
