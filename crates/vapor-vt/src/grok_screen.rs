// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The unified Grok Build editor is a closed box above the active key bar.
//! A quoted answer, a status message, or an old editor alone cannot accept input.

use crate::{GrokState, rows::text_width};

pub(crate) struct Editor {
    pub(crate) draft: Vec<String>,
    pub(crate) width: usize,
    pub(crate) empty: bool,
    pub(crate) working: bool,
    pub(crate) limited: bool,
    mode: Option<&'static str>,
}

/// The mode named on the current Grok editor, in the spelling of --permission-mode.
pub fn permission_mode(lines: &[String]) -> Option<&'static str> {
    editor(lines)?.mode
}

// Grok can put "Always allow" first and "always-approve" last.
// Never navigate this menu on behalf of the person. [usage.actions]
pub(crate) fn permission(lines: &[String]) -> Option<(usize, usize)> {
    let end = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let keys = lines[end].trim();
    if !(keys.ends_with("[unified]")
        && keys.contains(":select")
        && keys.contains("Tab:next option"))
    {
        return None;
    }
    let mut selected = None;
    let mut count = 0;
    let mut once = false;
    let mut refuse = false;
    for line in lines[..end]
        .iter()
        .rev()
        .skip_while(|l| l.trim().is_empty())
    {
        let Some(row) = line.strip_prefix("  ┃") else {
            break;
        };
        let row = row.trim();
        if row.is_empty() && count > 0 {
            break;
        }
        let label = row
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start();
        if let Some(text) = label.strip_prefix("(●) ") {
            if selected.replace(count).is_some() {
                return None;
            }
            once |= text == "Yes, proceed";
            refuse |= text.starts_with("No, reject");
        } else if let Some(text) = label.strip_prefix("(○) ") {
            once |= text == "Yes, proceed";
            refuse |= text.starts_with("No, reject");
        } else {
            continue;
        }
        count += 1;
    }
    if !once || !refuse {
        return None;
    }
    Some((count - 1 - selected?, count))
}

pub(crate) fn state(lines: &[String]) -> GrokState {
    if permission(lines).is_some() {
        return GrokState::CommandApprovalPrompt;
    }
    let Some(editor) = editor(lines) else {
        return GrokState::Unknown;
    };
    if editor.working {
        GrokState::Working
    } else if !editor.empty {
        GrokState::Unknown
    } else if editor.limited {
        GrokState::UsageLimitRefusal
    } else {
        GrokState::EmptyInputBox
    }
}

fn limit(lines: &[String]) -> bool {
    // Only a final framed error from a failed request. Model text and
    // user input both start farther inside the left margin than the bar.
    let mut error = Vec::new();
    for row in lines.iter().rev().skip_while(|l| l.trim().is_empty()) {
        let Some(text) = row.strip_prefix("  ┃  ") else {
            break;
        };
        if error.len() >= 5 {
            return false;
        }
        error.push(text.trim());
    }
    error.reverse();
    let message = error.join(" ");
    let Some(why) = message.strip_prefix("Retry failed: rate_limit_error: You have reached your ")
    else {
        return false;
    };
    matches!(why, "weekly usage limit." | "monthly usage limit.")
}

