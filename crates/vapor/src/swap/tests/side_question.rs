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

/// Claude Code 2.1.358 with `below` in place of its editor.
fn shown(below: &str) -> String {
    let below = below.replace('\n', "\r\n");
    format!("\x1b[2J\x1b[H❯ Check the parser.\r\n\r\n⏺ It accepts an empty list.\r\n\r\n{below}")
}

/// The same with a rule over `below`. `above` is the row over that rule.
fn held(above: &str, rule: &str, below: &str) -> String {
    shown(&format!("{above}\n{}\n{below}", rule.repeat(100)))
}

fn close(title: &str) -> String {
    format!("Press Esc in this session to close its {title} panel. Its work waits until then.")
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
    approval: Option<ApprovalNotice>,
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
            approval: None,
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
            let (tracker, approval) = (&mut self.tracker, self.approval);
            let (mut last, mut out) = (None, Vec::new());
            self.pty
                .sync_permission(tracker, question, approval, &mut out, &mut last)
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
    let unnamed = &report("blocked", "dialog open");
    let working = &report("working", "1 shell still running");
    for (frame, says, expected) in [
        // Esc answers nothing here, because the person opened it.
        (held(WAITS, PANEL, SETTINGS), unnamed, &*close("Settings")),
        (held("", PANEL, SETTINGS), unnamed, &close("Settings")),
        (held(WAITS, PANEL, MODEL), unnamed, &close("Select model")),
        // Elsewhere it can be an answer.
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
        // The value can be longer than a row.
        (
            held(
                "",
                DIALOG,
                &format!(
                    "  Wait for the sample check with token={}\n  {}\n\n  ← to go back · esc to close",
                    "a".repeat(59),
                    "b".repeat(60)
                ),
            ),
            unnamed,
            &close("Wait for the sample check with token=[redacted]"),
        ),
    ] {
        let mut session = Session::new();
        let told = session.shows(&(frame.clone() + says));
        let expected = waits(AttentionKind::Question, expected);
        assert_eq!(told, Vec::from_iter(expected), "{says:?}\n{frame}");
        // A report that names the wait says more.
        let named = report("blocked:kind=permission", "approve Bash: make");
        let expected = waits(AttentionKind::Permission, "approve Bash: make");
        assert_eq!(session.shows(&named), Vec::from_iter(expected), "{frame}");
        assert!(session.written.text().is_empty(), "{frame}");
    }
}

/// A dialog with `rows` rows under its title and a blank one.
fn tall(title: &str, rows: usize) -> String {
    let rule = DIALOG.repeat(100);
    let rows = "  Its safety check can't run here.\n".repeat(rows);
    format!("{rule}\n  {title}\n\n{rows}\n  enter to stay in auto mode · esc to cancel")
}

/// The classic renderer draws every rule with the same sign, and puts the line about the work
/// somewhere else.
// [queue.unsure]
#[test]
fn a_wait_in_the_classic_renderer_is_told_by_its_title_too() {
    let rule = DIALOG.repeat(100);
    let aside = "  /btw Which input failed?\n\n    The empty one.\n\n  c to copy · esc to close";
    let editor = format!("{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on");
    let auto_mode = "Auto mode can't check actions in this session";
    for (below, expected) in [
        (
            format!("❯ /config\n\n{rule}\n{SETTINGS}\n{WAITS}"),
            &*close("Settings"),
        ),
        (
            format!("❯ /model\n{WAITS}\n\n{rule}\n{MODEL}"),
            &close("Select model"),
        ),
        (format!("❯ /model\n\n{rule}\n{MODEL}"), "Select model"),
        (format!("❯ /btw Which input failed?\n\n{aside}"), CLOSE_IT),
        // A panel from a turn stays above the editor.
        (
            format!("✻ Worked for 5s\n{WAITS}\n\n{aside}\n\n{editor}"),
            CLOSE_IT,
        ),
        (
            format!("✻ Worked for 5s\n{WAITS}\n\n{rule}\n{MODEL}\n\n{editor}"),
            &close("Select model"),
        ),
        // The top of these is off the screen.
        (tall(auto_mode, 30), auto_mode),
        (
            format!("❯ /model\n{WAITS}\n\n{}", tall("Select model", 18)),
            &close("Select model"),
        ),
        // The rows of a long draft stay above the dialog that took its place.
        (
            format!("{rule}\n❯ Compare\n  both\n\n{}", tall("Select model", 19)),
            "Select model",
        ),
    ] {
        let mut session = Session::new();
        let frame = shown(&below) + &report("blocked", "dialog open");
        let expected = waits(AttentionKind::Question, expected);
        assert_eq!(session.shows(&frame), Vec::from_iter(expected), "{below}");
        assert!(session.written.text().is_empty(), "{below}");
    }
    // Claude Code can offer choices before its first report.
    let error = "Settings Error";
    let choices = tall(error, 30).replace("stay in auto mode", "confirm");
    let told = Session::new().shows(&shown(&choices));
    assert_eq!(told, Vec::from_iter(waits(AttentionKind::Question, error)));
}

