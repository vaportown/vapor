// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A client that reports a question, and nothing once Vapor has answered it.

use super::*;
use vapor_vt::samples;

/// As Claude Code 2.1.357 writes them.
const DIALOG: &str = "\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07";
const TRUST: &str =
    "\x1b]7501;state=blocked:app=claude-code:kind=permission:msg=dHJ1c3QgdGhpcyBmb2xkZXI=\x07";
const CODEX_TRUST: &str = "\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/trust\x07";

fn client(provider: ProviderKind) -> (LivePty, ScriptedReader) {
    let (mut pty, tx, ..) = idle_handoff_client();
    pty.provider = provider;
    (pty, tx)
}

fn waits(pty: &LivePty) -> bool {
    pty.can_continue(&ScreenView::read(pty))
}

#[test]
fn a_report_of_a_question_that_vapor_answered_ends_with_the_question() {
    let copy = samples::CLAUDE_ACCOUNT_COPY_CONFIRM;
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    for (provider, question, report, after) in [
        (
            claude,
            samples::CLAUDE_LIMIT_MENU,
            DIALOG,
            samples::CLAUDE_LIMIT_WAIT,
        ),
        (
            claude,
            samples::CLAUDE_LIMIT_MENU,
            DIALOG,
            samples::CLAUDE_IDLE,
        ),
        (claude, copy, DIALOG, samples::CLAUDE_IDLE),
        (
            claude,
            samples::CLAUDE_FOLDER_QUESTION,
            TRUST,
            samples::CLAUDE_IDLE,
        ),
        (
            codex,
            samples::CODEX_FOLDER_QUESTION,
            CODEX_TRUST,
            samples::CODEX_IDLE,
        ),
    ] {
        // The report comes before Vapor's Enter, or after it while the question still shows.
        for late in [false, true] {
            let (mut pty, _tx) = client(provider);
            pty.draw(question.as_bytes());
            if !late {
                pty.draw(report.as_bytes());
            }
            let _ = ScreenView::read(&pty);
            pty.pressed_enter();
            if late {
                pty.draw(report.as_bytes());
            }
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            assert!(!pty.end_answered_question(at(0)), "{question}");
            assert!(!pty.end_answered_question(at(5_000)), "{question}");
            pty.draw(after.as_bytes());
            assert!(!pty.end_answered_question(at(5_100)), "{question}");
            assert!(!waits(&pty), "{question}");
            assert!(!pty.end_answered_question(at(6_000)), "{question}");
            assert!(pty.end_answered_question(at(6_100)), "{question}");
            assert!(waits(&pty), "late {late}: {question}");
            // The next one holds the session again, for as long as it is reported.
            pty.draw(report.as_bytes());
            pty.draw(after.as_bytes());
            assert!(!pty.end_answered_question(at(60_000)), "{question}");
            assert!(!waits(&pty), "{question}");
        }
    }
}

#[test]
fn a_question_that_opens_after_vapors_answer_holds() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let answered = || {
        let (mut pty, tx) = client(ProviderKind::Claude);
        pty.draw(samples::CLAUDE_LIMIT_MENU.as_bytes());
        pty.draw(DIALOG.as_bytes());
        pty.pressed_enter();
        pty.draw(samples::CLAUDE_LIMIT_WAIT.as_bytes());
        assert!(!pty.end_answered_question(at(0)));
        (pty, tx)
    };
    // It is reported within the second, and the screen looks as before.
    let (mut pty, _tx) = answered();
    pty.draw(DIALOG.as_bytes());
    pty.draw(samples::CLAUDE_LIMIT_WAIT.as_bytes());
    for secs in [1, 2, 60] {
        assert!(!pty.end_answered_question(at(secs)));
        assert!(!waits(&pty));
    }
    // It only shows on the screen, and the second counts from the end of it.
    let (mut pty, _tx) = answered();
    pty.draw(samples::CLAUDE_FOLDER_QUESTION.as_bytes());
    assert!(!pty.end_answered_question(at(2)));
    pty.draw(samples::CLAUDE_LIMIT_WAIT.as_bytes());
    assert!(!pty.end_answered_question(at(3)));
    assert!(!waits(&pty));
    assert!(pty.end_answered_question(at(4)));
    assert!(waits(&pty));
    // Background work asks for itself, and nobody has answered that.
    let (mut pty, _tx) = answered();
    pty.draw(b"\x1b]7501;state=blocked:app=claude-code:kind=permission:id=helper\x07");
    assert!(pty.end_answered_question(at(1)));
    assert!(!waits(&pty));
}

/// The installed Claude Code says its refusal again within a quarter of a second.
#[test]
fn a_newer_report_counts_from_the_first_moment() {
    let (mut pty, _tx) = client(ProviderKind::Claude);
    pty.draw(samples::CLAUDE_LIMIT_MENU.as_bytes());
    pty.draw(DIALOG.as_bytes());
    pty.pressed_enter();
    pty.draw(b"\x1b]7501;state=error:app=claude-code\x07");
    pty.draw(samples::CLAUDE_LIMIT_WAIT.as_bytes());
    assert!(waits(&pty));
    assert!(!pty.end_answered_question(Instant::now()));
    assert!(pty.answered.get().is_none());
}

/// The settings are read on a thread of their own. While that one is slow, or when the client
/// writes something first, nobody has said that Vapor may not press a key.
#[test]
fn settings_that_come_late_refuse_nothing() {
    let (mut pty, _tx) = client(ProviderKind::Codex);
    let (reader, unanswered) = settings::Reader::unanswered();
    pty.settings = Some(reader);
    pty.draw(samples::CODEX_FOLDER_QUESTION.as_bytes());
    let view = ScreenView::read(&pty);
    let folder = vec![samples::FOLDER.into()];
    let mut answerer = FolderAnswerer::new(true, folder, Instant::now(), Pace::default());

    let mut output = None;
    assert_eq!(pty.allows(&mut output, |_| true), Allowed::Unknown);
    assert!(output.is_none());
    assert!(!pty.check_launch_settings(&view, &mut answerer, &mut output));
    pty.wake_tx.send(PtyEvent::Output(b"x".to_vec())).unwrap();
    assert_eq!(pty.allows(&mut output, |_| true), Allowed::Unknown);
    assert!(output.is_some());
    assert!(!pty.check_launch_settings(&view, &mut answerer, &mut output));
    assert_eq!(answerer.left_to_person(), None);

    // The words for a client that has just opened stay with Vapor, which tries again.
    let (mut opened, _output, written, _) = idle_handoff_client();
    opened.settings = pty.settings.clone();
    let (host, wait) = (&mut Vec::new(), Duration::ZERO);
    let delivery =
        opened.deliver_prompt_with_timing(CONTINUE_PROMPT, host, wait, wait, false, || false);
    assert_eq!(delivery, Ok(PromptDelivery::Withheld { typed: false }));
    assert!(written.text().is_empty() && opened.blocked_handoff.is_none());

    // Nobody reads them any more, so the person decides.
    drop(unanswered);
    assert_eq!(pty.allows(&mut None, |_| true), Allowed::No);
    assert!(pty.check_launch_settings(&view, &mut answerer, &mut None));
    assert!(answerer.left_to_person().is_some());
}
