// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Provider screen classification, read from structure.
//!
//! A terminal can show any sentence. A conversation quotes a dialog, a transcript scrolls
//! past, a person pastes a refusal into a draft. So no state here is decided by whether a
//! phrase is visible. Each state has a place on the screen: a dialog is the last block
//! drawn, a composer sits above the client's own status rows, and a limit notice sits where
//! the client draws it next to that composer. Text above a live composer is conversation,
//! whatever it says.
//!
//! The per-provider modules hold the rules.

use crate::claude_screen::ClaudeLimitNotice;
pub use crate::claude_screen::{LimitMenu, LimitedModel};
use crate::screen::VtScreen;
use crate::{antigravity_screen, claude_screen, codex_screen, grok_screen};

/// Supported CLI agent providers for deterministic VT screen classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    ClaudeCode,
    Codex,
    Antigravity,
    Grok,
}

/// Deterministic screen states for Claude Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClaudeCodeState {
    EmptyInputBox,
    LimitDialog,
    Unknown,
    FolderTrustDialog,
    Working,
    ClientResetWait,
}

/// Deterministic screen states for Codex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodexState {
    Unknown,
    Working,
    UsageLimitRefusal,
    /// The lower-credit model picker, without a refusal.
    RateLimitWarning,
    EmptyInputBox,
}

/// Deterministic screen states for Antigravity (`agy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AntigravityState {
    Unknown,
    Working,
    EmptyInputBox,
    UsageLimitRefusal,
    CommandApprovalPrompt,
    WorkspaceTrustDialog,
}

/// Grok Build with the active unified editor in view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrokState {
    CommandApprovalPrompt,
    Unknown,
    Working,
    EmptyInputBox,
    UsageLimitRefusal,
}

/// Unified provider-tagged screen classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenClassification {
    ClaudeCode(ClaudeCodeState),
    Codex(CodexState),
    Antigravity(AntigravityState),
    Grok(GrokState),
}

impl ScreenClassification {
    /// The client has not drawn enough of its editor to act on it.
    pub const fn unknown(provider: ProviderKind) -> Self {
        match provider {
            ProviderKind::Grok => Self::Grok(GrokState::Unknown),
            ProviderKind::ClaudeCode => Self::ClaudeCode(ClaudeCodeState::Unknown),
            ProviderKind::Codex => Self::Codex(CodexState::Unknown),
            ProviderKind::Antigravity => Self::Antigravity(AntigravityState::Unknown),
        }
    }
}

/// Classifies a `VtScreen` for the given `ProviderKind`.
#[must_use]
pub fn classify(provider: ProviderKind, screen: &VtScreen) -> ScreenClassification {
    if !settled(screen) {
        return ScreenClassification::unknown(provider);
    }
    classify_lines(
        provider,
        &client_rows(provider, screen),
        Some(screen.cols()),
        Some(screen.cursor()),
    )
}

/// The visible rows as the readers of a client's state take them: without the words that Claude
/// Code itself puts into an empty editor, such as its suggestion for the next prompt. Rows alone
/// don't show whose words they are.
#[must_use]
pub fn client_rows(provider: ProviderKind, screen: &VtScreen) -> Vec<String> {
    match provider {
        ProviderKind::ClaudeCode => claude_screen::rows(screen),
        ProviderKind::Codex | ProviderKind::Antigravity | ProviderKind::Grok => {
            screen.visible_lines()
        }
    }
}

/// Classifies already-extracted visible screen lines for `provider`, avoiding repeated
/// `VtScreen::visible_lines()` allocations when running multiple screen readers on one frame.
#[must_use]
pub fn classify_lines(
    provider: ProviderKind,
    lines: &[String],
    columns: Option<usize>,
    cursor: Option<(usize, usize)>,
) -> ScreenClassification {
    match provider {
        ProviderKind::ClaudeCode => {
            ScreenClassification::ClaudeCode(claude_code_state(lines, columns, cursor))
        }
        ProviderKind::Grok => ScreenClassification::Grok(grok_screen::state(lines)),
        ProviderKind::Codex => ScreenClassification::Codex(codex_state(lines, columns)),
        ProviderKind::Antigravity => {
            ScreenClassification::Antigravity(antigravity_state(lines, columns))
        }
    }
}

/// Word stems of a choice that would move the account onto paid usage: credits, extra
/// usage, pay-as-you-go, billing, overage, buying or a plan upgrade. Broad on purpose: they
/// are only looked for in the choices of a menu, where a false match costs an automated
/// key, and a miss could cost money.
const PAID_USAGE_STEMS: [&str; 13] = [
    "credit",
    "upgrade",
    "extra usage",
    "more usage",
    "pay-as-you-go",
    "pay as you go",
    "billing",
    "monthly spend limit",
    "overage",
    "purchase",
    "buy ",
    "add funds",
    "api usage",
];

/// Rows above the screen's last row searched for the menu.
const PAID_MENU_REACH: usize = vapor_core::limits::MENU_ROWS - 1;

/// Marks a client draws in front of the highlighted (or every) choice of a menu.
const CHOICE_MARKS: [char; 10] = ['❯', '›', '>', '▶', '→', '*', '●', '◉', '○', '◯'];

/// Rows that tell how to answer a menu.
const MENU_HINTS: [&str; 9] = [
    "to confirm",
    "esc to cancel",
    "to select",
    "enter continue",
    "esc back",
    "navigate",
    "↑/↓",
    "↑↓",
    "press enter",
];

/// Whether any client's screen offers a choice that would move the account onto paid
/// usage, such as Claude's "Switch to usage credits".
///
/// Vapor sends no automated key at all while this holds. Enter answers whatever choice is
/// highlighted and a digit picks a choice outright, so a key meant for an editor or a
/// folder question must never land on such a menu. The person's own keys are not held
/// back.
///
/// Only a menu at the bottom of the screen counts: a numbered choice with the pointer on
/// it, or choices next to a row that tells how to answer them. A choice wrapped over
/// several rows is read whole. Prose, a list in a reply or a past prompt that mentions
/// credits further up is not a menu.
#[must_use]
pub fn offers_paid_usage(screen: &VtScreen) -> bool {
    offers_paid_usage_lines(&screen.visible_lines())
}

/// [`offers_paid_usage`] for screen lines read directly.
#[must_use]
pub fn offers_paid_usage_lines(lines: &[String]) -> bool {
    // Claude Code's question about copying a conversation from another account is drawn
    // under the conversation it resumes, which a usage limit often ended with the
    // client's offer of credits. Its reader takes only its own three or two choices, none
    // of them paid, as the last block on the screen: the rows above its rule are
    // conversation, not choices.
    if crate::account_copy::read(lines, None).is_some() {
        return false;
    }
    // Claude's reset timer says "esc to cancel". Only rows below its live
    // editor can be choices, even if the conversation contains a numbered list.
    // The agents that it lists there are none, whatever their tasks say.
    let lines = &claude_screen::without_agents(lines);
    let lines = match claude_screen::composer_with_status(lines) {
        Some((editor, status)) if editor.limit_notice.is_some() => status,
        _ => crate::rows::above_title_rule(lines),
    };
    let Some(last) = lines.iter().rposition(|l| !l.trim().is_empty()) else {
        return false;
    };
    let rows = lines[..=last].iter().map(|line| {
        line.trim()
            .trim_matches(|c: char| matches!(c, '│' | '┃' | '║' | '|'))
            .trim()
    });
    if antigravity_screen::limit_menu(rows.clone()) {
        return true;
    }
    let rows: Vec<_> = rows.skip(last.saturating_sub(PAID_MENU_REACH)).collect();

    let numbered = |text: &str| {
        text.split_once(['.', ')']).is_some_and(|(digits, rest)| {
            (1..=2).contains(&digits.len())
                && digits.bytes().all(|b| b.is_ascii_digit())
                && rest.starts_with(' ')
                && !rest.trim().is_empty()
        })
    };
    fn marked(row: &str) -> Option<&str> {
        row.strip_prefix(CHOICE_MARKS)
            .map(str::trim_start)
            .filter(|rest| !rest.is_empty())
    }
    let hint = |row: &str| MENU_HINTS.iter().any(|h| crate::rows::contains_ci(row, h));

    use vapor_core::limits::{MENU_ROWS, MenuRow, menu_items};
    let mut facts = [MenuRow::Blank; MENU_ROWS];
    for (tag, &row) in facts.iter_mut().zip(&rows) {
        *tag = if row.is_empty() {
            MenuRow::Blank
        } else if hint(row) {
            MenuRow::Hint
        } else if let Some(rest) = marked(row) {
            if numbered(rest) {
                MenuRow::PointedNumber
            } else {
                MenuRow::Item
            }
        } else if numbered(row) {
            MenuRow::Item
        } else {
            MenuRow::Text
        };
    }
    let Some(items) = menu_items(&facts[..rows.len()]) else {
        // Keep automatic keys out of an unreadable menu.
        return true;
    };
    items.into_iter().any(|span| paid_choice(&rows[span]))
}

/// Only join rows from a single choice. A line break may split a word
/// or stand for a space. Preserve ordinary spaces within each row.
fn paid_choice(rows: &[&str]) -> bool {
    let mut item = String::new();
    for (line, row) in rows.iter().enumerate() {
        if line != 0 {
            item.push('\n');
        }
        for (at, word) in row.split_whitespace().enumerate() {
            if at != 0 {
                item.push(' ');
            }
            item.push_str(word);
        }
    }
    item.make_ascii_lowercase();
    item.push(' ');
    PAID_USAGE_STEMS.iter().any(|stem| {
        if rows.len() == 1 {
            return item.contains(stem);
        }
        // All stems start with an ASCII letter. At each occurrence a
        // soft wrap consumes the next space, or no character at all.
        item.match_indices(&stem[..1]).any(|(start, _)| {
            let mut want = stem.bytes().peekable();
            for ch in item[start..].bytes() {
                if ch == b'\n' && want.peek() != Some(&b' ') {
                    continue;
                }
                if want.next() != Some(if ch == b'\n' { b' ' } else { ch }) {
                    return false;
                }
                if want.peek().is_none() {
                    return true;
                }
            }
            false
        })
    })
}

/// Whether `screen` shows text typed into the client's editor and not yet sent: a draft
/// that is not the client's own placeholder, with no turn in progress. Used to tell
/// whether Enter after typed-in text started a turn or was taken as part of the text.
///
/// A screen between frames, or not yet redrawn after a change of width, shows no draft,
/// and neither does one without an editor this crate recognises.
#[must_use]
pub fn shows_draft(provider: ProviderKind, screen: &VtScreen) -> bool {
    if !settled(screen) {
        return false;
    }
    let lines = client_rows(provider, screen);
    match provider {
        ProviderKind::Codex => codex_screen::shows_draft_at_width(&lines, Some(screen.cols())),
        ProviderKind::ClaudeCode | ProviderKind::Antigravity | ProviderKind::Grok => {
            shows_draft_lines(provider, &lines)
        }
    }
}

/// [`shows_draft`] for screen lines read directly.
#[must_use]
pub fn shows_draft_lines(provider: ProviderKind, lines: &[String]) -> bool {
    match provider {
        ProviderKind::ClaudeCode => claude_screen::composer(lines)
            .is_some_and(|c| !c.empty && c.placeholder.is_none() && !c.working),
        ProviderKind::Grok => grok_screen::editor(lines).is_some_and(|e| !e.empty && !e.working),
        ProviderKind::Codex => codex_screen::shows_draft(lines),
        ProviderKind::Antigravity => matches!(
            antigravity_screen::composer(lines),
            Some(antigravity_screen::Composer::Draft)
        ),
    }
}

/// How much of the prompt is visible in the focused editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptEcho {
    /// The entire draft matches, including all continuation lines.
    Complete,
    /// The visible prefix reaches the editor's right edge. The rest is unconfirmed.
    AtEdge,
}

/// Read the draft from the client's own editor bounds. A continuation row can
/// start with a prompt mark, and a paragraph break need not end the draft.
#[must_use]
pub fn prompt_echo(provider: ProviderKind, screen: &VtScreen, prompt: &str) -> Option<PromptEcho> {
    prompt_progress(provider, screen, prompt).and_then(|draft| draft.echo)
}

/// The welcome banner at the top of a new Codex screen. It can delay
/// admission while the editor animates. It never authorizes a key.
#[must_use]
pub fn codex_welcome(screen: &VtScreen) -> bool {
    settled(screen)
        && screen
            .visible_lines()
            .iter()
            .map(|row| row.trim())
            .find(|row| !row.is_empty())
            .is_some_and(|row| row.starts_with(">_ OpenAI Codex (v") && row.ends_with(')'))
}

/// For a redraw only. When Codex has room for one status row, a
/// fragment of that row can look like another line of the draft. Require
/// the whole draft above a full-width rule. Never send a key on this basis.
#[must_use]
pub fn codex_draft_above_partial_status(screen: &VtScreen, prompt: &str) -> bool {
    if !settled(screen) {
        return false;
    }
    let Some((rows, width)) = codex_screen::draft_for_enter(screen.visible_lines(), screen.cols())
    else {
        return false;
    };
    let [draft @ .., rule, _status] = rows.as_slice() else {
        return false;
    };
    rule.trim_end().chars().eq(std::iter::repeat_n('─', width))
        && prompt_rows(draft, ProviderKind::Codex, prompt, width).and_then(|draft| draft.echo)
            == Some(PromptEcho::Complete)
}

/// Whether Escape can dismiss the yearly Codex recap over the expected
/// empty editor or complete draft. Never use this result to submit a prompt.
#[must_use]
pub fn codex_recap_over_editor(screen: &VtScreen, prompt: Option<&str>) -> bool {
    if !settled(screen) {
        return false;
    }
    let width = screen.cols();
    let Some(lines) = codex_screen::behind_recap(screen.visible_lines(), width) else {
        return false;
    };
    let Some(prompt) = prompt else {
        return codex_state(&lines, Some(width)) == CodexState::EmptyInputBox;
    };
    let Some((rows, cols)) = codex_screen::draft_for_enter(lines, width) else {
        return false;
    };
    prompt_rows(&rows, ProviderKind::Codex, prompt, cols).and_then(|draft| draft.echo)
        == Some(PromptEcho::Complete)
}

/// A matching draft can arrive across several terminal reads. A partial
/// prefix permits waiting for more text, never sending a key.
pub struct PromptProgress {
    pub visible: usize,
    pub echo: Option<PromptEcho>,
}

#[must_use]
pub fn prompt_progress(
    provider: ProviderKind,
    screen: &VtScreen,
    prompt: &str,
) -> Option<PromptProgress> {
    prompt_echo_inner(provider, screen, prompt, false)
}

/// Like [`prompt_echo`], but also reads a draft typed into the focused editor
/// while the client is actively working (for `/btw` side-chat or urgent delivery).
/// Dialogs, approvals, and limit notices still return `None`.
#[must_use]
pub fn prompt_echo_while_working(
    provider: ProviderKind,
    screen: &VtScreen,
    prompt: &str,
) -> Option<PromptEcho> {
    prompt_echo_inner(provider, screen, prompt, true).and_then(|draft| draft.echo)
}

/// Whether `screen` shows an active turn in progress with an empty focused composer
/// and no dialog, approval, or limit prompt open. Used so `/btw` side-chat and urgent
/// messages can be polled and typed while the session is working without disturbing
/// a human draft.
#[must_use]
pub fn has_empty_working_composer(provider: ProviderKind, screen: &VtScreen) -> bool {
    if !settled(screen) {
        return false;
    }
    has_empty_working_composer_lines(
        provider,
        &client_rows(provider, screen),
        Some(screen.cols()),
        Some(screen.cursor()),
    )
}

/// [`has_empty_working_composer`] for screen lines read directly.
#[must_use]
pub fn has_empty_working_composer_lines(
    provider: ProviderKind,
    lines: &[String],
    columns: Option<usize>,
    cursor: Option<(usize, usize)>,
) -> bool {
    match provider {
        ProviderKind::ClaudeCode => {
            claude_screen::folder_question(lines, columns).is_none()
                && claude_screen::composer(lines).is_some_and(|c| {
                    c.working
                        && c.limit_notice.is_none()
                        && (c.empty || (cursor.is_some() && c.placeholder == cursor))
                })
        }
        ProviderKind::Grok => grok_screen::editor(lines).is_some_and(|e| e.empty && e.working),
        ProviderKind::Codex => codex_screen::has_empty_working_composer(lines, columns),
        ProviderKind::Antigravity => {
            antigravity_screen::folder_question(lines, columns).is_none()
                && !antigravity_screen::command_approval(lines)
                && antigravity_screen::subagent_approval_cue(lines).is_none()
                && matches!(
                    antigravity_screen::composer(lines),
                    Some(antigravity_screen::Composer::WorkingEmpty)
                )
        }
    }
}

