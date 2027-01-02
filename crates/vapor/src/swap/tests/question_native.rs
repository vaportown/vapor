// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.person-answers] Exercise the session's terminal and its real
//! question link, including the redraw required after each keystroke.

use super::*;
use crate::client::question::Link;
use vapor_notify::question::{Answer, Value};

struct Session {
    pty: LivePty,
    _reader: ScriptedReader,
    written: BufWriter,
    keys: InputRouter,
    link: Link,
    questions: question::Questions,
}

impl Session {
    fn new(provider: ProviderKind) -> Self {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        pty.provider = provider;
        pty.resize(TermSize { rows: 28, cols: 94 });
        pty.draw(b"\x1b[?1049h\x1b[?2004h");
        let keys = InputRouter::new(Arc::clone(&pty.writer));
        Self {
            pty,
            _reader,
            written,
            keys,
            link: Link::default(),
            questions: question::Questions::default(),
        }
    }

    fn see(&mut self, frame: &str) -> Vec<u8> {
        self.pty.draw(frame.as_bytes());
        self.pty.last_change = Instant::now().checked_sub(APPROVAL_REDRAW_SETTLE).unwrap();
        let view = ScreenView::read(&self.pty);
        self.questions
            .observe(&self.link, &mut self.pty, &view, self.keys.selection());
        std::mem::take(&mut *self.written.0.lock().unwrap())
    }

    fn answer(&mut self, value: Value) {
        let form = self.link.shown().0.expect("current question");
        assert!(form.accepts(&value), "missing answer on {}", form.original);
        self.link.receive(Answer {
            id: form.id,
            value,
            issued_ms: continuous_millis().unwrap(),
        });
    }
}

// [queue.changed] Polls can arrive after the paste has been written
// but before the client draws it. Wait on the same dim placeholder,
// even though a local edit disabled the untouched-menu shortcut.
#[test]
fn codex_waits_for_a_replacement_while_the_empty_row_is_unchanged() {
    let page = |draft: &str, col: usize| {
        format!(
            "\x1b[2J\x1b[H• Queued follow-up inputs\r\n\r\n  Which size?\r\n\r\n    1. Small\r\n    2. Large\r\n  \x1b[1m› 3. \x1b[22m{draft}\r\n\r\n  \x1b[1menter\x1b[22m submit   ⌃] skip   ⇧→ main prompt\x1b[7;{col}H"
        )
    };
    let old = page("Hello", 13);
    let empty = page("\x1b[2mOther\x1b[22m", 8);
    for (changed, extra) in [(false, false), (true, false), (false, true)] {
        let mut s = Session::new(ProviderKind::Codex);
        s.keys.forward(b"Hello");
        s.written.0.lock().unwrap().clear();
        assert!(s.see(&old).is_empty());
        let form = s.link.shown().0.unwrap();
        s.answer(Value::ReadDraft);
        assert!(s.see("").is_empty());
        assert_eq!(s.link.take_draft(Some(&form)).unwrap().text, "Hello");
        s.answer(Value::Text("World".into()));
        assert_eq!(s.see(""), b"\x15");
        assert_eq!(s.see(&empty), b"\x1b[200~World\x1b[201~");
        assert!(s.see("").is_empty());
        if changed {
            assert!(s.see(&empty.replace("Small", "Tall")).is_empty());
            assert!(s.see(&page("World", 13)).is_empty());
            assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(false));
        } else if extra {
            // The trimmed row matches. The live insertion cursor
            // proves that the echo contains one more space.
            assert!(s.see(&(page("World ", 14) + "\x1b[?25h")).is_empty());
            assert!(s.see(&page("World", 13)).is_empty());
            assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(false));
        } else {
            assert_eq!(s.see(&page("World", 13)), b"\r");
        }
    }
}

