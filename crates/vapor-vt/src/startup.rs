// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [approvals.judge] First-run screens with a way forward that keeps the
//! current settings. Read the whole page. Both a theme preview and a
//! sign-in picker can say "press enter to continue".

use crate::rows::{
    ends_with_ci, eq_norm_compact_rows, eq_norm_hint_rows, eq_norm_words, hint_eq_clauses,
};
use crate::{ProviderKind, VtScreen};

/// A clipped page can request a redraw but has no key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupScreen {
    Clipped,
    Ready(StartupPage),
}

/// The control with focus, including the state of the data sharing box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupPage {
    Theme,
    SharingOff,
    Previous,
    Done,
    SecurityNotes,
    SignedIn,
}

/// Read the client's own rows at launch. Never combine a pointer from the
/// last size with the label that occupies its position at the new size.
#[must_use]
pub fn read_startup(
    provider: ProviderKind,
    screen: &VtScreen,
    lines: &[String],
) -> Option<StartupScreen> {
    if !screen.frame_complete() || !screen.redrawn() {
        return None;
    }
    let rows: Vec<_> = lines
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect();
    match provider {
        ProviderKind::Antigravity if screen.alternate() => antigravity(&rows),
        ProviderKind::ClaudeCode => claude(&rows),
        ProviderKind::Codex if screen.alternate() => codex(&rows),
        _ => None,
    }
}

fn skip_logo<'a>(mut rows: &'a [&'a str]) -> &'a [&'a str] {
    while let [first, rest @ ..] = rows
        && first.chars().all(|c| " ▄▀█▓▒░.*".contains(c))
    {
        rows = rest;
    }
    rows
}

/// A regular editor footer can carry a second request next to the model.
/// At setup only a model and its optional effort level may follow the keys.
fn setup_model(row: &str) -> bool {
    let model = match row.split_once(" · ") {
        Some((model, "low" | "medium" | "high")) => model,
        Some(_) => return false,
        None => row,
    };
    matches!(
        model,
        "Gemini 3.8 Flash" | "Gemini 4 Carbon" | "Gemini 4 Hydrogen" | "Gemini 4 Neon"
    )
}

fn antigravity(rows: &[&str]) -> Option<StartupScreen> {
    use StartupPage::*;
    const WELCOME: &str = "Welcome to Antigravity CLI!";
    const TERMS: &str = "Terms of Service & Data Use";
    const SCROLL: &str = "shift+↑/↓ scroll";
    let mut rows = skip_logo(rows);
    if let [rest @ .., last] = rows
        && setup_model(last)
    {
        rows = rest;
    }
    // On a short screen the scroll hint can share the Enter row.
    // A narrow pane can cut off both title and hint. A prefix only
    // earns a redraw, and only alongside the buttons and the hint.
    if rows.first().is_some_and(|title| {
        title.len() >= "Welcome to A".len()
            && (WELCOME.starts_with(*title) || TERMS.starts_with(*title))
    }) && rows
        .iter()
        .any(|r| *r == "[Next]" || r.contains("[Done]") || r.contains("[Previous]"))
        && rows.iter().any(|r| {
            ends_with_ci(r, SCROLL)
                || (r.starts_with("shift+↑/↓") && SCROLL.starts_with(*r))
                || (r.starts_with("(widen the") && !r.ends_with(')'))
        })
    {
        return Some(StartupScreen::Clipped);
    }
    let [body @ .., buttons, keys] = rows else {
        return None;
    };
    let confirm = hint_eq_clauses(keys, &["↑/↓ navigate", "enter confirm"]);
    let toggle = hint_eq_clauses(keys, &["↑/↓ navigate", "enter toggle"]);
    if let [WELCOME, choices @ ..] = body
        && *buttons == "[Next]"
        && confirm
    {
        return agy_theme(choices).then_some(StartupScreen::Ready(Theme));
    }
    let [TERMS, text @ ..] = body else {
        return None;
    };
    let page = if toggle && eq_norm_words(buttons, "[Previous] [Done]") {
        SharingOff
    } else if confirm && eq_norm_words(buttons, "> Previous [Done]") {
        Previous
    } else if confirm && eq_norm_words(buttons, "[Previous] > Done") {
        Done
    } else {
        return None;
    };
    // This version has one optional checkbox. A changed disclosure, a
    // second choice, or a checked box must stay with the person.
    let rule = text
        .iter()
        .position(|r| r.starts_with("----") && r.chars().all(|c| c == '-'))?;
    if !eq_norm_compact_rows(
        &text[..rule],
        "\
        AI coding agents are known to have certain security risks, including autonomous code \
        execution, data exfiltration, prompt injection and supply chain risks. \
        Ensure that you monitor and verify all actions taken by the agent.",
    ) {
        return None;
    }
    let (first, rest) = text[rule + 1..].split_first()?;
    let first = if toggle {
        first.strip_prefix('>')?.trim_start()
    } else {
        *first
    };
    let label = first.strip_prefix("[ ] ")?;
    let copy = "\
        Yes, I agree to help improve Antigravity CLI by allowing Google to collect and use my \
        Interactions data, subject to the Google Antigravity CLI Terms of Service and Google \
        Privacy Policy. I understand I can choose to opt out later whenever I want via my settings. \
        Links: - Terms of Service: https://antigravity.google/terms \
        - Privacy Policy: https://policies.google.com/privacy";
    let copy = copy.strip_prefix(label)?;
    eq_norm_compact_rows(rest, copy).then_some(StartupScreen::Ready(page))
}

/// Every option is present and exactly one has the client's selection mark.
fn marked_theme<'a>(choices: impl Iterator<Item = &'a str>, names: &[&str], mark: &str) -> bool {
    let mut selected = false;
    let all = choices
        .map(|choice| {
            if !selected && let Some(name) = choice.strip_prefix(mark) {
                selected = true;
                name
            } else {
                choice
            }
        })
        .eq(names.iter().copied());
    all && selected
}