/// The classic renderer leaves these panels above an editor that has no keyboard.
fn after_turn(cols: usize, panel: &str) -> String {
    let rule = DIALOG.repeat(cols);
    let top = if panel.starts_with("  /btw") {
        String::new()
    } else {
        format!("{rule}\n")
    };
    shown(&format!(
        "✻ Worked for 5s · done 1:30 PM\n\n{top}{panel}\n\n{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on"
    )) + &report("done", "")
}

const ASIDE: &str =
    "  /btw Which input?\n\n    The empty one.\n\n  c to copy · f to fork · esc to close";

// [queue.unsure] [queue.changed] Even Claude Code's own "done" report leaves the panel open.
#[test]
fn a_classic_panel_never_takes_a_message_or_its_enter() {
    for panel in [ASIDE, MODEL, SETTINGS] {
        let (mut client, _reader, written, pace) = idle_handoff_client();
        let session = SessionId("test".into());
        let approver = Approver::new(crate::approvals::ApprovalMode::Off, session.clone(), pace);
        let tracker = StatusTracker::new(session, Instant::now(), pace);
        client.draw(after_turn(100, panel).as_bytes());
        let view = ScreenView::read(&client);
        assert!(!view.at_empty_prompt, "{panel}");
        assert!(!view.inbox_open(&tracker, &approver));
        assert!(!view.allows_review(false));
        for typed in [false, true] {
            assert!(client.delivery_refusal(typed, false).is_some());
        }
        assert!(written.text().is_empty());

        client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        let back = ScreenView::read(&client);
        assert!(back.at_empty_prompt && back.inbox_open(&tracker, &approver));
        assert!(client.delivery_refusal(false, false).is_none());
    }
}

// [queue.changed] A matching echo can sit behind a panel that takes Enter.
#[test]
fn a_classic_panel_blocks_enter_even_over_a_matching_draft() {
    for panel in [ASIDE, MODEL, SETTINGS] {
        let (mut client, _reader, written, pace) = idle_handoff_client();
        let session = SessionId("test".into());
        let approver = Approver::new(crate::approvals::ApprovalMode::Off, session.clone(), pace);
        let tracker = StatusTracker::new(session, Instant::now(), pace);
        let frame = after_turn(100, panel).replace("❯ ", "❯ continue");
        client.draw(frame.as_bytes());
        let view = ScreenView::read(&client);
        assert_eq!(
            vapor_vt::prompt_echo(
                vapor_vt::ProviderKind::ClaudeCode,
                &client.screen,
                "continue"
            ),
            Some(vapor_vt::PromptEcho::Complete),
        );
        assert!(client.delivery_refusal(true, false).is_some(), "{panel}");
        assert!(!view.inbox_open(&tracker, &approver));
        assert!(!view.allows_review(false));
        for key in [b"\r".as_slice(), b"another message"] {
            assert!(!client.send_turn_if(key, || true).unwrap());
        }
        assert_eq!(written.text(), "");
        // Closing a panel belongs to the person. It must leave their draft intact.
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        router
            .classic_panel(&client, &view, &mut notice, &mut io::sink())
            .unwrap();
        router.forward(b"\x1b");
        client.draw(
            vapor_vt::samples::CLAUDE_IDLE
                .replace("❯ ", "❯ continue")
                .as_bytes(),
        );
        let back = ScreenView::read(&client);
        router
            .classic_panel(&client, &back, &mut notice, &mut io::sink())
            .unwrap();
        assert_eq!(written.text(), "\x1b");
        assert!(shows_draft(
            vapor_vt::ProviderKind::ClaudeCode,
            &client.screen
        ));
        assert!(client.delivery_refusal(false, false).is_some());
        assert!(client.delivery_refusal(true, false).is_none());
    }
}

