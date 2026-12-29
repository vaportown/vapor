// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use base64::Engine as _;

const CLOSE_IT: &str =
    "Press Esc in this session to close its /btw panel. Its work waits until then.";
/// The row over a panel once work waits behind it.
const WAITS: &str = "Background update waiting while this panel is open";
/// Something that the person opened.
const PANEL: &str = "▔";
/// Something that Claude Code asks by itself.
const DIALOG: &str = "─";

/// Claude Code 2.1.358 with `below` in place of its editor, under a rule. `above` is the row over
/// that rule.
fn held(above: &str, rule: &str, below: &str) -> String {
    let rule = rule.repeat(100);
    let below = below.replace('\n', "\r\n");
    format!(
        "\x1b[2J\x1b[H❯ Check the parser.\r\n\r\n⏺ It accepts an empty list.\r\n\r\n{above}\r\n{rule}\r\n{below}"
    )
}

/// An answered side question.
fn panel(above: &str) -> String {
    let answer = "    1. The one without a newline.\n\n  c to copy · f to fork · esc to close";
    let question = format!("  /btw Which empty input failed?\n\n{answer}");
    held(above, PANEL, &question)
}

fn report(fields: &str, said: &str) -> String {
    let said = base64::engine::general_purpose::STANDARD.encode(said);
    format!("\x1b]7501;state={fields}:app=claude-code:msg={said}\x07")
}

type Told = (SessionActivity, Option<(AttentionKind, String)>);

fn waits(kind: AttentionKind, message: &str) -> Option<Told> {
    let why = Some((kind, message.to_owned()));
    Some((SessionActivity::NeedsYou, why))
}

/// A session, and what the daemon hears about it.
struct Session {
    pty: LivePty,
    _reader: ScriptedReader,
    written: BufWriter,
    tracker: StatusTracker,
    start: Instant,
    second: u64,
}

impl Session {
    fn new() -> Self {
        let (pty, _reader, written, pace) = idle_handoff_client();
        let start = Instant::now();
        Self {
            pty,
            _reader,
            written,
            tracker: StatusTracker::new(SessionId("s".into()), start, pace),
            start,
            second: 0,
        }
    }

    /// Draws `frame`. A wait is told once it has lasted.
    fn shows(&mut self, frame: &str) -> Vec<Told> {
        self.pty.draw(frame.as_bytes());
        let told = [self.second, self.second + 5].map(|at| {
            let view = ScreenView::read(&self.pty);
            if let Some(base) = self.pty.supervision_status(&view) {
                self.tracker.set_base(base);
            }
            let question = self.pty.pending_question(&view, false);
            let (mut last, mut out) = (None, Vec::new());
            self.pty
                .sync_permission(&mut self.tracker, question, None, &mut out, &mut last)
                .unwrap();
            let now = self.start + Duration::from_secs(at);
            self.tracker.poll(now, at, false)
        });
        self.second += 10;
        let told = told.into_iter().flatten().map(|event| match event {
            PoolEvent::SessionStatus {
                activity,
                attention,
                ..
            } => (activity, attention.map(|why| (why.kind, why.message))),
            other => panic!("{other:?}"),
        });
        told.collect()
    }

    /// Whether the client has to draw its screen again.
    fn doubts(&mut self) -> bool {
        let view = ScreenView::read(&self.pty);
        self.pty.doubt(&view, |_| None, self.start).is_some()
    }
}

/// The words of the pane come from the panel, and whether it waits from the client.
// [queue.unsure]
#[test]
fn a_side_question_that_holds_its_session_says_how_to_close_it() {
    let mut session = Session::new();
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
            panel(WAITS) + &report("blocked", "dialog open"),
            waits(AttentionKind::Question, CLOSE_IT),
        ),
        // Half a frame doesn't tell whether the panel is gone.
        ("\x1b[?2026h\x1b[2J\x1b[H".into(), None),
        (panel(WAITS) + "\x1b[?2026l", None),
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
            waits(AttentionKind::Question, vapor_proto::CLIENT_DIALOG),
        ),
    ] {
        assert_eq!(session.shows(&frame), Vec::from_iter(expected), "{frame:?}");
        let view = ScreenView::read(&session.pty);
        assert!(!view.menu && !view.asks(), "{frame:?}");
        assert!(!(view.side_question && session.doubts()), "{frame:?}");
    }
    let written = session.written.text();
    assert!(written.is_empty(), "Vapor closes nothing by itself");
}

/// Too tall for the person's own `❯` to pass for a choice.
const SETTINGS: &str = "  Settings  Status   Config   Usage   Stats

  Version:            2.1.358
  Session name:       /rename to add a name
  Session kind:       interactive
  cwd:                /work/sample

  Model:              Default
  Setting sources:    User settings

  System diagnostics
  ⚠ The sample command is missing.

  ←/→ to switch · esc to close";
