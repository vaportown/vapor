// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::client::question::Link;
use question::Questions;
use vapor_notify::question::{Answer, Value};
use vapor_vt::samples;

/// Claude Code 2.1.358 asks, with the pointer on the first choice.
const ASK: &str = "\
────────────────────────────────────────────────────────────
  Ask · Parser

  Which parser should stay?
  ❯ 1. Old
       Use the old one
    2. New
       Use the new one
    3. Type something else

  ↑/↓ to navigate · enter to select · esc to cancel";
const UNNAMED: &str = "\
────────────────────────────────────────────────────────────
  Plan the change first?

  ❯ Yes
    No

  enter to confirm · esc to cancel";
const PANEL: &str = "\
▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
  Settings  Status   Config   Usage   Stats

  Version: 2.1.358

  ←/→ to switch · esc to close";
/// A request for permission that the pane has no room for.
const LONG: &str = include_str!("../../../../vapor-vt/tests/fixtures/look/claude-80x24.raw");

fn frame(dialog: &str) -> String {
    let dialog = dialog.replace('\n', "\r\n");
    format!("\x1b[2J\x1b[H⏺ Both parsers work.\r\n\r\n{dialog}")
}

/// The same question with the pointer on its second choice.
fn below(ask: &str) -> String {
    let pointer = if ask.contains('❯') { "❯" } else { "›" };
    ask.replace(&format!("{pointer} 1."), "  1.")
        .replace("    2.", &format!("  {pointer} 2."))
}