// [queue.changed] A redraw cannot split one paste between the client and Vapor.
#[test]
fn an_open_paste_keeps_the_editor_until_its_end_marker_across_a_panel() {
    for (before, after) in [
        (None, Some(after_turn(100, MODEL))),
        (Some(after_turn(100, MODEL)), None),
        (Some(panel("")), Some(after_turn(100, ASIDE))),
    ] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut sync = |frame: &str| {
            client.draw(frame.as_bytes());
            let view = ScreenView::read(&client);
            router.set_side_question(view.side_question);
            router
                .classic_panel(&client, &view, &mut notice, &mut io::sink())
                .unwrap();
        };
        let marker = router.input.observe(b"\x1b[200~");
        if let Some(before) = before {
            sync(&before);
        }
        router.forward_observed(marker);
        if let Some(after) = after {
            sync(&after);
        }
        router.forward(b"first\rsecond");
        sync(&panel(""));
        router.forward(b"\x1b[201~");
        assert_eq!(written.text(), "\x1b[200~first\rsecond\x1b[201~");
        assert_eq!(router.enters(), 0);
        sync(vapor_vt::samples::CLAUDE_IDLE);
        router.forward(b"\x15");
        assert!(!router.has_draft());
    }
}

// [queue.unsure] A side question keeps its shortcuts out of the pasted words.
#[test]
fn a_split_paste_cannot_close_a_side_question_or_start_a_turn() {
    let start = b"\x1b[200~";
    let end = b"\x1b[201~";
    for split in 1..start.len() {
        let (client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        router.forward_observed(router.input.observe(&start[..split]));
        router.set_side_question(true);
        router.forward_observed(router.input.observe(&start[split..]));
        assert!(router.has_draft());
        router.forward(b"\x1b[201x");
        router.forward(b"\r");
        router.forward(b"/clear\r");
        router.forward_observed(router.input.observe(&end[..split]));
        assert!(router.has_draft());
        router.forward_observed(router.input.observe(&end[split..]));
        assert!(!router.has_draft());
        assert_eq!(router.enters(), 0);
        assert_eq!(router.conversation_resets(ProviderKind::Claude), 0);
        assert_eq!(written.text(), "\x1b[200~\x1b[201x\r/clear\r\x1b[201~");
    }
}

// [queue.changed] Enter typed with a draft can't select the model or send the draft.
#[test]
fn the_person_closes_the_classic_panel_to_edit_their_words() {
    for panel in [ASIDE, MODEL, SETTINGS] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut host = Vec::new();
        let mut sync = |client: &LivePty| {
            let view = ScreenView::read(client);
            router
                .classic_panel(client, &view, &mut notice, &mut host)
                .unwrap();
        };
        client.draw(b"\x1b[?2004h");
        client.draw(after_turn(100, panel).as_bytes());
        sync(&client);
        for part in ["f", "ix ", "the ", "draft", "\r"] {
            router.forward(part.as_bytes());
        }
        sync(&client);
        assert!(router.has_draft());
        assert_eq!(written.text(), "", "{panel}");
        router.forward(b"\x1b");
        sync(&client);
        assert_eq!(written.text(), "\x1b", "{panel}");
        client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        sync(&client);
        sync(&client);
        assert!(String::from_utf8(host).unwrap().contains("Esc"));
        assert_eq!(
            written.text(),
            "\x1b\x1b[200~fix the draft\x1b[201~",
            "{panel}"
        );
        assert!(router.has_draft());
        assert_eq!(router.enters(), 0);
        router.forward(b"\r");
        assert_eq!(router.enters(), 1);
    }
}

