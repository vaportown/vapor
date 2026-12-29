// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use base64::Engine as _;

const CLOSE_IT: &str =
    "Press Esc in this session to close its /btw panel. Its work waits until then.";

/// Claude Code 2.1.358 with an answered side question in place of its editor. `above` is the row
/// over the panel.
fn panel(above: &str) -> String {
    let rule = "▔".repeat(100);
    format!(
        "\x1b[2J\x1b[H❯ Check the parser.\r\n\r\n⏺ It accepts an empty list.\r\n\r\n{above}\r\n{rule}\r\n  \
         /btw Which empty input failed?\r\n\r\n    1. The one without a newline.\r\n\r\n  \
         c to copy · f to fork · esc to close"
    )
}

fn report(fields: &str, said: &str) -> String {
    let said = base64::engine::general_purpose::STANDARD.encode(said);
    format!("\x1b]7501;state={fields}:app=claude-code:msg={said}\x07")
}

/// The words of the pane come from the panel, and whether it waits from the client.
// [queue.unsure]
#[test]
fn a_side_question_that_holds_its_session_says_how_to_close_it() {
    let update = "Background update waiting while this panel is open";
    let waits = |kind, message: &str| {
        let why = Some((kind, message.to_owned()));
        Some((SessionActivity::NeedsYou, why))
    };
    let unnamed = vapor_vt::StatusReport::from_vapor(ProgramStatus::Blocked, "dialog open");
    let (_, unnamed) = Status::from_report(&unnamed).attention.unwrap();
    let (mut pty, _reader, written, pace) = idle_handoff_client();
    let start = Instant::now();
    let mut tracker = StatusTracker::new(SessionId("s".into()), start, pace);
    let (mut last, mut out) = (None, Vec::new());
    let mut second = 0;
    for (frame, expected) in [
        // The person can read the answer for as long as they like, also beside work.
        (panel(""), None),
        (
            report("working", "1 shell still running"),
            Some((SessionActivity::Working, None)),
        ),
        (report("done", ""), Some((SessionActivity::Idle, None))),
        // The work ends, and its result waits behind the panel.
        (
            panel(update) + &report("blocked", "dialog open"),
            waits(AttentionKind::Question, CLOSE_IT),
        ),
        // Half a frame doesn't tell whether the panel is gone.
        ("\x1b[?2026h\x1b[2J\x1b[H".into(), None),
        (panel(update) + "\x1b[?2026l", None),
        // A request says more, and Claude Code hides it behind the panel.
        (
            report("blocked:kind=permission", "approve Bash: make"),
            waits(AttentionKind::Permission, "approve Bash: make"),
        ),
        (
            report("blocked", "dialog open"),
            waits(AttentionKind::Question, CLOSE_IT),
        ),
        (
            vapor_vt::samples::CLAUDE_WORKING.to_owned() + &report("working", ""),
            Some((SessionActivity::Working, None)),
        ),
        // The words belong to this panel and not to another dialog.
        (
            "\x1b[2J\x1b[H  Settings\r\n\r\n  esc to close".to_owned()
                + &report("blocked", "dialog open"),
            waits(AttentionKind::Question, &unnamed),
        ),
    ] {
        pty.draw(frame.as_bytes());
        // A wait is told once it has lasted.
        let told = [second, second + 5].map(|at| {
            let view = ScreenView::read(&pty);
            assert!(!view.menu && !view.asks(), "{frame:?}");
            if view.side_question {
                assert_eq!(pty.doubt(&view, |_| None, start), None, "{frame:?}");
            }
            if let Some(base) = pty.supervision_status(&view) {
                tracker.set_base(base);
            }
            let question = pty.pending_question(&view, false);
            pty.sync_permission(&mut tracker, question, None, &mut out, &mut last)
                .unwrap();
            tracker.poll(start + Duration::from_secs(at), at, false)
        });
        second += 10;
        let told = told.into_iter().flatten().map(|event| match event {
            PoolEvent::SessionStatus {
                activity,
                attention,
                ..
            } => (activity, attention.map(|why| (why.kind, why.message))),
            other => panic!("{other:?}"),
        });
        assert_eq!(
            told.collect::<Vec<_>>(),
            Vec::from_iter(expected),
            "{frame:?}"
        );
    }
    assert!(written.text().is_empty(), "Vapor closes nothing by itself");
}

// Claude Code offers `c` to copy the answer. The editor behind the panel stays empty, and a
// message can go into it afterwards. `f` needs an answer, and Claude Code drops what comes in one
// read with the key that closes the panel.
#[test]
fn a_key_for_an_open_side_question_is_no_draft() {
    let (pty, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    router.set_side_question(true);
    let keys = ["c", "\t", "x", "q", "f", "\n", "\x1b[200~a \r\x1b[201~"];
    let with_the_key = ["\x1b/clear\r", "\r/clear\r", " /clear\r"];
    for key in keys.into_iter().chain(with_the_key) {
        router.forward(key.as_bytes());
        router.set_side_question(true);
        assert!(!router.has_draft(), "{key:?}");
    }
    assert_eq!(router.conversation_resets(ProviderKind::Claude), 0);
    router.set_side_question(false);
    router.forward(b"c");
    assert!(router.has_draft());
    // Every key reaches the client.
    assert_eq!(written.text(), keys.concat() + &with_the_key.concat() + "c");
}

// Messages for the old conversation end with `/clear`, also when it comes before the client has
// drawn its editor again.
#[test]
fn a_command_after_the_key_that_closes_a_side_question_counts() {
    let long = ["\x1b[27u", "\x1b[99;5u", "\x1b[100;5u", "\x1b[27u/clear\r"];
    let (pty, _reader, _, _) = idle_handoff_client();
    for key in ["\x1b", "\r", " ", "\x03", "\x04"].into_iter().chain(long) {
        let router = InputRouter::new(Arc::clone(&pty.writer));
        router.set_side_question(true);
        router.forward(b"c");
        // The focus and the mouse are no keys.
        router.forward(format!("\x1b[I{key}").as_bytes());
        assert!(!router.has_draft(), "{key:?}");
        // The answer goes on in a frame from before the key.
        router.set_side_question(true);
        router.forward(b"/clear\r");
        assert_eq!(
            router.conversation_resets(ProviderKind::Claude),
            1,
            "{key:?}"
        );
        // The next question takes keys again.
        router.set_side_question(false);
        router.set_side_question(true);
        router.forward(b"c");
        assert!(!router.has_draft(), "{key:?}");
    }
}