pub(crate) fn editor(lines: &[String]) -> Option<Editor> {
    let last = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let keys = lines[last]
        .strip_prefix("  ")?
        .trim_end()
        .strip_suffix("[unified]")?
        .trim_end();
    let send = keys.starts_with("Enter:send");
    let suggested = keys.starts_with("Tab/→:accept suggestion");
    if !(send || suggested || keys.starts_with("Shift+Tab:mode")) || keys.contains(":queue") {
        return None;
    }
    let bottom = lines[..last].iter().rposition(|l| !l.trim().is_empty())?;
    let rim = lines[bottom]
        .strip_prefix("  ╰")?
        .trim_end()
        .strip_suffix('╯')?;
    let label = rim.trim_matches('─').trim();
    if !(label == "Grok 5 Beta" || label.starts_with("Grok 5 Beta · ")) {
        return None;
    }
    let width = text_width(rim);
    let top = lines[..bottom]
        .iter()
        .rposition(|l| !l.starts_with("  │"))?;
    let rule = lines[top]
        .strip_prefix("  ╭")?
        .trim_end()
        .strip_suffix('╮')?;
    if width < 10 || width != rule.chars().count() || !rule.chars().all(|c| c == '─') {
        return None;
    }
    let mut draft = Vec::new();
    for row in &lines[top + 1..bottom] {
        let inner = row.strip_prefix("  │")?.trim_end().strip_suffix('│')?;
        if text_width(inner) != width {
            return None;
        }
        let prefix = if draft.is_empty() { " ❯ " } else { "   " };
        if !inner.starts_with(prefix) {
            return None;
        }
        draft.push(inner.trim_end().to_owned());
    }
    let empty = suggested || (draft.first()?.trim() == "❯" && draft.len() == 1);
    if empty == send {
        return None;
    }
    let above = &lines[..top];
    let status = above
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map_or("", |s| s.trim());
    if status.contains("Starting session…") || status.starts_with("▾ Queued ") {
        return None;
    }
    let working = keys.contains("Ctrl+c:cancel") || status.ends_with("[stop]");
    Some(Editor {
        mode: match label {
            "Grok 5 Beta · plan" => Some("plan"),
            "Grok 5 Beta · auto-review" => Some("auto"),
            // Default and acceptEdits can both leave the mode out.
            _ => None,
        },
        draft,
        width: width - 1,
        empty,
        working,
        limited: !working && limit(above),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        PromptEcho, ProviderKind::Grok, ScreenClassification, VtScreen, classify, prompt_echo,
        samples::*, shows_draft,
    };
    use proptest::prelude::*;

    fn read(bytes: &str, chunks: usize) -> VtScreen {
        let mut screen = VtScreen::new(20, 60, 0);
        for chunk in bytes.as_bytes().chunks(chunks) {
            screen.feed(chunk);
        }
        screen
    }

    #[test]
    fn the_editor_must_be_complete_and_current() {
        for (frame, state) in [
            (GROK_IDLE, GrokState::EmptyInputBox),
            (GROK_WORKING, GrokState::Working),
            (GROK_USAGE_LIMIT, GrokState::UsageLimitRefusal),
        ] {
            for cut in [1, 3, 41, frame.len()] {
                assert_eq!(
                    classify(Grok, &read(frame, cut)),
                    ScreenClassification::Grok(state)
                );
            }
            for missing in ["╭", "❯", "╯", "[unified]"] {
                assert_eq!(
                    classify(Grok, &read(&frame.replace(missing, " "), 5)),
                    ScreenClassification::Grok(GrokState::Unknown)
                );
            }
        }
        for quote in [
            GROK_USAGE_LIMIT.replace("  ┃  ", "     ┃  "),
            GROK_USAGE_LIMIT.replace("weekly", "per-minute"),
            GROK_USAGE_LIMIT.replace("  ╭", "     That was an example.\r\n  ╭"),
        ] {
            assert_eq!(
                classify(Grok, &read(&quote, 8)),
                ScreenClassification::Grok(GrokState::EmptyInputBox)
            );
        }
    }

    #[test]
    fn grok_asks_in_the_pane_and_never_accepts_a_key_from_vapor() {
        let frame = command_request(Grok, 1);
        let mut screen = VtScreen::new(24, 100, 0);
        screen.feed(frame.as_bytes());
        assert_eq!(
            classify(Grok, &screen),
            ScreenClassification::Grok(GrokState::CommandApprovalPrompt)
        );
        let menu = crate::read_approval_request(Grok, &screen).unwrap();
        assert_eq!(menu.once_choice(), None);
        assert!(menu.answerable().is_none());
        assert_eq!(menu.selected, 1);
        screen.feed(GROK_IDLE.as_bytes());
        assert!(crate::read_approval_request(Grok, &screen).is_none());
    }

    #[test]
    fn modes_come_from_the_editor_that_owns_the_key_bar() {
        for (name, mode) in [("plan", "plan"), ("auto-review", "auto")] {
            let frame = GROK_IDLE.replace(
                &format!("{} Grok 5 Beta", "─".repeat(name.len() + 3)),
                &format!(" Grok 5 Beta · {name}"),
            );
            let lines = read(&frame, 1).visible_lines();
            assert_eq!(permission_mode(&lines), Some(mode));
            assert_eq!(permission_mode(&lines[..1]), None);
        }
    }

    #[test]
    fn suggestions_are_neither_drafts_nor_evidence_of_delivery() {
        let typed = GROK_IDLE
            .replace("❯       ", "❯ go    ")
            .replace("Shift+Tab:mode", "Enter:send");
        let draft = read(&typed, 1);
        assert!(shows_draft(Grok, &draft));
        assert_eq!(prompt_echo(Grok, &draft, "go"), Some(PromptEcho::Complete));
        assert_eq!(prompt_echo(Grok, &draft, "stop"), None);
        let suggested = read(&typed.replace("Enter:send", "Tab/→:accept suggestion"), 1);
        assert!(!shows_draft(Grok, &suggested));
        assert_eq!(prompt_echo(Grok, &suggested, "go"), None);
        assert_eq!(
            classify(Grok, &suggested),
            ScreenClassification::Grok(GrokState::EmptyInputBox)
        );
    }

    proptest! {
        #[test]
        fn arbitrary_frames_never_depend_on_input_boundaries(bytes in prop::collection::vec(any::<u8>(), 0..256), at in 1usize..48) {
            let mut full = VtScreen::new(12, 60, 0);
            full.feed(&bytes);
            let mut fragmented = VtScreen::new(12, 60, 0);
            for c in bytes.chunks(at) { fragmented.feed(c); }
            prop_assert_eq!(classify(Grok, &full), classify(Grok, &fragmented));
            prop_assert_eq!(shows_draft(Grok, &full), shows_draft(Grok, &fragmented));
            prop_assert_eq!(prompt_echo(Grok, &full, "go"), prompt_echo(Grok, &fragmented, "go"));
        }
    }
}
