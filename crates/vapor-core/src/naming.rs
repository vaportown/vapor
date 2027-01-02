// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Session naming: what to call a task as its work unfolds.
//!
//! A task starts out named after its prompt. A session started by hand has the name of its
//! folder until its first request.
//! Give the request a short local title while the first turn is in progress. A client
//! may echo that same request in its terminal title, complete with its folder.

use serde::{Deserialize, Serialize};

/// The longest automatic title, in characters. Longer ones are cut at a word.
pub const MAX_TITLE_CHARS: usize = 48;

/// The longest title a naming plugin may supply, in characters.
pub const MAX_PLUGIN_TITLE_CHARS: usize = 80;

/// What a namer has to go on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameSignals {
    /// The window title the client last set, without its leading status glyph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_title: Option<String>,
    /// The prompt the task was dispatched with; empty for a session started by hand.
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub cwd: String,
    /// The task's one-line status, such as "Running on claude:work".
    #[serde(default)]
    pub headline: String,
    /// The task's state: launching, working, waiting, idle, exited or failed.
    #[serde(default)]
    pub state: String,
}

/// Names a terminal title can carry that say nothing about the work.
const APP_NAMES: &[&str] = &[
    "claude code",
    "claude",
    "codex",
    "openai codex",
    "antigravity",
    "agy",
    "grok",
    "grok build",
    "vapor",
];

/// Removes the status glyph clients put in front of their window title ("✳ ", "◐ ", "⠙ "):
/// a first word without a single letter or digit, followed by more.
#[must_use]
pub fn strip_status_glyph(raw: &str) -> &str {
    let mut rest = raw.trim();
    // The Grok spinner carries a changing status ahead of the request.
    // Keep separators in the request and normal titles from other clients.
    if rest.ends_with(" - grok")
        && let Some((mark, tail)) = rest.split_once(" - ")
        && matches!(mark.chars().next(), Some('⠁'..='⣿'))
        && mark.chars().count() == 1
        && let Some((status, title)) = tail.split_once(" - ")
        && status.ends_with('…')
    {
        rest = title;
    }
    for _ in 0..2 {
        let Some((first, tail)) = rest.split_once(char::is_whitespace) else {
            break;
        };
        if first.chars().any(char::is_alphanumeric) || tail.trim().is_empty() {
            break;
        }
        rest = tail.trim_start();
    }
    rest
}