// [queue.changed] [queue.person-answers] A question borrows rows from the same editor.
#[test]
fn a_panel_draft_survives_the_rows_a_question_takes_and_gives_back() {
    use crate::below::tests as below;
    use vapor_proto::home::Given;

    let (mut client, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    let rows = below::asking(Vec::new());
    let mut requests = rows.requests().unwrap();
    router.input.share(rows.clone());
    let mut host = dock::Docked::new(io::sink(), rows.clone());
    let runner = PtySessionRunner::new(
        RunnerConfig::new(ProviderKind::Claude, "/"),
        LocalPoolStore::in_memory(),
    );
    let whole = TermSize {
        rows: 24,
        cols: 100,
    };
    let mut notice = renewal::SwitchNotice::new();
    let mut sync = |client: &LivePty| {
        router
            .classic_panel(
                client,
                &ScreenView::read(client),
                &mut notice,
                &mut io::sink(),
            )
            .unwrap();
    };
    let panel = after_turn(100, ASIDE);
    client.draw(panel.as_bytes());
    let fit = host
        .fit(whole, &client.screen, false, Instant::now())
        .unwrap();
    assert_eq!(fit.size, whole);
    runner.client_resized(whole, fit, &router.input);
    sync(&client);
    let mut redraw = |client: &mut LivePty, whole| {
        let fit = host
            .fit(whole, &client.screen, false, Instant::now())
            .unwrap();
        assert!(runner.client_resized(whole, fit, &router.input));
        client.resize(fit.size);
        client.draw(panel.as_bytes());
        sync(client);
        fit.size.rows
    };

    // A change to the terminal itself must invalidate the draft.
    router.forward(b"first");
    assert!(router.has_draft());
    let whole = TermSize { rows: 25, ..whole };
    assert_eq!(redraw(&mut client, whole), whole.rows);
    assert!(!router.has_draft());

    router.forward(b"unfinished");
    assert!(router.has_draft());
    rows.ask(vec![below::question("q", &["Yes", "No"])]);
    for open in [true, false] {
        assert_eq!(redraw(&mut client, whole) < whole.rows, open);
        assert!(router.has_draft(), "question open: {open}");
        if open {
            router.forward(b"\x11answer");
            rows.wait(below::PAUSE);
            router.forward(b"\r");
            let given = below::answered(requests.try_recv().ok());
            assert_eq!(given, Some(Given::Text("answer".into())));
            rows.ask(Vec::new());
        }
    }
    assert!(written.text().is_empty());
    rows.wait(below::PAUSE);
    router.forward(b"\x1b");
    client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
    sync(&client);
    assert_eq!(written.text(), "\x1bunfinished");
    assert_eq!(router.enters(), 0);
}

// [queue.changed] Esc can reach the panel before the next word, and a mouse
// report can arrive while the editor is redrawing.
#[test]
fn a_classic_draft_survives_the_return_to_the_editor() {
    for (before, after, pointer) in [
        ("", "next words", ""),
        ("next words", "", "\x1b[<35;10;5M"),
        ("next ", "words", "\x1b[<35;10;5M"),
        ("", "", ""),
    ] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut sync = |client: &LivePty| {
            router
                .classic_panel(
                    client,
                    &ScreenView::read(client),
                    &mut notice,
                    &mut io::sink(),
                )
                .unwrap();
        };
        client.draw(after_turn(100, ASIDE).as_bytes());
        sync(&client);
        router.forward(before.as_bytes());
        router.forward(b"\x1b");
        router.forward(pointer.as_bytes());
        router.forward(after.as_bytes());
        assert_eq!(written.text(), format!("\x1b{pointer}"));
        client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        sync(&client);
        router.forward(b".");
        assert_eq!(written.text(), format!("\x1b{pointer}{before}{after}."));
        assert_eq!(router.enters(), 0);
    }
}

// [queue.changed] Esc can close the panel while the original turn is working.
#[test]
fn a_classic_draft_can_return_before_the_turn_finishes() {
    for frame in [
        vapor_vt::samples::CLAUDE_WORKING,
        vapor_vt::samples::CLAUDE_IDLE,
    ] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut sync = |client: &LivePty| {
            router
                .classic_panel(
                    client,
                    &ScreenView::read(client),
                    &mut notice,
                    &mut io::sink(),
                )
                .unwrap();
        };
        let panel = after_turn(100, ASIDE)
            .replace("✻ Worked for 5s · done 1:30 PM", "✳ Thinking…")
            .replace("⏵⏵ auto mode on", "esc to interrupt")
            .replace(&report("done", ""), &report("working", ""));
        client.draw(panel.as_bytes());
        sync(&client);
        router.forward(b"draft\r");
        assert_eq!(written.text(), "");
        router.forward(b"\x1b");
        client.draw(frame.as_bytes());
        sync(&client);
        assert_eq!(written.text(), "\x1bdraft");
        assert_eq!(router.enters(), 0);
        assert!(router.has_draft());
    }
}