/// Read the choices to the left of the preview. Its sample commands,
/// warnings, and key hints are decoration.
fn agy_theme(rows: &[&str]) -> bool {
    const TITLE: &str = "Choose your color scheme:";
    const THEMES: [&str; 8] = [
        "terminal",
        "light",
        "solarized light",
        "colorblind-friendly light",
        "dark",
        "solarized dark",
        "colorblind-friendly dark",
        "tokyo night",
    ];
    let [title, body @ .., end] = rows else {
        return false;
    };
    if *title == TITLE {
        return *end == "(widen the terminal to see a preview)"
            && marked_theme(body.iter().copied(), &THEMES, "> ");
    }
    if !title
        .strip_prefix(TITLE)
        .is_some_and(|r| r.trim().starts_with("╭─") && r.ends_with('╮'))
        || !end.starts_with("╰─")
        || !end.ends_with('╯')
    {
        return false;
    }
    let mut choices = Vec::new();
    for row in body {
        let Some((choice, _)) = row.strip_suffix('│').and_then(|r| r.split_once('│')) else {
            return false;
        };
        if !choice.trim().is_empty() {
            choices.push(choice.trim());
        }
    }
    marked_theme(choices.into_iter(), &THEMES, "> ")
}

const CLAUDE_NOTES: &str = "\
    Security notes: 1. Claude can make mistakes. You're responsible for Claude's actions and \
    should always review them, especially when running code. \
    2. Due to prompt injection risks, only use it with code you trust \
    Learn more: https://code.claude.com/docs/en/security Press Enter to continue";