// [queue.first] [queue.changed] The draft on the first page does
// not turn the following pages into read-only prompts. The terminal
// can also hide a saved literal "Other" under the same menu label.
#[test]
fn codex_keeps_the_next_two_questions_after_revising_the_first() {
    fn draw(count: usize, selected: usize, answer: &str) -> String {
        let header = if count > 1 {
            format!("  1 of {count}\r\n")
        } else {
            String::new()
        };
        let next = if count > 1 {
            "   ⇧← next question"
        } else {
            ""
        };
        let mut screen =
            format!("\x1b[2J\x1b[H• Queued follow-up inputs\r\n\r\n{header}  Which size?\r\n\r\n");
        for (i, text) in ["Small", "Large", answer].iter().enumerate() {
            let n = i + 1;
            if n == selected {
                screen += &format!("  \x1b[1m› {n}. \x1b[22m{text}\r\n");
            } else {
                screen += &format!("    {n}. {text}\r\n");
            }
        }
        let row = 7 + usize::from(count > 1);
        let col = if answer.starts_with('\x1b') {
            8
        } else {
            8 + answer.len()
        };
        format!(
            "{screen}\r\n  \x1b[1menter\x1b[22m submit   ⌃] skip   ⇧→ main prompt{next}\x1b[{row};{col}H"
        )
    }
    let empty = "\x1b[2mOther\x1b[22m";
    for literal in [false, true] {
        let mut s = Session::new(ProviderKind::Codex);
        s.keys.forward(b"First");
        s.written.0.lock().unwrap().clear();
        assert!(s.see(&draw(3, 3, "First")).is_empty());
        let form = s.link.shown().0.unwrap();
        s.answer(Value::ReadDraft);
        assert!(s.see("").is_empty());
        assert_eq!(s.link.take_draft(Some(&form)).unwrap().text, "First");
        s.answer(Value::Text("New".into()));
        assert_eq!(s.see(""), b"\x15");
        assert_eq!(s.see(&draw(3, 3, empty)), b"\x1b[200~New\x1b[201~");
        assert_eq!(s.see(&draw(3, 3, "New")), b"\r");
        assert!(s.see(&draw(2, 1, "Other")).is_empty());
        assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(true));
        assert!(s.see("").is_empty());
        let next = s.link.shown().0.unwrap();
        assert!(next.accepts(&Value::Choice(2)));
        s.answer(Value::Text("Second".into()));
        assert_eq!(s.see(""), b"\x1b[B");
        assert!(s.see("").is_empty());
        assert_eq!(s.see(&draw(2, 2, "Other")), b"\x1b[B");
        if literal {
            assert!(s.see(&draw(2, 3, "Other")).is_empty());
            assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(false));
        } else {
            assert_eq!(s.see(&draw(2, 3, empty)), b"\x1b[200~Second\x1b[201~");
            assert_eq!(s.see(&draw(2, 3, "Second")), b"\r");
            assert!(s.see(&draw(1, 1, "Other")).is_empty());
            assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(true));
            assert!(s.see("").is_empty());
            s.answer(Value::Choice(2));
            assert_eq!(s.see(""), b"\x1b[B");
            assert_eq!(s.see(&draw(1, 2, "Other")), b"\r");
        }
    }
}

fn draw(provider: ProviderKind, text: &str) -> String {
    let (panel, column) = match provider {
        ProviderKind::Claude => (
            format!(
                "────────────────────────────────────────────────────────────\n  \x1b[1mAsk\x1b[m · Size\n\n  Which size?\n    1. Original\n    2. Fit\n  ❯ 3. {}\n\n  ↑/↓ to navigate · enter to submit · ctrl+g to edit in Vim · esc to cancel",
                if text.is_empty() {
                    "T\x1b[2mype something else\x1b[m"
                } else {
                    text
                }
            ),
            7,
        ),
        ProviderKind::Antigravity => (
            format!(
                "Question\n────────────────────────────────────────────────────────\n\n\x1b[1mQuestion 1/1: Which size?\x1b[m\n\n  1. Original\n  2. Fit\n> 3. Write-in...\n\n  Your answer:\n  {text}\n\n\n\n  \x1b[1menter\x1b[m submit · esc back\nesc to cancel                 ⚑ 1 needs you · alt+[ agents"
            ),
            2,
        ),
        ProviderKind::Grok => (
            format!(
                "   ◆ Waiting for answers: Which size?…            1s ⇣40 [stop]\n\n  ┃\n  ┃  Which size?\n  ┃\n  ┃\n  ┃  1 (○) Original\n  ┃  2 (○) Fit\n  ┃  z (●) ❯ {text}\n  ┃\n  ┃  ↑/↓ navigate · y copy                           Enter:edit\n  ┃\n\n  \x1b[1mEnter\x1b[m:submit  │  Esc:back                   [unified]"
            ),
            13,
        ),
        _ => unreachable!(),
    };
    let row = match provider {
        ProviderKind::Claude => 7,
        ProviderKind::Antigravity => 11,
        _ => 9,
    };
    format!(
        "\x1b[H\x1b[2J{}\x1b[{row};{}H",
        panel.replace('\n', "\r\n"),
        column + text.chars().count() + 1
    )
}
const CLIENTS: [ProviderKind; 3] = [
    ProviderKind::Claude,
    ProviderKind::Antigravity,
    ProviderKind::Grok,
];