// [queue.changed] A classic redraw need not use synchronized output.
#[test]
fn the_first_rows_of_a_redraw_cannot_discard_a_classic_draft() {
    let idle = vapor_vt::samples::CLAUDE_IDLE;
    let (mut client, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    let mut notice = renewal::SwitchNotice::new();
    let mut sync = |client: &LivePty| {
        router
            .classic_panel(
                client,
                &ScreenView::read(client),
                &mut notice,
                &mut io::sink(),
            )
            .unwrap();
    };
    client.draw(after_turn(100, ASIDE).as_bytes());
    sync(&client);
    router.forward(b"a draft");
    router.forward(b"\x1b");
    let (top, editor) = idle.split_at(idle.find('\n').unwrap() + 1);
    client.draw(top.as_bytes());
    sync(&client);
    assert_eq!(written.text(), "\x1b");
    client.draw(editor.as_bytes());
    sync(&client);
    assert_eq!(written.text(), "\x1ba draft");
}

// [queue.changed] A panel can repaint above the draft before the person presses Esc.
#[test]
fn a_classic_panel_can_redraw_while_holding_the_first_word() {
    let (mut client, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    let mut notice = renewal::SwitchNotice::new();
    let mut sync = |client: &LivePty| {
        router
            .classic_panel(
                client,
                &ScreenView::read(client),
                &mut notice,
                &mut io::sink(),
            )
            .unwrap();
    };
    let panel = after_turn(100, ASIDE);
    client.draw(panel.as_bytes());
    sync(&client);
    router.forward(b"f");
    sync(&client);
    let (top, rest) = panel.split_at(panel.find('\n').unwrap() + 1);
    client.draw(top.as_bytes());
    sync(&client);
    router.forward(b"ix");
    client.draw(rest.as_bytes());
    sync(&client);
    assert_eq!(written.text(), "");
    router.forward(b"\x1b");
    client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
    sync(&client);
    assert_eq!(written.text(), "\x1bfix");
}

// [queue.changed] Neither a long pause nor Enter before seeing the shortcut is a choice.
#[test]
fn a_classic_panel_shortcut_needs_enter_after_the_offer() {
    let several = ASIDE.replace("esc to close", "x to clear history · esc to close");
    let session = MODEL.replace(
        "enter to save",
        "s to use this session only · enter to save",
    );
    for (panel, key, offered) in [
        (ASIDE, "f", true),
        (ASIDE, "c", true),
        (ASIDE, "x", false),
        (&several, "x", true),
        (MODEL, "s", false),
        (&session, "s", true),
        (MODEL, "2", true),
        (MODEL, "9", false),
        (SETTINGS, "f", false),
    ] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        client.draw(after_turn(100, panel).as_bytes());
        let mut sync = || {
            let mut host = Vec::new();
            router
                .classic_panel(&client, &ScreenView::read(&client), &mut notice, &mut host)
                .unwrap();
            String::from_utf8(host).unwrap()
        };
        sync();
        router.forward(format!("{key}\r").as_bytes());
        sync();
        assert_eq!(written.text(), "");
        router.forward(b"\x15");
        router.forward(key.as_bytes());
        let hint = sync();
        assert_eq!(
            hint.contains(&format!("Enter uses {key}")),
            offered,
            "{hint:?}"
        );
        for _ in 0..4 {
            sync();
        }
        assert_eq!(written.text(), "");
        router.forward(b"\r");
        sync();
        assert_eq!(written.text(), if offered { key } else { "" });
        assert_eq!(router.enters(), 0);
    }
}

#[test]
fn a_classic_panel_keeps_a_slow_word_and_cancels_a_stale_shortcut() {
    for changed in [false, true] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut sync = |client: &LivePty| {
            router
                .classic_panel(
                    client,
                    &ScreenView::read(client),
                    &mut notice,
                    &mut io::sink(),
                )
                .unwrap();
        };
        client.draw(after_turn(100, ASIDE).as_bytes());
        sync(&client);
        router.forward(b"f");
        sync(&client);
        if changed {
            router.forward(b"\r");
            client.draw(after_turn(100, SETTINGS).as_bytes());
        } else {
            router.forward(b"ix this\r");
        }
        sync(&client);
        assert_eq!(written.text(), "");
        router.forward(b"\x1b");
        // Claude Code can erase the panel and redraw its editor in separate reads.
        client.draw(b"\x1b[6;1H\x1b[J");
        sync(&client);
        client.draw(b"\x1b[2J\x1b[H");
        sync(&client);
        assert_eq!(written.text(), "\x1b");
        client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        sync(&client);
        assert_eq!(
            written.text(),
            if changed { "\x1b" } else { "\x1bfix this" }
        );
    }
}