/// Collapses whitespace and drops control characters.
fn squash(raw: &str) -> String {
    raw.split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Cuts `title` to `max` characters, at a word when one ends in the second half.
fn cut(title: &str, max: usize) -> String {
    if title.chars().count() <= max {
        return title.to_string();
    }
    let keep: String = title.chars().take(max.saturating_sub(1)).collect();
    let at_word = keep
        .rfind(' ')
        .filter(|&at| keep[..at].chars().count() >= max / 2)
        .map_or(keep.as_str(), |at| &keep[..at]);
    format!(
        "{}…",
        at_word.trim_end_matches([' ', ',', ';', ':', '-', '|'])
    )
}

fn folder_of(cwd: &str) -> &str {
    cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// Turns the window title a client set into a task name, or `None` when the title says
/// nothing about the work (empty, the app's own name, the folder).
#[must_use]
pub fn clean_terminal_title(raw: &str, cwd: &str) -> Option<String> {
    let squashed = squash(raw);
    let title = strip_status_glyph(&squashed);
    let mut title = title.strip_suffix(" - grok").unwrap_or(title);
    let folder = folder_of(cwd);
    // Codex appends the folder: "<thread name> | <folder>".
    if !folder.is_empty()
        && let Some(head) = title.strip_suffix(folder)
        && let Some(head) = head.trim_end().strip_suffix('|')
    {
        title = head.trim_end();
    }
    // A clipped echo would replace the full request. Claude Code can also
    // report a numbered copy of a conversation after a login switch.
    if title == cwd.trim_end_matches('/')
        || title.ends_with("...")
        || title.ends_with('…')
        || title.ends_with(" (Branch)")
        || title
            .strip_suffix(')')
            .and_then(|s| s.rsplit_once(" (Branch "))
            .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    // A window title can quote a command, and the command a password.
    let title = squash(&crate::activity::shorten_message(title));
    if !title.chars().any(char::is_alphanumeric)
        || title == folder
        || APP_NAMES.iter().any(|app| title.eq_ignore_ascii_case(app))
    {
        return None;
    }
    Some(cut(&subject(&title), MAX_TITLE_CHARS))
}

/// Extract the request before clipping it to the space in the session list.
/// Work only on reduced, redacted text. Leave unfamiliar phrasing intact.
fn subject(text: &str) -> std::borrow::Cow<'_, str> {
    fn ask(line: &str) -> Option<&str> {
        const OPENINGS: &[&str] = &[
            "please ",
            "can you ",
            "can we ",
            "could you ",
            "could we ",
            "would you ",
            "i need to ",
            "i want to ",
            "i wanna ",
            "i'd like to ",
            "i’d like to ",
            "we need to ",
            "let's ",
            "let’s ",
        ];
        let after = |prefix: &&str| {
            let (start, rest) = line.split_at_checked(prefix.len())?;
            start.eq_ignore_ascii_case(prefix).then_some(rest)
        };
        OPENINGS.iter().find_map(after)
    }
    fn end(text: &str) -> Option<usize> {
        [". ", "? ", "! "].iter().filter_map(|s| text.find(s)).min()
    }
    // A later question can depend on the first sentence for its subject or project.
    let Some(mut words) = ask(text) else {
        return text.into();
    };
    for prefix in [
        "please ",
        "look into ",
        "find out ",
        "the best way to ",
        "best way to ",
    ] {
        if let Some((start, rest)) = words.split_at_checked(prefix.len())
            && start.eq_ignore_ascii_case(prefix)
        {
            words = rest;
        }
    }
    let words = words[..end(words).unwrap_or(words.len())].trim_end_matches(['.', '?', '!']);
    if !words.chars().any(char::is_alphanumeric) {
        return text.into();
    }
    let mut title = words.to_owned();
    if !words
        .split_whitespace()
        .next()
        .is_some_and(|word| word.contains('.') || word.chars().skip(1).any(char::is_uppercase))
        && let Some(first) = title.get_mut(..1)
    {
        first.make_ascii_uppercase();
    }
    title.into()
}

/// Tidies a title a naming plugin chose. Keep one bounded line without controls.
/// `None` when nothing is left.
#[must_use]
pub fn tidy_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let squashed = squash(line);
    (!squashed.is_empty()).then(|| cut(&squashed, MAX_PLUGIN_TITLE_CHARS))
}

/// Use the first meaningful line of a checked chapter or request while the model
/// title is unavailable. Reuse the activity builder's bounded text reduction.
#[must_use]
pub fn title_from_intent(intent: &str) -> Option<String> {
    let (_, text) = crate::extract_at_project(intent);
    // A pasted screenshot or URL may be the only thing on the first line.
    let text = text
        .strip_prefix("[path]")
        .or_else(|| text.strip_prefix("[url]"))
        .filter(|rest| rest.starts_with(char::is_whitespace) && !rest.trim().is_empty())
        .unwrap_or(text);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let title = squash(&crate::activity::shorten_message(line));
    let words = subject(&title)
        .split_whitespace()
        .take(12)
        .collect::<Vec<_>>()
        .join(" ");
    words
        .chars()
        .any(char::is_alphanumeric)
        .then(|| cut(&words, MAX_TITLE_CHARS))
}