// [queue.first] Continuing a draft after a word break must not join
// the next word to the previous one. Claude draws its own caret.
#[test]
fn native_word_breaks_survive_the_private_read() {
    for provider in CLIENTS {
        for words in ["North ", "North   ", "East  side"] {
            let mut s = Session::new(provider);
            let caret = if provider == ProviderKind::Claude {
                "\x1b[?25l"
            } else {
                "\x1b[?25h"
            };
            let frame = format!("{caret}{}", draw(provider, words));
            assert!(s.see(&frame).is_empty());
            let form = s.link.shown().0.unwrap();
            assert!(form.accepts(&Value::ReadDraft), "{provider:?} {words:?}");
            assert!(!serde_json::to_string(&form).unwrap().contains(words.trim()));
            s.answer(Value::ReadDraft);
            assert!(s.see(&frame).is_empty());
            let copy = s.link.take_draft(Some(&form)).unwrap();
            assert_eq!(copy.text, words, "{provider:?}");
        }
    }
}

#[test]
fn a_native_write_in_has_choices_and_a_private_edit() {
    for provider in CLIENTS {
        let mut s = Session::new(provider);
        let old = draw(provider, "Last time");
        assert!(s.see(&old).is_empty());
        let form = s.link.shown().0.unwrap();
        assert!(!serde_json::to_string(&form).unwrap().contains("Last time"));
        assert!(
            form.accepts(&Value::Choice(1)) && form.accepts(&Value::Choice(2)),
            "{provider:?}"
        );
        assert!(!form.accepts(&Value::Choice(3)));
        s.answer(Value::ReadDraft);
        assert!(s.see(&old).is_empty());
        let copy = s.link.take_draft(Some(&form)).unwrap();
        assert_eq!(copy.text, "Last time");
        assert!(s.link.take_draft(Some(&form)).is_none());
        s.answer(Value::Text("Next time".into()));
        assert_eq!(s.see(&old), b"\x15", "{provider:?}");
        assert!(s.see(&old).is_empty());
        let empty = draw(provider, "");
        assert_eq!(
            s.see(&empty),
            b"\x1b[200~Next time\x1b[201~",
            "{provider:?}"
        );
        assert!(s.see(&empty).is_empty());
        let next = draw(provider, "Next time");
        assert_eq!(s.see(&next), b"\r", "{provider:?}");
        assert!(s.see(&next).is_empty());
        assert!(s.link.shown().1.is_none());
    }
}

// [queue.changed] No second key after a changed question, client echo
// or input from the person. An unchanged screen never confirms Enter.
#[test]
fn changing_a_native_write_in_stops_on_interruption() {
    for provider in CLIENTS {
        for change in 0..4 {
            let mut s = Session::new(provider);
            let old = draw(provider, "Before");
            assert!(s.see(&old).is_empty());
            s.answer(Value::ReadDraft);
            assert!(s.see(&old).is_empty());
            s.answer(Value::Text("After".into()));
            assert_eq!(s.see(&old), b"\x15");
            let empty = draw(provider, "");
            let next = match change {
                0 => empty.replace("Which size?", "Which mode?"),
                1 => empty.replace("Original", "Copy"),
                2 => {
                    s.keys.forward(b"z");
                    s.written.0.lock().unwrap().clear();
                    empty
                }
                _ => {
                    assert!(!s.see(&empty).is_empty());
                    draw(provider, "Altered")
                }
            };
            assert!(s.see(&next).is_empty(), "{provider:?} {change}");
            assert_eq!(s.link.shown().1.map(|t| t.pressed), Some(false));
        }
    }
}

fn grok_away(frame: &str) -> String {
    let (panel, _) = frame.rsplit_once("\x1b[").unwrap();
    panel.replace(
        "\x1b[1mEnter\x1b[m:submit  │  Esc:back",
        "\x1b[1mTab\x1b[m:next answer  │  Esc:unselect",
    ) + "\x1b[1;1H"
}

fn agy_away(frame: &str) -> String {
    let (panel, _) = frame.rsplit_once("\x1b[").unwrap();
    panel.replace(
        "  Your answer:\r\n  Before\r\n\r\n\r\n\r\n  \x1b[1menter\x1b[m submit · esc back",
        "  ↑/↓ navigate · enter write-in · esc skip",
    ) + "\x1b[1;1H"
}

fn claude_away(frame: &str) -> String {
    let (panel, _) = frame.rsplit_once("\x1b[").unwrap();
    panel
        .replace(
            "  ❯ 3. T\x1b[2mype something else\x1b[m",
            "    3. Type something else",
        )
        .replace("    2. Fit", "  ❯ 2. Fit")
        .replace("enter to submit · ctrl+g to edit in Vim", "enter to select")
        + "\x1b[6;3H"
}