fn prompt_echo_inner(
    provider: ProviderKind,
    screen: &VtScreen,
    prompt: &str,
    allow_working: bool,
) -> Option<PromptProgress> {
    if !settled(screen) {
        return None;
    }
    let lines = client_rows(provider, screen);
    let main;
    let (rows, width): (&[String], usize) = match provider {
        ProviderKind::Grok => {
            let editor = grok_screen::editor(&lines)?;
            if editor.empty || editor.limited || (editor.working && !allow_working) {
                return None;
            }
            main = (editor.draft, editor.width);
            (&main.0, main.1)
        }
        ProviderKind::Codex => {
            main = if allow_working {
                codex_screen::draft_for_enter_while_working(lines, screen.cols())?
            } else {
                codex_screen::draft_for_enter(lines, screen.cols())?
            };
            (&main.0, main.1)
        }
        ProviderKind::ClaudeCode => {
            let editor = claude_screen::composer(&lines)?;
            if editor.empty || editor.placeholder.is_some() {
                return None;
            }
            let draft_ok = if allow_working {
                editor.limit_notice.is_none()
                    && claude_screen::folder_question(&lines, Some(screen.cols())).is_none()
            } else {
                !editor.working && editor.limit_notice != Some(ClaudeLimitNotice::UsageCredits)
            };
            if !draft_ok {
                return None;
            }
            let (top, bottom, _) = claude_screen::composer_bounds(&lines)?;
            (
                &lines[top + 1..bottom],
                crate::rows::text_width(lines[bottom].trim_end()),
            )
        }
        ProviderKind::Antigravity => {
            if allow_working
                && (antigravity_screen::folder_question(&lines, Some(screen.cols())).is_some()
                    || antigravity_screen::command_approval(&lines)
                    || antigravity_screen::subagent_approval_cue(&lines).is_some())
            {
                return None;
            }
            let composer = antigravity_screen::composer_rows(&lines)?;
            let draft_ok = match composer.state {
                antigravity_screen::Composer::Draft => true,
                antigravity_screen::Composer::WorkingDraft => allow_working,
                antigravity_screen::Composer::Empty
                | antigravity_screen::Composer::UsageLimit
                | antigravity_screen::Composer::WorkingEmpty => false,
            };
            if !draft_ok {
                return None;
            }
            (composer.input, composer.width)
        }
    };
    prompt_rows(rows, provider, prompt, width.min(screen.cols()))
}

/// Whether a client draws `prompt` as the label that is all its editor shows. Claude Code does that
/// with a paste of more than 800 characters, Codex with one of more than 1,000, and Antigravity has
/// such a label, too. None shows a word of it, so this holds for a text that Vapor has pasted into an empty editor, for as long as
/// nobody types. Vapor pastes one line: a label that counts lines stands for somebody else's text.
fn folded(provider: ProviderKind, label: &str, prompt: &str) -> bool {
    // Half of what a client folds today. A short text is always drawn in its own words.
    const LONG: usize = 400;
    let long = prompt.chars().count();
    let between = |start: &str, end: &str| label.strip_prefix(start)?.strip_suffix(end);
    let number = |text: &str| {
        if text.starts_with(['+', '0']) {
            None
        } else {
            text.parse::<usize>().ok()
        }
    };
    // Antigravity counts, too. Whether it counts letters or bytes isn't documented.
    let counted = |text: &str| {
        text.split_once(' ').is_some_and(|(pasted, count)| {
            number(pasted).is_some()
                && number(count).is_some_and(|n| n == long || n == prompt.len())
        })
    };
    if long <= LONG {
        return false;
    }
    // Each editor has its own receipt for the single paste.
    match provider {
        ProviderKind::Codex => {
            between("[Pasted Content ", " chars]").and_then(number) == Some(long)
        }
        ProviderKind::ClaudeCode => between("[Pasted text #", "]").and_then(number).is_some(),
        ProviderKind::Grok => false,
        ProviderKind::Antigravity => between("[Pasted text #", " chars]").is_some_and(counted),
    }
}

fn prompt_rows(
    rows: &[String],
    provider: ProviderKind,
    prompt: &str,
    width: usize,
) -> Option<PromptProgress> {
    let marks: &[char] = match provider {
        ProviderKind::Codex => &['›', '»'],
        ProviderKind::ClaudeCode => &['❯', '>'],
        ProviderKind::Grok => &['❯'],
        ProviderKind::Antigravity => &['>'],
    };
    let (line, rest) = rows.split_first()?;
    let first = line.trim_start().strip_prefix(marks)?;
    let drawn = std::iter::once(first).chain(rest.iter().map(String::as_str));
    let label: Vec<&str> = drawn.flat_map(str::split_whitespace).collect();
    if folded(provider, &label.join(" "), prompt) {
        return Some(PromptProgress {
            visible: prompt.chars().filter(|c| !c.is_whitespace()).count(),
            echo: Some(PromptEcho::Complete),
        });
    }
    let mut remaining = prompt;
    let mut visible = 0;
    // A wrapped row can break a word. Within a row, spaces separate words
    // even when the client changes indentation or expands tabs.
    for row in std::iter::once(first).chain(rest.iter().map(String::as_str)) {
        for (index, word) in row.split_whitespace().enumerate() {
            if index > 0 && !remaining.starts_with(char::is_whitespace) {
                return None;
            }
            remaining = remaining.trim_start().strip_prefix(word)?;
            visible += word.chars().count();
        }
    }
    if visible == 0 {
        return None;
    }
    if remaining.trim_start().is_empty() {
        return Some(PromptProgress {
            visible,
            echo: Some(PromptEcho::Complete),
        });
    }
    // An arbitrary prefix can be a different message, even when long. For
    // clients that clip a paste, the last draft row must run to the edge.
    let used = crate::rows::text_width(rows.last()?.trim_end());
    Some(PromptProgress {
        visible,
        echo: (visible >= 24 && used >= width).then_some(PromptEcho::AtEdge),
    })
}

/// After Enter, Codex can focus a side tab instead of returning to the main
/// editor. Only the full question in that tab can acknowledge this submission.
/// This observation never admits input into the side tab.
#[must_use]
pub fn codex_btw_received(screen: &VtScreen, prompt: &str) -> bool {
    let Some(question) = prompt.strip_prefix("/btw ") else {
        return false;
    };
    settled(screen)
        && codex_screen::side_question(screen.visible_lines())
            .and_then(|rows| prompt_rows(&rows, ProviderKind::Codex, question, screen.cols()))
            .is_some_and(|p| p.echo == Some(PromptEcho::Complete))
}

/// Whether a side tab of Codex has the keyboard and nothing is typed into it. Codex's switch key
/// then gives the keyboard back to Main. A draft or a menu in the tab is for the person to finish.
#[must_use]
pub fn codex_side_tab_has_keyboard(screen: &VtScreen) -> bool {
    settled(screen) && codex_screen::focused_side_tab(screen.visible_lines()).is_some()
}

/// Whether `screen` shows rows its client finished drawing for the current width. Inside a
/// synchronized update or an escape sequence the screen is a mix of two frames, and after a
/// change of width its rows are cut or padded, not redrawn. A reading of either could take
/// half a frame or a clipped row for something the client never showed, so neither is read.
fn settled(screen: &VtScreen) -> bool {
    screen.frame_complete() && screen.drawn_since_resize()
}

/// The model a usage limit stopped, from Claude Code's menu or
/// its own inline refusal by the idle editor.
/// A reply quoting a limit or a screen between frames names nothing.
#[must_use]
pub fn claude_limited_model(screen: &VtScreen) -> Option<LimitedModel> {
    if !settled(screen) {
        return None;
    }
    claude_limited_model_lines(&screen.visible_lines())
}

/// [`claude_limited_model`] for screen lines read directly.
#[must_use]
pub fn claude_limited_model_lines(lines: &[String]) -> Option<LimitedModel> {
    claude_screen::limited_model(lines)
}

/// Where to move the pointer to wait for Claude Code's automatic continuation.
/// A limit dialog can lack this choice. It then yields no keyboard action.
#[must_use]
pub fn read_claude_limit_menu(screen: &VtScreen) -> Option<LimitMenu> {
    if !settled(screen) {
        return None;
    }
    claude_screen::limit_menu(&screen.visible_lines())
}

/// Classifies a Claude Code `VtScreen`.
///
/// A screen that is between frames, or not yet redrawn after a change of width, is
/// `Unknown`.
#[must_use]
pub fn classify_claude_code(screen: &VtScreen) -> ClaudeCodeState {
    if !settled(screen) {
        return ClaudeCodeState::Unknown;
    }
    claude_code_state(
        &claude_screen::rows(screen),
        Some(screen.cols()),
        Some(screen.cursor()),
    )
}

/// Classifies Claude Code screen lines directly: the whole of a terminal's screen, top to
/// bottom, of unknown width and with no cursor.
///
/// Without a cursor the client's placeholder (`Try "fix lint errors"`) cannot be told from
/// the same words typed as a draft, so an editor that shows it is `Unknown` here.
/// [`classify_claude_code`] knows the cursor and reads it as `EmptyInputBox`.
#[must_use]
pub fn classify_claude_code_lines(lines: &[String]) -> ClaudeCodeState {
    claude_code_state(lines, None, None)
}

/// - `FolderTrustDialog`: the folder question is the last block on the screen
///   ([`crate::read_folder_question`]).
/// - `ClientResetWait`: the client's usage-limit notice is on the first row under an empty
///   composer, or inline under `⎿` directly above an idle empty composer, with no turn in
///   progress.
/// - `Working`: the composer's status rows offer `esc to interrupt`, or a progress row sits
///   at the margin right above the composer.
/// - `EmptyInputBox`: the composer is empty, or holds the client's own words with the cursor on
///   their first letter, where the client keeps it. A composer that writes to an open agent or to
///   the person's team is none.
/// - `LimitDialog`: with no composer on screen, the screen ends in the client's limit menu.
/// - `Unknown`: anything else, including a draft or a credit notice without a running turn.
fn claude_code_state(
    lines: &[String],
    columns: Option<usize>,
    cursor: Option<(usize, usize)>,
) -> ClaudeCodeState {
    if claude_screen::folder_question(lines, columns).is_some() {
        return ClaudeCodeState::FolderTrustDialog;
    }
    let composer = claude_screen::composer(lines);
    let empty = composer.is_some_and(|composer| {
        composer.empty || (cursor.is_some() && composer.placeholder == cursor)
    });
    match composer {
        Some(composer) if composer.working => ClaudeCodeState::Working,
        // A draft under the notice keeps the screen unknown: a move would discard it.
        Some(_) if !empty => ClaudeCodeState::Unknown,
        Some(composer) => match composer.limit_notice {
            Some(ClaudeLimitNotice::Refusal) => ClaudeCodeState::ClientResetWait,
            Some(ClaudeLimitNotice::UsageCredits) => ClaudeCodeState::Unknown,
            None => ClaudeCodeState::EmptyInputBox,
        },
        None if claude_screen::model_limit_menu(lines)
            || claude_screen::legacy_limit_menu(lines) =>
        {
            ClaudeCodeState::LimitDialog
        }
        None => ClaudeCodeState::Unknown,
    }
}

/// Classifies a Codex `VtScreen`.
///
/// A screen that is between frames, or not yet redrawn after a change of width, is
/// `Unknown`.
#[must_use]
pub fn classify_codex(screen: &VtScreen) -> CodexState {
    if !settled(screen) {
        return CodexState::Unknown;
    }
    codex_state(&screen.visible_lines(), Some(screen.cols()))
}

/// Classifies Codex screen lines directly: the whole of a terminal's screen, top to bottom.
///
/// - `UsageLimitRefusal`: the client's `■ You've hit your usage limit` notice is the block
///   directly above an empty editor, or the screen ends in the model suggestion drawn under
///   that notice, or in the workspace limit picker.
/// - `RateLimitWarning`: the model suggestion alone after a turn.
/// - `Working`: the status row that ends `esc to interrupt)` is the block directly above
///   the editor.
/// - `EmptyInputBox`: an empty editor (or the `Ask Codex to do anything` placeholder) with
///   the model shown under it, no turn in progress and no dialog next to it.
/// - `Unknown`: anything else, including a typed draft and Codex's folder question, for
///   which this enum has no state ([`crate::read_folder_question`] reads it).
#[must_use]
pub fn classify_codex_lines(lines: &[String]) -> CodexState {
    codex_state(lines, None)
}

fn codex_state(lines: &[String], columns: Option<usize>) -> CodexState {
    match codex_screen::read_at_width(lines, columns) {
        codex_screen::Reading::UsageLimit => CodexState::UsageLimitRefusal,
        codex_screen::Reading::RateLimitWarning => CodexState::RateLimitWarning,
        codex_screen::Reading::Working => CodexState::Working,
        codex_screen::Reading::Idle => CodexState::EmptyInputBox,
        codex_screen::Reading::Unknown => CodexState::Unknown,
    }
}

/// Classifies an Antigravity (`agy`) `VtScreen`.
///
/// A screen that is between frames, or not yet redrawn after a change of width, is
/// `Unknown`.
#[must_use]
pub fn classify_antigravity(screen: &VtScreen) -> AntigravityState {
    if !settled(screen) {
        return AntigravityState::Unknown;
    }
    antigravity_state(&screen.visible_lines(), Some(screen.cols()))
}

/// The first visible part of the notice can precede the idle editor. This
/// only marks when the person could have responded, never a reason to switch.
#[must_use]
pub fn antigravity_limit_started(screen: &VtScreen, previous: Option<&str>) -> bool {
    let lines = screen.visible_lines();
    let Some((start, _)) = lines
        .iter()
        .enumerate()
        .rev()
        .skip_while(|(_, row)| row.is_empty())
        .take(antigravity_screen::LIMIT_ROWS)
        .find(|(_, row)| {
            row.starts_with('⚠')
                && antigravity_screen::limit_openings().any(|prefix| {
                    let expected = prefix.chars().map(crate::rows::norm_char);
                    let mut both = row.chars().map(crate::rows::norm_char).zip(expected);
                    both.all(|(ch, expected)| ch == expected)
                })
        })
    else {
        return false;
    };
    // A completed refusal can stay above the next draft or working footer.
    // Its ID precedes a new partial notice, so search only below the marker.
    previous.is_none_or(|id| antigravity_screen::quota_id(&lines[start..]).as_deref() != Some(id))
}

/// The validated refusal identity survives a redraw or a rewrapped ID.
/// Use it only to compare frames in the current session.
#[must_use]
pub fn antigravity_limit_id(screen: &VtScreen) -> Option<String> {
    if !settled(screen) {
        return None;
    }
    let lines = screen.visible_lines();
    (antigravity_state(&lines, Some(screen.cols())) == AntigravityState::UsageLimitRefusal)
        .then(|| antigravity_screen::quota_id(&lines))?
}

/// The refusal ID above a Gemini editor, with or without the pending command.
/// A hidden model label, working composer, or approval cannot identify it.
#[must_use]
pub fn antigravity_gemini_editor(screen: &VtScreen) -> Option<String> {
    settled(screen).then(|| antigravity_screen::gemini_editor(&screen.visible_lines()))?
}

