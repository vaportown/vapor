// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Distinguish a question for the person from a command approval. Never infer a
//! reply or include a question, its choices, or a draft in the result.

use crate::rows::{
    above_title_rule, eq_norm_compact_rows, eq_norm_hint_rows, is_blank, is_decorative,
    menu_option, split_once_hint_sep, strip_box_frame,
};
use crate::{ProviderKind, codex_screen};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientDialog {
    /// An answer panel or a queued question waiting at an idle Codex editor.
    Question,
    /// An editor underneath a menu is not safe for typing.
    Other,
}

/// A question can wait while the client keeps working in its editor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClientPrompts {
    pub dialog: Option<ClientDialog>,
    pub working_question: bool,
}

#[must_use]
pub fn client_dialog_lines(provider: ProviderKind, lines: &[String]) -> Option<ClientDialog> {
    client_prompts(provider, lines).dialog
}

/// Inspect both panes once. A dialog takes priority over a queued question.
#[must_use]
pub fn client_prompts(provider: ProviderKind, lines: &[String]) -> ClientPrompts {
    use codex_screen::QueuedQuestion;
    let inspect = |rows: &[String]| {
        let codex = provider == ProviderKind::Codex;
        let queued = if codex {
            codex_screen::queued_question(rows)
        } else {
            None
        };
        let dialog = if answer_panel(provider, rows)
            || queued == Some(QueuedQuestion::Idle)
            || crate::question::panel(provider, rows).is_some()
        {
            Some(ClientDialog::Question)
        } else if codex && codex_screen::pane_has_dialog(rows) {
            Some(ClientDialog::Other)
        } else {
            None
        };
        ClientPrompts {
            dialog,
            working_question: dialog.is_none() && queued == Some(QueuedQuestion::Working),
        }
    };
    if provider == ProviderKind::Codex
        && let Some((left, right, _)) = codex_screen::split_side_panes(lines)
    {
        let a = inspect(&left);
        let b = inspect(&right);
        if b.dialog == Some(ClientDialog::Question) || a.dialog.is_none() && b.dialog.is_some() {
            return b;
        }
        if a.dialog.is_some() || a.working_question {
            return a;
        }
        return b;
    }
    inspect(lines)
}

// The counter can wrap mid-word in a narrow pane. Only combine adjacent
// header fragments and only above the selected answer.
pub(super) fn question_counter(rows: &[impl AsRef<str>]) -> Option<String> {
    let mut header = String::new();
    for line in rows.iter().take(3) {
        let row = strip_box_frame(line.as_ref());
        if row.is_empty() || header.len() + row.len() > 80 {
            return None;
        }
        header.extend(row.chars().filter(|c| !c.is_whitespace()));
        if header.ends_with(')') {
            break;
        }
    }
    header.ends_with("unanswered)").then_some(header)
}

pub(super) fn numbered_question(rows: &[impl AsRef<str>]) -> bool {
    let Some(header) = question_counter(rows) else {
        return false;
    };
    let Some((index, rest)) = header
        .strip_prefix("Question")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    let Some((total, remaining)) = rest
        .strip_suffix("unanswered)")
        .and_then(|s| s.split_once('('))
    else {
        return false;
    };
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    matches!((number(index), number(total), number(remaining)),
        (Some(i), Some(n), Some(k)) if (1..=n).contains(&i) && (1..=n).contains(&k))
}

#[derive(Copy, Clone, PartialEq)]
enum Panel {
    Ask,
    ExitPlan,
    Codex,
}

fn panel_footer(provider: ProviderKind, rows: &[&str]) -> Option<Panel> {
    match provider {
        ProviderKind::ClaudeCode
            if eq_norm_hint_rows(rows, "↑/↓ to navigate · Enter to select · Esc to cancel") =>
        {
            Some(Panel::Ask)
        }
        ProviderKind::ClaudeCode if eq_norm_hint_rows(rows, "Enter to confirm · Esc to cancel") => {
            Some(Panel::ExitPlan)
        }
        ProviderKind::Codex
            if eq_norm_hint_rows(
                rows,
                "tab to add notes | enter to submit answer | esc to interrupt",
            ) =>
        {
            Some(Panel::Codex)
        }
        _ => None,
    }
}

// The report shortcut can start at the far right of the title. Reflowing
// that line can insert several blank rows. Require the complete title and
// explanation, in order, above the selected answer.
fn exit_plan_heading(rows: &[String]) -> bool {
    let mut heading = [""; 12];
    for (i, row) in rows.iter().take(heading.len()).enumerate() {
        heading[i] = strip_box_frame(row);
        if heading[i].ends_with('e')
            && (eq_norm_compact_rows(
                &heading[..=i],
                "Exit plan mode? Claude wants to exit plan mode",
            ) || eq_norm_compact_rows(
                &heading[..=i],
                "Exit plan mode? ctrl+x r to report unwanted prompt Claude wants to exit plan mode",
            ))
        {
            return true;
        }
    }
    false
}