// [queue.unsure] If Claude omits the write-in, the final row can be
// a named answer. With a selection footer, Enter would submit it.
#[test]
fn claude_cannot_focus_a_missing_write_in_by_accepting_the_last_name() {
    let last =
        claude_away(&draw(ProviderKind::Claude, "")).replace("    3. Type something else\r\n", "");
    for frame in [
        last.clone(),
        last.replace("1. Original", "1. [ ] Original")
            .replace("2. Fit", "2. [ ] Fit\r\n       Submit")
            .replace("enter to select", "space to toggle"),
    ] {
        let mut s = Session::new(ProviderKind::Claude);
        assert!(s.see(&frame).is_empty());
        if let Some(form) = s.link.shown().0 {
            let pick = if frame.contains("toggle") {
                Value::Several {
                    picks: vec![0],
                    text: None,
                }
            } else {
                Value::Choice(1)
            };
            if form.accepts(&pick) {
                s.answer(pick);
                assert!(s.see(&frame).is_empty(), "Enter would submit Fit");
            }
            assert!(!form.accepts(&Value::ReadDraft));
        }
    }
}

// [queue.changed] With the first name highlighted, a missing editor
// makes the last name look exactly like a saved answer. It must never
// travel as the person's words, even if the rest of the form matches.
#[test]
fn a_claude_name_is_not_a_saved_answer_when_the_write_in_is_missing() {
    let last =
        claude_away(&draw(ProviderKind::Claude, "")).replace("    3. Type something else\r\n", "");
    let first = last
        .replace("  ❯ 2. Fit", "    2. Fit")
        .replace("    1. Original", "  ❯ 1. Original");
    let mut s = Session::new(ProviderKind::Claude);
    assert!(s.see(&first).is_empty());
    let form = s.link.shown().0.unwrap();
    s.answer(Value::ReadDraft);
    let pressed = s.see(&first);
    assert!(s.link.take_draft(Some(&form)).is_none());
    assert_eq!(pressed, b"\x1b[B");
    assert!(s.see(&last).is_empty());
    assert!(s.link.take_draft(Some(&form)).is_none());
    assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(false));
}

// [queue.answer-once] Selecting a replacement must not put a digit
// in the editor or attach the old text to the named choice.
#[test]
fn choosing_a_name_from_an_editor_sends_only_the_name() {
    for provider in CLIENTS {
        let mut s = Session::new(provider);
        let old = draw(provider, "Before");
        assert!(s.see(&old).is_empty());
        s.answer(Value::Choice(2));
        let first = s.see(&old);
        assert!(s.see(&old).is_empty());
        match provider {
            ProviderKind::Claude => {
                assert_eq!(first, b"\x15");
                let empty = draw(provider, "");
                assert_eq!(s.see(&empty), b"\x1b[A");
                assert_eq!(s.see(&claude_away(&empty)), b"\r");
            }
            ProviderKind::Antigravity => {
                assert_eq!(first, b"\x1b");
                let back = agy_away(&old);
                assert_eq!(s.see(&back), b"\x1b[A");
                let moved = back
                    .replace("  2. Fit", "> 2. Fit")
                    .replace("> 3.", "  3.")
                    .replace("enter write-in", "enter select");
                assert_eq!(s.see(&moved), b"\r");
            }
            ProviderKind::Grok => {
                assert_eq!(first, b"\x1b");
                let back = grok_away(&old);
                assert_eq!(s.see(&back), b"\x1b[A");
                let moved = back.replace("Enter:edit", "Enter:submit");
                assert_eq!(s.see(&moved), b"2");
                assert!(s.see(&moved).is_empty());
                let editor = vapor_vt::samples::GROK_IDLE.replace("Grok 5 Beta", "grok-5-beta");
                assert!(s.see(&editor).is_empty());
                assert_eq!(s.link.shown().1.map(|t| t.pressed), Some(true));
            }
            _ => unreachable!(),
        }
    }
}

// [queue.changed] One line or one visual row may disappear per Ctrl+U.
// A partial removal authorizes only another clear, never a paste.
#[test]
fn a_native_write_in_verifies_partial_clears_and_the_cursor() {
    for provider in CLIENTS {
        let mut s = Session::new(provider);
        let old = draw(provider, "The first and second line");
        let moved = old.clone() + "\x1b[2D";
        assert!(s.see(&moved).is_empty());
        s.answer(Value::ReadDraft);
        assert!(s.see(&moved).is_empty());
        s.answer(Value::Text("After".into()));
        assert_eq!(s.see(&moved), b"\x05");
        assert_eq!(s.see(&old), b"\x15");
        if provider == ProviderKind::Claude {
            assert_eq!(s.see(&draw(provider, "The first and")), b"\x15");
        }
        assert!(s.see(&draw(provider, "Someone else")).is_empty());
        assert_eq!(s.link.shown().1.map(|t| t.pressed), Some(false));
    }
}

