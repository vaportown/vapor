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
    // A restored question can return to an editor with the model ID
    // in place of its display name. Both have the same closed rim.
    let (model, mode) = label
        .split_once(" · ")
        .map_or((label, None), |(model, mode)| (model, Some(mode)));
    if !matches!(model, "Grok 5 Beta" | "grok-5-beta") {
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
        mode: match mode {
            Some("plan") => Some("plan"),
            Some("auto-review") => Some("auto"),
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

/// [queue.first] Grok Build's AskQuestion has its own waiting line,
/// numbered answers, write-in, navigation legend, and key bar. The
/// approval menu shares the frame but none of those controls.
pub(crate) fn question_panel(
    lines: &[String],
    screen: Option<&crate::VtScreen>,
) -> Option<crate::question::Question> {
    use crate::question::{
        Editor, Kind, MAX_BYTES, MAX_ROWS, Native, Question, editing, safe, unwrapped,
    };
    let end = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let keys = lines[end].trim().strip_suffix("[unified]")?.trim_end();
    let typing = keys == "Enter:submit  │  Esc:back";
    if !typing
        && !matches!(
            keys,
            "Tab:next answer"
                | "Tab:next answer  │  Esc:scrollback"
                | "Tab:next answer  │  Esc:unselect"
                | "Tab:next answer  │  Esc:scrollback  │  Shift+x:dismiss"
                | "Tab:next answer  │  Esc:unselect  │  Shift+x:dismiss"
        )
    {
        return None;
    }
    let last = end.checked_sub(2)?;
    if !lines[last + 1].trim().is_empty() {
        return None;
    }
    let start = (end.saturating_sub(MAX_ROWS)..=last).rfind(|&i| !lines[i].starts_with("  ┃"))? + 1;
    if start > last {
        return None;
    }
    let status = lines[..start]
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty())?
        .trim();
    if !status.starts_with("◆ Waiting for an") || !status.ends_with("[stop]") {
        return None;
    }
    let lines = &lines[start..=last];
    if lines.iter().map(String::len).sum::<usize>() > MAX_BYTES || !lines.iter().all(|s| safe(s)) {
        return None;
    }
    let frame = lines
        .iter()
        .map(|s| {
            let row = s.strip_prefix("  ┃")?.trim_end();
            if row.is_empty() {
                Some("")
            } else {
                row.strip_prefix("  ")
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let ["", rows @ .., "", controls, ""] = &frame[..] else {
        return None;
    };
    let (nav, key) = controls.rsplit_once("  Enter:")?;
    let (page, nav) = if nav.starts_with('[') {
        let (page, menu) = nav.split_once("] ")?;
        let (n, total) = page.strip_prefix('[')?.split_once('/')?;
        if crate::question::position(n.as_bytes())? > crate::question::position(total.as_bytes())? {
            return None;
        }
        (page, menu)
    } else {
        ("", nav)
    };
    if !nav.starts_with("↑/↓ navi")
        || !matches!(key, "edit" | "submit" | "next" | "select")
        || (typing && key != "edit")
    {
        return None;
    }
    let gap = rows.windows(2).position(|pair| pair == ["", ""])?;
    let prompt = rows[..gap].join(" ");
    if prompt.trim().is_empty() {
        return None;
    }
    let choices = &rows[gap + 2..];
    let z = choices.iter().position(|s| s.starts_with("z "))?;
    let mut labels = Vec::<String>::new();
    let mut checks = Vec::new();
    let mut many = None;
    let mut first = None;
    let mut highlighted = Vec::new();
    for (offset, row) in choices[..z].iter().enumerate() {
        if let Some(more) = row.strip_prefix("      ") {
            let label = labels.last_mut()?;
            label.push(' ');
            label.push_str(more);
            continue;
        }
        let (shortcut, rest) = row.split_once(' ')?;
        if shortcut.len() != 1 || !matches!(shortcut.as_bytes()[0],b'1'..=b'9'|b'a'..=b'x') {
            return None;
        }
        let num = shortcut.chars().next()?.to_digit(36)? as usize;
        if *first.get_or_insert(num) + labels.len() != num {
            return None;
        }
        let (boxes, label) = if let Some(s) = rest.strip_prefix("[x] ") {
            checks.push(labels.len());
            (true, s)
        } else if let Some(s) = rest.strip_prefix("[ ] ") {
            (true, s)
        } else {
            (
                false,
                rest.strip_prefix("(○) ")
                    .or_else(|| rest.strip_prefix("(●) "))?,
            )
        };
        if many.replace(boxes).is_some_and(|m| m != boxes) {
            return None;
        }
        if screen.is_some_and(|s| s.grok_highlight(start + 1 + gap + 2 + offset)) {
            highlighted.push(labels.len() + 1);
        }
        labels.push(label.into());
    }
    let many = many?;
    let last = choices[z];
    let placeholder = if many {
        "z [ ] Type your answer here"
    } else {
        "z (○) Type your answer here"
    };
    let (lead, inactive) = if many {
        ("z [x] ❯", "z [ ] ❯")
    } else {
        ("z (●) ❯", "z (○) ❯")
    };
    let mut parts = Vec::new();
    if last == placeholder {
        if typing || choices.len() != z + 1 {
            return None;
        }
    } else {
        // Space on a name or Esc in the menu can uncheck the
        // write-in while keeping its text. Typing always checks it.
        let rest = last.strip_prefix(lead).or_else(|| {
            last.strip_prefix(inactive)
                .filter(|s| !typing && !s.is_empty())
        })?;
        parts.push(if rest.is_empty() {
            ""
        } else {
            rest.strip_prefix(' ')?
        });
        for row in &choices[z + 1..] {
            parts.push(row.strip_prefix("        ")?);
        }
    }
    let options = labels.join("\n");
    let identity = if page.is_empty() { "Grok" } else { page };
    let preview = || {
        Question::preview(
            Kind::Grok,
            format!("{prompt}\n\n{options}"),
            format!("{identity}\n{prompt}\n{options}"),
        )
    };
    let Some(screen) = screen.filter(|s| s.bold_lead(end)) else {
        return Some(preview());
    };
    let (editor, text) = if typing {
        let mut text = unwrapped(&parts, screen.cols().saturating_sub(15))?;
        let editor = editing(
            screen,
            start + 1 + gap + 2 + z,
            13,
            &parts,
            &mut text,
            screen.cursor_shown(),
        )?;
        (editor, text)
    } else if let [part] = parts[..] {
        (
            if last.starts_with(inactive) {
                Editor::Unchecked {
                    clipped: part.ends_with('…'),
                }
            } else if part.ends_with('…') {
                Editor::Summary
            } else {
                Editor::Saved
            },
            part.to_owned(),
        )
    } else if parts.is_empty() {
        (Editor::Menu, String::new())
    } else {
        return Some(preview());
    };
    let selected = if key == "edit" {
        labels.len() + 1
    } else if labels.len() > Native::GROK_SHORTCUTS {
        let [pointer] = highlighted[..] else {
            return Some(preview());
        };
        pointer
    } else {
        0
    };
    Native {
        labels,
        selected,
        checks: many.then_some(checks),
        editor,
        first: first?,
    }
    .panel(Kind::Grok, &prompt, &options, identity, text)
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