fn answer_panel(provider: ProviderKind, lines: &[String]) -> bool {
    let (pointer, lines) = match provider {
        ProviderKind::ClaudeCode => ('❯', above_title_rule(lines)),
        ProviderKind::Codex => ('›', lines),
        ProviderKind::Antigravity => return false,
    };
    let Some(last) = lines
        .iter()
        .rposition(|l| !is_blank(l) && !is_decorative(l))
    else {
        return false;
    };
    // A queued question has no submit keys. A quoted menu has a later editor.
    let mut footer = [""; 5];
    let mut panel = None;
    for (i, row) in lines[..=last].iter().rev().take(footer.len()).enumerate() {
        let at = footer.len() - 1 - i;
        footer[at] = strip_box_frame(row);
        if let Some(kind) = panel_footer(provider, &footer[at..]) {
            panel = Some((kind, last - i));
            break;
        }
    }
    let Some((kind, start)) = panel else {
        return false;
    };
    let body = &lines[start.saturating_sub(64)..start];
    let mut pointed = false;
    // Whether the panel can go on above the screen.
    let mut cut = start <= 64 && kind != Panel::ExitPlan;
    for (i, line) in body.iter().enumerate().rev() {
        let row = strip_box_frame(line);
        if row.starts_with(pointer) && menu_option(row).is_some_and(|c| c.digit.is_some()) {
            if pointed {
                return false;
            }
            pointed = true;
        }
        if !pointed {
            continue;
        }
        match kind {
            Panel::Codex if row.starts_with("Question") && numbered_question(&body[i..]) => {
                return true;
            }
            Panel::Ask
                if split_once_hint_sep(row).is_some_and(|(label, title)| {
                    label.trim() == "Ask" && !title.trim().is_empty()
                }) =>
            {
                return true;
            }
            Panel::ExitPlan if row.starts_with("Exit") && exit_plan_heading(&body[i..]) => {
                return true;
            }
            Panel::Codex if row.starts_with("Question") => cut = false,
            Panel::Ask if line.starts_with('─') => cut = false,
            _ => {}
        }
    }
    // The keys belong to this panel alone. A pane that is too short hides its header.
    pointed && cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_counter_and_submit_keys_can_both_wrap() {
        for width in 18..=96 {
            let mut screen = crate::VtScreen::new(40, width, 0);
            screen.feed("  Question 1/2 (1 unanswered)\r\n  Pick one.\r\n › 1. First\r\n   2. Second\r\n  tab to add notes | enter to submit answer | esc to interrupt".as_bytes());
            assert_eq!(
                client_dialog_lines(ProviderKind::Codex, &screen.visible_lines()),
                Some(ClientDialog::Question),
                "width {width}"
            );
        }
    }

    #[test]
    fn the_exit_plan_heading_and_hint_can_wrap_before_the_selected_option() {
        let mut recorded = crate::VtScreen::new(40, 120, 0);
        recorded.feed(include_bytes!(
            "../tests/fixtures/claude-exit-plan-question-120x40.raw"
        ));
        let title = recorded.visible_lines().join("\r\n");
        let short = "Exit plan mode?\r\nClaude wants to exit plan mode\r\n  1. Yes\r\n❯ 2. No\r\nEnter to confirm · Esc to cancel";
        for width in 18..=120 {
            for text in [title.trim_end(), short] {
                let mut screen = crate::VtScreen::new(96, width, 0);
                screen.feed(text.as_bytes());
                assert_eq!(
                    client_dialog_lines(ProviderKind::ClaudeCode, &screen.visible_lines()),
                    Some(ClientDialog::Question),
                    "width {width}"
                );
            }
        }
        for bad in [
            short.replace("Exit plan mode?", "Exit plan mode? Unrelated"),
            short.replace("Claude wants", "This text says Claude wants"),
            short.replace('❯', " "),
            format!("{short}\r\n❯"),
        ] {
            let lines = bad.lines().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(client_dialog_lines(ProviderKind::ClaudeCode, &lines), None);
        }
    }

    #[test]
    fn a_queued_question_keeps_an_idle_editor_until_the_person_responds() {
        let queued = "• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer";
        let meter = "                         ⚠ weekly limit: 8% left · /status";
        let screen = |body: &str| {
            let text =
                format!("{body}\n\n› Ask Codex to do anything\n\n  GPT-6.3-Astra persistent · ~");
            text.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        for text in [
            queued.to_owned(),
            queued.replace("\n  ", "\n   "),
            format!("■ You've hit your usage limit.\n{queued}\n{meter}"),
            queued.replace("1 question", "3 questions"),
        ] {
            let rows = screen(&text);
            assert_eq!(
                client_dialog_lines(ProviderKind::Codex, &rows),
                Some(ClientDialog::Question),
                "{text}"
            );
            assert_ne!(
                crate::classify_codex_lines(&rows),
                crate::CodexState::EmptyInputBox
            );
        }
        for text in [
            format!("• Working (4s · esc to interrupt)\n{queued}\n{meter}"),
            format!("{queued}\n• Finished."),
            format!("{queued}\n› A new request."),
            queued.replace("1 question", "0 questions"),
            queued.replace("1 question", "3 questions left"),
            queued.replace("⇧← to answer", "← to edit"),
            queued.replace("\n    ⇧", "\n ⇧"),
            queued.replace("\n  ?", "\n?"),
            queued.replace("• Queued", "• The queued"),
        ] {
            assert_eq!(
                client_dialog_lines(ProviderKind::Codex, &screen(&text)),
                None,
                "{text}"
            );
        }
    }

    #[test]
    fn a_working_question_is_visible_without_becoming_a_dialog() {
        let queue = "• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer";
        let text = |rows: &str| {
            format!(
                "• Working (4s · esc to interrupt)\n{rows}\n\n› Ask Codex to do anything\n\n  GPT-6.3-Astra persistent · ~"
            )
        };
        for count in [
            queue.to_owned(),
            queue.replace("1 question", "12 questions"),
        ] {
            let bytes = text(&count).replace('\n', "\r\n");
            for width in [40, 60, 80, 120] {
                for size in [1, 7, 251] {
                    let mut screen = crate::VtScreen::new(24, width, 0);
                    for chunk in bytes.as_bytes().chunks(size) {
                        screen.feed(chunk);
                    }
                    let lines = screen.visible_lines();
                    let prompts = client_prompts(ProviderKind::Codex, &lines);
                    assert!(prompts.working_question, "width {width}, chunk {size}");
                    assert_eq!(prompts.dialog, None);
                    assert_eq!(
                        crate::classify_codex_lines(&lines),
                        crate::CodexState::Working
                    );
                }
            }
        }
        for body in [
            format!("{queue}\n• Finished."),
            format!("{queue}\n› More work"),
            queue.replace("1 question", "0 questions"),
            queue.replace("1 question", "2 question"),
            queue.replace("to answer", "to edit"),
            queue.replace("    ⇧", " ⇧"),
            queue.replace("• Queued", "  • Queued"),
        ] {
            let lines = text(&body).lines().map(str::to_owned).collect::<Vec<_>>();
            assert!(
                !client_prompts(ProviderKind::Codex, &lines).working_question,
                "{body}"
            );
        }
    }

    #[test]
    fn a_question_needs_its_own_controls_and_cannot_be_history() {
        let text = "  Question 1/2 (2 unanswered)\n  Pick one.\n› 1. One\n  2. Two\n  tab to add notes | enter to\n  submit answer | esc to interrupt";
        let panel = |s: &str| {
            client_dialog_lines(
                ProviderKind::Codex,
                &s.lines().map(str::to_owned).collect::<Vec<_>>(),
            ) == Some(ClientDialog::Question)
        };
        assert!(panel(text));
        assert!(panel(
            &text.replace("Pick one.", "Question about the build?")
        ));
        for s in [
            text.replace("1/2", "3/2"),
            text.replace("›", " "),
            text.replace("answer", "question"),
            format!("{text}\n› \n\n  GPT-6 high · ~"),
            "• Working (2s · esc to interrupt)\n? 1 question\n⇧← to answer".to_owned(),
        ] {
            assert!(!panel(&s), "{s}");
        }
    }

    // [queue.unsure]
    #[test]
    fn a_question_taller_than_its_pane_waits_for_the_person() {
        let codex = "  Question 1/2 (2 unanswered)\n  Pick one.\n\n  › 1. One\n    2. Two\n\n  tab to add notes | enter to submit answer | esc to interrupt";
        let claude = "────────────\n  Ask · Drink\n\n  Tea or coffee?\n\n  ❯ 1. Tea\n       You prefer tea.\n    2. Coffee\n\n  ↑/↓ to navigate · Enter to select · Esc to cancel";
        for (provider, panel, pointer) in [
            (ProviderKind::Codex, codex, 3),
            (ProviderKind::ClaudeCode, claude, 5),
        ] {
            let rows: Vec<String> = panel.lines().map(str::to_owned).collect();
            for hidden in 0..=pointer {
                assert_eq!(
                    client_dialog_lines(provider, &rows[hidden..]),
                    Some(ClientDialog::Question),
                    "{provider:?} without {hidden} rows"
                );
            }
            // Without its choice it can be any form.
            assert_ne!(
                client_dialog_lines(provider, &rows[pointer + 1..]),
                Some(ClientDialog::Question)
            );
        }
        // The rule is on the screen, so the missing header can't be above it.
        let other: Vec<String> = claude
            .replace("Ask · Drink", "Another form")
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(client_dialog_lines(ProviderKind::ClaudeCode, &other), None);
    }
}