// [queue.person-answers] Space marks a different answer without
// removing the text from Grok's write-in. It can be reopened with z.
#[test]
fn grok_keeps_an_unselected_write_in_beside_the_chosen_name() {
    let mut s = Session::new(ProviderKind::Grok);
    let full = draw(ProviderKind::Grok, "One more");
    let named = full.replace("2 (○)", "2 (●)").replace("z (●)", "z (○)");
    let saved = grok_away(&named).replace("Enter:edit", "Enter:submit");
    assert!(s.see(&saved).is_empty());
    let form = s.link.shown().0.expect("question with a saved note");
    assert!(form.accepts(&Value::Choice(2)));
    s.answer(Value::ReadDraft);
    assert!(s.see(&saved).is_empty());
    assert_eq!(s.link.take_draft(Some(&form)).unwrap().text, "One more");
    s.answer(Value::Text("Different".into()));
    assert_eq!(s.see(&saved), b"z");
    assert_eq!(s.see(&full), b"\x15");
    // The typing footer requires an active write-in.
    let mut invalid = Session::new(ProviderKind::Grok);
    assert!(invalid.see(&named).is_empty());
    assert!(invalid.link.shown().0.is_none());
}

// [queue.changed] Only entering the editor can reveal the trailing
// space. A changed word must interrupt the private read.
#[test]
fn editable_saved_notes_restore_the_last_space() {
    for provider in [ProviderKind::Claude, ProviderKind::Grok] {
        let (saved, key) = if provider == ProviderKind::Claude {
            (
                claude_away(&draw(provider, ""))
                    .replace("Type something else", "My note")
                    .replace("↑/↓ to navigate · ", ""),
                &b"\x1b[B"[..],
            )
        } else {
            (grok_away(&draw(provider, "My note")), &b"\r"[..])
        };
        for next in ["My note ", "My notebook "] {
            let mut s = Session::new(provider);
            assert!(s.see(&saved).is_empty());
            let form = s.link.shown().0.unwrap();
            s.answer(Value::ReadDraft);
            assert_eq!(s.see(&saved), key);
            assert!(s.link.take_draft(Some(&form)).is_none());
            let focused = format!("\x1b[?25h{}", draw(provider, next));
            assert!(s.see(&focused).is_empty());
            let copy = s.link.take_draft(Some(&form)).map(|draft| draft.text);
            assert_eq!(
                copy.as_deref(),
                (next == "My note ").then_some(next),
                "{provider:?}"
            );
        }
    }
}

// [queue.person-answers] Highlighting the write-in is not a vote.
// Reopening it with Enter or z would replace a different choice.
#[test]
fn reading_an_unchecked_grok_answer_never_checks_it() {
    for multi in [false, true] {
        for focused in [false, true] {
            for text in ["One more", "A very long answer…"] {
                let mut saved = grok_away(&draw(ProviderKind::Grok, text))
                    .replace("2 (○)", "2 (●)")
                    .replace("z (●)", "z (○)");
                if multi {
                    saved = saved.replace("(○)", "[ ]").replace("(●)", "[x]");
                }
                if !focused {
                    saved = saved.replace("Enter:edit", "Enter:submit");
                }
                let mut s = Session::new(ProviderKind::Grok);
                assert!(s.see(&saved).is_empty());
                let form = s.link.shown().0.unwrap();
                let named = if multi {
                    Value::Several {
                        picks: vec![1],
                        text: None,
                    }
                } else {
                    Value::Choice(2)
                };
                assert!(form.accepts(&named));
                if text.ends_with('…') {
                    assert!(!form.accepts(&Value::ReadDraft));
                } else {
                    s.answer(Value::ReadDraft);
                    assert!(s.see(&saved).is_empty());
                    let copy = s.link.take_draft(Some(&form)).unwrap();
                    assert_eq!(copy.text, text);
                    assert_eq!(copy.picks, if multi { vec![1] } else { vec![] });
                }
                assert!(s.see(&saved).is_empty());
                s.answer(named);
                let key = s.see(&saved);
                assert_eq!(
                    key,
                    if focused {
                        &b"\x1b[A"[..]
                    } else if multi {
                        b"\r"
                    } else {
                        b"2"
                    }
                );
                if multi && focused {
                    // Up may move the highlight. It never checks a
                    // write-in, even if the text is unchanged.
                    let moved = saved.replace("Enter:edit", "Enter:submit");
                    assert!(s.see(&moved.replace("z [ ]", "z [x]")).is_empty());
                    assert_eq!(s.link.shown().1.map(|t| t.pressed), Some(false));
                }
            }
        }
    }
}