// [queue.changed] Neither a different client nor a different dialog gets a pending draft.
#[test]
fn a_classic_draft_needs_the_same_editor_after_escape() {
    for interruption in ["dialog", "client", "turn", "resize", "split", "malformed"] {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut sync = |pty: &LivePty| {
            let view = ScreenView::read(pty);
            router
                .classic_panel(pty, &view, &mut notice, &mut io::sink())
                .unwrap();
        };
        client.draw(b"\x1b[?2004h");
        client.draw(after_turn(100, ASIDE).as_bytes());
        sync(&client);
        let word = if interruption == "malformed" {
            b"\xff".as_slice()
        } else {
            "文".as_bytes()
        };
        for chunk in [&b"\x1b[20"[..], b"0~", word, b"\x1b[2", b"01~"] {
            router.forward_observed(router.input.observe(chunk));
        }
        router.forward(b"\x1b");
        sync(&client);
        match interruption {
            "dialog" => client.draw(held("", DIALOG, SERVER).as_bytes()),
            "client" => client.started += Duration::from_secs(1),
            "turn" => client.draw(report("working", "").as_bytes()),
            "resize" => client.screen.resize(20, 80),
            "split" => client.draw(b"\x1b[?2026h"),
            _ => {}
        }
        sync(&client);
        assert_eq!(written.text(), "\x1b", "{interruption}");
        client.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        sync(&client);
        assert_eq!(written.text(), "\x1b", "{interruption}");
        if interruption == "split" {
            client.draw(b"\x1b[?2026l");
            sync(&client);
            assert_eq!(written.text(), "\x1b\x1b[200~文\x1b[201~");
        }
    }
}

// [queue.changed] One read can replace a dialog before the next poll.
#[test]
fn a_dialog_and_an_editor_in_one_read_cancel_the_classic_draft() {
    for prefix in ["", "\x1b[2J\x1b[H⏺ Done.\r\n", "\x1b[?2026h"] {
        let (mut client, _reader, written, pace) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut notice = renewal::SwitchNotice::new();
        let mut approver = Approver::new(
            crate::approvals::ApprovalMode::Off,
            SessionId("s".into()),
            pace,
        );
        let mut turns = LimitTurns::default();
        client.draw(after_turn(100, ASIDE).as_bytes());
        let view = ScreenView::read(&client);
        router
            .classic_panel(&client, &view, &mut notice, &mut io::sink())
            .unwrap();
        router.forward(b"hold this");
        router.forward(b"\x1b");
        if !prefix.is_empty() {
            client.draw(prefix.as_bytes());
            router
                .classic_panel(
                    &client,
                    &ScreenView::read(&client),
                    &mut notice,
                    &mut io::sink(),
                )
                .unwrap();
        }
        let view = ScreenView::read(&client);
        turns.observe_screen(router.typing(), &view, &client, false);
        let mut frames = held("", DIALOG, SERVER);
        if prefix == "\x1b[?2026h" {
            frames.push_str("\x1b[?2026l");
        }
        frames.push_str(vapor_vt::samples::CLAUDE_IDLE);
        client.reads.fetch_add(1, Ordering::Release);
        turns.absorb_output(&mut client, frames.as_bytes(), false, &mut approver);
        let view = ScreenView::read(&client);
        assert!(view.at_empty_prompt);
        router
            .classic_panel(&client, &view, &mut notice, &mut io::sink())
            .unwrap();
        router.forward(b"\x1b");
        router
            .classic_panel(&client, &view, &mut notice, &mut io::sink())
            .unwrap();
        assert_eq!(written.text(), "\x1b\x1b", "{prefix:?}");
        assert!(!router.has_draft());
    }
}