/// Home picks the second choice of `ask`. Then `next` happens, once Vapor has `sent` Enter or
/// before that: the receipt, and whether Home gets a question to answer again.
fn answered_by(
    client: ProviderKind,
    ask: &str,
    sent: bool,
    next: impl Fn(&mut LivePty),
) -> (Option<bool>, bool) {
    let size = TermSize { rows: 24, cols: 80 };
    let (mut pty, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let (link, mut questions) = (Link::default(), Questions::default());
    pty.provider = client;
    pty.resize(size);
    pty.draw(b"\x1b[?1049h");
    let mut keys = |happens: &dyn Fn(&mut LivePty), passes: &[bool]| {
        happens(&mut pty);
        let confirmed = || link.shown().1.is_some_and(|took| took.pressed);
        let before = confirmed();
        for &moves in passes {
            let at = Instant::now();
            pty.last_change = if moves {
                at + Duration::from_secs(60)
            } else {
                at.checked_sub(APPROVAL_REDRAW_SETTLE).unwrap()
            };
            let mut view = ScreenView::read(&pty);
            let occasion = crate::swap::look::Occasion {
                at,
                size,
                answering: false,
                keys: router.input_generation(),
                input: router.selection().generation,
                typing: false,
                pointing: false,
                person: &router.input,
            };
            if pty.look(&mut io::sink(), &view, occasion).unwrap() {
                view = ScreenView::read(&pty);
            }
            questions.observe(&link, &mut pty, &view, router.selection());
            assert!(!moves || confirmed() == before, "the client still draws");
        }
        std::mem::take(&mut *written.0.lock().unwrap())
    };
    // The session looks at a frame while the client draws, and again once nothing moves.
    let both = &[true, false][..];
    let first = |pty: &mut LivePty| pty.draw(ask.as_bytes());
    assert_eq!(keys(&first, both), b"");
    let id = link.shown().0.unwrap().id;
    link.receive(Answer {
        id,
        value: Value::Choice(2),
        issued_ms: continuous_millis().unwrap(),
    });
    assert_eq!(keys(&first, both), b"\x1b[B");
    if sent {
        assert_eq!(keys(&|pty| pty.draw(below(ask).as_bytes()), both), b"\r");
        assert_eq!(keys(&next, both), b"");
    } else {
        // The session sees this frame only once nothing moves, so a look can start at it.
        assert_eq!(keys(&next, &[false]), b"");
    }
    let receipt = link.shown().1.map(|took| {
        assert_eq!(took.id, id);
        took.pressed
    });
    assert_eq!(keys(&next, both), b"");
    (receipt, link.shown().0.is_some())
}

fn answered(next: &str) -> (Option<bool>, bool) {
    answered_by(ProviderKind::Claude, &frame(ASK), true, |pty| {
        pty.draw(next.as_bytes())
    })
}

// [queue.changed] A text-only question has its own editor. An answer
// typed there cannot fill in Other on the next page. A saved write-in
// can survive a visit to that editor, though.
#[test]
fn a_text_answer_in_codex_does_not_edit_the_next_menu() {
    let (mut pty, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let (link, mut questions) = (Link::default(), Questions::default());
    pty.provider = ProviderKind::Codex;
    pty.resize(TermSize { rows: 24, cols: 80 });
    let text = frame(
        "• Queued follow-up inputs\n\n  1 of 2\n  Which name?\n\n  \x1b[2mType your answer\x1b[22m\n\n  enter submit ⌃] skip ⇧→ main prompt ⇧← next question",
    );
    let menu = frame(
        "• Queued follow-up inputs\n\n  Which target?\n\n  \x1b[1m› 1. Desktop\x1b[22m\n    2. Phone\n    3. Other\n\n  enter submit ⌃] skip ⇧→ main prompt",
    );
    let mut observe = |draw: &str| {
        pty.draw(draw.as_bytes());
        let view = ScreenView::read(&pty);
        for _ in 0..2 {
            questions.observe(&link, &mut pty, &view, router.selection());
        }
        link.shown().0.unwrap()
    };
    let pick = Value::Choice(2);
    for name in ["Alpha", "Beta"] {
        let first = observe(&text);
        assert!(first.accepts(&Value::Text(name.into())));
        router.forward(format!("{name}\r").as_bytes());
        let last = observe(&menu);
        assert_ne!(last.id, first.id);
        assert!(last.accepts(&pick), "{name}");
    }
    router.forward(b"\x1b[B\x1b[BOther\x1b[A\x1b[A\x15");
    assert!(!observe(&menu).accepts(&pick));
    assert!(observe(&text).accepts(&Value::Text("Gamma".into())));
    router.forward(b"Gamma\r");
    assert!(!observe(&menu).accepts(&pick));
    assert_eq!(
        written.text(),
        "Alpha\rBeta\r\x1b[B\x1b[BOther\x1b[A\x1b[A\x15Gamma\r"
    );
}

// [queue.unsure] Claude Code sends the write-in with a named answer.
// Codex appends the next paste to it. After Up either draft can look
// exactly like the empty hint.
#[test]
fn a_write_in_cannot_reenable_buttons_by_copying_the_hint() {
    let codex = "• Queued follow-up inputs\n\n  Which parser should stay?\n\n  › 1. Old\n    2. New\n    3. Other\n\n  enter submit ⌃] skip ⇧→ main prompt";
    for (client, ask, hint, idle) in [
        (ProviderKind::Codex, codex, "Other", samples::CODEX_IDLE),
        (
            ProviderKind::Claude,
            ASK,
            "Type something else",
            samples::CLAUDE_IDLE,
        ),
    ] {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let (link, mut questions) = (Link::default(), Questions::default());
        pty.provider = client;
        pty.resize(TermSize { rows: 24, cols: 80 });
        let menu = frame(ask);
        let mut observe = |draw: &str| {
            pty.draw(draw.as_bytes());
            let view = ScreenView::read(&pty);
            for _ in 0..2 {
                questions.observe(&link, &mut pty, &view, router.selection());
            }
            link.shown().0
        };
        let pick = Value::Choice(1);
        let first = observe(&menu).unwrap();
        assert!(first.accepts(&pick));
        // The whole edit can arrive between two observations of the menu.
        router.forward(format!("\x1b[B\x1b[B{hint}\x1b[A\x1b[A").as_bytes());
        let edited = observe(&menu).unwrap();
        assert_ne!(edited.id, first.id);
        assert_eq!(edited.original, "Which parser should stay?");
        assert!(!edited.accepts(&pick));
        let before = written.0.lock().unwrap().len();
        for id in [first.id, edited.id] {
            link.receive(Answer {
                id,
                value: pick.clone(),
                issued_ms: continuous_millis().unwrap(),
            });
            assert_eq!(observe(&menu).unwrap().id, edited.id);
        }
        assert_eq!(written.0.lock().unwrap().len(), before);
        // Ctrl+U on a different option does not clear the hidden field.
        router.forward(b"\x15");
        assert!(!observe(&menu).unwrap().accepts(&pick));
        assert!(observe(idle).is_none());
        assert!(observe(&menu).unwrap().accepts(&pick));
        // Navigation alone still allows an answer. The edit, the
        // return to the first row, and Ctrl+U can share one read.
        router.forward(b"\x1b[B\x1b[A");
        assert!(observe(&menu).unwrap().accepts(&pick));
        let edit = format!("\x1b[B\x1b[B\x1b[200~{hint}\x1b[201~\x1b[A\x1b[A");
        for together in [true, false] {
            if together {
                router.forward(format!("{edit}\x15").as_bytes());
            } else {
                router.forward(edit.as_bytes());
                router.forward(b"\x15");
            }
            assert!(!router.has_draft());
            let saved = observe(&menu).unwrap();
            assert!(!saved.accepts(&pick), "{client:?}, one read: {together}");
            assert_eq!(saved.original, "Which parser should stay?");
            assert!(observe(idle).is_none());
            assert!(observe(&menu).unwrap().accepts(&pick));
        }
    }
}

// [queue.answer-once] Claude Code shows one dialog at a time. Another one confirms the answer, even
// if Home can't answer that one.
#[test]
fn whatever_follows_an_answer_to_claude_confirms_it() {
    let other = ASK.replace("Which parser", "Which test");
    assert_eq!(answered(&frame(&other)), (Some(true), true));
    let tabs = other
        .replace("Ask · Parser", "Ask  Tests   Inputs   Submit")
        .replace("navigate", "navigate · ←/→ to switch");
    assert_eq!(answered(&frame(&tabs)), (Some(true), true));
    let boxes = other
        .replace(". Old", ". [ ] Old")
        .replace(". New", ". [ ] New")
        .replace("Type", "[ ] Type")
        .replace("enter to select", "space to toggle");
    for (name, next) in [
        ("boxes missing their submit row", &*frame(&boxes)),
        ("a dialog without a reader", &frame(UNNAMED)),
        ("a panel", &frame(PANEL)),
        ("a request for permission", samples::CLAUDE_COMMAND_APPROVAL),
        ("a request too long for the pane", LONG),
        ("the prompt", samples::CLAUDE_IDLE),
        ("work", samples::CLAUDE_WORKING),
        ("a usage limit", samples::CLAUDE_LIMIT_MENU),
    ] {
        assert_eq!(answered(next), (Some(true), false), "{name}");
    }
}

// [queue.answer-once] The question can stand there until the client has read the key, and it may
// have asked the same once more. Neither is a receipt, and neither gets a second key.
#[test]
fn the_same_question_confirms_no_answer() {
    let same = frame(&below(ASK));
    let editing = ASK
        .replace("❯ 1.", "  1.")
        .replace("    3. Type something else", "  ❯ 3. Private draft")
        .replace("enter to select", "enter to submit · ctrl+g to edit in Vim");
    for (name, next) in [
        ("as it was", same.clone()),
        ("editing the same question", frame(&editing)),
        ("under a new row", same.replace("work", "do well")),
        ("from its start", frame(ASK)),
        ("nothing", "\x1b[2J\x1b[H".to_owned()),
    ] {
        assert_eq!(answered(&next), (None, false), "{name}");
    }
}

// [queue.answer-once] Claude uses blank rows both within the prompt
// and before the choices. Only the reader knows where the prompt ends.
#[test]
fn a_paragraph_break_does_not_end_the_question() {
    let ask = ASK.replace("Which parser", "│ Both work.\n  │\n  │ Which parser");
    let editor = ask
        .replace("❯ 1.", "  1.")
        .replace("    3. Type something else", "  ❯ 3. Private draft")
        .replace("enter to select", "enter to submit · ctrl+g to edit in Vim");
    let after = |next: &str| {
        answered_by(ProviderKind::Claude, &frame(&ask), true, |pty| {
            pty.draw(frame(next).as_bytes())
        })
    };
    assert_eq!(after(&editor), (None, false));
    let shorter = editor.replace("\n  │\n  │ Which parser should stay?", "");
    assert_eq!(after(&shorter), (Some(true), true));
    assert_eq!(
        after(&editor.replace("Which parser", "Which test")),
        (Some(true), true)
    );
}

// [queue.answer-once] The key may not have arrived when the pane gets another size or the client
// ends.
#[test]
fn an_interruption_confirms_no_answer() {
    let ask = ASK.replace("Old", "Yes, I trust this folder");
    let after =
        |next: &dyn Fn(&mut LivePty)| answered_by(ProviderKind::Claude, &frame(&ask), true, next);
    let larger = |pty: &mut LivePty| pty.resize(TermSize { rows: 30, cols: 90 });
    assert_eq!(after(&larger), (Some(false), false));
    assert_eq!(after(&|pty| pty.eof_seen = true), (Some(false), false));
    // Half of this dialog can be one about a folder, so Vapor makes room for it.
    let half = frame(&below(&ask)).replace(" · esc to cancel", "");
    let looks = |pty: &mut LivePty| {
        pty.draw(half.as_bytes());
        let (at, view) = (pty.started, ScreenView::read(pty));
        let answerer = FolderAnswerer::new(true, vec!["/work/project".into()], at, Pace::default());
        pty.fit_folder(at, &view, &answerer, true, None);
    };
    let with_a_look = |pty: &mut LivePty| {
        looks(pty);
        assert!(pty.looks.folder());
    };
    assert_eq!(after(&with_a_look), (Some(false), false));
    // The window gets another size at that moment.
    let with_both = |pty: &mut LivePty| {
        looks(pty);
        pty.look_ends(pty.started);
    };
    assert_eq!(after(&with_both), (Some(false), false));
}

// [queue.answer-once] On the way to the choice, nothing has been answered.
#[test]
fn what_comes_before_enter_confirms_no_answer() {
    for next in [
        LONG,
        samples::CLAUDE_COMMAND_APPROVAL,
        samples::CLAUDE_IDLE,
        samples::CLAUDE_WORKING,
    ] {
        let before = answered_by(ProviderKind::Claude, &frame(ASK), false, |pty| {
            pty.draw(next.as_bytes())
        });
        assert_eq!(before, (Some(false), false));
    }
}

// [queue.answer-once] Codex confirms an answer with its next question, its work, or its prompt.
#[test]
fn a_folder_question_confirms_no_answer_to_codex() {
    let ask = "\x1b[2J\x1b[H  Question 1/1 (1 unanswered)\r\n  Which parser?\r\n  › 1. Old\r\n    2. New\r\n  tab to add notes | enter to submit answer | esc to interrupt";
    let answered = |next: &str| {
        answered_by(ProviderKind::Codex, ask, true, |pty| {
            pty.draw(next.as_bytes())
        })
    };
    assert_eq!(answered(samples::CODEX_IDLE), (Some(true), false));
    assert_eq!(
        answered(samples::CODEX_FOLDER_QUESTION),
        (Some(false), false)
    );
}