fn claude(rows: &[&str]) -> Option<StartupScreen> {
    let (version, body) = match rows {
        ["Welcome to Claude Code", version, rest @ ..] => (*version, rest),
        [title, rest @ ..] => (
            title.strip_prefix("Welcome to Claude Code ").unwrap_or(""),
            rest,
        ),
        [] => return None,
    };
    let welcome = version.strip_prefix('v').is_some_and(|v| {
        v.split('.').count() == 3
            && v.split('.')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    });
    let rows = if welcome { skip_logo(body) } else { rows };
    if welcome && eq_norm_compact_rows(rows, CLAUDE_NOTES) {
        return Some(StartupScreen::Ready(StartupPage::SecurityNotes));
    }
    // A short pane loses the top of the page. Check the entire visible
    // suffix, including the link, before asking for a larger picture.
    if !welcome
        && rows.last()?.eq_ignore_ascii_case("Press Enter to continue")
        && let Some(first) = rows.first()?.split_whitespace().next()
        && CLAUDE_NOTES.match_indices(first).any(|(start, _)| {
            let rest = &CLAUDE_NOTES[start..];
            rest.contains("https://code.claude.com/docs/en/security")
                && eq_norm_compact_rows(rows, rest)
        })
    {
        return Some(StartupScreen::Clipped);
    }
    let rule = |row: &&str| row.starts_with("╌╌╌") && row.chars().all(|c| c == '╌');
    let end = rows.iter().rposition(rule)?;
    let keys = &rows[end + 1..];
    if ![
        "↑/↓ to navigate · enter to continue · ctrl+t to disable highlighting",
        "↑/↓ to navigate · enter to continue · ctrl+t to enable highlighting",
        "enter to continue · ctrl+t to disable highlighting",
        "enter to continue · ctrl+t to enable highlighting",
    ]
    .iter()
    .any(|hint| eq_norm_hint_rows(keys, hint))
    {
        return None;
    }
    if !welcome {
        return Some(StartupScreen::Clipped);
    }
    let start = rows.iter().position(rule)?;
    let ["Let's get started.", menu @ ..] = &rows[..start] else {
        return None;
    };
    // A saved selection can scroll the first option out of view.
    if menu
        .iter()
        .any(|t| t.ends_with('…') || (t.starts_with(['↑', '↓']) && t.ends_with(" more")))
    {
        return Some(StartupScreen::Clipped);
    }
    let choice = menu
        .iter()
        .position(|r| r.ends_with("Auto (match terminal)"))?;
    if !eq_norm_compact_rows(
        &menu[..choice],
        "\
        Choose the text style that looks best with your terminal To change this later, run /theme",
    ) {
        return None;
    }
    let themes = &menu[choice..];
    let known = [
        "Auto (match terminal)",
        "Dark mode",
        "Light mode",
        "Dark mode (colorblind-friendly)",
        "Light mode (colorblind-friendly)",
        "Dark mode (ANSI colors only)",
        "Light mode (ANSI colors only)",
    ];
    let example = r#"1 function greet() {
        2 - console.log("Hello, World!");
        2 + console.log("Hello, Claude!");
        3 }"#;
    (start < end
        && eq_norm_compact_rows(&rows[start + 1..end], example)
        && marked_theme(themes.iter().copied(), &known, "❯ ✔ "))
    .then_some(StartupScreen::Ready(StartupPage::Theme))
}

fn codex(rows: &[&str]) -> Option<StartupScreen> {
    // Only the receipt for a subscription login. The provider picker,
    // the API billing receipt, and model offers also end in an Enter hint.
    const RECEIPT: &str = "\
        Welcome to Codex, OpenAI's command-line coding agent \
        ✓ Signed in with your ChatGPT account You're in control \
        Learn about permissions and approvals in the Codex docs \
        Codex can make mistakes Review the code it writes and commands it runs \
        Included with your ChatGPT plan Your plan's rate limits and training data preferences apply \
        Press enter to continue";
    let rows = skip_logo(rows);
    if eq_norm_compact_rows(rows, RECEIPT) {
        return Some(StartupScreen::Ready(StartupPage::SignedIn));
    }
    // Codex draws from the top down, so a short pane can hide the key.
    let last = rows.last()?.split_whitespace().next_back()?;
    (rows.iter().any(|r| r.starts_with('✓'))
        && RECEIPT.match_indices(last).any(|(i, _)| {
            let prefix = &RECEIPT[..i + last.len()];
            prefix.contains("your ChatGPT account") && eq_norm_compact_rows(rows, prefix)
        }))
    .then_some(StartupScreen::Clipped)
}
