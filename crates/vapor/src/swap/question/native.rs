// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.answer-once] The client owns the cursor. Every intermediate
//! key has one expected effect. Do not queue keys behind that effect.

use super::{Control, FolderStep, Input, Kind, Phase, Question, Step, Value};
use vapor_notify::question::{WriteIn, valid_draft, valid_text};
use vapor_vt::question::{Editor, Native};

pub(super) fn input(panel: &Question, field: &Native) -> Input {
    let checks = field.checks.as_ref().is_some_and(|picks| !picks.is_empty());
    let write = match panel.write_in() {
        Some(s)
            if !valid_draft(s)
                || vapor_vt::question::folded_answer(s)
                || !vapor_core::question::shareable(s) =>
        {
            WriteIn::None
        }
        Some(_) => WriteIn::Draft,
        None if field.editor == (Editor::Unchecked { clipped: true }) => WriteIn::None,
        None if checks || matches!(field.editor, Editor::Summary | Editor::Viewport) => {
            WriteIn::Draft
        }
        None => WriteIn::Other,
    };
    Input::Native {
        labels: field.labels.clone(),
        many: field.checks.is_some(),
        write,
    }
}

pub(super) fn text(value: &Value) -> Option<&str> {
    match value {
        Value::Text(text)
        | Value::Several {
            text: Some(text), ..
        } => Some(text),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Key<'a> {
    Literal(u8),
    Move(FolderStep),
    Paste(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Expect {
    Pointer(usize),
    Focus,
    End,
    Clear,
    Leave,
    Toggle(usize),
    Echo,
}

impl Expect {
    /// [queue.changed] A change elsewhere on the same page invalidates
    /// this transaction, including a change to any other checkbox.
    pub(super) fn saw(self, previous: &Question, now: &Question, answer: &Value) -> bool {
        if let (
            Control::Draft { labels, .. },
            Control::Draft {
                labels: next,
                selected,
                editor,
            },
        ) = (&previous.control, &now.control)
        {
            return answer == &Value::ReadDraft
                && previous.kind == Kind::Async
                && now.kind == previous.kind
                && labels == next
                && previous.body == now.body
                && previous.pending == now.pending
                && previous.submit == now.submit
                && (now.same_write_in(previous)
                    || matches!(
                        previous.control,
                        Control::Draft {
                            editor: Editor::Summary,
                            ..
                        }
                    ) && previous.same_write_in(now))
                && match self {
                    Self::Pointer(row) => {
                        row == *selected
                            && matches!(
                                editor,
                                Editor::Writing { .. } | Editor::Saved | Editor::Summary
                            )
                    }
                    Self::End => now.write_in().is_some() && previous.write_in().is_none(),
                    _ => false,
                };
        }
        let (Control::Native(old), Control::Native(new)) = (&previous.control, &now.control) else {
            return false;
        };
        if previous.kind != now.kind
            || previous.body != now.body
            || old.labels != new.labels
            || old.first != new.first
        {
            return false;
        }
        let old_text = previous.write_in();
        let new_text = now.write_in();
        // In Grok, identical words can be checked or unchecked.
        // Moving between names and toggling one must preserve both
        // the check and the visible write-in, even a clipped label.
        if previous.kind == Kind::Grok
            && matches!(self, Self::Pointer(_) | Self::Toggle(_))
            && (old.editor != new.editor || !previous.same_write_in(now))
        {
            return false;
        }
        let same = old_text == new_text;
        if let Self::Toggle(i) = self {
            let (Some(was), Some(is)) = (&old.checks, &new.checks) else {
                return false;
            };
            let mut expected = was.clone();
            match expected.binary_search(&i) {
                Ok(at) => {
                    expected.remove(at);
                }
                Err(at) => expected.insert(at, i),
            }
            return *is == expected
                && same
                && old.editor == new.editor
                && old.selected == new.selected;
        }
        if old.checks != new.checks {
            return false;
        }
        let at_end = new.editor == Editor::Writing { end: true };
        // A saved row hides the space after the last word. Only
        // entering or leaving the editor can explain this difference.
        // Toggling a box and confirming a paste need exact text.
        let same_row = same
            || old.writing() != new.writing()
                && old_text.zip(new_text).is_some_and(|(was, now)| {
                    was.trim_end_matches(' ') == now.trim_end_matches(' ')
                });
        match self {
            Self::Focus => {
                new.writing()
                    && new.selected == new.labels.len() + 1
                    && (same_row || previous.expands_summary(now))
            }
            Self::End => at_end && same,
            // Claude Code clears one visual line at a time.
            Self::Clear => {
                at_end
                    && old_text.is_some_and(|old| {
                        new_text.is_none_or(|s| {
                            previous.kind == Kind::Claude
                                && old.len() > s.len()
                                && old.starts_with(s)
                        })
                    })
            }
            Self::Leave => {
                !new.writing()
                    && new.selected == new.labels.len() + 1
                    && (same_row
                        || (previous.kind == Kind::Antigravity && new_text.is_none())
                        || now.expands_summary(previous))
            }
            Self::Pointer(index) => {
                new.selected == index
                    && same_row
                    && (new.writing()
                        == (now.kind == Kind::Claude && index == new.labels.len() + 1))
            }
            Self::Echo => at_end && new_text.is_some() && new_text == text(answer),
            Self::Toggle(_) => false,
        }
    }
}

pub(super) fn empty(panel: &Question) -> bool {
    matches!(&panel.control, Control::Native(field) if matches!(field.editor, Editor::Writing { .. }))
        && panel.write_in().is_none()
}

fn move_to(selected: usize, target: usize) -> Step<'static> {
    if selected < target {
        Step::Native(
            Key::Move(FolderStep::MoveDown),
            Some(Expect::Pointer(selected + 1)),
        )
    } else if selected > target {
        Step::Native(
            Key::Move(FolderStep::MoveUp),
            Some(Expect::Pointer(selected - 1)),
        )
    } else {
        Step::Stop
    }
}

fn confirm(expected: Expect) -> Step<'static> {
    Step::Native(Key::Move(FolderStep::Confirm), Some(expected))
}

// [queue.changed] A partial Claude draw can put a named option
// where the saved answer should be. Only an arrow to that row and
// a matching edit footer can distinguish the two.
pub(super) fn reopen(kind: Kind, field: &Native) -> bool {
    field.editor == Editor::Summary
        || field.editor == Editor::Saved
            && (kind == Kind::Claude
                || kind == Kind::Grok && field.selected == field.labels.len() + 1)
}

fn focus(kind: Kind, field: &Native) -> Step<'static> {
    if kind == Kind::Claude {
        move_to(field.selected, field.labels.len() + 1)
    } else if field.selected == field.labels.len() + 1 {
        confirm(Expect::Focus)
    } else if kind == Kind::Grok {
        Step::Native(Key::Literal(b'z'), Some(Expect::Focus))
    } else {
        move_to(field.selected, field.labels.len() + 1)
    }
}