#[test]
fn a_classic_panel_with_its_own_text_field_keeps_every_key() {
    let settings = SETTINGS.replace(
        "←/→ to switch · esc to close",
        "↓ to navigate · ↑ to switch tabs · esc to go back",
    );
    let (mut client, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    client.draw(after_turn(100, &settings).as_bytes());
    let view = ScreenView::read(&client);
    assert!(!view.at_empty_prompt);
    router
        .classic_panel(
            &client,
            &view,
            &mut renewal::SwitchNotice::new(),
            &mut io::sink(),
        )
        .unwrap();
    router.forward(b"/model\r");
    assert_eq!(written.text(), "/model\r");
}

/// What scrolled off can belong to a dialog that is long gone.
#[test]
fn an_old_title_is_no_name_for_the_next_menu() {
    let menu = "  ❯ 1. Default\r\n    2. Sample\r\n\r\n  enter to save · esc to cancel";
    let old = shown(&tall("Settings Error", 30));
    for next in [
        // The other screen has nothing above it.
        format!("\x1b[?1049h\x1b[2J\x1b[H{menu}"),
        format!("\r\n\r\n⏺ Done.\r\n\r\n{menu}"),
    ] {
        let mut session = Session::new();
        let told = session.shows(&(old.clone() + &next + &report("blocked", "dialog open")));
        let choices = waits(AttentionKind::Permission, vapor_proto::CLIENT_CHOICES);
        assert_eq!(told, Vec::from_iter(choices), "{next}");
    }
}

/// An agent beside the turn has a question of its own. Its words say more than a panel's title.
// [queue.unsure]
#[test]
fn a_panel_hides_no_question_with_words() {
    let which = waits(AttentionKind::Question, "Which build?");
    let asks = report("blocked:kind=question:id=worker/1", "Which build?");
    for (frame, title) in [
        (panel(WAITS), CLOSE_IT),
        (held(WAITS, PANEL, MODEL), &close("Select model")),
        (
            held("", DIALOG, SERVER),
            "New MCP server found in this project: sample",
        ),
    ] {
        let mut session = Session::new();
        let both = frame.clone() + &report("blocked", "dialog open") + &asks;
        assert_eq!(
            session.shows(&both),
            Vec::from_iter(which.clone()),
            "{frame}"
        );
        let told = session.shows("\x1b]7501;state=clear:id=worker/1\x07");
        let expected = waits(AttentionKind::Question, title);
        assert_eq!(told, Vec::from_iter(expected), "{frame}");
    }
}

/// Vapor's hook holds a question for some minutes. Then Claude Code asks it in the pane, where it
/// can wait for hours.
// [queue.unsure]
#[test]
fn a_question_on_the_screen_keeps_its_own_words() {
    let asks = |words: &str| {
        let choices = "  ❯ 1. Old\n       Use the old one\n    2. New\n       Use the new one\n    3. Type something else";
        let keys = "  ↑/↓ to navigate · enter to select · esc to cancel";
        let below = format!("  Ask · Sample\n\n  {words}\n\n{choices}\n\n{keys}");
        held("", DIALOG, &below)
    };
    let (parser, folder) = ("Which parser should stay?", "Which folder is the sample?");
    let (old, new) = (&format!("answer: {parser} (Old · New)"), folder);
    let named = &report("blocked:kind=question", old);
    let title = base64::engine::general_purpose::STANDARD.encode(new);
    let mut session = Session::new();
    for (frame, expected) in [
        // A panel can be over it. Its words are the same once the panel is closed.
        (panel("") + named, Some(&**old)),
        (asks(parser), None),
        (
            asks(folder) + &report(&format!("blocked:title={title}"), "dialog open"),
            Some(new),
        ),
        (
            asks(parser) + &report("blocked", "dialog open"),
            Some(vapor_proto::CLIENT_QUESTION),
        ),
        (
            asks(parser) + &report("blocked:kind=question", "Is token=fixture-value old?"),
            Some("Is token=[redacted] old?"),
        ),
        // The client says what it asks next before it draws that.
        (
            asks(parser) + &report("blocked:kind=permission", "approve Bash: make"),
            Some(vapor_proto::CLIENT_QUESTION),
        ),
        // Of two questions, the one with words counts.
        (
            asks(parser)
                + &report("blocked", "dialog open")
                + &report("blocked:kind=question:id=worker/1", old),
            Some(old),
        ),
        (
            asks(parser) + &report("blocked:kind=question", ""),
            Some(vapor_proto::CLIENT_QUESTION),
        ),
        (
            asks(folder) + &report("blocked:kind=question", folder),
            Some(new),
        ),
        // Claude Code says no more about a question that is too long for its report.
        (
            asks(folder) + &report("blocked:kind=question", "input needed"),
            Some(vapor_proto::CLIENT_QUESTION),
        ),
    ] {
        let expected = expected.and_then(|words| waits(AttentionKind::Question, words));
        assert_eq!(session.shows(&frame), Vec::from_iter(expected), "{frame}");
    }
    // The person can answer it although Vapor has text that it couldn't send, or doesn't know yet
    // that the approval before it is over.
    let refused = PromptDelivery::Refused(TypedTextRefused::Control).blocked("fixture", false);
    for (blocked, approval) in [(refused, None), (None, Some(ApprovalNotice::Reviewing))] {
        let mut session = Session::new();
        session.pty.blocked_handoff = blocked;
        session.approval = approval;
        let expected = waits(AttentionKind::Question, old);
        let told = session.shows(&(asks(parser) + named));
        assert_eq!(told, Vec::from_iter(expected), "{approval:?}");
        assert!(session.written.text().is_empty());
    }
}

/// Vapor answers this question itself once it can read it. The title is all that a wrong picture
/// leaves of it here, so the client has to draw it again.
#[test]
fn a_question_that_lost_a_row_is_drawn_again() {
    let lost = vapor_vt::samples::CLAUDE_ACCOUNT_COPY_CONFIRM.replace("    Continue\r\n", "");
    let unnamed = &report("blocked", "dialog open");
    for (frame, title, again) in [
        (&lost, "Copy this session to user@example.com?", true),
        (&held("", PANEL, MODEL), "Select model", true),
        (
            &held("", DIALOG, SERVER),
            "New MCP server found in this project: sample",
            true,
        ),
        // These pictures say why the client waits.
        (&held("", PANEL, SETTINGS), &close("Settings"), false),
        (&held(WAITS, PANEL, MODEL), &close("Select model"), false),
    ] {
        let mut session = Session::new();
        let told = session.shows(&(frame.clone() + unnamed));
        let expected = waits(AttentionKind::Question, title);
        assert_eq!(told, Vec::from_iter(expected), "{frame}");
        assert_eq!(session.doubts(), again, "{frame}");
    }
}

/// For some seconds after Ctrl+U the rule offers the person their text back.
// [queue.unsure]
#[test]
fn a_panel_keeps_its_name_while_its_rule_has_words() {
    let offers = format!("{} ctrl+y to paste deleted text ▔\n", PANEL.repeat(69));
    let unnamed = &report("blocked", "dialog open");
    for (frame, title) in [
        (held(WAITS, PANEL, SETTINGS), close("Settings")),
        (held("", PANEL, SETTINGS), close("Settings")),
        (held(WAITS, PANEL, MODEL), close("Select model")),
        (held("", PANEL, MODEL), "Select model".to_owned()),
        (panel(WAITS), CLOSE_IT.to_owned()),
    ] {
        let rule = PANEL.repeat(100) + "\r\n";
        let frame = frame.replace(&rule, &offers.replace('\n', "\r\n"));
        assert!(frame.contains("ctrl+y"), "{frame}");
        let mut session = Session::new();
        let told = session.shows(&(frame.clone() + unnamed));
        let expected = waits(AttentionKind::Question, &title);
        assert_eq!(told, Vec::from_iter(expected), "{frame}");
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