// [queue.changed] The field holds a summary when it is closed.
#[test]
fn grok_reopens_a_truncated_draft_before_returning_it() {
    let mut s = Session::new(ProviderKind::Grok);
    let collapsed = grok_away(&draw(ProviderKind::Grok, "A very long answer…"));
    assert!(s.see(&collapsed).is_empty());
    let form = s.link.shown().0.unwrap();
    s.answer(Value::ReadDraft);
    assert_eq!(s.see(&collapsed), b"\r");
    assert!(s.link.take_draft(Some(&form)).is_none());
    let full = draw(ProviderKind::Grok, "A very long answer with a tail");
    assert!(s.see(&full).is_empty());
    assert_eq!(
        s.link.take_draft(Some(&form)).unwrap().text,
        "A very long answer with a tail"
    );
}

// [queue.unsure] A saved note can remain on a different row. Only
// the client-drawn title identifies it as a live editor.
#[test]
fn claude_retains_the_saved_note_beside_a_named_choice() {
    let mut s = Session::new(ProviderKind::Claude);
    let page = claude_away(&draw(ProviderKind::Claude, ""))
        .replace("Type something else", "My note")
        .replace("↑/↓ to navigate · ", "");
    assert!(s.see(&page).is_empty());
    let form = s.link.shown().0.unwrap();
    s.answer(Value::ReadDraft);
    assert_eq!(s.see(&page), b"\x1b[B");
    assert!(s.link.take_draft(Some(&form)).is_none());
    assert!(s.see(&draw(ProviderKind::Claude, "My note")).is_empty());
    assert_eq!(s.link.take_draft(Some(&form)).unwrap().text, "My note");
}

// [queue.changed] Antigravity shows at most three rows, even with
// more room below the editor. A full viewport can omit either end.
#[test]
fn antigravity_reads_the_whole_window_before_sharing_a_draft() {
    for change in 0..3 {
        let provider = ProviderKind::Antigravity;
        let mut s = Session::new(provider);
        let line = "a".repeat(90);
        let visible = format!("{line}{line}tail");
        let short = draw(provider, "x").replace(
            "  x\r\n\r\n\r\n\r\n",
            &format!("  {line}\r\n  {line}\r\n  tail\r\n\r\n"),
        ) + "\x1b[13;7H";
        assert!(s.see(&short).is_empty());
        let form = s.link.shown().0.unwrap();
        assert!(!form.original.contains(&line));
        s.answer(Value::ReadDraft);
        assert!(s.see(&short).is_empty());
        assert!(s.link.take_draft(Some(&form)).is_none());
        assert!(s.pty.screen.cols() > 94);
        // Antigravity can erase the old frame before it repaints.
        assert!(s.see("\x1b[H\x1b[2J").is_empty());
        assert!(s.link.take_draft(Some(&form)).is_none());
        assert!(s.link.shown().1.is_none());
        let full = format!("head {visible}");
        let redraw = draw(provider, &full);
        let wide = match change {
            0 => redraw,
            1 => redraw.replace("Which size?", "Which crop?"),
            _ => redraw.replace("tail", "lost"),
        };
        assert!(s.see(&wide).is_empty());
        let copy = s.link.take_draft(Some(&form));
        if change == 0 {
            assert_eq!(copy.unwrap().text, full);
            s.pty.looks = Default::default();
            s.pty.resize(TermSize { rows: 28, cols: 94 });
            assert!(s.see(&short).is_empty());
            s.answer(Value::Text("New".into()));
            assert!(s.see(&short).is_empty());
            assert!(s.see("\x1b[H\x1b[2J").is_empty());
            assert_eq!(s.see(&wide), b"\x15");
            assert_eq!(s.see(&draw(provider, "")), b"\x1b[200~New\x1b[201~");
            assert_eq!(s.see(&draw(provider, "New")), b"\r");
        } else {
            assert!(copy.is_none());
        }
    }
}

// [queue.changed] New labels alone never acknowledge a submission.
#[test]
fn a_repainted_choice_does_not_confirm_the_answer() {
    for provider in CLIENTS {
        let mut s = Session::new(provider);
        let old = draw(provider, "Note");
        assert!(s.see(&old).is_empty());
        s.answer(Value::ReadDraft);
        assert!(s.see(&old).is_empty());
        s.answer(Value::Text("Note".into()));
        assert_eq!(s.see(&old), b"\r");
        assert!(s.see(&old.replace("Original", "Actual")).is_empty());
        assert!(s.link.shown().1.is_none(), "{provider:?}");
    }
}

// [queue.changed] A replacement can wrap even if the original fit.
#[test]
fn a_long_antigravity_replacement_gets_room_before_the_original_is_cleared() {
    for changed in [false, true] {
        let provider = ProviderKind::Antigravity;
        let mut s = Session::new(provider);
        let old = draw(provider, "Short");
        assert!(s.see(&old).is_empty());
        s.answer(Value::ReadDraft);
        assert!(s.see(&old).is_empty());
        let long = "a long line ".repeat(30).trim().to_owned();
        s.answer(Value::Text(long.clone()));
        assert!(s.see(&old).is_empty());
        assert!(s.pty.screen.cols() > long.len());
        if changed {
            assert!(s.see(&draw(provider, "Oops")).is_empty());
            assert!(s.see(&old).is_empty());
        } else {
            assert_eq!(s.see(&old), b"\x15");
            assert_eq!(
                s.see(&draw(provider, "")),
                format!("\x1b[200~{long}\x1b[201~").as_bytes()
            );
            assert_eq!(s.see(&draw(provider, &long)), b"\r");
        }
    }
}

