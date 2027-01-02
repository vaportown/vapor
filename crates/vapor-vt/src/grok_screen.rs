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
    // Grok drops Tab and Ctrl+C from the key bar in a narrow pane.
    let bar = keys.strip_suffix("[unified]")?.trim_end();
    let (numbers, rest) = bar.split_once(":select")?;
    let (start, stop) = numbers.split_once('/')?;
    if ![start, stop]
        .iter()
        .all(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'))
        || !(rest.trim().is_empty() || rest.trim_start().starts_with("│  Tab:next option"))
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
            once |= matches!(text, "Yes" | "Yes, proceed");
            refuse |= text.starts_with("No, reject");
        } else if let Some(text) = label.strip_prefix("(○) ") {
            once |= matches!(text, "Yes" | "Yes, proceed");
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
    // The CLI adds the chosen effort to the name. Narrow windows can
    // clip the permission suffix without clipping the name or effort.
    let model = model.strip_suffix('…').unwrap_or(model);
    let (name, effort) = match model.split_once(" (") {
        Some((name, rest)) => (name, Some(rest.strip_suffix(')')?)),
        None => (model, None),
    };
    let name = match name {
        "grok-4.7" => "Grok 4.7",
        "grok-5-beta" => "Grok 5 Beta",
        name => name,
    };
    match (name, effort) {
        ("Grok 4.7" | "Grok 5 Beta", None | Some("low" | "medium" | "high"))
        | ("Grok 4.7", Some("xhigh"))
        | ("Grok 5 Beta", Some("max")) => {}
        _ => return None,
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
    let waiting = lines[..start].iter().rposition(|l| !l.trim().is_empty())?;
    let status = lines[waiting].trim();
    if !(status.starts_with("◆ Waiting for an") || status.starts_with("◆ Waiting …"))
        || !status.ends_with("[stop]")
    {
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
    // [queue.unsure] At 30 columns the page counter can replace the
    // arrows. A clipped form can open the pane, never take a key.
    if (status.starts_with("◆ Waiting …") || nav.ends_with('…'))
        && (nav.starts_with("↑/↓") || nav.starts_with('['))
        && rows
            .iter()
            .any(|r| r.starts_with("z (") || r.starts_with("z ["))
    {
        return Some(Question::preview(
            Kind::Grok,
            "Answer in Grok Build.".into(),
            String::new(),
        ));
    }
    let (page, total, nav) = if nav.starts_with('[') {
        let (page, menu) = nav.split_once("] ")?;
        let (n, total) = page.strip_prefix('[')?.split_once('/')?;
        let total = crate::question::position(total.as_bytes())?;
        if crate::question::position(n.as_bytes())? > total {
            return None;
        }
        (page, Some(total), menu)
    } else {
        ("", None, nav)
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
    // [queue.changed] During a redraw the waiting line can belong to
    // the next request while the choices belong to the previous one.
    // The CLI shortens the heading from the right, sometimes before the
    // title. A group names its total here, not the current question.
    let expected = match total {
        Some(n) => format!("◆ Waiting for answers: {n} questions"),
        None => format!("◆ Waiting for answers: {prompt}"),
    };
    let matches = status.rsplit_once('…').is_some_and(|(title, rest)| {
        expected.starts_with(title) && rest.trim_start().starts_with(|c: char| c.is_ascii_digit())
    });
    if !matches || prompt.ends_with(['…', '⋯']) || labels.iter().any(|l| l.ends_with(['…', '⋯']))
    {
        return Some(preview());
    }
    let Some(screen) = screen.filter(|s| {
        s.bold_lead(end)
            && s.frame_complete()
            && s.drawn_since_resize()
            // A new timer alone leaves options from the old size on screen.
            && s.stale_rows() <= waiting
            && s.uneven_rows(s.rows()) == 0
    }) else {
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
    fn grok_effort_and_cancelled_input_survive_compact_layouts() {
        // At 40 columns, the spinner is the only sign that a turn is running.
        let frame = concat!(
            "  ╭──────────────────────────────────╮\r\n",
            "  │ ❯                                │\r\n",
            "  ╰───────── Grok 4.7 (high) · plan ─╯\r\n\r\n",
            "  Shift+Tab:mode             [unified]",
        );
        let idle = read(frame, 1);
        assert_eq!(state(&idle.visible_lines()), GrokState::EmptyInputBox);
        assert_eq!(permission_mode(&idle.visible_lines()), Some("plan"));
        let busy = read(
            &format!("   ⠴ Waiting for respon…   1.4s [stop]\r\n\r\n{frame}"),
            2,
        );
        assert_eq!(state(&busy.visible_lines()), GrokState::Working);
        let restored = read(
            &frame
                .replace("❯      ", "❯ check")
                .replace("Shift+Tab:mode", "Enter:send    "),
            3,
        );
        assert!(shows_draft(Grok, &restored));
        assert_eq!(state(&restored.visible_lines()), GrokState::Unknown);
        assert_eq!(
            prompt_echo(Grok, &restored, "check"),
            Some(PromptEcho::Complete)
        );
        for unknown in ["fast", "max ", "HIGH"] {
            let changed = read(&frame.replace("high", unknown), 4);
            assert_eq!(state(&changed.visible_lines()), GrokState::Unknown);
        }
        // At 30 columns, never infer permission from a clipped label.
        let small = concat!(
            "  ╭────────────────────────╮\r\n",
            "  │ ❯                      │\r\n",
            "  ╰─ Grok 5 Beta (medium)…─╯\r\n\r\n",
            "  Shift+Tab:mode   [unified]",
        );
        let compact = read(small, 2).visible_lines();
        assert_eq!(state(&compact), GrokState::EmptyInputBox);
        assert_eq!(permission_mode(&compact), None);
    }

    #[test]
    fn grok_47_keeps_the_same_approval_and_input_boundaries() {
        for (frame, expected) in [
            (GROK_IDLE, GrokState::EmptyInputBox),
            (GROK_WORKING, GrokState::Working),
            (GROK_USAGE_LIMIT, GrokState::UsageLimitRefusal),
        ] {
            let older = frame.replace(" Grok 5 Beta ", "─── Grok 4.7 ");
            // Returning from a question can show the native ID.
            for display in [
                frame.replace("Grok 5 Beta", "grok-5-beta"),
                older.replace("Grok 4.7", "grok-4.7"),
                older.clone(),
            ] {
                for n in [1, 7, 29] {
                    assert_eq!(
                        classify(Grok, &read(&display, n)),
                        ScreenClassification::Grok(expected)
                    );
                }
            }
            for variant in ["Grok 4.6", "Grok 4.x", "Grok 5  "] {
                assert_eq!(
                    classify(Grok, &read(&older.replace("Grok 4.7", variant), 2)),
                    ScreenClassification::Grok(GrokState::Unknown)
                );
            }
        }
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

    // [queue.unsure] Grok uses "Yes" for Edit and "Yes, proceed" for Shell.
    #[test]
    fn grok_edit_and_compressed_shell_menus_stay_with_the_person() {
        for (cols, allow, keys) in [
            (
                80,
                "Yes",
                "2/4:select  │  Tab:next option  │  Ctrl+c:cancel",
            ),
            (40, "Yes, proceed", "2/4:select"),
            (30, "Yes", "2/4:select"),
        ] {
            let mut screen = VtScreen::new(22, cols, 0);
            screen.feed(format!(
                "  ┃  ›  A tool\r\n  ┃\r\n  ┃  2 (○) Always allow\r\n  ┃  3 (●) {allow}\r\n  ┃  4 (○) No, reject (typ\r\n  ┃    (○) Yes, and don't\r\n  ┃        ask again\r\n  ┃\r\n  {keys}  [unified]"
            ).as_bytes());
            let dialog = crate::read_approval_request(Grok, &screen).expect("approval in the pane");
            assert_eq!(dialog.selected, 1);
            assert!(dialog.once_choice().is_none() && dialog.answerable().is_none());
        }
    }

    const ASK: &str = "   ◆ Waiting for answers: Which path?…    0.5s [stop]\r\n\r\n  ┃\r\n  ┃  Which path?\r\n  ┃\r\n  ┃\r\n  ┃  1 (○) First\r\n  ┃  2 (○) Second\r\n  ┃  z (○) Type your answer here\r\n  ┃\r\n  ┃  ↑/↓ navigate · y copy      Enter:submit\r\n  ┃\r\n\r\n  \x1b[1mTab\x1b[m:next answer  │  Esc:scrollback   [unified]";

    // [queue.first] The CLI shows this question in place of its editor.
    #[test]
    fn grok_native_question_reaches_needs_you_and_does_not_expose_a_draft() {
        use crate::question::{Control, read_live_question};
        let screen = read(ASK, 3);
        let lines = screen.visible_lines();
        assert_eq!(
            crate::client_dialog_lines(Grok, &lines),
            Some(crate::ClientDialog::Question)
        );
        assert!(crate::read_approval_request(Grok, &screen).is_none());
        let panel = read_live_question(Grok, &screen, &lines).unwrap();
        assert!(panel.original.contains("Which path?"));
        assert!(!matches!(panel.control, Control::Preview));
        let edited = ASK
            .replace("z (○) Type your answer here", "z (●) ❯ private draft")
            .replace("Enter:submit", "Enter:edit")
            .replace("Esc:scrollback", "Esc:unselect");
        let screen = read(&edited, 1);
        let panel = read_live_question(Grok, &screen, &screen.visible_lines()).unwrap();
        assert!(matches!(panel.control, Control::Native(_)));
        assert!(!panel.original.contains("private") && !panel.body.contains("private"));
    }

    // [queue.changed] A redraw can replace the waiting line first. Never send
    // an answer for the old panel, even if the page and options look unchanged.
    #[test]
    fn grok_question_checks_the_heading_before_sending() {
        use crate::question::{Control, read_live_question};
        let group = ASK
            .replacen("Which path?", "2 questions", 1)
            .replace("↑/↓ navigate · y copy", "[1/2] ↑/↓ navigate · ←/→ question");
        let native = |frame: &str| {
            let screen = read(frame, 3);
            read_live_question(Grok, &screen, &screen.visible_lines())
                .is_some_and(|p| matches!(p.control, Control::Native(_)))
        };
        for (frame, title) in [(group.as_str(), "2 questions…"), (ASK, "Which path?…")] {
            assert!(native(frame));
            let heading = format!("Waiting for answers: {title}");
            assert!(native(&frame.replace(&heading, "Waiting for an…")));
            for stale in ["Another path?…", "3 questions…", "Other?", "3… wrong…"] {
                assert!(!native(&frame.replacen(title, stale, 1)), "{stale}");
            }
            assert!(!native(&frame.replace("┃  Which path?", "┃  Which path…")));
        }
        assert!(native(&group.replace("2 questions…", "2 ques…")));
        assert!(!native(&group.replace("2 questions…", "Which path?…")));
        assert!(!native(&group.replace("2 questions…", "2 questions")));
        assert!(!native(&ASK.replace("Which path?…", "Which… other…")));
    }

    // [queue.changed] A cursor move or status tick cannot make options from
    // the old width safe to send. Older history above a new panel can stay.
    #[test]
    fn grok_question_requires_redrawing_the_form_after_resize() {
        use crate::question::{Control, read_live_question};
        let native = |s: &VtScreen| {
            read_live_question(Grok, s, &s.visible_lines())
                .is_some_and(|p| matches!(p.control, Control::Native(_)))
        };
        let mut screen = read(&format!("History\r\n{ASK}"), 3);
        assert!(native(&screen));
        for (height, width) in [(20, 80), (20, 60), (22, 60)] {
            screen.resize(height, width);
            assert!(!native(&screen));
            screen.feed(b"\x1b[2;43H1"); // Only the elapsed time changed.
            assert!(screen.drawn_since_resize() && !screen.redrawn());
            assert!(!native(&screen));
            screen.feed(b"\x1b[2;1H\x1b[2K");
            screen.feed(ASK.split_once("\r\n").unwrap().0.as_bytes());
            assert!(!native(&screen));
            screen.feed(b"\x1b[2;1H\x1b[J");
            screen.feed(ASK.as_bytes());
            assert!(native(&screen));
        }
    }

    // [queue.changed] No live keyboard authority comes from an old menu or a partial redraw.
    #[test]
    fn grok_question_requires_the_current_complete_list() {
        use crate::question::{Control, read_live_question};
        for change in [
            ASK.replace("2 (○)", "3 (○)"),
            ASK.replace("First", "Second"),
            ASK.replace("1 (○)", "1 [x]"),
            ASK.replace("1 (○)", "1 [ ]"),
            ASK.replace("First", "Firs…"),
            ASK.replace("↑/↓", "[3/2] ↑/↓"),
            ASK.replace("◆ Waiting", "◆ Replying"),
            ASK.replacen("Which path?", "Who owns it?", 1),
            ASK.replace("↑/↓ navigate", "↑/↓ …"),
            format!("{ASK}\x1b[?2026h"),
        ] {
            let screen = read(&change, 7);
            let panel = read_live_question(Grok, &screen, &screen.visible_lines());
            assert!(panel.is_none_or(|p| matches!(p.control, Control::Preview)));
        }
        let screen = read(&format!("{ASK}\r\n{GROK_IDLE}"), 5);
        assert!(read_live_question(Grok, &screen, &screen.visible_lines()).is_none());
    }

    proptest! {
        // [queue.unsure] A private answer can look like another option.
        #[test]
        fn grok_write_in_never_becomes_a_choice_or_a_public_label(text in "[^\\p{C}]{0,36}", width in 1..31usize) {
            use crate::question::read_live_question;
            let edited = ASK.replace("z (○) Type your answer here", &format!("z (●) ❯ draft:{text}"));
            let screen = read(&edited, width);
            if let Some(q) = read_live_question(Grok, &screen, &screen.visible_lines()) {
                prop_assert!(!q.body.contains("draft:") && !q.original.contains("draft:"));
            }
        }
    }

    // [queue.first] In 30 columns Grok drops even the arrow hints in a group.
    #[test]
    fn grok_compact_group_is_a_question_with_no_remote_choice() {
        let lines = [
            "   ◆ Waiting …   0.5s [stop]",
            "",
            "  ┃",
            "  ┃  Which path?",
            "  ┃",
            "  ┃",
            "  ┃  1 (○) First",
            "  ┃  2 (○) Second choi…",
            "  ┃  z (○) Type your answe",
            "  ┃",
            "  ┃  [1/2…  Enter:select",
            "  ┃",
            "",
            "  Tab:next answer  [unified]",
        ];
        let mut screen = VtScreen::new(25, 30, 0);
        screen.feed(lines.join("\r\n").as_bytes());
        let q =
            crate::question::read_live_question(Grok, &screen, &screen.visible_lines()).unwrap();
        assert!(matches!(q.control, crate::question::Control::Preview));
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