fn clear(field: &Native) -> Step<'static> {
    match field.editor {
        Editor::Writing { end: false } => Step::Native(Key::Literal(5), Some(Expect::End)),
        Editor::Writing { end: true } => Step::Native(Key::Literal(21), Some(Expect::Clear)),
        _ => Step::Stop,
    }
}

fn shortcut(field: &Native, index: usize, check: Option<Expect>) -> Step<'static> {
    if field.selected > 0 {
        // A number on the write-in row starts typing, even after Esc.
        return Step::Native(Key::Move(FolderStep::MoveUp), Some(Expect::Pointer(0)));
    }
    if field.first != 1 || index >= Native::GROK_SHORTCUTS {
        return Step::Stop;
    }
    let Some(key) = char::from_digit((index + 1) as u32, 36) else {
        return Step::Stop;
    };
    Step::Native(Key::Literal(key as u8), check)
}

pub(super) fn step<'a>(
    panel: &Question,
    field: &Native,
    phase: Phase,
    value: &'a Value,
) -> Step<'a> {
    let kind = panel.kind;
    // Larger Grok menus use the same verified arrow sequence as the
    // other clients. A bold label identifies the active row.
    let direct = kind == Kind::Grok && field.labels.len() <= Native::GROK_SHORTCUTS;
    let current = panel.write_in();
    let target = text(value);
    let checked = matches!(phase, Phase::Driving(true));
    let many = field.checks.is_some();
    let changed = match (&field.checks, value) {
        (Some(was), Value::Several { picks, .. }) => {
            (0..field.labels.len()).find(|i| was.contains(i) != picks.contains(i))
        }
        (None, Value::Text(_) | Value::Choice(_)) => None,
        (_, Value::ReadDraft) if reopen(kind, field) => return focus(kind, field),
        _ => return Step::Stop,
    };
    if let Some(text) = target
        && (!valid_text(text)
            || vapor_core::typed_input::check(text).is_err()
            || matches!(phase, Phase::Ready)
                && (current.is_some()
                    || matches!(field.editor, Editor::Summary | Editor::Viewport)))
    {
        return Step::Stop;
    }
    let last = field.labels.len() + 1;
    let ready = changed.is_none() && current == target && field.editor != Editor::Summary;
    // A checked write-in moves to Next or Submit before confirming.
    if kind == Kind::Claude
        && many
        && field.selected == last + 1
        && ready
        && (target.is_some() || checked)
    {
        return Step::Enter;
    }
    if field.writing() {
        if ready && target.is_some() {
            return if kind == Kind::Claude && many {
                confirm(Expect::Pointer(last + 1))
            } else {
                Step::Enter
            };
        }
        // A single named Grok answer replaces the draft. A multiple
        // choice would keep it, so clear it before leaving the editor.
        if current.is_some()
            && (kind == Kind::Claude
                || kind == Kind::Grok && (many || target.is_some())
                || kind == Kind::Antigravity && target.is_some() && changed.is_none())
        {
            return clear(field);
        }
        if changed.is_none()
            && let Some(text) = target
        {
            return Step::Native(Key::Paste(text), Some(Expect::Echo));
        }
        if kind != Kind::Claude {
            return Step::Native(Key::Literal(27), Some(Expect::Leave));
        }
    } else if kind == Kind::Claude && !checked {
        // The unfocused row can look exactly like the empty hint. Claude
        // sends that note along with a named choice. Check the focused
        // field before choosing, even when its label looks empty.
        return focus(kind, field);
    } else if kind == Kind::Grok
        && many
        && target.is_none()
        && !matches!(field.editor, Editor::Menu | Editor::Unchecked { .. })
    {
        return focus(kind, field);
    }
    if let Some(index) = changed {
        let toggle = Some(Expect::Toggle(index));
        if direct {
            return shortcut(field, index, toggle);
        }
        if field.selected != index + 1 {
            return move_to(field.selected, index + 1);
        }
        return Step::Native(Key::Literal(b' '), toggle);
    }
    if target.is_some() {
        return focus(kind, field);
    }
    if let Value::Choice(n) = *value {
        if n == 0 || n > field.labels.len() {
            return Step::Stop;
        }
        if direct {
            return shortcut(field, n - 1, None);
        }
        if field.selected != n {
            return move_to(field.selected, n);
        }
        return Step::Enter;
    }
    match kind {
        Kind::Claude => move_to(field.selected, last + 1),
        Kind::Grok if field.selected == last => Step::Native(
            Key::Move(FolderStep::MoveUp),
            Some(Expect::Pointer(if direct { 0 } else { last - 1 })),
        ),
        Kind::Antigravity if field.selected == last => move_to(field.selected, last - 1),
        Kind::Grok | Kind::Antigravity => Step::Enter,
        _ => Step::Stop,
    }
}