// [queue.changed] Grok repaints the lower half of the form separately.
// A transient missing footer must not withdraw the pending private read.
#[test]
fn grok_keeps_the_same_request_until_an_editor_repaint_settles() {
    let mut s = Session::new(ProviderKind::Grok);
    let old = grok_away(&draw(ProviderKind::Grok, "A very long answer…"));
    assert!(s.see(&old).is_empty());
    s.answer(Value::ReadDraft);
    assert_eq!(s.see(&old), b"\r");
    assert!(s.questions.clipped(&s.pty));
    let whole = draw(ProviderKind::Grok, "A very long answer with a tail");
    let (first, last) = whole.split_at(whole.find("  ┃  z").unwrap());
    s.pty.draw(first.as_bytes());
    s.pty.last_change = Instant::now();
    let view = ScreenView::read(&s.pty);
    s.questions
        .observe(&s.link, &mut s.pty, &view, s.keys.selection());
    assert!(s.questions.clipped(&s.pty));
    assert!(s.see(last).is_empty());
    let form = s.link.shown().0.unwrap();
    assert_eq!(
        s.link.take_draft(Some(&form)).unwrap().text,
        "A very long answer with a tail"
    );
}

// [queue.changed] Grok prints a letter for every row, but the keys
// past f can move to the top or start typing a new custom answer.
#[test]
fn grok_moves_by_the_highlight_for_late_options_and_stops_on_a_jump() {
    let page = |pointer: u32, many: bool, tick: bool| {
        let mut rows = Vec::new();
        for n in 1..=20 {
            let id = char::from_digit(n, 36).unwrap();
            let mark = match (many, tick && n == 18) {
                (true, true) => "\x1b[1m[x]\x1b[m",
                (true, false) => "[ ]",
                _ => "(○)",
            };
            let ink = if n == pointer { "\x1b[1m" } else { "" };
            rows.push(format!("{id} {mark} {ink}View {n}\x1b[m"));
        }
        grok_away(&draw(ProviderKind::Grok, "Hello"))
            .replace("1 (○) Original\r\n  ┃  2 (○) Fit", &rows.join("\r\n  ┃  "))
            .replace("Enter:edit", "Enter:submit")
            .replace(
                "z (●) ❯ Hello",
                if many {
                    "z [ ] Type your answer here"
                } else {
                    "z (●) ❯ Hello"
                },
            )
    };
    for many in [false, true] {
        for changed in [false, true] {
            let mut s = Session::new(ProviderKind::Grok);
            s.pty.resize(TermSize {
                rows: 112,
                cols: 94,
            });
            let before = page(20, many, false);
            assert!(s.see(&before).is_empty());
            s.answer(if many {
                Value::Several {
                    picks: vec![17],
                    text: None,
                }
            } else {
                Value::Choice(18)
            });
            assert_eq!(s.see(&before), b"\x1b[A");
            if changed {
                assert!(s.see(&page(18, many, false)).is_empty());
                assert_eq!(s.link.shown().1.map(|r| r.pressed), Some(false));
                continue;
            }
            assert_eq!(s.see(&page(19, many, false)), b"\x1b[A");
            let next = s.see(&page(18, many, false));
            if many {
                assert_eq!(next, b" ");
                assert_eq!(s.see(&page(18, true, true)), b"\r");
            } else {
                assert_eq!(next, b"\r");
            }
        }
    }
}