/// A working turn, a dialog, or a different complete refusal invalidates
/// an earlier retry even if the client later redraws the previous editor.
#[must_use]
pub fn antigravity_retry_interrupted(screen: &VtScreen, original: &str) -> bool {
    if !settled(screen) {
        return false;
    }
    let lines = screen.visible_lines();
    // A narrow pane can wrap the menu's key row. Its cancel footer alone
    // suffices to *stop* a retry, even if we cannot identify the choices.
    if offers_paid_usage_lines(&lines)
        || lines
            .iter()
            .rev()
            .find(|line| !line.trim().is_empty())
            .is_some_and(|line| line.trim_start().starts_with("esc to cancel"))
    {
        return true;
    }
    match antigravity_state(&lines, Some(screen.cols())) {
        AntigravityState::Working
        | AntigravityState::WorkspaceTrustDialog
        | AntigravityState::CommandApprovalPrompt
        | AntigravityState::EmptyInputBox => true,
        AntigravityState::UsageLimitRefusal | AntigravityState::Unknown => {
            antigravity_screen::subagent_approval_cue(&lines).is_some()
                || antigravity_screen::editor_refusal(&lines).is_some_and(|id| id != original)
        }
    }
}

/// Classifies Antigravity (`agy`) screen lines directly: the whole of a terminal's screen,
/// top to bottom, of unknown width.
#[must_use]
pub fn classify_antigravity_lines(lines: &[String]) -> AntigravityState {
    antigravity_state(lines, None)
}