const MODEL: &str = "  Select model\n  Your pick is the default for new sessions.\n\n  ❯ 1. Default (recommended) ✔\n    2. Sample\n\n  ↑/↓ to navigate · enter to save · esc to cancel";
const AUTO_MODE: &str = "  Auto mode can't check actions in this session

  Its safety check runs on a server that this session can't reach.

  You can stay in auto mode and approve each action that needs the check yourself.

  Or you can leave for accept edits mode, which has no safety check. File edits then run without
  asking. This turn stops, and background tasks go on.

  To fix this, let the gateway allow the check:
  https://gateway.invalid/docs

  enter to stay in auto mode · shift+tab to leave for accept edits mode and stop · esc to cancel";
const SERVER: &str = "  New MCP server found in this project: sample\n\n  MCP servers can run code.\n\n    Use this MCP server\n  ❯ Continue without using this MCP server\n\n  enter to confirm · esc to reject";

/// Claude Code reports only an open dialog about these, or nothing. What it drew says which one.
// [queue.unsure]
#[test]
fn a_wait_without_a_name_is_told_by_the_title_on_the_screen() {
    let close = |title| {
        format!("Press Esc in this session to close its {title} panel. Its work waits until then.")
    };
    let unnamed = &report("blocked", "dialog open");
    let working = &report("working", "1 shell still running");
    for (frame, says, expected) in [
        // Esc answers nothing here, because the person opened it.
        (held(WAITS, PANEL, SETTINGS), unnamed, &*close("Settings")),
        (held(WAITS, PANEL, MODEL), unnamed, &close("Select model")),
        // Elsewhere it can be an answer.
        (held("", PANEL, SETTINGS), unnamed, "Settings"),
        (held("", PANEL, MODEL), unnamed, "Select model"),
        (held("", PANEL, MODEL), working, "Select model"),
        // The client can go on before it draws the panel again.
        (held(WAITS, PANEL, MODEL), working, "Select model"),
        (
            held("", DIALOG, AUTO_MODE),
            unnamed,
            "Auto mode can't check actions in this session",
        ),
        (
            held(WAITS, DIALOG, AUTO_MODE),
            unnamed,
            "Auto mode can't check actions in this session",
        ),
        (
            held("", DIALOG, SERVER),
            &String::new(),
            "New MCP server found in this project: sample",
        ),
        // A project chooses the name of its server.
        (
            held("", DIALOG, &SERVER.replace("sample", "token=fixture-value")),
            &String::new(),
            "New MCP server found in this project: token=[redacted]",
        ),
    ] {
        let mut session = Session::new();
        let told = session.shows(&(frame.clone() + says));
        let expected = waits(AttentionKind::Question, expected);
        assert_eq!(told, Vec::from_iter(expected), "{says:?}\n{frame}");
        assert!(!session.doubts(), "{says:?}\n{frame}");
        // A report that names the wait says more.
        let named = report("blocked:kind=permission", "approve Bash: make");
        let expected = waits(AttentionKind::Permission, "approve Bash: make");
        assert_eq!(session.shows(&named), Vec::from_iter(expected), "{frame}");
        assert!(session.written.text().is_empty(), "{frame}");
    }
}

/// The person can leave a panel open while nothing waits for it.
// [queue.unsure]
#[test]
fn an_open_panel_alone_is_no_wait() {
    for (says, activity) in [
        (report("working", ""), SessionActivity::Working),
        (report("done", ""), SessionActivity::Idle),
    ] {
        for above in ["", WAITS] {
            let mut session = Session::new();
            let told = session.shows(&(held(above, PANEL, SETTINGS) + &says));
            assert_eq!(told, [(activity, None)], "{above:?} {says:?}");
        }
    }
}

/// Claude Code reports its menu at a limit in the same way, and Vapor reads that menu itself.
#[test]
fn a_menu_at_a_limit_is_no_panel() {
    let menu = "  What do you want to do?\n\n  ❯ 1. Stop and wait for limit to reset\n    2. Wait here, then continue automatically at 10pm\n    3. Switch to usage credits\n\n  enter to confirm · esc to cancel";
    let mut session = Session::new();
    let frame = held("", PANEL, menu) + &report("blocked", "dialog open");
    session.pty.draw(frame.as_bytes());
    let view = ScreenView::read(&session.pty);
    assert!(is_limit_state(view.classification).is_some(), "{frame}");
    assert_eq!(session.pty.pending_question(&view, false), None);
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