// [queue.show-all] A scrolled multiple choice can hide a checked
// option. The pane gets its rows back before the person reads or edits.
#[test]
fn grok_includes_the_checks_above_its_last_visible_choices() {
    let provider = ProviderKind::Grok;
    let short = draw(provider, "Hello")
        .replace("1 (○) Original", "3 [ ] Tall")
        .replace("2 (○) Fit", "4 [ ] Wide")
        .replace("z (●)", "z [x]");
    let full = short
        .replace(
            "3 [ ] Tall",
            "1 [x] Original\r\n  ┃  2 [ ] Fit\r\n  ┃  3 [ ] Tall",
        )
        .replace("\x1b[9;", "\x1b[11;");
    for changed in [false, true] {
        let mut s = Session::new(provider);
        assert!(s.see(&short).is_empty());
        assert!(s.see(&short).is_empty());
        assert!(s.pty.screen.rows() > 28);
        let screen = if changed {
            full.replace("Tall", "Huge")
        } else {
            full.clone()
        };
        assert!(s.see(&screen).is_empty());
        if changed {
            assert!(
                s.link
                    .shown()
                    .0
                    .is_none_or(|f| !f.accepts(&Value::ReadDraft))
            );
            continue;
        }
        let form = s.link.shown().0.unwrap();
        assert!(form.accepts(&Value::ReadDraft));
        assert!(form.original.contains("Original") && form.original.contains("Wide"));
        // A resize can move the window to the first choices while
        // leaving the cursor on the write-in.
        let restored = short
            .replace("3 [ ] Tall", "1 [x] Original")
            .replace("4 [ ] Wide", "2 [ ] Fit");
        s.pty.looks = Default::default();
        s.pty.resize(TermSize { rows: 28, cols: 94 });
        assert!(s.see(&restored).is_empty());
        assert!(s.link.shown().0.as_ref() == Some(&form));
        s.answer(Value::ReadDraft);
        assert!(s.see(&restored).is_empty());
        assert!(s.see(&full).is_empty());
        let draft = s.link.take_draft(Some(&form)).unwrap();
        assert_eq!(draft.picks, [0]);
        assert_eq!(draft.text, "Hello");
        s.pty.looks = Default::default();
        s.pty.resize(TermSize { rows: 28, cols: 94 });
        assert!(s.see(&restored).is_empty());
        s.answer(Value::Several {
            picks: vec![0],
            text: Some("Hello".into()),
        });
        assert!(s.see(&restored).is_empty());
        assert!(s.see(&full.replace("1 [x]", "1 [ ]")).is_empty());
        assert_eq!(s.link.shown().1.map(|t| t.pressed), Some(false));
    }
}

// [queue.person-answers] Reading a multiple choice includes the checks
// with the draft. A new check after that read voids the pending answer.
#[test]
fn a_multiple_choice_edit_checks_the_rest_of_the_form_too() {
    for provider in CLIENTS {
        let mut s = Session::new(provider);
        let panel = draw(provider, "Words");
        let (page, tick) = match provider {
            ProviderKind::Claude => (
                panel
                    .replace("1. Original", "1. [✔] Original")
                    .replace("2. Fit", "2. [ ] Fit")
                    .replace("3. Words", "3. [✔] Words\r\n       Submit")
                    .replace("enter to submit", "enter to confirm")
                    + "\x1b[7;17H",
                "[✔]",
            ),
            ProviderKind::Antigravity => (
                panel
                    .replace("1. Original", "1. [x] Original")
                    .replace("2. Fit", "2. [ ] Fit"),
                "[x]",
            ),
            ProviderKind::Grok => (
                panel
                    .replace("1 (○)", "1 [x]")
                    .replace("2 (○)", "2 [ ]")
                    .replace("z (●)", "z [x]"),
                "[x]",
            ),
            _ => unreachable!(),
        };
        assert!(s.see(&page).is_empty());
        let form = s.link.shown().0.unwrap();
        let submit = Value::Several {
            picks: vec![0],
            text: Some("After".into()),
        };
        assert!(form.accepts(&submit), "{provider:?}");
        assert!(!form.accepts(&Value::Choice(1)));
        assert!(!serde_json::to_string(&form).unwrap().contains("Words"));
        s.answer(Value::ReadDraft);
        assert!(s.see(&page).is_empty());
        let draft = s.link.take_draft(Some(&form)).unwrap();
        assert_eq!(draft.text, "Words");
        assert_eq!(draft.picks, [0]);
        s.answer(submit);
        assert!(s.see(&page.replacen(tick, "[ ]", 1)).is_empty());
        assert_eq!(s.link.shown().1.map(|t| t.pressed), Some(false));
    }
}

// [queue.unsure] No draft read when a client cannot take a safe
// replacement, or when the editor looks like it contains a secret.
#[test]
fn a_private_or_unwritable_answer_leaves_the_named_choices_available() {
    for provider in CLIENTS {
        for (text, disabled) in [
            ("Words", true),
            ("password: hunter2", false),
            ("See [Pasted text #1 +10 lines]", false),
            ("[Image #2]", false),
        ] {
            let mut s = Session::new(provider);
            let mut page = draw(provider, text);
            if disabled {
                page.push_str("\x1b[?2004l");
            }
            assert!(s.see(&page).is_empty());
            let form = s.link.shown().0.unwrap();
            assert!(form.accepts(&Value::Choice(2)));
            assert!(!form.accepts(&Value::ReadDraft));
            assert!(!form.accepts(&Value::Text("After".into())));
            assert!(!serde_json::to_string(&form).unwrap().contains(text));
        }
    }
}