/// The client's current topic, then a bounded form of the request.
#[must_use]
pub fn builtin_session_name(signals: &NameSignals) -> Option<String> {
    signals
        .terminal_title
        .as_deref()
        .and_then(|title| clean_terminal_title(title, &signals.cwd))
        .or_else(|| {
            title_from_intent(&signals.prompt)
                .filter(|title| !title.eq_ignore_ascii_case(folder_of(&signals.cwd)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.chapters]
    #[test]
    fn the_subject_fits_even_when_the_question_has_a_long_lead_in() {
        for (request, expected) in [
            (
                "I want to look into why uploads fail on mobile",
                "Why uploads fail on mobile",
            ),
            (
                "could you please fix the SQLite timeout? Then test it.",
                "Fix the SQLite timeout",
            ),
            ("i wanna compare HTTP and HTTPS", "Compare HTTP and HTTPS"),
            ("Please don’t delete the cache", "Don’t delete the cache"),
            ("Can you explain v2.1.3?", "Explain v2.1.3"),
            (
                "[path]\nPlease repair the upload form",
                "Repair the upload form",
            ),
            ("[url] Can you explain the error?", "Explain the error"),
            ("I need to", "I need to"),
            ("I want tokens to expire", "I want tokens to expire"),
            ("[ui] Fix the menu", "[ui] Fix the menu"),
            (
                "[api] Routes. Can we simplify them?",
                "[api] Routes. Can we simplify them?",
            ),
            ("Could you please fix it? I can test.", "Fix it"),
            ("Can you run cargo test?", "Run cargo test"),
            ("I need to look into iOS crashes", "iOS crashes"),
            ("Compare A and B", "Compare A and B"),
            ("修复上传问题", "修复上传问题"),
        ] {
            assert_eq!(
                title_from_intent(request).as_deref(),
                Some(expected),
                "{request}"
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn a_request_always_gives_at_most_one_bounded_title(text in ".{0,240}") {
            let request = format!("Could you please {text}");
            if let Some(title) = title_from_intent(&request) {
                proptest::prop_assert!(title.chars().count() <= MAX_TITLE_CHARS);
                proptest::prop_assert!(!title.chars().any(char::is_control));
                proptest::prop_assert!(!title.trim().is_empty());
            }
        }
    }

    #[test]
    fn strips_the_status_glyph_clients_animate() {
        for raw in [
            "✳ Fix the router",
            "◐ Fix the router",
            "⠙ Fix the router",
            "Fix the router",
        ] {
            assert_eq!(strip_status_glyph(raw), "Fix the router", "{raw}");
        }
        assert_eq!(strip_status_glyph("✳"), "✳");
        assert_eq!(strip_status_glyph("3 things to fix"), "3 things to fix");
        assert_eq!(strip_status_glyph("· ⠙ Two glyphs"), "Two glyphs");
    }

    #[test]
    fn grok_opening_titles_cannot_replace_the_task() {
        let cwd = "/work/project";
        for name in ["grok", "Grok Build", "⠙ Grok"] {
            assert_eq!(clean_terminal_title(name, cwd), None);
        }
        for raw in [
            "⠋ - Waiting for response… - Fix the Grok import - grok",
            "Fix the Grok import - grok",
        ] {
            let reported = strip_status_glyph(raw);
            assert_eq!(
                clean_terminal_title(reported, cwd).as_deref(),
                Some("Fix the Grok import")
            );
        }
        assert_eq!(
            clean_terminal_title("Fix the Grok import", cwd).as_deref(),
            Some("Fix the Grok import")
        );
    }

    #[test]
    fn claude_code_titles_become_names_and_its_own_name_does_not() {
        let cwd = "/Users/dev/src/vapor";
        assert_eq!(clean_terminal_title("✳ Claude Code", cwd), None);
        assert_eq!(clean_terminal_title("Claude Code", cwd), None);
        assert_eq!(clean_terminal_title("", cwd), None);
        assert_eq!(clean_terminal_title("✳ Fix it (Branch)", cwd), None);
        assert_eq!(
            clean_terminal_title("Branched session (Branch 6)", cwd),
            None
        );
        assert_eq!(
            clean_terminal_title("◐ Could you fix the upload | vapor", cwd).as_deref(),
            Some("Fix the upload")
        );
        assert_eq!(
            clean_terminal_title("◐ Ok reply", cwd).as_deref(),
            Some("Ok reply")
        );
    }

    #[test]
    fn codex_titles_lose_the_folder_and_a_bare_folder_is_no_name() {
        let cwd = "/Users/dev/src/vapor/";
        assert_eq!(clean_terminal_title("⠹ vapor", cwd), None);
        assert_eq!(clean_terminal_title("vapor", cwd), None);
        assert_eq!(
            clean_terminal_title("⠋ tidy the changelog | vapor", cwd).as_deref(),
            Some("tidy the changelog")
        );
        // Another folder's name is part of the title.
        assert_eq!(
            clean_terminal_title("compare with | other", cwd).as_deref(),
            Some("compare with | other")
        );
    }

    #[test]
    fn long_titles_are_cut_at_a_word() {
        let raw = "reply with just the word ok, nothing else at all and then stop please";
        let cut = clean_terminal_title(raw, "/tmp/work").expect("a name");
        assert_eq!(cut, "reply with just the word ok, nothing else at…");
        assert!(cut.chars().count() <= MAX_TITLE_CHARS);
        // As many ASCII letters in a row would count as a key.
        let one_word = "ä".repeat(200);
        let cut = clean_terminal_title(&one_word, "/tmp/work").expect("a name");
        assert_eq!(cut.chars().count(), MAX_TITLE_CHARS);
    }

    #[test]
    fn a_title_that_quotes_a_command_loses_its_password() {
        for (raw, name) in [
            (
                "✳ Deploy with DB_PASS=hunter2 | app",
                "Deploy with DB_PASS=•••",
            ),
            (
                "Run mysql --password hunter2 on staging",
                "Run mysql --password ••• on staging",
            ),
            (
                "Open postgres://app:hunter2@db.example.com/app",
                "Open db.example.com",
            ),
        ] {
            assert_eq!(clean_terminal_title(raw, "/w/app").as_deref(), Some(name));
        }
    }

    #[test]
    fn control_characters_and_runs_of_space_are_removed() {
        assert_eq!(
            clean_terminal_title("  Fix\tthe \u{1b}[31m  router\u{7} ", "/x").as_deref(),
            Some("Fix the [31m router")
        );
        assert_eq!(
            tidy_title("\n  My   session \nsecond line").as_deref(),
            Some("My session")
        );
        assert_eq!(tidy_title(" \n\t "), None);
        assert_eq!(
            tidy_title(&"word ".repeat(40)).map(|t| t.chars().count() <= MAX_PLUGIN_TITLE_CHARS),
            Some(true)
        );
    }

    #[test]
    fn the_built_in_namer_uses_the_request_when_the_client_has_no_topic() {
        let mut signals = NameSignals {
            prompt: "  @vapor  Fix   the router\nRun the tests.".into(),
            cwd: "/Users/dev/src/vapor".into(),
            ..NameSignals::default()
        };
        assert_eq!(
            builtin_session_name(&signals).as_deref(),
            Some("Fix the router")
        );
        signals.terminal_title = Some("Router lint cleanup".into());
        assert_eq!(
            builtin_session_name(&signals).as_deref(),
            Some("Router lint cleanup")
        );
        signals.terminal_title = Some("Claude Code".into());
        assert_eq!(
            builtin_session_name(&signals).as_deref(),
            Some("Fix the router")
        );
        // A folder says as little about the work as the client's own name.
        signals.terminal_title = Some("\u{2839} vapor".into());
        assert_eq!(
            builtin_session_name(&signals).as_deref(),
            Some("Fix the router")
        );
        signals.prompt = "vapor".into();
        assert_eq!(builtin_session_name(&signals), None);
        signals.prompt = "please fix the image upload queue".into();
        signals.terminal_title = Some("Please fix the image... | vapor".into());
        assert_eq!(
            builtin_session_name(&signals).as_deref(),
            Some("Fix the image upload queue")
        );
        signals.terminal_title = None;
        signals.prompt = "a b c d e f g h i j k l m n".into();
        assert_eq!(
            builtin_session_name(&signals).as_deref(),
            Some("a b c d e f g h i j k l")
        );
        signals.prompt.clear();
        signals.terminal_title = Some("\u{25d0} Ok reply".into());
        assert_eq!(builtin_session_name(&signals).as_deref(), Some("Ok reply"));
    }
}