/// - `WorkspaceTrustDialog`: the folder question is the last block on the screen
///   ([`crate::read_folder_question`]).
/// - `CommandApprovalPrompt`: the screen ends in the client's own four-choice command menu.
/// - `Working`: the composer sits above the `esc to cancel` footer.
/// - `UsageLimitRefusal`: a complete quota notice and its error ID sit above an empty editor.
/// - `EmptyInputBox`: the composer is empty, or shows the client's mode hint, above the
///   client's footer.
/// - `Unknown`: anything else, a typed draft included.
fn antigravity_state(lines: &[String], columns: Option<usize>) -> AntigravityState {
    if antigravity_screen::folder_question(lines, columns).is_some() {
        return AntigravityState::WorkspaceTrustDialog;
    }
    if antigravity_screen::command_approval(lines) {
        return AntigravityState::CommandApprovalPrompt;
    }
    match antigravity_screen::composer(lines) {
        Some(antigravity_screen::Composer::UsageLimit) => AntigravityState::UsageLimitRefusal,
        Some(antigravity_screen::Composer::Empty) => AntigravityState::EmptyInputBox,
        Some(
            antigravity_screen::Composer::WorkingEmpty | antigravity_screen::Composer::WorkingDraft,
        ) => AntigravityState::Working,
        Some(antigravity_screen::Composer::Draft) | None => AntigravityState::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_composer_must_drop_the_draft_to_confirm_enter() {
        use crate::samples::*;
        for (provider, working, marker, drafted, question) in [
            (
                ProviderKind::ClaudeCode,
                CLAUDE_WORKING,
                "❯ ",
                "❯ Later",
                CLAUDE_COMMAND_APPROVAL,
            ),
            (
                ProviderKind::Codex,
                CODEX_WORKING,
                "› Ask Codex to do anything",
                "› Later",
                CODEX_FOLDER_QUESTION,
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_WORKING,
                "\r\n>\r\n",
                "\r\n> Later\r\n",
                ANTIGRAVITY_COMMAND_APPROVAL,
            ),
        ] {
            let cleared =
                |frame: &str| has_empty_working_composer(provider, &feed_screen(24, 80, frame));
            assert!(cleared(working), "{provider:?}");
            assert!(!cleared(&working.replace(marker, drafted)), "{provider:?}");
            assert!(!cleared(question), "{provider:?}");
            assert!(!cleared(&format!("{working}\x1b[")));
        }
    }

    const RULE: &str = "────────────────────────────────────────────────────────────";

    #[test]
    fn a_named_claude_composer_keeps_the_inline_limit_after_a_redraw() {
        let frame = format!(
            "❯ Finish the build\r\n  ⎿  You've hit your Fable limit · resets Dec 21 at\r\n     11pm (America/New_York)\r\n\r\n \
             Build and verify the last changes in a narrow terminal w… ─\r\n❯ \r\n{RULE}\r\n  ▶▶ auto mode on (shift+tab to cycle)"
        );
        let state = |rows: &str| {
            let mut screen = VtScreen::new(14, 60, 0);
            screen.feed(rows.as_bytes());
            classify_claude_code(&screen)
        };
        assert_eq!(state(&frame), ClaudeCodeState::ClientResetWait);
        for other in [
            frame.replace("❯ \r", "❯ draft\r"),
            frame.replace("❯ \r", "> \r"),
            frame.replace("terminal w…", "t…"),
            frame.replace("… ─", "… x"),
            frame.replace("You've hit", "A tool printed: You've hit"),
            frame.replace("▶▶ auto mode on", "esc to interrupt"),
            frame.replace("11pm (America/New_York)", "11pm\r\n⏺ Done."),
        ] {
            assert_ne!(state(&other), ClaudeCodeState::ClientResetWait, "{other}");
        }
    }

    #[test]
    fn codex_limit_warning_owns_the_screen_even_without_a_refused_turn() {
        let menu = "• Build passed.\r\n\r\n  Approaching rate limits\r\n  Switch to gpt-6-luna for lower credit usage?\r\n\r\n\r\n› 1. Switch to gpt-6-luna\r\n  2. Keep current model\r\n  3. Keep current model (never show again)";
        let full = format!("{menu}\r\n\r\n  enter select · esc back");
        let state = |rows: &str, height| {
            let mut screen = VtScreen::new(height, 60, 0);
            screen.feed(rows.as_bytes());
            classify_codex(&screen)
        };
        let warning = state(&full, 24);
        assert_eq!(warning, CodexState::RateLimitWarning);
        assert_eq!(state(menu, 9), warning);
        assert_eq!(state(menu, 24), CodexState::Unknown);
        for other in [
            full.replace("› 1.", "  1."),
            full.replace("  2.", "› 2."),
            full.replace("1. Switch to gpt-6-luna", "1. Switch to another"),
            full.replace("enter select", "enter approve"),
            full.replace("Approaching rate limits", "Model selection"),
            format!("{full}\r\n\r\n› my draft\r\n\r\n  GPT-6.2-Astra high · ~/work"),
            format!("{full}\r\n\r\n› \r\n\r\n  GPT-6.2-Astra high · ~/work"),
        ] {
            assert_ne!(state(&other, 24), warning, "{other}");
        }
    }

    fn feed_screen(rows: usize, cols: usize, content: &str) -> VtScreen {
        let mut s = VtScreen::new(rows, cols, 16);
        s.feed(content.as_bytes());
        s
    }

    // [limit.safe] A card can authorize Escape, never Enter. A quoted card,
    // another dialog, or a different draft cannot authorize Escape.
    #[test]
    fn a_codex_recap_must_cover_the_expected_editor() {
        let line = "Continue from the handoff file";
        let idle = crate::samples::CODEX_RECAP_CARD;
        let card = idle.replace("Ask Codex to do anything", line);
        for width in [80, 164] {
            let screen = |frame: &str| feed_screen(24, width, frame);
            let shown = screen(&card);
            assert_eq!(prompt_echo(ProviderKind::Codex, &shown, line), None);
            assert!(codex_recap_over_editor(&shown, Some(line)));
            assert!(!codex_recap_over_editor(&shown, None));
            assert!(!codex_recap_over_editor(&shown, Some("Continue")));
            assert!(codex_recap_over_editor(&screen(idle), None));
            assert!(!codex_recap_over_editor(&screen(idle), Some(line)));
            for other in [
                card.replace("Watch now", "Accept"),
                card.replace("esc dismiss", "esc select"),
                card.replace("Your 2026", "Your 2027"),
                card.replace("› Continue", "• Answer.\r\n› Continue"),
                card.replace("› Continue", "› 1. Yes\r\n  2. No\r\n› Continue"),
                card.replace(
                    "  Your 2026",
                    "• Working (12s • esc to interrupt)\r\n  Your 2026",
                ),
                format!("{card}\x1b[?2026h"),
            ] {
                assert!(
                    !codex_recap_over_editor(&screen(&other), Some(line)),
                    "{other}"
                );
            }
        }
    }

    // [limit.safe] The key hint can span several rows in a narrow
    // terminal. A partial card cannot own Escape or expose the editor.
    #[test]
    fn wrapped_recap_hints_block_enter_and_only_complete_cards_allow_escape() {
        let hint = "↑↓ choose · enter select · esc dismiss · type to continue";
        let line = "Continue the guide";
        let card = crate::samples::CODEX_RECAP_CARD.replace("Ask Codex to do anything", line);
        for (width, keys) in [
            (
                30,
                "↑↓ choose · enter select ·\r\n  esc dismiss · type to\r\n  continue",
            ),
            (
                30,
                "↑↓ choose · enter select ·\r\nesc dismiss · type to\r\ncontinue",
            ),
            (
                40,
                "↑↓ choose · enter select\r\n  · esc dismiss · type to continue",
            ),
            (40, hint),
        ] {
            let wrapped = card.replace(hint, keys);
            let screen = feed_screen(24, width, &wrapped);
            assert_eq!(
                prompt_echo(ProviderKind::Codex, &screen, line),
                None,
                "{width}"
            );
            assert!(codex_recap_over_editor(&screen, Some(line)), "{width}");
            for bad in [
                wrapped.replace("continue", "cont"),
                wrapped.replace("esc dismiss", "esc back"),
                wrapped.replace("Your 2026", "Your 2025"),
                wrapped.replace("› Watch now", "  Watch now"),
                card.replace(hint, ""),
            ] {
                let screen = feed_screen(24, width, &bad);
                assert!(!codex_recap_over_editor(&screen, Some(line)));
                assert_eq!(
                    prompt_echo(ProviderKind::Codex, &screen, line),
                    None,
                    "{bad}"
                );
            }
        }
    }

    proptest::proptest! {
        // [limit.safe] A broken status row can prompt a repaint but
        // cannot stand in for a verified editor.
        #[test]
        fn a_single_broken_status_row_never_authorizes_enter(width in 40..120usize) {
            let rule = "─".repeat(width);
            let line = "Resume from the last step";
            let frame = format!("{rule}\r\n› {line}\r\n{rule}\r\n  partial status");
            let screen = feed_screen(24, width, &frame);
            proptest::prop_assert!(shows_draft(ProviderKind::Codex, &screen));
            proptest::prop_assert_eq!(prompt_echo(ProviderKind::Codex, &screen, line), None);
            proptest::prop_assert!(codex_draft_above_partial_status(&screen, line));
            proptest::prop_assert!(!codex_draft_above_partial_status(&screen, "Resume"));
            for other in [
                frame.replace("step", "step with changes"),
                frame.replace(&rule, "────────"),
                frame.replace("partial status", "1. Yes\r\n  2. No"),
                format!("{frame}\x1b[?2026h"),
            ] {
                let screen = feed_screen(24, width, &other);
                proptest::prop_assert!(!codex_draft_above_partial_status(&screen, line));
            }
        }

        // [limit.safe] Splitting a redraw cannot make a partial card actionable
        // or turn a different paste count into our draft.
        #[test]
        fn a_folded_draft_under_the_recap_needs_the_right_count(
            count in 1_001..4_000usize, width in 30..180usize, chunk in 1..96usize,
        ) {
            let card = crate::samples::CODEX_RECAP_CARD.replace(
                "Ask Codex to do anything", &format!("[Pasted Content {count} chars]"),
            );
            let line = "é".repeat(count);
            let mut screen = feed_screen(24, width, "\x1b[?2026h");
            for part in card.as_bytes().chunks(chunk) {
                screen.feed(part);
                proptest::prop_assert!(!codex_recap_over_editor(&screen, Some(&line)));
            }
            screen.feed(b"\x1b[?2026l");
            proptest::prop_assert!(codex_recap_over_editor(&screen, Some(&line)));
            proptest::prop_assert!(!codex_recap_over_editor(&screen, Some(&line[2..])));
            proptest::prop_assert_eq!(prompt_echo(ProviderKind::Codex, &screen, &line), None);
        }
    }

    /// A screen 100 columns wide that shows `rows`.
    fn shown(rows: &[&str]) -> VtScreen {
        feed_screen(rows.len() + 2, 100, &rows.join("\r\n"))
    }

    // The earlier versions of these tests fed one or two bare lines of wording ("5-hour
    // limit reached.", "Waiting for reset...", "│ ❯ │") and expected a state. Wording alone
    // no longer decides anything, and should not: the same lines appear in conversations.
    // Each state is now shown the way its client draws it, and the bare lines are checked to
    // read as `Unknown`.

    #[test]
    fn claude_code_states_are_read_from_realistic_screens() {
        let trust = shown(&[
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
        ]);
        assert_eq!(
            classify_claude_code(&trust),
            ClaudeCodeState::FolderTrustDialog
        );
        // The older layout: the question as the title, numbered choices, Yes first.
        let older = shown(&[
            RULE,
            " Do you trust the files in this folder?",
            "",
            " /tmp/vapor-fixture/project",
            "",
            " ❯ 1. Yes, proceed",
            "   2. No, exit",
            "",
            " Enter to confirm · Esc to cancel",
        ]);
        assert_eq!(
            classify_claude_code(&older),
            ClaudeCodeState::FolderTrustDialog
        );

        let menu = shown(&[
            " You've hit your limit for this model.",
            "",
            " ❯ 1. Stop and wait for limit to reset",
            "   2. Wait here, then continue automatically at 10pm",
            "   3. Switch to usage credits",
            "",
            " Enter to confirm · Esc to cancel",
        ]);
        assert_eq!(classify_claude_code(&menu), ClaudeCodeState::LimitDialog);

        let waiting = shown(&[
            "⏺ Done.",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ⚠ Usage limit reached · limit resets 10pm",
            "    Continuing automatically at 10pm · Esc to cancel · /usage-credits to continue now",
        ]);
        assert_eq!(
            classify_claude_code(&waiting),
            ClaudeCodeState::ClientResetWait
        );

        let working = shown(&[
            "⏺ Reading the file.",
            "",
            "✽ Thinking… (12s · ↓ 1.2k tokens · esc to interrupt)",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ⏵⏵ auto mode on (shift+tab to cycle)",
        ]);
        assert_eq!(classify_claude_code(&working), ClaudeCodeState::Working);

        let idle = shown(&[
            "⏺ Done.",
            "",
            "✻ Cooked for 42m",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ? for shortcuts",
        ]);
        assert_eq!(classify_claude_code(&idle), ClaudeCodeState::EmptyInputBox);
        // The client's placeholder, with its insertion point on the first letter.
        let mut welcome = shown(&[RULE, "❯ Try \"fix lint errors\"", RULE, "  ? for shortcuts"]);
        welcome.feed(b"\x1b[2;3H");
        assert_eq!(
            classify_claude_code(&welcome),
            ClaudeCodeState::EmptyInputBox
        );
        // The same words typed leave the insertion point at their end, and rows read
        // without a cursor cannot tell. Neither is an empty editor.
        welcome.feed(b"\x1b[2;24H");
        assert_eq!(classify_claude_code(&welcome), ClaudeCodeState::Unknown);
        assert_eq!(
            classify_claude_code_lines(&welcome.visible_lines()),
            ClaudeCodeState::Unknown
        );

        // A typed draft is neither idle nor working, with or without the limit notice.
        let draft = shown(&["⏺ Done.", "", RULE, "❯ fix the build", RULE]);
        assert_eq!(classify_claude_code(&draft), ClaudeCodeState::Unknown);
        let draft_at_limit = shown(&[
            RULE,
            "❯ one more thing",
            RULE,
            "  ⚠ Usage limit reached · limit resets 10pm",
        ]);
        assert_eq!(
            classify_claude_code(&draft_at_limit),
            ClaudeCodeState::Unknown
        );
    }

    #[test]
    fn claude_code_wording_without_its_layout_is_unknown() {
        // What the earlier tests expected a state from.
        for bare in [
            "Do you trust the files in this folder?\r\n1. Yes, proceed\r\n2. No, exit",
            "You've reached your usage limit for today.",
            "5-hour limit reached. Upgrade to continue.",
            "You hit your limit — please wait.",
            "Waiting for reset...\r\nResets at 4:00 PM UTC",
            "✽ Thinking… (esc to interrupt)\r\n│ ❯ │",
            "╭────────────╮\r\n│ ❯          │\r\n╰────────────╯",
        ] {
            let s = feed_screen(10, 60, bare);
            assert_eq!(classify_claude_code(&s), ClaudeCodeState::Unknown, "{bare}");
        }
        // The folder question's hint says "Esc to cancel". It is a dialog, not a turn.
        let hint = feed_screen(10, 60, " Enter to confirm · Esc to cancel");
        assert_eq!(classify_claude_code(&hint), ClaudeCodeState::Unknown);
    }

    #[test]
    fn codex_states_are_read_from_realistic_screens() {
        const EDITOR: [&str; 4] = [
            "› Ask Codex to do anything",
            "",
            "  GPT-6.2-Astra high · ~/work",
            "  ← for agents · ? for shortcuts",
        ];
        let above = |rows: &[&str]| shown(&[rows, &[""], &EDITOR].concat());

        // The straight and the curly apostrophe.
        for notice in [
            "■ You've hit your usage limit. Try again later.",
            "■ You’ve hit your usage limit. Try again later.",
        ] {
            assert_eq!(
                classify_codex(&above(&[notice])),
                CodexState::UsageLimitRefusal,
                "{notice}"
            );
        }
        // A narrow terminal wraps the refusal in the middle of its opening words.
        let narrow = feed_screen(
            12,
            28,
            "■ You’ve hit your usage limit. Try again later.\r\n\r\n› Ask Codex to do anything\r\n\r\n  GPT-6.2-Astra high · ~",
        );
        assert_eq!(narrow.visible_lines()[1], "t. Try again later.");
        assert_eq!(classify_codex(&narrow), CodexState::UsageLimitRefusal);

        assert_eq!(
            classify_codex(&above(&["• Working (12s • esc to interrupt)"])),
            CodexState::Working
        );
        assert_eq!(
            classify_codex(&above(&["• All checks pass."])),
            CodexState::EmptyInputBox
        );
        let bare_prompt = shown(&["› ", "", "  GPT-6.2-Astra high · ~/work"]);
        assert_eq!(classify_codex(&bare_prompt), CodexState::EmptyInputBox);
        let draft = shown(&["› fix the build", "", "  GPT-6.2-Astra high · ~/work"]);
        assert_eq!(classify_codex(&draft), CodexState::Unknown);
    }

    #[test]
    fn codex_wording_without_its_layout_is_unknown() {
        // What the earlier tests expected a state from: the refusal with no editor under
        // it, a spinner row with no editor, and a prompt mark with no model under it.
        for bare in [
            "■ You've hit your usage limit. Try again later.",
            "■ You’ve hit your usage limit.",
            "⠋ Working... (esc to interrupt)",
            "› ",
        ] {
            let s = feed_screen(10, 60, bare);
            assert_eq!(classify_codex(&s), CodexState::Unknown, "{bare}");
        }
    }

    #[test]
    fn antigravity_states_are_read_from_realistic_screens() {
        const FOOTER: &str =
            "? for shortcuts                       auto · Gemini 4 Carbon · medium";
        const WORKING: &str =
            "esc to cancel                         auto · Gemini 4 Carbon · medium";
        let trust = shown(&[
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
        ]);
        assert_eq!(
            classify_antigravity(&trust),
            AntigravityState::WorkspaceTrustDialog
        );

        let approval = shown(&[
            "Requesting permission for:",
            "   cargo test",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'cargo'",
            "  3. Yes, and always allow for commands that start with 'cargo' (Persist to settings.json)",
            "  4. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            WORKING,
        ]);
        assert_eq!(
            classify_antigravity(&approval),
            AntigravityState::CommandApprovalPrompt
        );

        let working = shown(&["⣷  Generating...", RULE, ">", RULE, WORKING]);
        assert_eq!(classify_antigravity(&working), AntigravityState::Working);
        let idle = shown(&[RULE, ">", RULE, FOOTER]);
        assert_eq!(classify_antigravity(&idle), AntigravityState::EmptyInputBox);
        let draft = shown(&[RULE, "> fix the build", RULE, FOOTER]);
        assert_eq!(classify_antigravity(&draft), AntigravityState::Unknown);
    }

    #[test]
    fn antigravity_quota_refusal_is_not_an_idle_editor() {
        let frame = crate::samples::ANTIGRAVITY_USAGE_LIMIT;
        let (partial, _) = frame.split_once("Error ID:").unwrap();
        let opening = feed_screen(40, 54, partial);
        let previous = Some("11111111-2222-4333-8444-555555555555-1234");
        assert!(antigravity_limit_started(&opening, previous));
        assert_eq!(antigravity_limit_id(&opening), None);
        let draft = frame.replace("\r\n>\r\n", "\r\n> a\r\n");
        let old = feed_screen(40, 54, &draft);
        assert!(!antigravity_limit_started(&old, previous));
        let new = feed_screen(40, 54, &format!("{draft}\r\n⚠ Individual"));
        assert!(antigravity_limit_started(&new, previous));
        let wide = frame
            .replace("your\r\nsubscription", "your subscription")
            .replace("in\r\n21h4m32s", "in 43s");
        let narrow = concat!(
            "⚠ Individual quota reached.\r\nPlease upgrade your subscription\r\n",
            "to increase your limits. Resets\r\nin 12m5s.\r\n",
            "Error ID: 11111111-2222-4333-8444-555555555555-1234\r\n\r\n",
            "────────────────────────────────\r\n>\r\n────────────────────────────────\r\n",
            "? for shortcuts"
        );
        for (width, text) in [(32, narrow), (54, frame), (120, &wide)] {
            let mut screen = feed_screen(14, width, "\x1b[?2026h\x1b[31m");
            screen.feed(text.as_bytes());
            assert_eq!(classify_antigravity(&screen), AntigravityState::Unknown);
            assert!(antigravity_limit_started(&screen, None));
            assert_eq!(antigravity_limit_id(&screen), None);
            screen.feed(b"\x1b[0m\x1b[?2026l");
            assert_eq!(
                antigravity_limit_id(&screen).as_deref(),
                Some("11111111-2222-4333-8444-555555555555-1234")
            );
            assert_eq!(
                classify_antigravity(&screen),
                AntigravityState::UsageLimitRefusal
            );
        }
    }

    #[test]
    fn pro_limit_requires_a_complete_notice_and_an_idle_editor() {
        let frame = crate::samples::ANTIGRAVITY_PRO_LIMIT;
        let id = Some("11111111-2222-4333-8444-555555555555-1234");
        let partial = feed_screen(20, 54, frame.split_once("Error ID:").unwrap().0);
        assert!(antigravity_limit_started(&partial, id));
        assert_eq!(antigravity_limit_id(&partial), None);
        let wide = frame
            .replace("limit.\r\nResets 9:05 PM.", "limit. Resets 12:59 AM.")
            .replace("=\r\nargon", "=argon");
        let narrow = frame
            .replace("Google AI", "Google\r\nAI")
            .replace("g1-upgrade", "g1-\r\nupgrade")
            .replace(&"─".repeat(54), &"─".repeat(32))
            .replace("             Claude Opus 5.5 · medium", "");
        for (cols, text) in [(32, &*narrow), (54, frame), (102, &*wide)] {
            let screen = feed_screen(20, cols, text);
            assert_eq!(antigravity_limit_id(&screen).as_deref(), id, "{cols}");
            assert!(!antigravity_limit_started(&screen, id));
            assert!(antigravity_gemini_editor(&screen).is_none());
        }
        for other in [
            frame.replace("⚠", "  ⚠"),
            frame.replace("9:05", "0:05"),
            frame.replace("9:05", "13:05"),
            frame.replace("9:05", "9:60"),
            frame.replace("9:05", "9:5"),
            frame.replace("PM.", "PM"),
            frame.replace("PM.", "later."),
            frame.replace("AI Ultra:", "AI Ultra"),
            frame.replace(".google/", ".example/"),
            frame.replace("argon_cli_limit", "something_else"),
            frame.replace("-1234\r\n", "-\r\n"),
            frame.replace("\r\n>\r\n", "\r\n> draft\r\n"),
            frame.replace("? for shortcuts", "esc to cancel"),
            frame.replace(
                "? for shortcuts",
                "● Agent(self: review)  Working\r\n──────────────\r\n? for shortcuts",
            ),
            frame.replace(
                "\r\n>\r\n",
                "\r\n> Upgrade to AI Ultra\r\nAdd AI credits\r\n",
            ),
            frame.replace("\r\n>\r\n", "\r\n> Run this command?\r\n"),
        ] {
            assert_eq!(
                antigravity_limit_id(&feed_screen(20, 96, &other)),
                None,
                "{other:?}"
            );
        }
    }

    // [limit.switch] [limit.safe]
    #[test]
    fn pro_upgrade_menu_confirms_a_limit_only_with_an_untouched_prompt() {
        let frame = crate::samples::ANTIGRAVITY_PRO_UPGRADE_MENU;
        let hint = " Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
        let id = "11111111-2222-4333-8444-555555555555-1234";
        // Stretch the caption until the warning reaches the input guard's first row.
        let tall = frame.replace(
            "  You can upgrade to a Google AI Ultra plan to receive higher rate limits.",
            "  You can\r\nupgrade to\r\na Google\r\nAI Ultra\r\nplan to\r\nreceive\r\nhigher\r\nrate\r\nlimits.",
        );
        assert_eq!(tall.lines().count(), antigravity_screen::LIMIT_ROWS);
        for text in [frame.replace(hint, ""), frame.to_owned(), tall.clone()] {
            let mut screen = feed_screen(40, 164, &format!("\x1b[?2026h{text}"));
            assert_eq!(antigravity_limit_id(&screen), None);
            screen.feed(b"\x1b[?2026l");
            assert!(offers_paid_usage(&screen));
            assert_eq!(antigravity_gemini_editor(&screen), None);
            assert_eq!(antigravity_limit_id(&screen).as_deref(), Some(id));
            assert!(screen.antigravity_limit().is_some());
            assert!(antigravity_retry_interrupted(&screen, id));
        }
        let (notice, _) = frame.split_once("Antigravity CLI").unwrap();
        let dismissed = format!("{notice}? for shortcuts     auto · Gemini Neon · xhigh");
        let screen = feed_screen(40, 80, &dismissed);
        assert_eq!(antigravity_limit_id(&screen).as_deref(), Some(id));
        assert!(!offers_paid_usage(&screen));

        for other in [
            tall.replace("upgrade to\r\na Google", "upgrade\r\nto\r\na Google"),
            frame.replace(hint, " draft"),
            frame.replace("to cycle)", "to cycle) draft"),
            frame.replace("to cycle)", "to cycle)\r\n"),
            frame.replace("auto · Gemini", "esc to cancel   auto · Gemini"),
            frame.replace("resets 9:05", "resets 9:06"),
            frame.replace("(Google AI Pro)", "(Google AI Plus)"),
            frame.replace("> Upgrade to AI Ultra", "> Upgrade to AI Plus"),
            frame.replacen("higher rate limits.", "other benefits.", 1),
            frame.replace("  You can upgrade", "  You could upgrade"),
            frame.replace(
                "  You can upgrade to a Google AI Ultra plan to receive higher rate limits.",
                "  Higher rate limits and faster quota refreshes",
            ),
            frame.replace("Error ID:", "Example:"),
            frame
                .replace("> Upgrade", "  Upgrade")
                .replace("  Switch model", "> Switch model"),
        ] {
            let screen = feed_screen(40, 164, &other);
            assert_eq!(antigravity_limit_id(&screen), None, "{other}");
            assert!(offers_paid_usage(&screen));
        }
    }

    #[test]
    fn moving_the_pro_selection_blocks_both_a_retry_and_a_switch() {
        let menu = crate::samples::antigravity_pro_picker().replace("> Upgrade", "  Upgrade");
        for choice in ["Add AI credits", "Switch model", "Not now"] {
            let moved = menu.replace(&format!("  {choice}"), &format!("> {choice}"));
            let screen = feed_screen(32, 54, &moved);
            assert_eq!(antigravity_limit_id(&screen), None);
            assert!(offers_paid_usage(&screen), "{choice}");
            assert!(antigravity_retry_interrupted(&screen, "prior"), "{choice}");
        }
    }

    #[test]
    fn a_dated_pro_limit_requires_the_same_date_and_an_empty_editor() {
        let frame = crate::samples::ANTIGRAVITY_PRO_LIMIT;
        let picker = crate::samples::antigravity_pro_picker();
        let id = Some("11111111-2222-4333-8444-555555555555-1234");
        for date in ["Jan 8", "Feb 29", "Apr 30", "Dec 31"] {
            let when = format!("{date} at 9:05 PM");
            let dated = frame.replace("9:05 PM", &when);
            let wide = dated
                .replace("limit.\r\nResets", "limit. Resets")
                .replace("=\r\nargon", "=argon");
            let narrow = dated.replace(" at ", " at\r\n");
            let menu = picker.replace("9:05 PM", &when);
            for (cols, text) in [(147, wide), (54, narrow), (62, menu)] {
                let screen = feed_screen(32, cols, &text);
                assert_eq!(antigravity_limit_id(&screen).as_deref(), id, "{text}");
                assert!(antigravity_gemini_editor(&screen).is_none());
            }
        }
        let dated = frame.replace("9:05 PM", "Aug 12 at 9:05 PM");
        let menu = picker.replace("9:05 PM", "Aug 12 at 9:05 PM");
        for other in [
            dated.replace("Aug 12", "Apr 31"),
            dated.replace("Aug 12", "Feb 30"),
            dated.replace("Aug 12", "Jul 32"),
            dated.replace("Aug 12", "Aug 0"),
            dated.replace("Aug 12", "Aug +1"),
            dated.replace("Aug 12", "Agu 12"),
            dated.replace("Aug 12 at", "Aug 12"),
            dated.replace("\r\n>\r\n", "\r\n> unsent\r\n"),
            dated.replace(
                "-1234\r\n\r\n",
                "-1234\r\n\r\n  ▸ 📎 2 media attached (ctrl+o to expand)\r\n",
            ),
            menu.replace("resets Aug 12", "resets Aug 13"),
            menu.replace("resets Aug 12 at ", "resets "),
            menu.replace("Resets Aug 12 at ", "Resets "),
        ] {
            assert_eq!(
                antigravity_limit_id(&feed_screen(32, 62, &other)),
                None,
                "{other}"
            );
        }
    }

    #[test]
    fn a_matching_pro_picker_confirms_the_refusal_but_never_accepts_input() {
        let frame = crate::samples::antigravity_pro_picker();
        let id = "11111111-2222-4333-8444-555555555555-1234";
        for text in [
            frame.clone(),
            frame.replace("Claude Opus 5.5", "Gemini 4 Carbon"),
            frame.replace(
                "Claude Opus 5.5 · medium",
                "auto · Claude Opus 5.5 · medium",
            ),
            // The rule under the editor can say how full the context is.
            frame.replace(
                "──────────\r\nAntigravity CLI",
                " ctx 3% ──\r\nAntigravity CLI",
            ),
            // Another plan, with another offer.
            frame
                .replace("Google AI Pro", "Google AI Plus")
                .replace("AI Ultra", "Google AI Pro"),
        ] {
            let screen = feed_screen(32, 54, &text);
            assert_eq!(antigravity_limit_id(&screen).as_deref(), Some(id));
            assert!(antigravity_limit_started(&screen, None));
            assert!(!antigravity_limit_started(&screen, Some(id)));
            assert_eq!(antigravity_gemini_editor(&screen), None);
            assert!(offers_paid_usage(&screen));
            assert!(antigravity_retry_interrupted(&screen, id));
        }
        for other in [
            frame.replace("resets 9:05", "resets 9:06"),
            frame.replace("9:05 PM.", "9:05 AM."),
            frame.replace("(Google AI Pro)", "(Other)"),
            frame.replace("(Google AI Pro)", "Google AI Pro"),
            frame.replace("> Upgrade to AI Ultra", "> Upgrade"),
            frame.replace("Upgrade to AI Ultra:\r\n", ""),
            frame.replace("Error ID:", "Request:"),
            frame.replace("\r\n>\r\n", "\r\n> keep my draft\r\n"),
            frame.replace("Antigravity CLI", "● Agent  Running\r\nAntigravity CLI"),
            frame
                .replace("> Upgrade", "  Upgrade")
                .replace("  Add AI", "> Add AI"),
            frame.replace("Keyboard:", ""),
            frame.replace("Claude Opus 5.5 · medium", "esc to cancel"),
            frame.replace("  Switch model\r\n", ""),
            format!("{frame}\r\nRun this command?"),
        ] {
            assert_eq!(
                antigravity_limit_id(&feed_screen(32, 54, &other)),
                None,
                "{other:?}"
            );
        }
    }

    /// As recorded with Antigravity CLI 1.6.3 at 120 columns.
    #[test]
    fn refusals_about_one_model_are_read_with_their_ids() {
        let id = "0d370265-b835-4f15-9961-ece82dcae5ca-3";
        let rule = "─".repeat(120);
        for notice in [
            "⚠ You have exhausted your capacity on this model. Your quota will reset after 44s.",
            "⚠ You have exhausted your quota on this model.",
        ] {
            let frame = format!(
                "> Go on with the next one.\r\n\r\n{notice}\r\nError ID: {id}\r\n\r\n\
                 {rule}\r\n>\r\n{rule}\r\n? for shortcuts   Gemini 3.8 Flash · high"
            );
            let screen = feed_screen(40, 120, &frame);
            assert_eq!(
                classify_antigravity(&screen),
                AntigravityState::UsageLimitRefusal,
                "{notice}"
            );
            assert_eq!(
                antigravity_limit_id(&screen).as_deref(),
                Some(id),
                "{notice}"
            );
            assert!(antigravity_limit_started(&screen, None), "{notice}");
        }
    }

    #[test]
    fn input_during_a_partial_antigravity_refusal_keeps_the_editor_a_draft() {
        let previous = "11111111-2222-4333-8444-555555555555-1";
        let id = "11111111-2222-4333-8444-555555555555-2";
        for notice in [
            "⚠ Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits. Resets in 1h.",
            "⚠ 5-hour third-party usage limit reached. Switch to Gemini models or wait for your limit to reset. Resets in 1h.",
            "⚠ You have exhausted your quota on this model.",
            "⚠ You have exhausted your capacity on this model. Your quota will reset after 44s.",
            "⚠ Your AI credits balance is too low to continue.",
            "⚠ You’ve reached your Google AI Ultra quota limit.",
            "⚠ You’ve reached your Team Premium quota limit.",
        ] {
            let (opening, rest) = notice.split_at(notice.char_indices().nth(12).unwrap().0);
            let mut screen = feed_screen(16, 160, &format!("\x1b[?2026h{opening}"));
            // The wrapper records the input count here, before the editor echoes the keys.
            assert!(
                antigravity_limit_started(&screen, Some(previous)),
                "{opening}"
            );
            assert_eq!(antigravity_limit_id(&screen), None);
            let draft = format!(
                "{rest}\r\nError ID: {id}\r\n\r\n{RULE}\r\n> keep this\r\n{RULE}\r\n? for shortcuts"
            );
            screen.feed(draft.as_bytes());
            assert!(
                antigravity_limit_started(&screen, Some(previous)),
                "{notice}"
            );
            assert_eq!(antigravity_limit_id(&screen), None);
            screen.feed(b"\x1b[?2026l");
            assert!(shows_draft(ProviderKind::Antigravity, &screen));
            assert_eq!(classify_antigravity(&screen), AntigravityState::Unknown);
            assert_eq!(antigravity_limit_id(&screen), None);
            assert!(!antigravity_limit_started(&screen, Some(id)));

            screen.feed(b"\x1b[5;2H\x1b[K");
            assert_eq!(
                antigravity_limit_id(&screen).as_deref(),
                Some(id),
                "{notice}"
            );
        }
        for other in [
            "  ⚠ Third-party quota",
            "> ⚠ You have exhausted",
            "⚠ Your files changed",
        ] {
            assert!(!antigravity_limit_started(
                &feed_screen(16, 160, other),
                None
            ));
        }
    }

    #[test]
    fn only_a_visible_gemini_footer_can_select_the_other_allowance() {
        let frame = crate::samples::ANTIGRAVITY_USAGE_LIMIT;
        let draft = frame.replace(
            "\r\n>\r\n",
            "\r\n> /model claude-opus-5-5-high continue\r\n",
        );
        for shown in [frame, draft.as_str()] {
            assert_eq!(
                antigravity_gemini_editor(&feed_screen(14, 54, shown)).as_deref(),
                Some("11111111-2222-4333-8444-555555555555-1234")
            );
            for other in [
                shown.replace("⚠ Individual quota reached.", "Copied notice"),
                shown.replace("Gemini 4 Neon", "Claude Opus"),
                shown.replace("Gemini 4 Neon", "GPT Astra"),
                shown.replace("Gemini 4 Neon", "Other Gemini"),
                shown.replace("auto · Gemini", "note · Gemini"),
                shown.replace("? for shortcuts", "esc to cancel"),
                shown.split_once("auto ·").unwrap().0.to_owned(),
                format!("\x1b[?2026h{shown}"),
            ] {
                assert!(
                    antigravity_gemini_editor(&feed_screen(14, 80, &other)).is_none(),
                    "{other:?}"
                );
            }
        }
    }

    #[test]
    fn a_new_refusal_stops_a_retry_even_when_the_model_label_changes_or_disappears() {
        let frame = crate::samples::ANTIGRAVITY_USAGE_LIMIT;
        let original = "11111111-2222-4333-8444-555555555555-1234";
        let body = frame.split_once("? for shortcuts").unwrap().0;
        for footer in [
            "? for shortcuts     auto · Claude Opus · high",
            "? for shortcuts",
            "",
        ] {
            for editor in [">", "> /model claude-opus-5-5-high continue"] {
                let shown =
                    format!("{body}{footer}").replace("\r\n>\r\n", &format!("\r\n{editor}\r\n"));
                let fresh = shown.replace("-1234", "-1235");
                let changed = feed_screen(14, 80, &fresh);
                assert!(antigravity_gemini_editor(&changed).is_none());
                assert!(
                    antigravity_retry_interrupted(&changed, original),
                    "{fresh:?}"
                );
                let same = feed_screen(14, 80, &shown);
                assert!(!antigravity_retry_interrupted(&same, original));
                let quote = fresh.replace("⚠", "copied ⚠");
                assert!(
                    antigravity_screen::editor_refusal(
                        &feed_screen(14, 80, &quote).visible_lines()
                    )
                    .is_none()
                );
            }
        }
    }

    #[test]
    fn antigravity_needs_the_complete_refusal_above_an_idle_editor() {
        let frame = crate::samples::ANTIGRAVITY_USAGE_LIMIT;
        for other in [
            frame.replace("⚠", "  ⚠"),
            frame.replace("⚠", "about ⚠"),
            frame.replace("subscription", "  subscription"),
            frame.replace("21h4m32s.", "later."),
            frame.replace("21h4m32s.", "2s5m."),
            frame.replace("-1234\r\n", "-\r\n"),
            frame.replace("11111111", "1111111g"),
            frame.replace("Error ID:", "Report ID:"),
            frame.replace("\r\n\r\n", "\r\nDone.\r\n\r\n"),
            frame.replace("\r\n\r\n", "\r\n"),
            frame.replace("\r\n>\r\n", "\r\n> draft\r\n"),
            frame.replace("? for shortcuts", "esc to cancel"),
            frame.split_once("? for shortcuts").unwrap().0.to_owned(),
        ] {
            assert_eq!(antigravity_limit_id(&feed_screen(14, 80, &other)), None);
            assert_ne!(
                classify_antigravity(&feed_screen(14, 80, &other)),
                AntigravityState::UsageLimitRefusal,
                "{other:?}"
            );
        }
    }

    #[test]
    fn antigravity_wording_without_its_layout_is_unknown() {
        // What the earlier tests expected a state from.
        for bare in [
            "Workspace Trust\r\nDo you trust this workspace?\r\n[Trust] [Don't Trust]",
            "Command Approval\r\nRun command? `cargo test`\r\n[Approve] [Always allow] [Deny]",
            "⠹ Generating… (Esc to cancel)",
            "│ > │",
        ] {
            let s = feed_screen(10, 60, bare);
            assert_eq!(
                classify_antigravity(&s),
                AntigravityState::Unknown,
                "{bare}"
            );
        }
    }

    #[test]
    fn unified_classify_dispatches_correctly() {
        let rows = [
            "■ You’ve hit your usage limit",
            "",
            "› Ask Codex to do anything",
            "",
            "  GPT-6.2-Astra high · ~/work",
        ];
        let s = shown(&rows);
        assert_eq!(
            classify(ProviderKind::Codex, &s),
            ScreenClassification::Codex(CodexState::UsageLimitRefusal)
        );
        // The same rows are not another client's screen.
        assert_eq!(
            classify(ProviderKind::ClaudeCode, &s),
            ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
        );
        assert_eq!(
            classify(ProviderKind::Antigravity, &s),
            ScreenClassification::Antigravity(AntigravityState::Unknown)
        );
    }

    #[test]
    fn a_screen_between_frames_or_not_redrawn_after_a_resize_is_unknown() {
        let rows = [RULE, "❯ ", RULE, "  ? for shortcuts"];
        let mut s = shown(&rows);
        assert_eq!(classify_claude_code(&s), ClaudeCodeState::EmptyInputBox);
        // Inside a synchronized update the screen is a mix of two frames.
        s.feed(b"\x1b[?2026h\x1b[1;1H");
        assert_eq!(classify_claude_code(&s), ClaudeCodeState::Unknown);
        s.feed(b"\x1b[?2026l");
        assert_eq!(classify_claude_code(&s), ClaudeCodeState::EmptyInputBox);
        // A new width cuts the rows the client drew.
        s.resize(6, 40);
        assert_eq!(classify_claude_code(&s), ClaudeCodeState::Unknown);
        assert_eq!(
            classify_claude_code_lines(&s.visible_lines()),
            ClaudeCodeState::EmptyInputBox,
            "the rows alone still read as a composer"
        );
        s.feed(format!("\x1b[2J\x1b[H{}", rows.join("\r\n")).as_bytes());
        // The rule wraps at 40 columns and is no longer one row: the client would have
        // drawn a shorter one. The screen is read again, as whatever it now shows.
        assert_eq!(classify_claude_code(&s), ClaudeCodeState::Unknown);
        let narrow = [
            "────────────────────",
            "❯ ",
            "────────────────────",
            "  ? for shortcuts",
        ];
        s.feed(format!("\x1b[2J\x1b[H{}", narrow.join("\r\n")).as_bytes());
        assert_eq!(classify_claude_code(&s), ClaudeCodeState::EmptyInputBox);
    }
    #[test]
    fn a_growing_prefix_can_extend_the_wait_without_authorizing_a_key() {
        let provider = ProviderKind::ClaudeCode;
        let mut screen = feed_screen(12, 80, crate::samples::CLAUDE_IDLE);
        let line = "Resume the guide check";
        screen.feed(b"\x1b[4;3H");
        assert!(prompt_progress(provider, &screen, line).is_none());
        for (index, byte) in line.bytes().enumerate() {
            screen.feed_byte(byte);
            let matched = prompt_progress(provider, &screen, line).unwrap();
            assert_eq!(
                matched.visible,
                line[..=index]
                    .split_whitespace()
                    .map(str::len)
                    .sum::<usize>()
            );
            let expected = (index + 1 == line.len()).then_some(PromptEcho::Complete);
            assert_eq!(matched.echo, expected);
            assert_eq!(prompt_echo(provider, &screen, line), expected);
        }
        screen.feed(b"!");
        assert!(prompt_progress(provider, &screen, line).is_none());
    }

    #[test]
    fn only_the_clients_own_label_confirms_a_folded_paste() {
        use ProviderKind::{Antigravity, ClaudeCode, Codex};
        let prompt = "x".repeat(1_200);
        for (owner, label) in [
            (ClaudeCode, "[Pasted text #1]"),
            (Antigravity, "[Pasted text #1 1200 chars]"),
            (Codex, "[Pasted Content 1200 chars]"),
        ] {
            for client in [ClaudeCode, Antigravity, Codex] {
                assert_eq!(
                    folded(client, label, &prompt),
                    client == owner,
                    "{client:?} {label}"
                );
            }
        }
        for (client, label) in [
            (ClaudeCode, "[Pasted text #+1]"),
            (ClaudeCode, "[Pasted text #0]"),
            (Antigravity, "[Pasted text #1 +1200 chars]"),
            (Codex, "[Pasted Content +1200 chars]"),
        ] {
            assert!(!folded(client, label, &prompt), "{client:?} {label}");
        }
    }

    #[test]
    fn a_label_counts_as_the_long_text_that_a_client_folded_into_it() {
        use crate::samples::{CLAUDE_IDLE, CODEX_IDLE};
        let long = format!("Go on in `/work/{}`.", "a-long-name/".repeat(73));
        let count = long.chars().count();
        let echo = |provider, editor: &str, prompt: &str| {
            let frame = match provider {
                ProviderKind::ClaudeCode => CLAUDE_IDLE.replace("❯ ", &format!("❯ {editor}")),
                _ => CODEX_IDLE.replace("Ask Codex to do anything", editor),
            };
            prompt_echo(provider, &feed_screen(12, 80, &frame), prompt)
        };
        let claude = |editor, prompt| echo(ProviderKind::ClaudeCode, editor, prompt);
        for label in ["[Pasted text #1]", "[Pasted text #12]"] {
            assert_eq!(claude(label, &long), Some(PromptEcho::Complete), "{label}");
            assert_eq!(claude(label, "Go on."), None, "{label}");
        }
        for other in [
            // Vapor pastes one line, so somebody else pasted these.
            "[Pasted text #1 +2 lines]",
            "[Pasted text #1] and more",
            "[Pasted text #1]\r\n  and more",
            "Look at [Pasted text #1]",
            "[Pasted text #1][Pasted text #2]",
            "[Pasted text #1] [Pasted text #2]",
            "[Pasted text #]",
            "[Pasted text #1",
            "[Image #1]",
        ] {
            assert_eq!(claude(other, &long), None, "{other}");
        }
        let wide = "é".repeat(500);
        for (label, prompt, ours) in [
            (format!("[Pasted text #1 {count} chars]"), &long, true),
            (
                format!("[Pasted text #1 {} chars]", count + 1),
                &long,
                false,
            ),
            (format!("[Pasted text #1 +{count} lines]"), &long, false),
            (format!("[Pasted text #a {count} chars]"), &long, false),
            ("[Pasted text #1 chars]".into(), &long, false),
            ("[Pasted text #2 500 chars]".into(), &wide, true),
            ("[Pasted text #2 1000 chars]".into(), &wide, true),
        ] {
            assert_eq!(
                folded(ProviderKind::Antigravity, &label, prompt),
                ours,
                "{label}"
            );
        }
        let codex = |editor: String| echo(ProviderKind::Codex, &editor, &long);
        let label = |count: usize| format!("[Pasted Content {count} chars]");
        assert_eq!(codex(label(count)), Some(PromptEcho::Complete));
        for other in [
            "[Pasted text #1]".to_owned(),
            format!("[Pasted text #1 {count} chars]"),
            label(count - 1),
            label(count + 1),
            format!("{} and more", label(count)),
            format!("{}{}", label(count), label(count)),
        ] {
            assert_eq!(codex(other.clone()), None, "{other}");
        }
    }

    /// The updates are as Claude Code 2.1.357 drew them in its two renderers, with other words.
    #[test]
    fn a_suggestion_for_the_next_prompt_is_an_empty_editor() {
        use crate::samples::CLAUDE_IDLE;
        let claude = ProviderKind::ClaudeCode;
        let screen = |updates: &[&str]| {
            let mut screen = feed_screen(12, 80, CLAUDE_IDLE);
            for update in updates {
                screen.feed(format!("\x1b[?2026h{update}\x1b[?25h\x1b[?2026l").as_bytes());
            }
            screen
        };
        const SUGGESTS: &str = "\x1b[4;3H\x1b[2mRun the tests again.\x1b[m\x1b[3G";
        // Under the cursor that Claude Code draws itself, the first letter is in reverse video.
        const UNDER_ITS_CURSOR: &str =
            "\x1b[4;3H\x1b[7mR\x1b[27m\x1b[2mun the tests again.\x1b[22m\x1b[3G";
        for again in [
            &[SUGGESTS][..],
            &[UNDER_ITS_CURSOR],
            &[SUGGESTS, UNDER_ITS_CURSOR],
            // The pane loses the focus, and then its letter is all that the client draws again.
            &[UNDER_ITS_CURSOR, "\x1b[4;3H\x1b[2mR\x1b[22m\x1b[3G"],
            &[SUGGESTS, "\x1b[4;3H\x1b[7mR\x1b[27m\x1b[3G"],
            // One that is cut off at the edge.
            &["\x1b[4;3H\x1b[2mLook at the made-up configur…\x1b[m\x1b[3G"],
            // The client writes its hint in an agent's editor with a capital.
            &["\x1b[4;3H\x1b[2mmessage @ana that the build is green\x1b[m\x1b[3G"],
            &["\x1b[4;3H\x1b[2mMessage the team about it\x1b[m\x1b[3G"],
            // Drawn a second time, over another suggestion, and after a draft was deleted.
            &[SUGGESTS, SUGGESTS],
            &[
                "\x1b[4;3H\x1b[2mAsk for a review of it.\x1b[m\x1b[3G",
                SUGGESTS,
                "\x1b[4;23H\x1b[K\x1b[3G",
            ],
            &["\x1b[4;3Hrun\x1b[K", "\x1b[4;3H\x1b[K", SUGGESTS],
        ] {
            let screen = screen(again);
            assert_eq!(
                classify_claude_code(&screen),
                ClaudeCodeState::EmptyInputBox
            );
            assert!(!shows_draft(claude, &screen), "{again:?}");
            // Vapor never takes the client's words for its own, even if they are the same.
            assert_eq!(prompt_echo(claude, &screen, "Run the tests again."), None);
            // Rows without their ink could as well be a draft.
            let (rows, cursor) = (screen.visible_lines(), Some(screen.cursor()));
            let state = classify_lines(claude, &rows, Some(80), cursor);
            assert_eq!(
                state,
                ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
            );
        }
        let suggested = screen(&[SUGGESTS]);
        for (what, updates) in [
            (
                "a text pasted over it",
                &["\x1b[4;3HLook at the log.\x1b[K"][..],
            ),
            ("its first letter typed", &["\x1b[4;3HR\x1b[K"]),
            ("taken over with Tab", &["\x1b[4;3HRun the tests again."]),
            (
                "taken over, and Home",
                &["\x1b[4;3HRun the tests again.", "\x1b[4;3H"],
            ),
            // Words that are dictated can change until they have ordinary ink.
            (
                "the cursor behind it, as after dictated words",
                &["\x1b[4;23H"],
            ),
            ("the cursor inside it", &["\x1b[4;4H"]),
            ("one letter in other ink", &["\x1b[4;7Ht\x1b[3G"]),
            (
                "a hint behind a command",
                &["\x1b[4;3H/model \x1b[2m[model]\x1b[m\x1b[K\x1b[10G"],
            ),
            (
                "a second row",
                &[
                    "\x1b[5;1H  of it\x1b[K\x1b[6;1H────────────────────────────────────────\x1b[4;3H",
                ],
            ),
            ("a shell command", &["\x1b[4;1H!\x1b[4;3H"]),
            (
                "a draft under the client's own cursor",
                &["\x1b[4;3H\x1b[7mR\x1b[27mun the tests again.\x1b[3G"],
            ),
            (
                "one letter under the client's own cursor",
                &["\x1b[4;3H\x1b[7mR\x1b[27m\x1b[K\x1b[3G"],
            ),
        ] {
            let mut screen = suggested.clone();
            let epoch = screen.screen_epoch();
            for update in updates {
                screen.feed(format!("\x1b[?2026h{update}\x1b[?25h\x1b[?2026l").as_bytes());
            }
            assert_eq!(
                classify_claude_code(&screen),
                ClaudeCodeState::Unknown,
                "{what}"
            );
            assert!(shows_draft(claude, &screen), "{what}");
            let moved_only = what.starts_with("the cursor");
            assert_eq!(screen.screen_epoch() == epoch, moved_only, "{what}");
        }
        let pasted = screen(&[SUGGESTS, "\x1b[4;3HLook at the log.\x1b[K"]);
        let echo = prompt_echo(claude, &pasted, "Look at the log.");
        assert_eq!(echo, Some(PromptEcho::Complete));
    }

    /// Claude Code 2.1.358 with an agent's transcript open, after `last`. `editor` is what stands
    /// in the editor, and `status` the rows under it.
    fn open_agent(last: &str, editor: &str, status: &str) -> VtScreen {
        let task = "Look for empty input";
        feed_screen(
            16,
            80,
            &format!(
                "❯ Look for an empty input.\r\n\r\n{last}\r\n\r\n{} {task} ─\r\n\
                 ❯\u{a0}{editor}\r\n{}\r\n{status}\r\n\r\n  ◯ main\r\n  ⏺ general-purpose  \
                 {task}   13s · ↑ 19 tokens\x1b[6;3H",
                "─".repeat(57),
                "─".repeat(80),
            ),
        )
    }

    /// The client's own `words` in that editor: without the focus, with it, after it was lost, and
    /// without colour.
    fn drawn_in_an_open_agent(words: &str) -> [String; 4] {
        let (first, rest) = words.split_at(1);
        let with_focus = format!("\x1b[7m{first}\x1b[27m\x1b[2m{rest}\x1b[22m");
        [
            format!("\x1b[2m{words}\x1b[22m"),
            with_focus.clone(),
            format!("{with_focus}\x1b[6;3H\x1b[2m{first}\x1b[22m"),
            format!("\x1b[7m{first}\x1b[27m{rest}"),
        ]
    }

    /// What is typed there goes to the agent, also after it has finished, and the conversation
    /// never gets it.
    #[test]
    fn an_editor_for_something_else_is_no_empty_editor() {
        let claude = ProviderKind::ClaudeCode;
        for (words, elsewhere) in [
            ("Message @general-purpose…", true),
            ("Message @reviewer, or…", true),
            // The client has a chat for a team, too.
            ("Message the team in builds…", true),
            // A narrow terminal cuts the words off.
            ("Message @gen…", true),
            ("Message the t…", true),
            ("Message …", true),
            ("Message…", true),
            // A message that the client is about to put into the editor.
            ("Taking your message back…", false),
            ("Taking your message bac…", false),
            ("Taking…", false),
        ] {
            for (way, drawn) in drawn_in_an_open_agent(words).iter().enumerate() {
                for (last, keys) in [
                    ("⏺ Found no empty input.", ""),
                    ("✶ Looking… (11s · ↓ 19 tokens)", " · esc to stop"),
                ] {
                    let status =
                        format!("  ⏵⏵ accept edits on (shift+tab to cycle){keys} · ↓ to manage");
                    let mut screen = open_agent(last, drawn, &status);
                    assert!(!has_empty_working_composer(claude, &screen), "{drawn:?}");
                    let state = classify_claude_code(&screen);
                    if keys.is_empty() {
                        assert_eq!(state, ClaudeCodeState::Unknown, "{drawn:?}");
                        assert!(shows_draft(claude, &screen), "{drawn:?}");
                    } else {
                        assert_eq!(state, ClaudeCodeState::Working, "{drawn:?}");
                    }
                    // Without ink these can be the person's words.
                    let says = elsewhere && way < 3;
                    assert_eq!(screen.claude_writes_elsewhere(), says, "{drawn:?}");
                    screen.feed(b"\x1b[?2026h");
                    assert!(!screen.claude_writes_elsewhere(), "half a frame: {drawn:?}");
                    let mut resized = open_agent(last, drawn, &status);
                    resized.resize(16, 79);
                    assert!(!resized.claude_writes_elsewhere(), "cut rows: {drawn:?}");
                }
            }
        }
        for own in ["", "\x1b[2mrun the tests again\x1b[22m", "Look again."] {
            let screen = open_agent("⏺ Done.", own, "  ? for shortcuts");
            assert!(!screen.claude_writes_elsewhere(), "{own:?}");
        }
    }

    /// Claude Code 2.1.358 says under an agent's editor, too, that a limit stopped the session.
    /// Nothing is lost there when another login takes over.
    #[test]
    fn a_limit_shows_under_the_editor_of_an_open_agent() {
        const LIMIT: &str = "  ⚠ Usage limit reached · limit resets 2am\r\n    \
                             Continuing automatically at 2am · esc to cancel\r\n  \
                             ⏵⏵ accept edits on (shift+tab to cycle) · ↓ to manage";
        const CREDITS: &str = "  Now using usage credits\r\n  ? for shortcuts";
        let claude = ProviderKind::ClaudeCode;
        let at = |editor: &str, status| open_agent("⏺ Found no empty input.", editor, status);
        let words = [
            "Message @general-purpose…",
            "Message the team in builds…",
            "Message …",
        ];
        for words in words {
            let [without_focus, with_focus, focus_lost, without_colour] =
                drawn_in_an_open_agent(words);
            for drawn in [&without_focus, &with_focus, &focus_lost] {
                let screen = at(drawn, LIMIT);
                assert_eq!(
                    classify_claude_code(&screen),
                    ClaudeCodeState::ClientResetWait,
                    "{drawn:?}"
                );
                assert_eq!(
                    screen.claude_limit_notice(),
                    Some(ClaudeLimitNotice::Refusal)
                );
                let paid = at(drawn, CREDITS);
                assert_eq!(classify_claude_code(&paid), ClaudeCodeState::Unknown);
                assert!(paid.claude_rests_on_credits(), "{drawn:?}");
                // A turn that is paid with credits can run on while the agent is open.
                let turn = open_agent("✶ Looking… (11s · ↓ 19 tokens)", drawn, CREDITS);
                assert_eq!(classify_claude_code(&turn), ClaudeCodeState::Working);
                for screen in [screen, paid, turn] {
                    assert!(!shows_draft(claude, &screen), "{drawn:?}");
                    assert!(!has_empty_working_composer(claude, &screen), "{drawn:?}");
                    // It isn't the conversation's editor all the same.
                    assert!(screen.claude_writes_elsewhere(), "{drawn:?}");
                }
            }
            let screen = at(&without_colour, LIMIT);
            assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Unknown);
            assert!(shows_draft(claude, &screen), "{without_colour:?}");
        }
        // These are somebody's words.
        let back = drawn_in_an_open_agent("Taking your message back…");
        for drawn in back.iter().map(String::as_str).chain(["Look again."]) {
            let screen = at(drawn, LIMIT);
            assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Unknown);
            assert!(shows_draft(claude, &screen), "{drawn:?}");
            assert!(!screen.claude_writes_elsewhere(), "{drawn:?}");
        }
        for own in ["", "\x1b[2mrun the tests again\x1b[22m"] {
            let screen = at(own, LIMIT);
            assert_eq!(
                classify_claude_code(&screen),
                ClaudeCodeState::ClientResetWait
            );
            assert!(!screen.claude_writes_elsewhere(), "{own:?}");
        }
    }

    /// Claude Code 2.1.358 after `↓ ↓ Enter`: an agent is open, and the cursor stays in the list of
    /// agents under the editor. `dot` marks the open one, which the platform decides.
    fn in_the_list(last: &str, editor: &str, notice: &str, dot: char) -> VtScreen {
        let task = "Look for empty input";
        feed_screen(
            16,
            80,
            &format!(
                "❯ Look for an empty input.\r\n\r\n{last}\r\n\r\n{} {task} ─\r\n\
                 ❯\u{a0}{editor}\r\n{}\r\n{notice}  ↑/↓ to select\r\n\r\n  ◯ main\r\n❯ {dot} \
                 general-purpose  {task}   14s · ↑ 52 tokens\r",
                "─".repeat(57),
                "─".repeat(80),
            ),
        )
    }

    /// The keys go to the list then, and the editor holds nothing of the person's. So a session at
    /// its limit can move from there as well.
    #[test]
    fn the_list_of_agents_can_have_the_keys() {
        const LIMIT: &str = "  ⚠ Usage limit reached · limit resets 2am\r\n    \
                             Continuing automatically at 2am · esc to cancel\r\n";
        const CREDITS: &str = "  Now using usage credits\r\n";
        const DONE: &str = "⏺ Found no empty input.";
        let claude = ProviderKind::ClaudeCode;
        let hint = |words: &str| format!("\x1b[2m{words}\x1b[22m");
        for words in [
            "Message @general-purpose…",
            "Message @gen…",
            "Message the team in builds…",
        ] {
            for (notice, says, state) in [
                ("", None, ClaudeCodeState::Unknown),
                (
                    LIMIT,
                    Some(ClaudeLimitNotice::Refusal),
                    ClaudeCodeState::ClientResetWait,
                ),
                (
                    CREDITS,
                    Some(ClaudeLimitNotice::UsageCredits),
                    ClaudeCodeState::Unknown,
                ),
            ] {
                for dot in ['⏺', '●'] {
                    let mut screen = in_the_list(DONE, &hint(words), notice, dot);
                    assert_eq!(classify_claude_code(&screen), state, "{words:?} {notice:?}");
                    assert_eq!(screen.claude_limit_notice(), says, "{words:?} {notice:?}");
                    let pays = says.is_some_and(ClaudeLimitNotice::using_credits);
                    assert_eq!(screen.claude_rests_on_credits(), pays, "{words:?}");
                    // It isn't the conversation's editor all the same.
                    assert!(screen.claude_writes_elsewhere(), "{words:?}");
                    assert!(screen.claude_lists_agents(), "{words:?}");
                    // Without a limit, the hint stays there, because nobody may type over it.
                    let hinted = shows_draft(claude, &screen);
                    assert_eq!(hinted, notice.is_empty(), "{words:?} {notice:?}");
                    let rows = crate::client_rows(claude, &screen);
                    assert!(
                        !crate::menu_waits(claude, &rows, 80),
                        "{words:?} {notice:?}"
                    );
                    assert!(!has_empty_working_composer(claude, &screen), "{words:?}");
                    let mut resized = screen.clone();
                    resized.resize(16, 79);
                    screen.feed(b"\x1b[?2026h");
                    for unsure in [resized, screen] {
                        assert_eq!(classify_claude_code(&unsure), ClaudeCodeState::Unknown);
                        assert_eq!(unsure.claude_limit_notice(), None, "{words:?}");
                        assert!(!unsure.claude_writes_elsewhere(), "{words:?}");
                        assert!(!unsure.claude_lists_agents(), "{words:?}");
                    }
                }
                // The open agent works. Its turn is no reason to move, and it shows that the keys
                // from before opened the agent. They chose nothing at a limit.
                let works = "✶ Looking… (11s · ↓ 19 tokens)";
                let works = in_the_list(works, &hint(words), notice, '⏺');
                assert_eq!(
                    classify_claude_code(&works),
                    ClaudeCodeState::Working,
                    "{words:?} {notice:?}"
                );
                assert!(!has_empty_working_composer(claude, &works), "{words:?}");
                if says == Some(ClaudeLimitNotice::Refusal) {
                    assert_eq!(works.claude_limit_notice(), None, "{words:?}");
                }
                // With the cursor in the editor instead, the screen says the same.
                for listed in [works, in_the_list(DONE, &hint(words), notice, '⏺')] {
                    let mut editor = listed.clone();
                    editor.feed(b"\r \x1b[6;3H");
                    assert!(!editor.claude_lists_agents() && listed.claude_lists_agents());
                    let rows = |screen| crate::client_rows(claude, screen);
                    assert_eq!(rows(&listed), rows(&editor), "{words:?} {notice:?}");
                }
            }
        }
        // Somebody's words stand in the editor, or they could be somebody's.
        let hint_and_more = format!("{} now", hint("Message @reviewer…"));
        for editor in [
            "Look again.",
            "Message @reviewer, please.",
            &hint("Taking your message back…"),
            &hint_and_more,
            &format!("{}\r\n  Look again.", hint("Message @reviewer…")),
            "Message @general-purpose…",
        ] {
            let screen = in_the_list(DONE, editor, LIMIT, '⏺');
            assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Unknown);
            assert_eq!(screen.claude_limit_notice(), None, "{editor:?}");
            assert!(shows_draft(claude, &screen), "{editor:?}");
            assert!(!screen.claude_writes_elsewhere(), "{editor:?}");
            assert!(screen.claude_lists_agents(), "{editor:?}");
        }
        // The cursor tells who has the keys. In the editor, it is the open agent.
        let open = in_the_list(DONE, &hint("Message @reviewer…"), LIMIT, '⏺');
        for (moved, elsewhere) in [
            ("\x1b[1C", false),
            ("\x1b[2C", false),
            ("\x1b[1A", false),
            ("\x1b[1A\x1b[2C", false),
            ("\x1b[6;1H", false),
            ("\x1b[1;1H", false),
            ("\x1b[6;3H", true),
        ] {
            let mut screen = open.clone();
            screen.feed(moved.as_bytes());
            assert_eq!(screen.claude_writes_elsewhere(), elsewhere, "{moved:?}");
            assert!(!screen.claude_lists_agents(), "{moved:?}");
        }
    }

    /// The conversation itself, with the cursor in the list of agents under its editor. `↓` leads
    /// there, and the way back from an agent's transcript ends there. `pays` stands at the right
    /// end of the row above the editor.
    fn beside_the_conversation(last: &str, pays: &str, editor: &str, under: &str) -> VtScreen {
        let rule = "─".repeat(80);
        feed_screen(
            22,
            80,
            &format!(
                "❯ Look for an empty input.\r\n\r\n{last}\r\n{pays:>78}\r\n{rule}\r\n\
                 ❯\u{a0}{editor}\r\n{rule}\r\n{under}"
            ),
        )
    }

    /// The rows of that list, each with the cursor on its pointer.
    const LISTS: [&str; 6] = [
        "  ↑/↓ to select\r\n\r\n❯ ⏺ main\r\n  ◯ reviewer  Look for empty input   24s\x1b[1A\r",
        "  ↑/↓ to select\r\n\r\n❯ ● main\r\n  ◯ reviewer  Look for empty input   24s\x1b[1A\r",
        "  enter to view · x to stop\r\n\r\n  ⏺ main\r\n❯ ◯ reviewer  Look for empty input\r",
        "  enter to view · x to stop\r\n\r\n  ⏺ main             ↑ 7 more\r\n  ◯ tester  Run\r\n\
         ❯ ◯ reviewer  Look for empty input\r",
        // A narrow or a low window cuts the list off.
        "  enter to v…\r\n\r\n  ⏺ main\r\n❯ ◯ revie…\r",
        "  ↑/↓ to…\r\n\r\n❯ ⏺ main\r",
    ];

    /// The keys go to that list, so nothing may be typed there, and the client hides whether its
    /// turn runs. It is no menu that hides a limit: nothing is lost when the session moves.
    #[test]
    fn the_list_of_agents_can_have_the_keys_beside_the_conversation() {
        const LIMIT: &str = "  ⚠ Usage limit reached · limit resets 2am\r\n    \
                             Continuing automatically at 2am · esc to cancel\r\n";
        const PAYS: &str = "Now using usage credits";
        const DONE: &str = "⏺ Found no empty input.";
        const WORKS: &str = "✶ Looking… (11s · ↓ 19 tokens)";
        let claude = ProviderKind::ClaudeCode;
        let (refusal, credits) = (
            Some(ClaudeLimitNotice::Refusal),
            Some(ClaudeLimitNotice::UsageCredits),
        );
        let words = |words: &str| format!("\x1b[2m{words}\x1b[22m");
        let empty = [
            String::new(),
            words("run the tests again"),
            words("Press up to edit queued messages"),
        ];
        let somebodys = [
            "Look again.".to_string(),
            "Look again.\r\n  And then rest.".into(),
            "\r\n  And then rest.".into(),
            words("Taking your message back…"),
        ];
        for list in LISTS {
            for (editor, drafted) in (empty.iter().map(|words| (words, false)))
                .chain(somebodys.iter().map(|words| (words, true)))
            {
                for (last, pays, notice, state, says) in [
                    (DONE, "", "", ClaudeCodeState::Unknown, None),
                    (WORKS, "", "", ClaudeCodeState::Unknown, None),
                    (DONE, "", LIMIT, ClaudeCodeState::ClientResetWait, refusal),
                    // The notice of an old limit stands there while the client goes on.
                    (WORKS, "", LIMIT, ClaudeCodeState::Working, None),
                    (DONE, PAYS, "", ClaudeCodeState::Unknown, credits),
                    (WORKS, PAYS, "", ClaudeCodeState::Working, credits),
                ] {
                    let what = format!("{last} {pays} {notice:?} {editor:?} {list:?}");
                    let mut screen =
                        beside_the_conversation(last, pays, editor, &format!("{notice}{list}"));
                    let works = state == ClaudeCodeState::Working;
                    let (state, says) = match says {
                        _ if works || !drafted => (state, says),
                        // A move would lose the draft.
                        Some(ClaudeLimitNotice::Refusal) => (ClaudeCodeState::Unknown, None),
                        _ => (ClaudeCodeState::Unknown, says),
                    };
                    assert_eq!(classify_claude_code(&screen), state, "{what}");
                    assert_eq!(screen.claude_limit_notice(), says, "{what}");
                    let noticed = !(pays.is_empty() && notice.is_empty());
                    let shown = drafted && noticed && !works;
                    assert_eq!(shows_draft(claude, &screen), shown, "{what}");
                    assert_eq!(screen.claude_writes_elsewhere(), !drafted, "{what}");
                    assert!(screen.claude_lists_agents(), "{what}");
                    assert!(!screen.claude_shows_agent(), "{what}");
                    assert!(!has_empty_working_composer(claude, &screen), "{what}");
                    let rows = crate::client_rows(claude, &screen);
                    assert!(!crate::menu_waits(claude, &rows, 80), "{what}");
                    let mut resized = screen.clone();
                    resized.resize(22, 79);
                    screen.feed(b"\x1b[?2026h");
                    for unsure in [resized, screen] {
                        assert_eq!(classify_claude_code(&unsure), ClaudeCodeState::Unknown);
                        assert_eq!(unsure.claude_limit_notice(), None, "{what}");
                        assert!(!unsure.claude_writes_elsewhere(), "{what}");
                        assert!(!unsure.claude_lists_agents(), "{what}");
                    }
                }
            }
            // With the cursor anywhere else, a pointer under the editor belongs to a menu.
            for moved in ["\x1b[6;3H", "\x1b[1C", "\x1b[2A", "\x1b[1;1H"] {
                let under = format!("{LIMIT}{list}{moved}");
                let screen = beside_the_conversation(DONE, "", "", &under);
                assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Unknown);
                assert_eq!(screen.claude_limit_notice(), None, "{moved:?} {list:?}");
                assert!(!screen.claude_writes_elsewhere(), "{moved:?} {list:?}");
                assert!(!screen.claude_lists_agents(), "{moved:?} {list:?}");
            }
        }
        // Neither is this the list, nor a menu that the client shows under its editor.
        for under in [
            "\r\n❯ ⏺ reviewer  Look for empty input\r",
            "\r\n  ⏺ main\r\n❯ reviewer  Look for empty input\r",
            "\r\n  ⏺ maintenance\r\n❯ ◯ reviewer  Look for empty input\r",
            "\r\n❯ 1. main\r\n  2. reviewer\x1b[1A\r",
            "\r\n  main\r\n❯ ● Use credits\r",
            // The client leaves the row above its list empty.
            "❯ ⏺ main\r\n  ◯ reviewer  Look for empty input\x1b[1A\r",
        ] {
            let under = format!("{LIMIT}{under}");
            let screen = beside_the_conversation(DONE, "", "", &under);
            assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Unknown);
            assert!(!screen.claude_writes_elsewhere(), "{under:?}");
            assert!(!screen.claude_lists_agents(), "{under:?}");
        }
    }

    /// Escape stops the agent whose transcript is open. A draft to it hides the hint in the editor,
    /// and then only the list says that the conversation is not on the screen. A status line of the
    /// person's own can look like that list, but the client draws it right under the editor.
    #[test]
    fn the_list_of_agents_tells_which_transcript_is_open() {
        let under = |last: &str, editor: &str, own: &str, rows: &str| {
            let rule = "─".repeat(80);
            feed_screen(
                20,
                80,
                &format!(
                    "{last}\r\n\r\n{rule}\r\n❯\u{a0}{editor}\r\n{rule}\r\n{own}  ⏵⏵ accept edits on\r\n\
                     \r\n{rows}\x1b[4;3H"
                ),
            )
        };
        let works = "✶ Looking… (11s · ↓ 19 tokens)";
        for (rows, open) in [
            ("  ◯ main\r\n  ⏺ reviewer  Look for empty input", true),
            ("  ◯ main\r\n  ● reviewer  Look for empty input", true),
            // The keys go to the list.
            ("❯ ◯ main\r\n  ⏺ reviewer  Look for empty input", true),
            ("  ◯ main\r\n❯ ⏺ reviewer  Look for empty input", true),
            // A long list, or a low window, shows only some of the agents.
            ("  ◯ main             ↑ 7 more\r\n  ◯ reviewer  Look", true),
            // The conversation is open.
            ("  ⏺ main\r\n  ◯ reviewer  Look for empty input", false),
            ("❯ ⏺ main\r\n  ◯ reviewer  Look for empty input", false),
            ("  ● main\r\n❯ ◯ reviewer  Look for empty input", false),
            ("  ◯ maintenance\r\n  ● reviewer  Look", false),
            // A low window has room for one row.
            ("  ◯ main", true),
            ("  ⏺ main", false),
            ("", false),
        ] {
            for own in [
                "",
                "  ◯ main\r\n",
                "  ◯ main\r\n  ● 3 files changed\r\n",
                "  On the train\r\n  ◯ main\r\n  ● 3 files changed\r\n",
                "  ● main\r\n  ◯ 3 files changed\r\n",
            ] {
                for editor in ["", "Look again."] {
                    let what = format!("{editor:?} {own:?} {rows:?}");
                    let mut screen = under(works, editor, own, rows);
                    assert_eq!(screen.claude_shows_agent(), open, "{what}");
                    let mut resized = screen.clone();
                    resized.resize(20, 79);
                    screen.feed(b"\x1b[?2026h");
                    for unsure in [resized, screen] {
                        assert!(!unsure.claude_shows_agent(), "{what}");
                    }
                }
            }
        }
        // The hint is enough where the list has no room.
        let hint = "\x1b[2mMessage @reviewer…\x1b[22m";
        assert!(under(works, hint, "", "").claude_shows_agent());
        // A status line can leave a row empty, too. The client's own list is below it.
        let (own, rows) = (
            "\x1b[44m \x1b[m\r\n  ◯ main\r\n",
            "  ⏺ main\r\n  ◯ reviewer  Look",
        );
        assert!(!under(works, "", own, rows).claude_shows_agent());
        // The conversation can quote the list.
        let quoted = "⏺ It says:\r\n\r\n  ◯ main\r\n  ⏺ reviewer  Look for empty input";
        assert!(!under(quoted, "", "", "").claude_shows_agent());
    }

    /// Claude Code 2.1.358 holds a message that comes during a turn above its editor. It gives
    /// it to the model with the next tool result, and its editor shows only a hint until then.
    #[test]
    fn a_message_that_claude_holds_for_the_turn_leaves_its_editor_empty() {
        let claude = ProviderKind::ClaudeCode;
        let hint = "Press up to edit queued messages";
        let screen = |cols: usize, turn: bool, editor: &str| {
            let rule = "─".repeat(cols);
            let (spinner, keys) = if turn {
                ("✳ Counting… (4s · ↓ 40 tokens)", " · esc to int…")
            } else {
                ("✻ Counted for 4s", "")
            };
            feed_screen(
                14,
                cols,
                &format!(
                    "⏺ Bash(count the parts)\r\n  ⎿  Running…\r\n\r\n❯ Look at the log.\r\n\
                     \x20 ⎿  Queued · ctrl+x ctrl+s\r\n\r\n{spinner}\r\n\r\n{rule}\r\n\
                     ❯\u{a0}{editor}\r\n{rule}\r\n  ⏵⏵ auto mode on{keys}\x1b[10;3H"
                ),
            )
        };
        let typed = "Look at the log again.";
        for (cols, shown) in [
            (100, hint),
            (
                100,
                "Press up to edit queued messages, Enter to send them now",
            ),
            (40, hint),
            (33, "Press up to edit queued messag…"),
            (30, "Press up to edit queued mes…"),
        ] {
            let under_its_cursor = format!("\x1b[7mP\x1b[27m\x1b[2m{}\x1b[22m", &shown[1..]);
            let under_the_terminals = format!("\x1b[2m{shown}\x1b[22m");
            let without_colour = format!("\x1b[7mP\x1b[27m{}", &shown[1..]);
            let focus_lost = format!("{under_its_cursor}\x1b[10;3H\x1b[2mP\x1b[22m");
            for drawn in [
                &under_its_cursor,
                &under_the_terminals,
                &focus_lost,
                &without_colour,
            ] {
                let held = screen(cols, true, drawn);
                assert_eq!(
                    classify_claude_code(&held),
                    ClaudeCodeState::Working,
                    "{cols}: {drawn:?}"
                );
                assert!(
                    has_empty_working_composer(claude, &held),
                    "{cols}: {drawn:?}"
                );
                assert_eq!(prompt_echo_while_working(claude, &held, shown), None);
                // Another message can be typed over it.
                let mut again = held;
                again.feed(format!("\x1b[10;3H{typed}\x1b[K").as_bytes());
                assert!(!has_empty_working_composer(claude, &again));
                assert_eq!(
                    prompt_echo_while_working(claude, &again, typed),
                    Some(PromptEcho::Complete)
                );
            }
            // Outside a turn the client holds nothing. Without ink these are the person's words.
            let idle = screen(cols, false, &without_colour);
            assert_eq!(classify_claude_code(&idle), ClaudeCodeState::Unknown);
            assert!(shows_draft(claude, &idle), "{cols}");
        }
        for draft in [
            "Press up",
            "Press up to edit…",
            "Press up to edit queued messages later",
            "Press up to edit the parts…",
        ] {
            let draft = screen(100, true, draft);
            assert!(!has_empty_working_composer(claude, &draft));
        }
        // The person typed the same words, and the cursor stands behind them.
        let mut same = screen(100, true, hint);
        same.feed(b"\x1b[10;35H");
        assert!(!has_empty_working_composer(claude, &same));
    }

    #[test]
    fn a_typed_prompt_waiting_for_enter_shows_as_a_draft() {
        use crate::samples::*;
        // The incident of 2026-12-07: the handoff prompt was typed into the replacement
        // and the Enter that followed it in the same burst never sent it.
        let draft = format!(
            "\x1b[2J\x1b[H⏺ Hi\r\n\r\n{RULE}\r\n❯ You are continuing an active coding session after an\r\n  automatic account rotation.\r\n{RULE}\r\n  ? for shortcuts"
        );
        assert!(shows_draft(
            ProviderKind::ClaudeCode,
            &feed_screen(12, 80, &draft)
        ));
        for idle in [CLAUDE_IDLE, CLAUDE_WORKING, CLAUDE_LIMIT_MENU] {
            assert!(!shows_draft(
                ProviderKind::ClaudeCode,
                &feed_screen(12, 80, idle)
            ));
        }

        let codex = "\x1b[2J\x1b[H• Done.\r\n\r\n› You are continuing an active session\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts";
        assert!(shows_draft(
            ProviderKind::Codex,
            &feed_screen(12, 80, codex)
        ));
        for idle in [CODEX_IDLE, CODEX_WORKING, CODEX_FOLDER_QUESTION] {
            assert!(!shows_draft(
                ProviderKind::Codex,
                &feed_screen(12, 80, idle)
            ));
        }

        let agy = "\x1b[2J\x1b[H────────────────────────────────────────\r\n> You are continuing an active session\r\n────────────────────────────────────────\r\n? for shortcuts       auto · Gemini 4 Carbon · medium";
        assert!(shows_draft(
            ProviderKind::Antigravity,
            &feed_screen(12, 80, agy)
        ));
        for idle in [ANTIGRAVITY_IDLE, ANTIGRAVITY_WORKING] {
            assert!(!shows_draft(
                ProviderKind::Antigravity,
                &feed_screen(12, 80, idle)
            ));
        }

        // A screen without an editor, such as a mock client's, shows none.
        assert!(!shows_draft(
            ProviderKind::ClaudeCode,
            &feed_screen(12, 80, "RECEIVED: hi")
        ));
    }
    #[test]
    fn soft_wraps_are_optional_spaces_only_within_one_paid_choice() {
        let menu = |rows: &[&str]| {
            let mut lines: Vec<_> = rows.iter().map(|r| r.to_string()).collect();
            lines.push("Enter to confirm · Esc to cancel".into());
            offers_paid_usage_lines(&lines)
        };
        for stem in PAID_USAGE_STEMS {
            let text = format!("{} today", stem.trim_end().to_ascii_uppercase());
            for at in 1..text.len() {
                let (left, right) = text.split_at(at);
                assert!(
                    menu(&[&format!("❯ 1. Switch to {left}"), right]),
                    "{stem} {at}"
                );
            }
        }
        assert!(menu(&["❯ 1. Switch to usage cre", "dits"]));
        assert!(menu(&["❯ 1. Use mon", "thly", "sp", "end lim", "it"]));
        assert!(menu(&["│ ❯ 2. Use pay-as- │", "│ you-g │", "│ o │"]));
        assert!(!menu(&["❯ 1. Switch to usage cre", "2. dits"]));
        assert!(!menu(&["❯ 1. Pay as", "○ you go"]));
        assert!(!menu(&["❯ 1. cre dits", "   2. Wait"]));
        assert!(!offers_paid_usage_lines(&[
            "A warning about cre".into(),
            "dits".into()
        ]));
    }

    #[test]
    fn a_paid_usage_choice_in_a_menu_is_seen() {
        use crate::samples::CLAUDE_LIMIT_MENU;
        assert!(offers_paid_usage(&feed_screen(12, 80, CLAUDE_LIMIT_MENU)));
        let lines = |rows: &[&str]| rows.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        const HINT: &str = " Enter to confirm · Esc to cancel";
        for rows in [
            &[
                " ❯ 1. Stop and wait",
                "   2. Switch to usage credits",
                "",
                HINT,
            ][..],
            &[" ❯ 3. Switch to usage credits (pay-as-you-go)"],
            &[
                "│ ❯ 1. Stop and wait for limit to reset │",
                "│   2. Buy extra usage │",
            ],
            &[" ❯ 1. Stop and wait", "   3. Upgrade your plan"],
            // Wrapped in a narrow terminal, mid-phrase.
            &[
                " ❯ 1. Stop and",
                "      wait",
                "   3. Switch to",
                "      usage credits",
                HINT,
            ],
            &[" ❯ 1. Stop and wait", "   2. Buy extra", "      usage"],
            &[" ❯ 1. Stop and wait", "   2. Upgrade to Max"],
            &[" ❯ 1. Keep waiting", "   2. Purchase more credits"],
            &[
                "› 1. Wait",
                "  2. Switch to API usage billing",
                "  enter continue · esc back",
            ],
            &["❯ Switch to usage credits", "  Stop and wait", HINT],
            &[
                "● Use AI credits",
                "○ Wait for reset",
                "↑/↓ Navigate · enter Confirm",
            ],
        ] {
            assert!(offers_paid_usage_lines(&lines(rows)), "{rows:?}");
        }
        // Prose, a list in a reply or a past prompt is not a menu.
        for rows in [
            &["⏺ Vapor never switches to usage credits on its own."][..],
            &[
                "> we should never pick extra usage by accident",
                "",
                "⏺ Agreed.",
            ],
            &[
                "⏺ Plan:",
                "  1. Add extra usage tracking",
                "  2. Upgrade the parser",
            ],
            &["❯ "],
            &[
                " ❯ 1. Stop and wait for limit to reset",
                "   2. Wait here",
                HINT,
            ],
        ] {
            assert!(!offers_paid_usage_lines(&lines(rows)), "{rows:?}");
        }
        // A menu at the bottom is found under a long transcript that mentions credits.
        let mut long: Vec<String> = (0..40)
            .map(|i| format!("⏺ line {i} about credits"))
            .collect();
        long.extend(lines(&[
            " ❯ 1. Stop and wait",
            "   2. Switch to usage credits",
            HINT,
        ]));
        assert!(offers_paid_usage_lines(&long));
    }

    /// Claude's "esc to cancel" stops the wait. It cannot select anything in
    /// an earlier request, a numbered reply, or a previous offer of credits.
    #[test]
    fn words_above_the_editor_of_a_waiting_session_are_no_paid_choices() {
        for said in [
            &["❯ Upgrade the dependencies and run the tests."][..],
            &[
                "⏺ Next steps:",
                "  1. Upgrade the parser",
                "  2. Fix the billing page",
            ],
            &[
                "❯ Go on.",
                "  ⎿  You've hit your weekly limit · resets Dec 26 at 1:45pm (UTC)",
                "     /usage-credits to finish what you’re working on.",
            ],
            &[
                "  ❯ 1. Wait for limit to reset",
                "    2. Adjust monthly spend limit: remove limit",
            ],
        ] {
            let rows: Vec<String> = said
                .iter()
                .chain(&[
                    "",
                    "∷ Usage limit reached · set to continue automatically at 1:45pm",
                    "",
                    RULE,
                    "❯ ",
                    RULE,
                    "  ⚠ Usage limit reached · limit resets 1:45pm",
                    "    Continuing automatically at 1:45pm · esc to cancel · /usage-credits to continue now",
                    "",
                    "  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents",
                ])
                .map(|row| (*row).to_string())
                .collect();
            assert_eq!(
                classify_claude_code_lines(&rows),
                ClaudeCodeState::ClientResetWait
            );
            assert!(!offers_paid_usage_lines(&rows), "{said:?}");
        }
    }

    /// Claude Code lists the agents of a session under its editor, each with its task. A task says
    /// anything, and no key chooses it there.
    #[test]
    fn what_an_agent_works_on_is_no_paid_choice() {
        const LIMIT: &str = "  ⚠ Usage limit reached · limit resets 2am\r\n    \
                             Continuing automatically at 2am · esc to cancel\r\n";
        const SAID: &str = "● Next steps:\r\n  1. Upgrade the parser\r\n  2. Fix the billing page";
        const MODES: &str = "  ⏵⏵ accept edits on (shift+tab to cycle)\r\n\r\n";
        let task = "Fix the billing page and buy nothing   24s · ↑ 18 tokens";
        for (keys, list) in [
            (MODES, format!("  ⏺ main\r\n  ◯ reviewer  {task}\x1b[8;3H")),
            (MODES, format!("  ◯ main\r\n  ● upgrade  {task}\x1b[8;3H")),
            (
                "  ↑/↓ to select\r\n\r\n",
                format!("❯ ● main\r\n  ◯ reviewer  {task}\x1b[1A\r"),
            ),
            (
                "  enter to view · x to stop\r\n\r\n",
                format!("  ⏺ main\r\n  ◯ tester  Run\r\n❯ ◯ reviewer  {task}\r"),
            ),
            (
                "  ↑/↓ to select\r\n\r\n",
                format!("  ◯ main\r\n❯ ⏺ reviewer  {task}\r"),
            ),
        ] {
            let under = format!("{LIMIT}{keys}{list}");
            let mut screen = beside_the_conversation(SAID, "", "", &under);
            assert_eq!(
                classify_claude_code(&screen),
                ClaudeCodeState::ClientResetWait,
                "{list:?}"
            );
            // The runner reads this again only after the text has changed.
            for moved in ["", "\x1b[1;1H", "\x1b[8;3H", "\x1b[8;1H", "\x1b[17;9H"] {
                let mut screen = screen.clone();
                screen.feed(moved.as_bytes());
                assert!(!offers_paid_usage(&screen), "{list:?} {moved:?}");
            }
            // A menu under the list still counts.
            for choice in [
                "  ❯ 1. Switch to usage credits",
                "Pay for more?\r\n  ● Use credits",
            ] {
                let mut menu = screen.clone();
                menu.feed(format!("\x1b7\x1b[18;1H{choice}\x1b8").as_bytes());
                assert!(offers_paid_usage(&menu), "{list:?} {choice:?}");
            }
            // So does one in place of the list.
            screen.feed("\x1b[14;1H\x1b[J  ● Use credits\r\n  ○ Wait\x1b[8;3H".as_bytes());
            assert!(offers_paid_usage(&screen), "{list:?}");
        }
    }

    #[test]
    fn a_paid_choice_below_a_waiting_editor_still_blocks_input() {
        let mut screen = feed_screen(18, 80, crate::samples::CLAUDE_LIMIT_WAIT);
        assert!(!offers_paid_usage(&screen));
        screen.feed("\r\n  ❯ 1. Adjust monthly spend\r\n       limit: remove limit".as_bytes());
        assert!(offers_paid_usage(&screen));
    }

    #[test]
    fn antigravity_tray_stays_visible_above_the_last_readable_draft_row() {
        let provider = ProviderKind::Antigravity;
        const WIDTH: usize = 24;
        let rule = "─".repeat(WIDTH);
        for height in 43..=46 {
            let mut draft = String::from("/btw Vapor: ");
            let mut rows = vec![rule.clone()];
            for i in 0..height {
                let prefix = if i == 0 { "> /btw Vapor: " } else { "  " };
                let count = if i + 1 == height {
                    1
                } else {
                    (WIDTH - prefix.len()) / 2
                };
                let word = "文".repeat(count);
                draft.push_str(&word);
                rows.push(format!("{prefix}{word}"));
            }
            rows.extend([rule.clone(), "esc to cancel".to_string()]);
            let composer = rows.join("\r\n");
            for distance in 0..=3 {
                let mut frame = String::new();
                if distance > 0 {
                    frame.push_str("needs approval · ctrl+k\r\n");
                    frame.push_str(&"worker\r\n".repeat(distance - 1));
                }
                frame.push_str(&composer);
                let screen = feed_screen(55, WIDTH, &frame);
                let echo = prompt_echo_while_working(provider, &screen, &draft);
                let request = crate::read_approval_request(provider, &screen);
                if height <= 45 && (1..=2).contains(&distance) {
                    assert_eq!(echo, None, "draft {height}, tray row {distance}");
                    let cue = request.expect("visible approval above the composer");
                    assert!(
                        cue.unclear.is_some(),
                        "a cue alone cannot confirm an action"
                    );
                } else {
                    assert!(request.is_none(), "draft {height}, row {distance}");
                    assert_eq!(
                        echo,
                        (height <= 45).then_some(PromptEcho::Complete),
                        "draft {height}, row {distance}"
                    );
                }
            }
        }
    }

    #[test]
    fn working_composer_reads_empty_and_btw_draft_across_all_providers() {
        let btw = "/btw Vapor: [from vapor-1] Quick status check on #478?";

        // 1. Antigravity: empty working composer vs wrapped working /btw draft.
        let agy_working_footer = "esc to cancel                       auto · Gemini 4 Neon · high";
        let agy_empty = shown(&["● Ran 2 commands", RULE, "> ", RULE, agy_working_footer]);
        assert_eq!(classify_antigravity(&agy_empty), AntigravityState::Working);
        assert!(has_empty_working_composer(
            ProviderKind::Antigravity,
            &agy_empty
        ));
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Antigravity, &agy_empty, btw),
            None
        );

        let agy_draft = shown(&[
            "● Ran 2 commands",
            RULE,
            "> /btw Vapor: [from vapor-1] Quick status",
            "  check on #478?",
            RULE,
            agy_working_footer,
        ]);
        assert_eq!(classify_antigravity(&agy_draft), AntigravityState::Working);
        assert!(!has_empty_working_composer(
            ProviderKind::Antigravity,
            &agy_draft
        ));
        assert_eq!(
            prompt_echo(ProviderKind::Antigravity, &agy_draft, btw),
            None
        );
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Antigravity, &agy_draft, btw),
            Some(PromptEcho::Complete)
        );

        // Antigravity: narrow terminal where a ~480-char draft wraps past 20 rows.
        let narrow_rule = "────────────────────────────────────────";
        let mut long_words = vec!["/btw", "Vapor:"];
        long_words.extend(std::iter::repeat_n("status", 95));
        let long_btw = long_words.join(" ");
        let mut narrow_rows = vec!["● Ran 2 commands".to_string(), narrow_rule.to_string()];
        let mut current = "> ".to_string();
        for word in long_btw.split_whitespace() {
            if current.len() + word.len() + 1 > 38 {
                narrow_rows.push(current);
                current = format!("  {word}");
            } else {
                if current.len() > 2 {
                    current.push(' ');
                }
                current.push_str(word);
            }
        }
        narrow_rows.push(current);
        narrow_rows.push(narrow_rule.to_string());
        narrow_rows.push("esc to cancel · auto · Gemini 4".to_string());
        assert!(narrow_rows.len() > 20, "expected >20 rows on narrow screen");
        let narrow_screen = feed_screen(narrow_rows.len() + 2, 40, &narrow_rows.join("\r\n"));
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Antigravity, &narrow_screen, &long_btw),
            Some(PromptEcho::Complete)
        );

        // Antigravity: subagent approval cue blocks both empty-working and working-draft echo.
        let agy_subagent_cue = shown(&[
            "Subagent needs approval · ctrl+k approve",
            RULE,
            "> /btw Vapor: [from vapor-1] Quick status check on #478?",
            RULE,
            agy_working_footer,
        ]);
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Antigravity, &agy_subagent_cue, btw),
            None
        );

        // 2. Claude Code: empty working composer vs working /btw draft.
        let claude_empty = shown(&[
            "● Running cargo test...",
            RULE,
            "❯ ",
            RULE,
            "  esc to interrupt",
        ]);
        assert_eq!(
            classify_claude_code(&claude_empty),
            ClaudeCodeState::Working
        );
        assert!(has_empty_working_composer(
            ProviderKind::ClaudeCode,
            &claude_empty
        ));

        let claude_draft = shown(&[
            "● Running cargo test...",
            RULE,
            &format!("❯ {btw}"),
            RULE,
            "  esc to interrupt",
        ]);
        assert_eq!(
            classify_claude_code(&claude_draft),
            ClaudeCodeState::Working
        );
        assert!(!has_empty_working_composer(
            ProviderKind::ClaudeCode,
            &claude_draft
        ));
        assert_eq!(
            prompt_echo(ProviderKind::ClaudeCode, &claude_draft, btw),
            None
        );
        assert_eq!(
            prompt_echo_while_working(ProviderKind::ClaudeCode, &claude_draft, btw),
            Some(PromptEcho::Complete)
        );

        // 3. Codex: empty working composer vs working /btw draft.
        let codex_empty = shown(&[
            "• Working (12s • esc to interrupt)",
            "",
            "› ",
            "",
            "  GPT-6.2-Astra high · ~/work",
            "  ← for agents · ? for shortcuts",
        ]);
        assert_eq!(classify_codex(&codex_empty), CodexState::Working);
        assert!(has_empty_working_composer(
            ProviderKind::Codex,
            &codex_empty
        ));

        let codex_draft = shown(&[
            "• Working (12s • esc to interrupt)",
            "",
            &format!("› {btw}"),
            "",
            "  GPT-6.2-Astra high · ~/work",
            "  ← for agents · ? for shortcuts",
        ]);
        assert_eq!(classify_codex(&codex_draft), CodexState::Working);
        assert!(!has_empty_working_composer(
            ProviderKind::Codex,
            &codex_draft
        ));
        assert_eq!(prompt_echo(ProviderKind::Codex, &codex_draft, btw), None);
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Codex, &codex_draft, btw),
            Some(PromptEcho::Complete)
        );

        // Codex: usage-limit notice above a typed draft blocks prompt_echo_while_working.
        let codex_limit_draft = shown(&[
            "■ You've hit your usage limit. Try again in 2 hours.",
            "",
            &format!("› {btw}"),
            "",
            "  GPT-6.2-Astra high · ~/work",
            "  ← for agents · ? for shortcuts",
        ]);
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Codex, &codex_limit_draft, btw),
            None
        );

        // Antigravity: live subagent tray cue above a >20-row wrapped narrow draft blocks echo.
        let mut narrow_cue_rows = vec![
            "Subagent needs approval · ctrl+k approve".to_string(),
            narrow_rule.to_string(),
        ];
        narrow_cue_rows.extend_from_slice(&narrow_rows[2..]);
        let narrow_cue_screen =
            feed_screen(narrow_cue_rows.len() + 2, 40, &narrow_cue_rows.join("\r\n"));
        assert_eq!(
            prompt_echo_while_working(ProviderKind::Antigravity, &narrow_cue_screen, &long_btw),
            None
        );
    }
}
