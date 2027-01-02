// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Real screen reads and synthetic clients for handoff and input races.

use super::*;

// [sessions.reopen] An ID can arrive before a turn. Codex can also
// close its verified writer before the background sampler reports the ID.
#[test]
fn a_fresh_client_has_to_save_its_own_turn_before_reopening() {
    use ProviderKind::{Antigravity, Claude, Codex};
    let id = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
    let cwd = "/work";
    for (provider, path, request) in [
        (
            Claude,
            format!("projects/-work/{id}.jsonl"),
            r#"{"type":"user","message":{"role":"user","content":"Finish the export."}}"#,
        ),
        (
            Codex,
            format!("sessions/2026/12/22/rollout-2026-12-22T00-00-00-{id}.jsonl"),
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"Finish the export."}}"#,
        ),
        (
            Antigravity,
            format!("brain/{id}/.system_generated/logs/transcript_full.jsonl"),
            r#"{"type":"USER_INPUT","status":"DONE","source":"USER","created_at":"2026-01-02T10:00:00Z","content":"Finish the export."}"#,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().canonicalize().unwrap();
        let file = profile.join(&path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let header = serde_json::json!({"type":"session_meta","payload":{"id":id,"source":"cli"}});
        std::fs::write(&file, format!("{header}\n")).unwrap();
        let (mut active, _tx, _, _) = idle_handoff_client();
        active.provider = provider;
        active.account.provider = provider;
        active.native_id = (provider != Codex).then(|| id.to_owned());
        active.waiting_for_record = true;
        let mut reader = FailureReader::new(&active, cwd);
        reader.config_dir = Some(profile.clone());
        reader.agy_brain = Some(profile.join("brain"));
        if provider == Codex {
            reader.last_verified_codex = Some(file.clone());
        }
        let (tx, rx) = mpsc::channel();
        let runner = PtySessionRunner::new(
            RunnerConfig::new(provider, cwd),
            LocalPoolStore::in_memory(),
        )
        .with_spawn_callback(move |_, _, _, native| tx.send(native.unwrap().to_owned()).unwrap());
        runner.register_saved_turn(&mut active, &reader);
        assert!(active.saved_id().is_none());
        assert!(rx.try_recv().is_err());
        if provider == Codex {
            // The heartbeat first names the writer between the header
            // and the final write. The client exits without another scan.
            active.native_id = Some(id.to_owned());
            reader.set_native_id(Some(id));
            assert_eq!(reader.closed_codex_path().as_ref(), Some(&file));
        }
        std::fs::write(&file, format!("{header}\n{request}\n")).unwrap();
        runner.register_saved_turn(&mut active, &reader);
        runner.register_saved_turn(&mut active, &reader);
        assert_eq!(active.saved_id(), Some(id), "{provider:?}");
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [id]);
        if provider == Codex {
            reader.set_native_id(Some("1f8e6c1a-bbbb-4bbb-8ccc-0123456789ab"));
            assert!(reader.closed_codex_path().is_none());
        }
    }
}

#[test]
#[ignore = "waits for the editor to settle before each of 12 pastes (scripts/long-tests.sh)"]
fn a_changed_codex_prefix_cannot_authorize_a_later_matching_draft() {
    let prompt = "You are continuing an active session with a pending request";
    let idle = vapor_vt::samples::CODEX_IDLE;
    let draft = |text: &str| idle.replace("Ask Codex to do anything", text);
    let prefix = draft("You are continuing");
    let full = draft(prompt);
    for conflict in [
        idle.to_owned(),
        draft("You are"),
        draft("Another draft"),
        vapor_vt::samples::CODEX_WORKING.to_owned(),
        vapor_vt::samples::CODEX_FOLDER_QUESTION.to_owned(),
        vapor_vt::samples::CODEX_USAGE_LIMIT.to_owned(),
    ] {
        for separate_reads in [true, false] {
            let (mut pty, tx, written, pace) = idle_handoff_client();
            pty.provider = ProviderKind::Codex;
            pty.draw(idle.as_bytes());
            let queued = Cell::new(false);
            let outcome = pty
                .deliver_prompt(prompt, &mut Vec::new(), &pace, false, || {
                    if !written.text().is_empty() && !queued.replace(true) {
                        let frames = [&prefix, &conflict, &full];
                        if separate_reads {
                            for frame in frames {
                                tx.send(PtyEvent::Output(frame.as_bytes().to_vec()))
                                    .unwrap();
                            }
                        } else {
                            tx.send(PtyEvent::Output(
                                format!("{prefix}{conflict}{full}").into_bytes(),
                            ))
                            .unwrap();
                        }
                    }
                    false
                })
                .unwrap();
            assert!(queued.get(), "{outcome:?}");
            assert_eq!(written.text(), prompt, "{outcome:?} {conflict:?}");
            assert_eq!(pty.enters_written.get(), 0);
        }
    }
}

#[test]
fn startup_exit_after_work_or_a_question_is_not_a_failed_launch() {
    use vapor_vt::samples::{CLAUDE_FOLDER_QUESTION, CLAUDE_LIMIT_MENU, CLAUDE_WORKING};
    const IDLE: &str = "\x1b]7501;state=idle:app=claude-code\x07";
    const START: &str = "\x1b[2J\x1b[HStarting";
    for (previous, last, retry) in [
        ("", START, true),
        ("", "", true),
        ("\x1b[2J\x1b[H", "Starting…\r\n", true),
        ("\x1b[1mRunning", "\x1b[0m startup...\r\n", true),
        ("", "\x1b[?2026hWorking", false),
        ("", "\x1b]7501;state=working", false),
        (CLAUDE_WORKING, START, false),
        (CLAUDE_FOLDER_QUESTION, START, false),
        (CLAUDE_LIMIT_MENU, START, false),
        (MODEL_CHANGE, START, false),
        ("Hold the release", "\rStarting         ", false),
        ("Approved?", "\x1b[2KStarting", false),
        ("Keep this draft", "\x1bcStarting", false),
        ("Working", "\r\n".repeat(24).as_str(), false),
        ("\x1b]7501;state=working:app=claude-code\x07", IDLE, false),
        (
            "\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07",
            IDLE,
            false,
        ),
    ] {
        let bytes = format!("{previous}{last}");
        // The kernel can coalesce both frames or split a clear or a status
        // report. Neither the terminal nor a native idle report undoes work.
        for split in [
            0,
            previous.len(),
            previous.len().saturating_sub(1),
            previous.len() + 1,
        ] {
            let (mut pty, reader, written, _) = idle_handoff_client();
            pty.screen = VtScreen::new(24, 100, SCREEN_SCROLLBACK);
            let (a, b) = bytes.as_bytes().split_at(split.min(bytes.len()));
            for part in [a, b].into_iter().filter(|part| !part.is_empty()) {
                reader.send(PtyEvent::Output(part.to_vec())).unwrap();
            }
            reader.send(PtyEvent::Eof).unwrap();
            let result = wait_for_replacement_admission(
                &mut pty,
                Duration::from_secs(1),
                &SessionApproval::new(false),
                FolderAnswerer::finished(Instant::now()),
                |_, _| true,
            );
            assert_eq!(
                matches!(result, AdmissionResult::Exited),
                retry,
                "{previous:?} + {last:?}, split {split}"
            );
            assert!(written.0.lock().unwrap().is_empty());
        }
    }
}

/// `main` as Codex draws it beside an answered side chat, on 24 rows of 100 columns.
fn beside_a_side_chat(main: &str) -> String {
    let mut screen = VtScreen::new(24, 63, 0);
    screen.feed(main.as_bytes());
    let mut main = screen.visible_lines();
    main.truncate(main.iter().rposition(|row| !row.is_empty()).unwrap() + 1);
    let side = ["›", "", "  GPT-6.2-Astra high · ~/work", ""].map(String::from);
    let row = |chat: &[String], row: usize| {
        let row = (row + chat.len()).checked_sub(24);
        row.map_or(String::new(), |row| chat[row].clone())
    };
    let rows: Vec<String> = (0..24)
        .map(|n| format!("{:63}│{}", row(&main, n), row(&side, n)))
        .collect();
    format!("\x1b[2J\x1b[H{}", rows.join("\r\n"))
}

#[test]
fn only_an_advertised_approval_key_can_leave_the_editor_after_confirmed_work() {
    let (mut pty, _reader, _written, _) = idle_handoff_client();
    let (provider, menu, work, _) = approval_screens()[1];
    pty.provider = provider;
    let start = Instant::now();
    let mut input =
        |menu: &str, prior: &[u8], key: &[u8], later: &[u8], answered: bool, work: &str| {
            let router = InputRouter::new(Arc::clone(&pty.writer));
            let mut turns = LimitTurns::default();
            router.forward(prior);
            turns.observe(router.typing(), || false);
            pty.draw(menu.as_bytes());
            let view = ScreenView::read(&pty);
            assert!(matches!(
                pty.approval_frame(&view, start),
                ApprovalFrame::Visible(..)
            ));
            router.forward(key);
            assert!(!turns.observe_screen(router.typing(), &view, &pty, answered));
            pty.draw(work.as_bytes());
            let view = ScreenView::read(&pty);
            let frame = pty.approval_frame(&view, start);
            assert!(matches!(frame, ApprovalFrame::SettlingProgress(_)));
            turns.finish_approval(frame, &view, &router, &pty, start);
            assert!(router.has_draft(), "the first redraw cannot release a key");
            router.forward(later);
            let frame = pty.approval_frame(&view, start + APPROVAL_REDRAW_SETTLE);
            assert!(matches!(frame, ApprovalFrame::Progress));
            turns.finish_approval(frame, &view, &router, &pty, start + APPROVAL_REDRAW_SETTLE);
            router
        };
    let wrapped = menu.replace(
        "  2. No,",
        "  2. Yes, and don't ask again for commands that start with\r\n     `cargo test` (p)\r\n  3. No,",
    );
    let router = input(&wrapped, b"", b"p", b"", false, work);
    assert!(!router.has_draft(), "shortcut on a continuation row");
    router.forward(b"/new\r");
    assert_eq!(router.conversation_resets(provider), 1);
    let quoted = wrapped.replace("with\r\n", "with (x)\r\n");
    assert!(input(&quoted, b"", b"x", b"", false, work).has_draft());
    for key in [
        b"x".as_slice(),
        b"p",
        b"yy",
        b"\x15y",
        b"\x1b[200~y\x1b[201~",
    ] {
        assert!(
            input(menu, b"", key, b"", false, work).has_draft(),
            "{key:?}"
        );
    }
    assert!(input(menu, b"draft", b"y", b"", false, work).has_draft());
    assert!(input(menu, b"", b"y", b"next draft", false, work).has_draft());
    assert!(input(menu, b"", b"y", b"", true, work).has_draft());
    let occupied = work.replace("Ask Codex to do anything", "y");
    assert!(input(menu, b"", b"y", b"", false, &occupied).has_draft());
    // Beside another chat, each choice's row goes on with that chat.
    let (split, working) = (beside_a_side_chat(menu), beside_a_side_chat(work));
    assert!(!input(&split, b"", b"y", b"", false, &working).has_draft());
    assert!(input(&split, b"", b"x", b"", false, &working).has_draft());
    let router = input(menu, b"", b"y", b"\x1b[I", false, work);
    assert!(!router.has_draft());
    assert_eq!(router.enters(), 0);
    router.forward(b"/new\r");
    assert_eq!(router.conversation_resets(provider), 1);
}

#[test]
fn a_refusal_can_replace_work_before_the_approval_reread() {
    use vapor_vt::samples::{CODEX_RATE_WARNING, CODEX_USAGE_LIMIT};
    let (provider, menu, work, _) = approval_screens()[1];
    let draft = CODEX_USAGE_LIMIT.replace("Ask Codex to do anything", "y");
    let replay = |progress: &str, refusal: &str, later: &[u8], queued: bool| {
        let (mut pty, _reader, _written, _) = idle_handoff_client();
        pty.provider = provider;
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let mut turns = LimitTurns::default();
        let mut approver = Approver::new(
            crate::approvals::ApprovalMode::Off,
            SessionId("s".into()),
            Pace::default(),
        );
        let start = Instant::now();
        pty.draw(menu.as_bytes());
        let mut view = ScreenView::read(&pty);
        assert!(matches!(
            pty.approval_frame(&view, start),
            ApprovalFrame::Visible(..)
        ));
        router.forward(b"y");
        let mut now = start;
        let chunks = [progress, refusal].into_iter().filter(|s| !s.is_empty());
        if queued {
            pty.reads
                .fetch_add(chunks.clone().count() as u64, Ordering::Release);
        }
        for text in chunks {
            now += APPROVAL_REDRAW_SETTLE / 2;
            turns.observe_screen(router.typing(), &view, &pty, false);
            if !queued {
                pty.reads.fetch_add(1, Ordering::Release);
            }
            turns.absorb_output(&mut pty, text.as_bytes(), false, &mut approver);
            view = ScreenView::read(&pty);
            let frame = pty.approval_frame(&view, now);
            turns.finish_approval(frame, &view, &router, &pty, now);
            assert!(router.has_draft(), "a first read cannot release the key");
        }
        let early = now + APPROVAL_REDRAW_SETTLE / 2;
        let frame = pty.approval_frame(&view, early);
        turns.finish_approval(frame, &view, &router, &pty, early);
        assert!(router.has_draft(), "a new notice must settle independently");
        router.forward(later);
        now += APPROVAL_REDRAW_SETTLE;
        let frame = pty.approval_frame(&view, now);
        turns.finish_approval(frame, &view, &router, &pty, now);
        router.has_draft()
    };
    let check =
        |progress: &str, refusal: &str, later: &[u8]| replay(progress, refusal, later, false);
    assert!(!check(work, CODEX_USAGE_LIMIT, b""));
    assert!(!check("", &format!("{work}{CODEX_USAGE_LIMIT}"), b""));
    let changed = CODEX_USAGE_LIMIT.replace("3:13", "4:30");
    assert!(!check(CODEX_USAGE_LIMIT, &changed, b""));
    let (top, footer) = CODEX_USAGE_LIMIT.split_at(CODEX_USAGE_LIMIT.find("  GPT").unwrap());
    assert!(!check(top, footer, b""));
    assert!(check("", top, b""));
    for remaining in ["Codex to do anything", "-Astra high"] {
        let (first, last) = CODEX_USAGE_LIMIT.split_at(CODEX_USAGE_LIMIT.find(remaining).unwrap());
        assert!(!check(first, last, b""), "split before {remaining}");
    }
    assert!(check(work, CODEX_USAGE_LIMIT, b"next draft"));
    assert!(check(work, &draft, b""));
    assert!(check(&draft, CODEX_USAGE_LIMIT, b""));
    for repaint in [
        "\x1b[3;1H\x1b[2K› Ask Codex to do anything",
        "\x1b[3;3HAsk Codex to do anything",
        "\x1b[3;3fAsk Codex to do anything",
        "\x1b[3d\x1b[3GAsk Codex to do anything",
    ] {
        assert!(check(&draft, repaint, b""));
        assert!(check("", &format!("{draft}{repaint}"), b""), "{repaint:?}");
    }
    let row = draft.split_once("\r\n\r\n  GPT").unwrap().0;
    for repaint in [
        "\x08Ask Codex to do anything",
        "\r› Ask Codex to do anything",
    ] {
        let combined = format!("{row}{repaint}\r\n\r\n{footer}");
        assert!(check("", &combined, b""), "{repaint:?}");
    }
    let busy = work.replace("Ask Codex to do anything", "y");
    assert!(check(&busy, CODEX_USAGE_LIMIT, b""));
    let hidden = format!("\x1b[?2026h{busy}");
    assert!(!check(
        &hidden,
        &format!("{CODEX_USAGE_LIMIT}\x1b[?2026l"),
        b""
    ));
    assert!(check(&hidden, &format!("{draft}\x1b[?2026l"), b""));
    assert!(check(work, CODEX_RATE_WARNING, b""));
    let picker =
        CODEX_RATE_WARNING.replace("• Results available.", "■ You’ve hit your usage limit.");
    assert!(check(&picker, CODEX_USAGE_LIMIT, b""));
    assert!(!replay(work, CODEX_USAGE_LIMIT, b"", true));
    assert!(!replay(menu, CODEX_USAGE_LIMIT, b"", true));
    // A menu can be repainted one row at a time. The first choice
    // looks like a dialog before enough has arrived to read the request.
    for split in [
        "1. Yes",
        "Yes, proceed",
        "  2. No,",
        " (esc)",
        "Press enter",
    ] {
        let (first, rest) = menu.split_at(menu.find(split).unwrap());
        let completed = format!("{rest}{CODEX_USAGE_LIMIT}");
        for queued in [true, false] {
            assert!(!replay(first, &completed, b"", queued), "{split} {queued}");
        }
    }
    let (first, rest) = menu.split_at(menu.find("  2. No,").unwrap());
    let repaint = format!("{first}\x1b[2K{rest}");
    assert!(!replay(&repaint, CODEX_USAGE_LIMIT, b"", true));
    assert!(replay(first, CODEX_USAGE_LIMIT, b"", true));
    for prior in [
        first.replace("cargo test", "cargo clean"),
        picker.clone(),
        draft.clone(),
    ] {
        assert!(replay(
            &prior,
            &format!("{menu}{CODEX_USAGE_LIMIT}"),
            b"",
            true
        ));
    }
    let changed_menu = menu.replace("cargo test", "cargo check");
    let clipped = draft.split_once("  GPT").unwrap().0;
    for conflict in [&picker, &draft, &busy, &changed_menu, clipped] {
        let completed = format!("\x1b[?2026h{conflict}\x1b[?2026l");
        for prior in [conflict, completed.as_str()] {
            assert!(
                replay(prior, CODEX_USAGE_LIMIT, b"", true),
                "queued {prior:?}"
            );
            let combined = format!("{prior}{CODEX_USAGE_LIMIT}");
            assert!(check("", &combined, b""), "combined {prior:?}");
        }
    }
}

#[test]
fn only_a_flushed_submission_advances_the_limit_menu_boundary() {
    let router = InputRouter::new(Arc::new(Mutex::new(Box::new(std::io::sink()))));
    let old = router.typing();
    let mut turns = LimitTurns::default();
    assert_eq!(turns.first(old, Some(0)), 0);
    router.forward(b"run checks");
    assert!(!turns.observe(router.typing(), || true));
    router.forward(b"\r");
    let sent = router.typing();
    assert!(turns.observe(sent, || true));
    assert_eq!(turns.first(sent, Some(0)), 2);
    assert_eq!(turns.first(old, Some(0)), 0);
    assert!(!old.current());
    router.forward(b"\x1b[B");
    assert!(!turns.observe(router.typing(), || true));
    assert!(!sent.current());
    router.set_at_limit(true);
    router.forward(b"2\r");
    assert!(!turns.observe(router.typing(), || true));
    router.set_at_limit(false);
    router.forward(b"fix\r\x1b[B");
    assert!(!turns.observe(router.typing(), || true));
    router.forward(b"one more\r");
    assert!(turns.observe(router.typing(), || true));
    assert_eq!(turns.first(router.typing(), Some(0)), 6);
}

#[test]
fn a_menu_selection_cannot_become_a_request_when_the_editor_reappears() {
    for split in 0..=2 {
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(std::io::sink()))));
        let mut turns = LimitTurns::default();
        assert_eq!(turns.first(router.typing(), Some(0)), 0);
        for part in [&b"2\r"[..split], &b"2\r"[split..]] {
            router.forward(part);
            assert!(!turns.observe(router.typing(), || false));
        }
        assert!(!turns.observe(router.typing(), || true));
        assert_eq!(turns.first(router.typing(), Some(0)), 0);
        let pending = router.input.observe(b"3\r");
        assert!(!turns.observe(router.typing(), || false));
        router.forward_observed(pending);
        assert!(!turns.observe(router.typing(), || true));
        router.forward(b"2\r");
        assert!(turns.observe(router.typing(), || true));
    }
}

#[test]
fn a_failed_write_never_counts_as_a_submission_for_limit_navigation() {
    struct Refuse;
    impl Write for Refuse {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let router = InputRouter::new(Arc::new(Mutex::new(Box::new(Refuse))));
    router.forward(b"run checks\r");
    assert!(!LimitTurns::default().observe(router.typing(), || true));
    assert!(!router.typing().current());
}

#[test]
fn picker_settle_excludes_gaps_and_preserves_navigation_through_a_split_frame() {
    let start = Instant::now();
    let mut pending = None;
    let mut read = |at, state, input| {
        let view = ScreenView {
            classification: ScreenClassification::Codex(state),
            ..ScreenView::default()
        };
        WarningSelection::observe(
            &mut pending,
            &view,
            input,
            start + Duration::from_millis(at),
        )
    };
    use CodexState::{EmptyInputBox, RateLimitWarning, Unknown};
    assert_eq!(read(0, RateLimitWarning, 7), Some((7, Duration::ZERO)));
    assert_eq!(read(90, Unknown, 7), None);
    assert_eq!(read(180, Unknown, 8), None);
    assert_eq!(
        read(210, RateLimitWarning, 8),
        Some((7, Duration::from_millis(90)))
    );
    assert_eq!(
        read(310, RateLimitWarning, 8),
        Some((7, Duration::from_millis(190)))
    );
    assert_eq!(read(350, Unknown, 8), None);
    assert_eq!(read(690, RateLimitWarning, 8), Some((8, Duration::ZERO)));
    assert_eq!(read(720, EmptyInputBox, 8), None);
    assert_eq!(read(740, RateLimitWarning, 9), Some((9, Duration::ZERO)));
}

#[test]
fn a_person_who_types_before_the_writer_lock_cancels_the_handoff_enter() {
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    let target = Arc::clone(&pty.writer);
    let seen = std::cell::Cell::new(false);
    let outcome = pty
        .deliver_prompt(
            "Resume the guide check",
            &mut Vec::new(),
            &pace,
            false,
            || {
                // Simulate a person getting their text to the PTY just before Vapor
                // takes the writer lock. An input check outside that lock misses it.
                if !written.text().is_empty() && target.try_lock().is_err() {
                    seen.set(true);
                }
                seen.get()
            },
        )
        .unwrap();
    assert_eq!(pty.enters_written.get(), 0);
    assert_eq!(outcome, PromptDelivery::PersonTook { typed: true });
}

#[test]
fn the_echo_must_be_in_the_focused_main_editor() {
    let (mut pty, _tx, _out, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    for (main, side, matches) in [
        ("» Check the guide", "›", true),
        ("› Check the guide", "›", true),
        ("›", "» Check the guide", false),
        ("› Check the guide", "» Ask a follow-up question", false),
        ("» Check the guide", "› Someone else's draft", false),
        ("» Check the guide", "› 1. Yes, proceed (y)", false),
        ("» Changed the guide", "›", false),
    ] {
        let footer = "  GPT-6.2-Astra high · ~/work";
        let mut frame = String::from("\x1b[2J\x1b[H");
        for (left, right) in [
            ("• Done.", "• Done."),
            ("", ""),
            (main, side),
            ("", ""),
            (footer, footer),
        ] {
            frame.push_str(&format!("{left:44}│{right}\r\n"));
        }
        pty.draw(frame.as_bytes());
        assert_eq!(
            pty.shows_prompt("Check the guide"),
            matches,
            "{main} / {side}"
        );
    }
}

#[test]
fn the_echo_cannot_join_or_split_words_inside_a_row() {
    let (mut pty, _tx, _out, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    for (editor, matches) in [
        ("Check the guide", true),
        ("Check  the guide", true),
        ("Check the\r\n  guide", true),
        ("Check the gui\r\n  de", true),
        ("Checkthe guide", false),
        ("Check the gui de", false),
        ("Check the gu", false),
    ] {
        let frame = format!("\x1b[2J\x1b[H› {editor}\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n");
        pty.draw(frame.as_bytes());
        assert_eq!(pty.shows_prompt("Check the guide"), matches, "{editor}");
    }
}

// [limit.other-client] [limit.safe]
#[test]
fn the_private_codex_editor_never_gets_enter_or_an_unbracketed_line() {
    for case in ["silent", "input", "disabled", "changed", "shown"] {
        let (mut pty, tx, written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.modes.bracketed_paste = true;
        pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());
        let line = "Check the guide";
        if case == "disabled" {
            tx.send(PtyEvent::Output(b"\x1b[?2004l".to_vec())).unwrap();
        }
        let sent = std::cell::Cell::new(false);
        let ready = pty
            .prepare_handoff(line, &pace, || {
                if written.text().is_empty() {
                    return false;
                }
                if !sent.replace(true) && case != "silent" {
                    // A 164-column welcome redraw can break a PTY read
                    // between "Ask Cod" and the rest of the placeholder.
                    if case == "shown" {
                        for part in [
                            "\x1b[2J\x1b[H› Ask Cod",
                            "ex to do anything\r\n\r\n  GPT-6.3 Astra max · ~/work\r\n",
                        ] {
                            tx.send(PtyEvent::Output(part.as_bytes().to_vec())).unwrap();
                        }
                    }
                    let draft = if case == "changed" {
                        "Check the budget"
                    } else {
                        line
                    };
                    tx.send(PtyEvent::Output(
                        format!("\x1b[2J\x1b[H>_ OpenAI Codex\r\n\r\n\r\n› {draft}\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n")
                            .into_bytes(),
                    ))
                    .unwrap();
                    if case == "changed" {
                        // A restored echo must not erase a real conflict.
                        tx.send(PtyEvent::Output(
                            format!(
                                "\x1b[2J\x1b[H› {line}\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n"
                            )
                            .into_bytes(),
                        ))
                        .unwrap();
                    }
                }
                case == "input"
            })
            .unwrap();
        assert_eq!(ready, case == "shown", "{case}");
        let paste = if case == "disabled" {
            ""
        } else {
            "\x1b[200~Check the guide\x1b[201~"
        };
        assert_eq!(written.text(), paste, "{case}");
        if ready {
            pty.keeper = Some(Box::new(keeper::Keeper::handoff(
                line,
                None,
                0,
                Instant::now(),
            )));
            // A later logo update can already be waiting. Drain it before
            // checking for unread output at the routing lock.
            tx.send(PtyEvent::Output(b"\x1b7\x1b[2;2H.\x1b8".to_vec()))
                .unwrap();
            assert!(pty.ready_for_swap().unwrap());
            pty.skip_handoff = true;
            assert!(!pty.ready_for_swap().unwrap(), "handoffs turned off");
            pty.skip_handoff = false;
            tx.send(PtyEvent::Output(
                vapor_vt::samples::CODEX_IDLE.as_bytes().to_vec(),
            ))
            .unwrap();
            assert!(
                !pty.ready_for_swap().unwrap(),
                "draft disappeared before commit"
            );
        }
        assert_eq!(pty.enters_written.get(), 0, "{case}");
    }
}

// [limit.switch] [limit.safe] Codex 0.180 can show the empty editor for
// one frame before its welcome animation covers the prompt for 15 seconds.
#[test]
#[ignore = "waits for the Codex welcome editor to settle (scripts/long-tests.sh)"]
fn codex_admission_waits_out_the_first_empty_welcome_frame() {
    let welcome = vapor_vt::samples::CODEX_IDLE.replace("• Done.", "  >_ OpenAI Codex (v0.180.0)");
    let covered = welcome.replace(
        "› Ask Codex to do anything",
        "›⠁Ask Codex to do anything   ⠈",
    );
    for cancel in [false, true] {
        let (mut rep, tx, written, _) = idle_handoff_client();
        rep.provider = ProviderKind::Codex;
        rep.modes.bracketed_paste = true;
        let show = |frame: &str| {
            tx.send(PtyEvent::Output(frame.as_bytes().to_vec()))
                .unwrap()
        };
        show(&welcome);
        let mut frames = 0;
        // The final repaint can arrive at the admission deadline. Make
        // the ordinary budget shorter than the stable editor check.
        let result = wait_for_replacement_admission(
            &mut rep,
            Duration::from_millis(100),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |rep, view| {
                if frames == 0 && view.at_empty_prompt {
                    frames += 1;
                    show(&covered);
                } else if frames == 1 && !view.at_empty_prompt {
                    assert!(shows_draft(to_vt_provider(rep.provider), &rep.screen));
                    frames += 1;
                    if cancel {
                        return false;
                    }
                    show(&welcome);
                }
                true
            },
        );
        assert_eq!(frames, 2, "the first empty frame was too early");
        assert!(matches!(
            (cancel, result),
            (false, AdmissionResult::Admitted) | (true, AdmissionResult::Unwanted)
        ));
        assert!(written.text().is_empty());
    }
}

// [limit.safe] A quoted recap can remain above a later turn. Even a
// private editor must not receive Escape for that.
#[test]
fn a_recap_in_codex_history_gets_no_key_during_admission() {
    let (mut rep, tx, written, _) = idle_handoff_client();
    rep.provider = ProviderKind::Codex;
    let past =
        vapor_vt::samples::CODEX_RECAP_CARD.replace("› Ask Codex", "• Done.\r\n\r\n› Ask Codex");
    tx.send(PtyEvent::Output(past.into_bytes())).unwrap();
    let result = wait_for_replacement_admission(
        &mut rep,
        Duration::from_secs(1),
        &SessionApproval::new(true),
        FolderAnswerer::finished(Instant::now()),
        |_, view| !view.recap_card,
    );
    assert!(matches!(result, AdmissionResult::Unwanted));
    assert!(written.text().is_empty());
}

// [limit.safe] A later card may cover a native continuation too. Never
// dismiss it for a queued message, a reset, or a turn already submitted.
#[test]
fn the_recap_needs_an_untouched_handoff_waiting_for_its_first_enter() {
    use keeper::{Keeper, Kind};
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let line = "Continue the previous request";
    let card = vapor_vt::samples::CODEX_RECAP_CARD.replace("Ask Codex to do anything", line);
    pty.draw(card.as_bytes());
    let now = Instant::now();
    for kind in [Kind::Handoff, Kind::Own, Kind::Queued] {
        let mut keep = Keeper::new(kind, line, 7, now);
        assert!(!keep.recap_over_draft(&pty, 7));
        keep.wrote(Some(pty.last_change), false, now);
        assert_eq!(keep.recap_over_draft(&pty, 7), kind == Kind::Handoff);
        assert!(!keep.recap_over_draft(&pty, 8));
        pty.skip_handoff = true;
        assert!(!keep.recap_over_draft(&pty, 7));
        pty.skip_handoff = false;
        keep.wrote(None, true, now);
        assert!(!keep.recap_over_draft(&pty, 7));
    }
}

// [limit.safe] After an update, the inherited client keeps control of its
// own card. A later login switch launches a fresh client in that wrapper.
#[test]
fn the_recap_of_a_new_login_after_a_wrapper_update_can_be_dismissed() {
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let line = "Continue the previous request";
    pty.draw(
        vapor_vt::samples::CODEX_RECAP_CARD
            .replace("Ask Codex to do anything", line)
            .as_bytes(),
    );
    let adopted = true;
    assert!(!pty.owns_recap(true, adopted, router.typing()));
    assert!(!pty.owns_recap(false, adopted, router.typing()));
    let now = Instant::now();
    let mut keep = keeper::Keeper::handoff(line, None, 0, now);
    keep.wrote(Some(pty.last_change), false, now);
    pty.keeper = Some(Box::new(keep));
    assert!(pty.owns_recap(false, adopted, router.typing()));
    router.forward(b"\r");
    assert!(!pty.owns_recap(false, adopted, router.typing()));
}

// [limit.safe] The last private frame can still be visible when control
// returns from committing the switch. A redraw can arrive on the next tick.
#[test]
fn a_private_echo_cannot_send_a_handoff_on_the_first_foreground_tick() {
    use keeper::{Keeper, Kind, Update};
    use vapor_vt::samples::CODEX_IDLE;
    let line = "Continue the previous request";
    let draft = CODEX_IDLE.replace("Ask Codex to do anything", line);
    for case in ["steady", "partial", "changed", "typing"] {
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        let config = RunnerConfig::new(pty.provider, "/work");
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let mut reader = FailureReader::new(&pty, "/work");
        pty.draw(draft.as_bytes());
        let start = Instant::now();
        let mut keep = Keeper::handoff(line, None, 0, start);
        keep.wrote(Some(pty.last_change), false, start);
        // The switch can take longer than every normal Enter delay.
        let visible = start + Duration::from_secs(5);
        keep.revealed(0, visible, &config.pace);
        pty.keeper = Some(Box::new(keep));
        let mut tick = |pty: &mut LivePty, now| {
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(pty),
                now,
            )
            .unwrap()
        };
        assert!(tick(&mut pty, visible) == Update::Waiting, "{case}");
        assert!(tick(&mut pty, visible + POLL_INTERVAL) == Update::Waiting);
        assert!(written.text().is_empty(), "{case}");
        match case {
            "partial" => pty.draw(
                draft
                    .replace("← for agents · ? for shortcuts", "partial status")
                    .as_bytes(),
            ),
            "changed" => pty.draw(draft.replace(line, "Someone else's draft").as_bytes()),
            "typing" => router.forward(b"x"),
            _ => {}
        }
        let update = tick(&mut pty, visible + config.pace.enter_delay);
        assert_eq!(update == Update::Enter(Kind::Handoff), case == "steady");
        let expected = match case {
            "steady" => "\r",
            "typing" => "x",
            _ => "",
        };
        assert_eq!(written.text(), expected, "{case}");
        assert_eq!(pty.enters_written.get(), u64::from(case == "steady"));
    }
}

// [limit.safe] A visible draft can have an unreadable footer. A lost
// resize can also leave the reader waiting for a frame that never comes.
#[test]
fn a_stalled_codex_handoff_gets_one_redraw_and_yields_to_manual_enter() {
    use keeper::{Keeper, Kind, Update};
    use vapor_vt::samples::CODEX_IDLE;
    let line = "Continue the previous request";
    let draft = CODEX_IDLE.replace("Ask Codex to do anything", line);
    let stale = draft.replace("← for agents · ? for shortcuts", "unrecognized status");
    for case in ["footer", "status", "resize", "manual", "empty", "changed"] {
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        let config = RunnerConfig::new(pty.provider, "/work");
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let mut reader = FailureReader::new(&pty, "/work");
        if case == "status" {
            pty.screen.resize(24, 60);
        }
        pty.draw(draft.as_bytes());
        let mut keep = Keeper::handoff(line, None, 0, Instant::now());
        keep.wrote(Some(pty.last_change), false, Instant::now());
        pty.keeper = Some(Box::new(keep));
        if case == "resize" {
            pty.screen.resize(24, 80);
        } else if case == "status" {
            // With only one status row, the indented fragment looks
            // like another row of the draft.
            let rule = "─".repeat(60);
            pty.draw(
                format!("\x1b[2J\x1b[21;1H{rule}\r\n› {line}\r\n{rule}\r\n  partial status")
                    .as_bytes(),
            );
            assert!(shows_draft(vapor_vt::ProviderKind::Codex, &pty.screen));
            assert!(!pty.shows_complete_prompt(line));
        } else {
            pty.draw(stale.as_bytes());
        }
        let start = Instant::now();
        let mut tick = |pty: &mut LivePty, seconds| {
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(pty),
                start + Duration::from_secs(seconds),
            )
            .unwrap()
        };
        assert!(tick(&mut pty, 0) == Update::Waiting, "{case}");
        assert!(tick(&mut pty, 3) == Update::Redraw, "{case}");
        let size = TermSize {
            rows: 24,
            cols: pty.screen.cols() as u16,
        };
        pty.force_redraw(size);
        // A cursor query can arrive while the old grid has moved up
        // one row. It is not a repaint of the draft.
        pty.draw(b"\x1b[6n");
        pty.redraw_restore = Some(Instant::now());
        assert!(pty.regains(size));
        if case == "footer" {
            // A fresh footer under old rows looks like the complete text.
            // It must not receive a key until the editor is repainted too.
            pty.draw("\x1b[6;1H\x1b[2K  ← for agents · ? for shortcuts".as_bytes());
            assert!(pty.shows_complete_prompt(line));
        }
        assert!(!pty.screen.redrawn());
        assert!(tick(&mut pty, 6) == Update::Waiting, "{case}");
        assert!(written.text().is_empty());
        if case == "manual" {
            router.forward(b"\r");
        }
        match case {
            "empty" => pty.draw(CODEX_IDLE.as_bytes()),
            "changed" => pty.draw(
                CODEX_IDLE
                    .replace("Ask Codex to do anything", "other")
                    .as_bytes(),
            ),
            _ => pty.draw(draft.as_bytes()),
        }
        let next = tick(&mut pty, 7);
        let send = matches!(case, "footer" | "status" | "resize");
        assert_eq!(next == Update::Enter(Kind::Handoff), send, "{case}");
        if send {
            // After a resize Codex can spend two seconds waiting for
            // a cursor position report before it reads that Enter.
            assert!(tick(&mut pty, 8) == Update::Waiting);
            assert!(tick(&mut pty, 9) == Update::Waiting);
        } else {
            tick(&mut pty, 45);
        }
        let expected = if send || case == "manual" { "\r" } else { "" };
        assert_eq!(written.text(), expected, "{case}");
        assert_eq!(pty.enters_written.get(), u64::from(send));
    }
}

// [limit.switch] [limit.safe] A recap can arrive between the paste and
// its first echo. Escape closes it. Only a fresh draft can finish the check.
#[test]
#[ignore = "waits for a recap redraw around each paste (scripts/long-tests.sh)"]
fn a_recap_over_the_private_codex_handoff_gets_only_escape() {
    use vapor_vt::samples::{CODEX_IDLE, CODEX_RECAP_CARD};
    let line = "Continue from the handoff file";
    let placeholder = "Ask Codex to do anything";
    let editor = CODEX_IDLE.replace(placeholder, line);
    let paste = format!("\x1b[200~{line}\x1b[201~");
    for case in [
        "before", "shown", "edited", "typing", "lost", "clipped", "stays",
    ] {
        let (mut pty, tx, written, mut pace) = idle_handoff_client();
        pace.enter_delay = Duration::from_millis(5);
        pty.provider = ProviderKind::Codex;
        pty.modes.bracketed_paste = true;
        let first = if case == "before" {
            CODEX_RECAP_CARD
        } else {
            CODEX_IDLE
        };
        pty.draw(first.as_bytes());
        let sent = Cell::new(false);
        let closed = Cell::new(false);
        let show = |frame: &str| {
            tx.send(PtyEvent::Output(frame.as_bytes().to_vec()))
                .unwrap()
        };
        let ready = pty
            .prepare_handoff(line, &pace, || {
                let keys = written.text();
                if keys.ends_with(&paste) && !sent.replace(true) {
                    match case {
                        "before" => show(&editor),
                        "edited" => show(&CODEX_RECAP_CARD.replace(placeholder, "Different text")),
                        _ => show(&CODEX_RECAP_CARD.replace(placeholder, line)),
                    }
                } else if keys.ends_with('\x1b') && !closed.replace(true) {
                    match case {
                        "before" | "lost" => show(CODEX_IDLE),
                        "clipped" => {
                            show(&CODEX_IDLE.replace(placeholder, "Continue"));
                            show(&editor);
                        }
                        "stays" => {}
                        _ => show(&editor),
                    }
                }
                case == "typing" && sent.get()
            })
            .unwrap();
        assert_eq!(ready, matches!(case, "before" | "shown"), "{case}");
        let keys = match case {
            "before" => format!("\x1b{paste}"),
            "edited" | "typing" => paste.clone(),
            _ => format!("{paste}\x1b"),
        };
        assert_eq!(written.text(), keys, "{case}");
        assert_eq!(pty.enters_written.get(), 0, "{case}");
    }
}

// [limit.other-client] [limit.safe] A prefix can fill the row before the
// handoff even names the file. Check both the paste and the last look.
#[test]
fn a_private_handoff_needs_more_than_a_prefix_at_the_right_edge() {
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Antigravity,
        ProviderKind::Codex,
    ] {
        check_private_echo(provider);
    }
}

fn check_private_echo(provider: ProviderKind) {
    use vapor_vt::samples::{ANTIGRAVITY_IDLE, CLAUDE_IDLE, CODEX_IDLE};
    let prefix = "You are continuing an active coding se";
    let line = format!("{prefix}ssion. Read /work/handoff.json.");
    let wrapped = format!("{prefix}\r\n  ssion. Read /work/handoff.json.");
    let long = long_text();
    let count = long.chars().count();
    let (idle, placeholder, mark, folded) = match provider {
        ProviderKind::Grok => unreachable!("only clients with a folded paste label"),
        ProviderKind::Codex => (
            CODEX_IDLE,
            "› Ask Codex to do anything",
            "›",
            format!("[Pasted Content {count} chars]"),
        ),
        ProviderKind::Claude => (CLAUDE_IDLE, "❯ ", "❯", "[Pasted text #1]".to_owned()),
        ProviderKind::Antigravity => (
            // At 40 columns the shortcuts fit but the model doesn't.
            ANTIGRAVITY_IDLE.split_once("       auto").unwrap().0,
            ">",
            ">",
            format!("[Pasted text #1 {count} chars]"),
        ),
    };
    for (text, echo, expected) in [
        (&line, prefix, false),
        (&line, wrapped.as_str(), true),
        (&long, folded.as_str(), true),
    ] {
        let (mut pty, tx, written, pace) = idle_handoff_client();
        pty.provider = provider;
        pty.screen = VtScreen::new(24, 40, SCREEN_SCROLLBACK);
        pty.modes.bracketed_paste = true;
        pty.draw(idle.as_bytes());
        assert!(pty.ready_for_swap().unwrap(), "{provider:?} at 40 columns");
        let frame = |draft: &str| idle.replace(placeholder, &format!("{mark} {draft}"));
        let sent = Cell::new(false);
        let ready = pty
            .prepare_handoff(text, &pace, || {
                if !written.text().is_empty() && !sent.replace(true) {
                    tx.send(PtyEvent::Output(frame(echo).into_bytes())).unwrap();
                }
                false
            })
            .unwrap();
        assert_eq!(
            written.text(),
            format!("\x1b[200~{text}\x1b[201~"),
            "{provider:?} {echo}"
        );
        if !expected {
            assert_eq!(
                vapor_vt::prompt_echo(to_vt_provider(pty.provider), &pty.screen, text),
                Some(vapor_vt::PromptEcho::AtEdge),
            );
            // A plain terminal can wait until after the switch to echo.
            // Once it does, the same prefix can't authorize Enter there.
            let (mut plain, output, keys, pace) = idle_handoff_client();
            plain.provider = provider;
            plain.screen = VtScreen::new(24, 40, SCREEN_SCROLLBACK);
            plain.draw(idle.as_bytes());
            let sent = Cell::new(false);
            plain
                .deliver_prompt(text, &mut io::sink(), &pace, false, || {
                    if !keys.text().is_empty() && !sent.replace(true) {
                        output
                            .send(PtyEvent::Output(frame(echo).into_bytes()))
                            .unwrap();
                    }
                    false
                })
                .unwrap();
            assert_eq!(keys.text(), *text, "{provider:?} sent Enter for a prefix");
        }
        assert_eq!(ready, expected, "{provider:?} {echo}");
        pty.keeper = Some(Box::new(keeper::Keeper::handoff(
            text,
            None,
            0,
            Instant::now(),
        )));
        assert_eq!(pty.ready_for_swap().unwrap(), expected, "{echo}");
        if text == &line && expected {
            tx.send(PtyEvent::Output(frame(prefix).into_bytes()))
                .unwrap();
            assert!(!pty.ready_for_swap().unwrap(), "the last row vanished");
            // It can vanish just after commit too, before the first Enter.
            let now = Instant::now();
            let mut keep = keeper::Keeper::handoff(text, Some("handoff"), 0, now);
            keep.wrote(Some(pty.last_change), false, now);
            pty.keeper = Some(Box::new(keep));
            let router = InputRouter::new(Arc::clone(&pty.writer));
            let mut reader = FailureReader::new(&pty, "/work");
            let mut config = RunnerConfig::new(pty.provider, "/work");
            config.pace = pace;
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(&pty),
                now + Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(written.text(), format!("\x1b[200~{text}\x1b[201~"));
        }
        assert_eq!(pty.enters_written.get(), 0);
    }
}

#[test]
fn a_welcome_redraw_can_enable_or_disable_bracketed_paste_before_the_handoff() {
    for enabled in [false, true] {
        let (mut pty, tx, written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.modes.bracketed_paste = !enabled;
        let mode = if enabled {
            "\x1b[?2004h"
        } else {
            "\x1b[?2004l"
        };
        let idle = vapor_vt::samples::CODEX_IDLE;
        tx.send(PtyEvent::Output(format!("{mode}{idle}").into_bytes()))
            .unwrap();
        let delivery = pty
            .deliver_prompt("Check the build", &mut Vec::new(), &pace, false, || {
                !written.text().is_empty()
            })
            .unwrap();
        assert_eq!(delivery, PromptDelivery::PersonTook { typed: true });
        let expected = if enabled {
            "\x1b[200~Check the build\x1b[201~"
        } else {
            "Check the build"
        };
        assert_eq!(written.text(), expected);
    }
}

#[test]
fn a_question_cannot_reopen_the_editor_for_a_stale_handoff() {
    let (mut pty, tx, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.draw("\x1b[2J\x1b[HApprove command?\r\n› 1. Yes\r\n  2. No\r\n› Ask Codex to do anything\r\n\r\n  GPT-6.2-Astra ultra · ~/src/demo\r\n".as_bytes());
    assert!(pty.delivery_refusal(false, false).is_some());
    let sent = std::cell::Cell::new(false);
    let outcome = pty
        .deliver_prompt(
            "Resume the guide check",
            &mut Vec::new(),
            &pace,
            false,
            || {
                // The client clears the question between the final observation
                // and the queue drain. The rejected frame still owns the turn.
                if !sent.replace(true) {
                    tx.send(PtyEvent::Output(
                        vapor_vt::samples::CODEX_IDLE.as_bytes().to_vec(),
                    ))
                    .unwrap();
                }
                false
            },
        )
        .unwrap();
    assert!(written.text().is_empty());
    assert_eq!(outcome, PromptDelivery::EditorChanged { typed: false });
}

#[test]
fn a_dialog_above_the_echo_never_receives_a_handoff_enter() {
    let (mut pty, tx, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());
    let sent = std::cell::Cell::new(false);
    let outcome = pty
        .deliver_prompt("Resume the guide check", &mut Vec::new(), &pace, false, || {
            if !written.text().is_empty() && !sent.replace(true) {
                tx.send(PtyEvent::Output(
                    "\x1b[2J\x1b[HApprove command?\r\n› 1. Yes\r\n  2. No\r\n› Resume the guide check\r\n\r\n  GPT-6.2-Astra ultra · ~/src/demo\r\n".as_bytes().to_vec()
                )).unwrap();
            }
            false
        })
        .unwrap();
    assert!(sent.get());
    assert_eq!(pty.enters_written.get(), 0);
    assert_eq!(outcome, PromptDelivery::EditorChanged { typed: true });
    assert_eq!(
        pty.delivery_refusal(true, true),
        Some(PromptDelivery::Unconfirmed)
    );
}

#[test]
fn a_question_for_the_person_keeps_the_keyboard_until_it_clears() {
    const CODEX: &str = "\x1b[2J\x1b[H  Question 1/1 (1 unanswered)\r\n  Choose one option.\r\n  › 1. Yes, proceed  Do it.\r\n    2. No            Stop.\r\n  tab to add notes | enter to submit answer | esc to interrupt";
    for (provider, bytes, idle) in [
        (
            ProviderKind::Claude,
            include_bytes!(
                "../../../../vapor-vt/tests/fixtures/claude-exit-plan-question-120x40.raw"
            )
            .as_slice(),
            vapor_vt::samples::CLAUDE_IDLE,
        ),
        (
            ProviderKind::Claude,
            include_bytes!(
                "../../../../vapor-vt/tests/fixtures/claude-ask-user-question-120x40.raw"
            )
            .as_slice(),
            vapor_vt::samples::CLAUDE_IDLE,
        ),
        (
            ProviderKind::Codex,
            CODEX.as_bytes(),
            vapor_vt::samples::CODEX_IDLE,
        ),
    ] {
        let (mut pty, _reader, written, pace) = idle_handoff_client();
        pty.screen = VtScreen::new(40, 120, SCREEN_SCROLLBACK);
        pty.provider = provider;
        pty.draw(bytes);
        let view = ScreenView::read(&pty);
        assert!(view.approval.is_none());
        assert!(
            pty.pending_question(&view, false).is_some(),
            "{provider:?}: {:?}",
            pty.screen.visible_lines()
        );
        // A delivery warning must not hide the client's live question.
        pty.blocked_handoff =
            PromptDelivery::Refused(TypedTextRefused::Control).blocked("fixture", false);
        assert!(matches!(
            pty.pending_question(&view, false),
            Some(ScreenQuestion::Answer(_))
        ));
        assert!(!view.at_empty_prompt && !view.at_empty_working_composer);
        assert!(!pty.ready_for_swap().unwrap());
        assert!(!pty.send_keys_if(b"\r", || true).unwrap());
        assert_eq!(
            pty.delivery_refusal(true, false),
            Some(PromptDelivery::EditorChanged { typed: true })
        );
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("fixture".into()), start, pace);
        let mut last = None;
        let mut out = Vec::new();
        let mut poll = |pty: &mut LivePty, seconds| {
            let view = ScreenView::read(pty);
            if let Some(base) = pty.supervision_status(&view) {
                tracker.set_base(base);
            }
            pty.sync_permission(
                &mut tracker,
                pty.pending_question(&view, false),
                None,
                &mut out,
                &mut last,
            )
            .unwrap();
            tracker.poll(start + Duration::from_secs(seconds), seconds, false)
        };
        assert!(poll(&mut pty, 0).is_none());
        assert!(matches!(poll(&mut pty, 3), Some(PoolEvent::SessionStatus {
            activity: SessionActivity::NeedsYou, attention: Some(why), ..
        }) if why.kind == AttentionKind::Question && why.message == vapor_proto::CLIENT_QUESTION));
        pty.draw(b"\x1b[?2026h\x1b[2J\x1b[H");
        assert!(poll(&mut pty, 4).is_none());
        pty.draw(b"\x1b[?2026l");
        pty.draw(idle.as_bytes());
        assert!(poll(&mut pty, 5).is_none());
        assert!(matches!(poll(&mut pty, 8), Some(PoolEvent::SessionStatus {
            activity: SessionActivity::NeedsYou, attention: Some(why), ..
        }) if why.message != vapor_proto::CLIENT_QUESTION));
        assert!(pty.blocked_handoff.is_some());
        pty.blocked_handoff = None;
        assert!(matches!(
            poll(&mut pty, 9),
            Some(PoolEvent::SessionStatus {
                activity: SessionActivity::Idle,
                attention: None,
                ..
            })
        ));
        assert!(written.text().is_empty());
    }
}

#[test]
#[ignore = "waits for late echoes across 16 handoffs (scripts/long-tests.sh)"]
fn a_late_echo_never_receives_an_immediate_second_enter() {
    struct LateEcho {
        output: ScriptedReader,
        frames: Vec<Vec<u8>>,
        entered: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Write for LateEcho {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes == b"\r" {
                self.entered.store(true, Ordering::Release);
                for frame in &self.frames {
                    self.output.send(PtyEvent::Output(frame.clone())).unwrap();
                }
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let menu = vapor_vt::samples::CLAUDE_LIMIT_MENU;
    let draft = vapor_vt::samples::CLAUDE_IDLE.replace("❯ ", "❯ Resume the guide check");
    let idle = vapor_vt::samples::CLAUDE_IDLE;
    let working = vapor_vt::samples::CLAUDE_WORKING;
    let standard = [
        (String::new(), None),
        (format!("\x1b[?2026h{menu}\x1b[?2026l"), None),
        (menu.to_owned(), None),
        (format!("{draft}{idle}"), None),
        (
            format!("\x1b[?2026h{draft}\x1b[?2026l\x1b[?2026h{idle}\x1b[?2026l"),
            None,
        ),
        (
            "\x1b]7501;state=blocked:kind=question\x07\x1b]7501;state=idle\x07".to_owned(),
            None,
        ),
        (String::new(), Some(working)),
        (String::new(), Some(idle)),
        (String::new(), Some(menu)),
    ]
    .into_iter()
    .map(|(prefix, before)| (vec![format!("{prefix}{draft}").into_bytes()], before));
    let partial = b"\x1b[4;3HResume ".to_vec();
    let split = [
        (vec![partial.clone(), b"the guide check".to_vec()], None),
        (vec![partial.clone()], None),
        (
            vec![partial, idle.as_bytes().to_vec(), draft.as_bytes().to_vec()],
            None,
        ),
        (
            vec![b"\x1b[4;3HOther".to_vec(), draft.as_bytes().to_vec()],
            None,
        ),
    ];
    let clipped = idle.replace("❯ ", "❯ You are continuing an active coding session");
    let full = clipped.replace(
        "coding session",
        "coding session\r\n  and should not publish",
    );
    let long_line = "You are continuing an active coding session and should not publish";
    let long = [
        (vec![clipped.as_bytes().to_vec()], None),
        (
            vec![full.as_bytes().to_vec(), clipped.as_bytes().to_vec()],
            None,
        ),
        (vec![full.as_bytes().to_vec()], Some(clipped.as_str())),
    ];
    let short = standard
        .chain(split)
        .map(|case| ("Resume the guide check", draft.as_str(), case));
    let long = long
        .into_iter()
        .map(|case| (long_line, full.as_str(), case));
    for (index, (line, echo, (frames, before_retry))) in short.chain(long).enumerate() {
        let (mut pty, tx, _, pace) = idle_handoff_client();
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        pty.writer = Arc::new(Mutex::new(Box::new(LateEcho {
            output: tx.clone(),
            frames,
            entered: Arc::clone(&entered),
        })));
        let outcome = pty
            .deliver_prompt(line, &mut Vec::new(), &pace, false, || {
                if let Some(frame) = before_retry
                    && entered.swap(false, Ordering::AcqRel)
                {
                    for text in [frame, echo] {
                        tx.send(PtyEvent::Output(text.as_bytes().to_vec())).unwrap();
                    }
                }
                false
            })
            .unwrap();
        assert_eq!(pty.enters_written.get(), 1, "case {index}: {outcome:?}");
    }
}

#[test]
fn a_handoff_echo_queued_at_the_deadline_still_needs_a_matching_editor() {
    let line = "Resume the guide check";
    let idle = vapor_vt::samples::CODEX_IDLE;
    let echo = idle.replace("Ask Codex to do anything", line);
    let partial = idle.replace("Ask Codex to do anything", "Resume the");
    let question = vapor_vt::samples::CODEX_FOLDER_QUESTION;
    for (frames, enters) in [
        (echo.as_str(), 1),
        (partial.as_str(), 0),
        ("\x1b[?2026h", 0),
        (
            &format!("{echo}\x1b]7501;state=blocked:kind=question\x07"),
            0,
        ),
        (&format!("{question}{echo}"), 0),
        (&format!("{echo}{question}"), 0),
    ] {
        let (mut pty, tx, written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.draw(idle.as_bytes());
        let queued = Cell::new(false);
        // The wrapper resumes after the draw window with the client's read
        // already queued. No sleep or scheduling race is needed.
        let outcome = pty
            .deliver_prompt_with_timing(
                line,
                &mut Vec::new(),
                pace.enter_delay,
                Duration::ZERO,
                false,
                || {
                    if !written.text().is_empty() && !queued.replace(true) {
                        tx.send(PtyEvent::Output(frames.as_bytes().to_vec()))
                            .unwrap();
                    }
                    false
                },
            )
            .unwrap();
        assert_eq!(pty.enters_written.get(), enters, "{outcome:?} {frames:?}");
        let end = if enters == 1 { "\r" } else { "" };
        assert_eq!(written.text(), format!("{line}{end}"));
    }
}

/// A text that a client draws as a label. Real paths of folders make the first one after a move this
/// long.
fn long_text() -> String {
    format!("Go on in `/work/{}`.", "a-long-name/".repeat(73))
}

#[test]
fn a_long_handoff_that_the_client_folds_gets_its_enter() {
    use vapor_vt::samples::{CLAUDE_IDLE, CODEX_IDLE};
    let line = long_text();
    let count = line.chars().count();
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    for (provider, label, person, enters) in [
        (claude, "[Pasted text #1]".to_owned(), false, 1),
        (claude, "[Pasted text #1]".to_owned(), true, 0),
        (claude, "[Pasted text #1 +2 lines]".to_owned(), false, 0),
        (claude, "[Pasted text #1] and more".to_owned(), false, 0),
        (codex, format!("[Pasted Content {count} chars]"), false, 1),
        (codex, format!("[Pasted Content {count} chars]"), true, 0),
        (
            codex,
            format!("[Pasted Content {} chars]", count + 1),
            false,
            0,
        ),
    ] {
        let (mut pty, tx, written, pace) = idle_handoff_client();
        pty.provider = provider;
        let (idle, editor, drawn) = match provider {
            ProviderKind::Claude => (CLAUDE_IDLE, "❯ ", format!("❯ {label}")),
            _ => (CODEX_IDLE, "Ask Codex to do anything", label.clone()),
        };
        pty.draw(idle.as_bytes());
        let frame = idle.replace(editor, &drawn);
        let queued = Cell::new(false);
        let outcome = pty
            .deliver_prompt_with_timing(
                &line,
                &mut Vec::new(),
                pace.enter_delay,
                Duration::ZERO,
                false,
                || {
                    let typed = !written.text().is_empty();
                    if typed && !queued.replace(true) {
                        tx.send(PtyEvent::Output(frame.clone().into_bytes()))
                            .unwrap();
                    }
                    typed && person
                },
            )
            .unwrap();
        assert_eq!(pty.enters_written.get(), enters, "{outcome:?} {label}");
        let end = if enters == 1 { "\r" } else { "" };
        assert_eq!(written.text(), format!("{line}{end}"));
    }
}

#[test]
fn a_fold_that_waits_gets_enter_again_until_the_person_types() {
    use vapor_vt::samples::CLAUDE_IDLE;
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let mut reader = FailureReader::new(&pty, "/work");
    let mut config = RunnerConfig::new(pty.provider, "/work");
    config.pace = pace;
    let now = Instant::now();
    let mut keep = keeper::Keeper::new(keeper::Kind::Own, &long_text(), 0, now);
    keep.wrote(Some(pty.last_change), false, now);
    pty.keeper = Some(Box::new(keep));
    let mut tick = |pty: &mut LivePty, seconds| {
        pty.keep_prompt(
            &mut io::sink(),
            router.typing(),
            &config,
            &mut reader,
            &ScreenView::read(pty),
            now + Duration::from_secs(seconds),
        )
        .unwrap()
    };
    pty.draw(CLAUDE_IDLE.replace("❯ ", "❯ [Pasted text #1]").as_bytes());
    for (at, count) in [(1, 1), (2, 2), (4, 2), (5, 3)] {
        tick(&mut pty, at);
        assert_eq!(written.text(), "\r".repeat(count), "at {at}");
        assert!(pty.blocked_handoff.is_none());
    }
    router.forward(b"\x1b[200~A text of the person\x1b[201~");
    let typed = written.text();
    tick(&mut pty, 60);
    assert_eq!(written.text(), typed);
}

#[test]
fn native_status_without_a_redraw_cannot_repeat_a_handoff_enter() {
    struct Reports {
        tx: ScriptedReader,
        after_enter: Vec<u8>,
    }
    impl Write for Reports {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let output = if bytes == b"\r" {
                self.after_enter.as_slice()
            } else {
                "\x1b[2J\x1b[H› Resume the guide check\r\n\r\n  GPT-6.2-Astra ultra · ~/src/demo\r\n".as_bytes()
            };
            self.tx.send(PtyEvent::Output(output.to_vec())).unwrap();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let working = b"\x1b]7501;state=working:app=fixture\x07";
    let blocked = b"\x1b]7501;state=blocked:kind=question\x07";
    let done = b"\x1b]7501;state=working\x07\x1b]7501;state=done\x07";
    let redraw = format!("\x1b[2J\x1b[Hsent\r\n{}", vapor_vt::samples::CODEX_WORKING);
    for (report, expected) in [
        (redraw.as_bytes(), PromptDelivery::Sent { enters: 1 }),
        (working.as_slice(), PromptDelivery::Sent { enters: 1 }),
        (blocked.as_slice(), PromptDelivery::Unconfirmed),
        (done.as_slice(), PromptDelivery::Unconfirmed),
        // A silent client or a title update leaves the previous pixels intact.
        (b"".as_slice(), PromptDelivery::Unconfirmed),
        (b"\x1b[3;25H1".as_slice(), PromptDelivery::Unconfirmed),
        (
            b"\x1b]0;new title\x07".as_slice(),
            PromptDelivery::Unconfirmed,
        ),
    ] {
        let (mut pty, tx, _, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());
        pty.writer = Arc::new(Mutex::new(Box::new(Reports {
            tx,
            after_enter: report.to_vec(),
        })));
        let delivery = pty
            .deliver_prompt(
                "Resume the guide check",
                &mut Vec::new(),
                &pace,
                false,
                || false,
            )
            .unwrap();
        assert_eq!(pty.enters_written.get(), 1, "{delivery:?}");
        assert_eq!(delivery, expected);
    }
}

// [limit.wait] No retries during a menu or an incomplete synchronized redraw.
#[test]
fn a_minute_of_redraws_and_a_question_do_not_spend_the_first_enter() {
    check_waiting_draft(keeper::Kind::Own, crate::autopilot::TEXT_WAITS);
    check_waiting_draft(keeper::Kind::Handoff, vapor_proto::HANDOFF_WAITING);
}

// [shepherd.disk] A handoff that remains visible never reaches the
// missing-text deadline. Distinguish it from an ordinary waiting message.
fn check_waiting_draft(kind: keeper::Kind, waits: &str) {
    use vapor_vt::samples::{CLAUDE_FOLDER_QUESTION, CLAUDE_IDLE};
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let mut reader = FailureReader::new(&pty, "/work");
    let mut config = RunnerConfig::new(pty.provider, "/work");
    config.pace = pace;
    let now = Instant::now();
    let mut keep = keeper::Keeper::new(kind, CONTINUE_PROMPT, 0, now);
    keep.wrote(Some(pty.last_change), false, now);
    keep.rest = [waiting_message()].into();
    pty.keeper = Some(Box::new(keep));
    let mut tick = |pty: &mut LivePty, seconds| {
        pty.keep_prompt(
            &mut io::sink(),
            router.typing(),
            &config,
            &mut reader,
            &ScreenView::read(pty),
            now + Duration::from_secs(seconds),
        )
        .unwrap()
    };
    pty.draw(b"\x1b[?2026h");
    for second in 0..60 {
        assert!(tick(&mut pty, second) == keeper::Update::Waiting);
        assert!(pty.blocked_handoff.is_none());
    }
    pty.draw(format!("{CLAUDE_FOLDER_QUESTION}\x1b[?2026l").as_bytes());
    assert!(tick(&mut pty, 60) == keeper::Update::Waiting);
    assert!(written.text().is_empty());
    let wrapped = CONTINUE_PROMPT.replace("result. Check", "result.\r\n  Check");
    let draft = CLAUDE_IDLE.replace("❯ ", &format!("❯ {wrapped}"));
    pty.draw(draft.as_bytes());
    for (at, count) in [
        (61, 1),
        (62, 2),
        (64, 2),
        (65, 3),
        (74, 3),
        (75, 4),
        (104, 4),
        (105, 5),
        (164, 5),
        (165, 6),
        (660, 7),
        (720, 8),
    ] {
        tick(&mut pty, at);
        assert_eq!(written.text(), "\r".repeat(count), "at {at}");
        // After a minute in the editor the session asks for the person, and Vapor goes on.
        let asks = pty.blocked_handoff.as_ref().map(|it| it.message.as_str());
        assert_eq!(asks, (at >= 121).then_some(waits), "at {at}");
    }
    pty.draw(CLAUDE_FOLDER_QUESTION.as_bytes());
    tick(&mut pty, 721);
    assert!(pty.blocked_handoff.is_none(), "the question comes first");
    pty.draw(draft.as_bytes());
    tick(&mut pty, 722);
    assert!(pty.blocked_handoff.is_some());
    router.forward(b"x");
    assert!(tick(&mut pty, 780) == keeper::Update::Notice);
    assert!(pty.blocked_handoff.is_some());
    assert_eq!(written.text(), format!("{}x", "\r".repeat(8)));
    // The message behind that text still waits.
    assert!(pty.keeper.take().is_some_and(|keep| keep.unsent()));
}

fn waiting_message() -> QueuedPrompt {
    QueuedPrompt {
        id: "waiting-0".into(),
        text: "Also cover the timeout.".into(),
        has_images: false,
        queued_at_secs: 0,
    }
}

/// The client takes Vapor's text with the Enter. A key after that belongs to the person's next
/// message, and what waits behind Vapor's text waits for that message too.
#[test]
fn a_key_after_enter_ends_neither_the_delivery_nor_what_waits_behind_it() {
    use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_WORKING};
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let mut reader = FailureReader::new(&pty, "/work");
    let mut config = RunnerConfig::new(pty.provider, "/work");
    config.pace = pace;
    let now = Instant::now();
    let mut keep = keeper::Keeper::new(keeper::Kind::Handoff, CONTINUE_PROMPT, 0, now);
    keep.rest = [waiting_message()].into();
    keep.wrote(Some(pty.last_change), true, now);
    pty.keeper = Some(Box::new(keep));
    let mut tick = |pty: &mut LivePty, seconds| {
        pty.keep_prompt(
            &mut io::sink(),
            router.typing(),
            &config,
            &mut reader,
            &ScreenView::read(pty),
            now + Duration::from_secs(seconds),
        )
        .unwrap()
    };
    let draft = CLAUDE_IDLE.replace("❯ ", "❯ x");
    router.forward(b"x");
    pty.draw(draft.as_bytes());
    for second in 0..5 {
        assert!(tick(&mut pty, second) == keeper::Update::Waiting);
    }
    pty.draw(CLAUDE_WORKING.as_bytes());
    let accepted = keeper::Update::Accepted(keeper::Kind::Handoff);
    assert!(tick(&mut pty, 5) == accepted);
    pty.draw(draft.as_bytes());
    for minute in 1..=60 {
        assert!(tick(&mut pty, minute * 60) == keeper::Update::Waiting);
    }
    assert!(pty.blocked_handoff.is_none());
    assert_eq!(written.text(), "x");
    router.forward(b"\x7f");
    pty.draw(CLAUDE_IDLE.as_bytes());
    for second in 1..=2 {
        tick(&mut pty, 3600 + second);
        assert_eq!(written.text(), "x\x7f", "a second after the last key");
    }
    tick(&mut pty, 3605);
    let sent = written.text();
    assert!(sent.starts_with("x\x7fAlso cover the timeout."), "{sent}");
}

/// The person can also type while Vapor waits for the new client's editor.
#[test]
fn a_person_who_types_first_loses_no_message_that_waits() {
    let (mut pty, _tx, _, _) = idle_handoff_client();
    let now = Instant::now();
    let first = keeper::Keeper::message(waiting_message(), 0, now);
    let took = PromptDelivery::PersonTook { typed: false };
    assert!(first.stopped(took, &mut pty, now) == keeper::Update::Waiting);
    assert!(pty.keeper.take().is_some_and(|keep| keep.unsent()));
    assert!(pty.blocked_handoff.is_none());

    let mut handoff = keeper::Keeper::new(keeper::Kind::Handoff, CONTINUE_PROMPT, 0, now);
    handoff.rest = [waiting_message()].into();
    let took = PromptDelivery::PersonTook { typed: false };
    assert!(handoff.stopped(took, &mut pty, now) == keeper::Update::Notice);
    assert!(pty.keeper.take().is_some_and(|keep| keep.unsent()));
    assert!(pty.blocked_handoff.is_some());
}

/// The ten minutes are for a client that doesn't take the message, not for a long turn.
#[test]
fn a_message_waits_for_the_end_of_a_turn_that_takes_hours() {
    use vapor_vt::samples::{CLAUDE_COMMAND_APPROVAL, CLAUDE_IDLE, CLAUDE_WORKING};
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let mut reader = FailureReader::new(&pty, "/work");
    let mut config = RunnerConfig::new(pty.provider, "/work");
    config.pace = pace;
    let now = Instant::now();
    let message = waiting_message();
    let text = message.text.clone();
    pty.keeper = Some(Box::new(keeper::Keeper::message(message, 0, now)));
    let mut tick = |pty: &mut LivePty, seconds| {
        pty.keep_prompt(
            &mut io::sink(),
            router.typing(),
            &config,
            &mut reader,
            &ScreenView::read(pty),
            now + Duration::from_secs(seconds),
        )
        .unwrap()
    };
    pty.draw(CLAUDE_WORKING.as_bytes());
    for minute in 0..=180 {
        assert!(tick(&mut pty, minute * 60) == keeper::Update::Waiting);
    }
    assert!(pty.blocked_handoff.is_none());
    // A question can cover the editor for longer. Vapor says that a message waits, and keeps it.
    pty.draw(CLAUDE_COMMAND_APPROVAL.as_bytes());
    assert!(tick(&mut pty, 190 * 60) == keeper::Update::Notice);
    pty.draw(CLAUDE_WORKING.as_bytes());
    assert!(tick(&mut pty, 191 * 60) == keeper::Update::Waiting);
    assert!(written.text().is_empty());
    pty.draw(CLAUDE_IDLE.as_bytes());
    tick(&mut pty, 191 * 60 + 1);
    assert!(written.text().starts_with(&text), "{}", written.text());
}

/// A resumed Claude Code works for a moment to note what was cut off, and no turn runs. Vapor's
/// text can stand in the editor meanwhile, without its Enter.
#[test]
fn a_client_that_is_busy_for_a_moment_has_not_taken_the_text_in_its_editor() {
    use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_WORKING};
    let text = "Resume the guide check";
    let with_text = |frame: &str| frame.replace("❯ ", &format!("❯ {text}"));
    for kind in [
        keeper::Kind::Handoff,
        keeper::Kind::Queued,
        keeper::Kind::Own,
    ] {
        let (mut pty, _tx, written, pace) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let mut reader = FailureReader::new(&pty, "/work");
        let mut config = RunnerConfig::new(pty.provider, "/work");
        config.pace = pace;
        let now = Instant::now();
        let mut keep = keeper::Keeper::new(kind, text, 0, now);
        keep.wrote(Some(pty.last_change), false, now);
        pty.keeper = Some(Box::new(keep));
        let mut tick = |pty: &mut LivePty, seconds| {
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(pty),
                now + Duration::from_secs(seconds),
            )
            .unwrap()
        };
        let accepted = keeper::Update::Accepted(kind);
        // Its own login's turn can go on by itself, and then nothing is left to send.
        if kind == keeper::Kind::Own {
            pty.draw(CLAUDE_WORKING.as_bytes());
            assert!(tick(&mut pty, 0) == accepted);
            continue;
        }
        // The client can draw the text late. A long turn is no reason for a notice either.
        for (minute, frame) in [CLAUDE_WORKING.to_owned(), with_text(CLAUDE_WORKING)]
            .iter()
            .cycle()
            .take(30)
            .enumerate()
        {
            pty.draw(frame.as_bytes());
            assert!(tick(&mut pty, minute as u64 * 60) == keeper::Update::Waiting);
            assert!(pty.blocked_handoff.is_none());
        }
        assert!(written.text().is_empty());
        pty.draw(with_text(CLAUDE_IDLE).as_bytes());
        assert!(tick(&mut pty, 1_801) == keeper::Update::Enter(kind));
        assert_eq!(written.text(), "\r");
        // Work above the text says nothing about that Enter.
        pty.draw(with_text(CLAUDE_WORKING).as_bytes());
        assert!(tick(&mut pty, 1_802) == keeper::Update::Waiting);
        pty.draw(CLAUDE_WORKING.as_bytes());
        assert!(tick(&mut pty, 1_803) == accepted);
        assert!(pty.keeper.is_none());
        assert_eq!(written.text(), "\r");
        // A client can lose the text as well. Vapor says so after ten minutes, and the next turn
        // ends its watch.
        let mut keep = keeper::Keeper::new(kind, text, 0, now);
        keep.wrote(Some(pty.last_change), false, now);
        pty.keeper = Some(Box::new(keep));
        pty.draw(CLAUDE_IDLE.as_bytes());
        assert!(tick(&mut pty, 1_804) == keeper::Update::Notice);
        if kind == keeper::Kind::Queued {
            let message = &pty.blocked_handoff.as_ref().unwrap().message;
            assert_ne!(message, vapor_proto::DELIVERY_TIMEOUT);
            assert!(!message.starts_with(vapor_proto::HANDOFF_TIMEOUT));
            assert!(message.contains("message"), "{message}");
        }
        pty.draw(with_text(CLAUDE_WORKING).as_bytes());
        assert!(tick(&mut pty, 1_805) == keeper::Update::Waiting);
        pty.draw(CLAUDE_WORKING.as_bytes());
        assert!(tick(&mut pty, 1_806) == accepted);
        assert_eq!(written.text(), "\r");
    }
}

/// The same moment just before the switch, once the next login's client has shown its editor. The
/// conversation still goes on there, unless more than that stands in the way.
// [limit.switch]
#[test]
fn a_resumed_client_that_is_busy_for_a_moment_takes_over_once_it_rests() {
    use WalkOutcome::{Committed, Exhausted, Withdrawn};
    use vapor_vt::samples::{
        CLAUDE_COMMAND_APPROVAL, CLAUDE_IDLE, CLAUDE_LIMIT_MENU, CLAUDE_WORKING,
    };
    let says =
        |state: &str, frame: &str| format!("\x1b]7501;state={state}:app=claude-code\x07{frame}");
    let (works, rests) = (says("working", CLAUDE_WORKING), says("idle", CLAUDE_IDLE));
    let brief = format!("{works}{rests}");
    let long = [&*works; 12];
    let asks = says("blocked", CLAUDE_COMMAND_APPROVAL);
    let draft = says("idle", &CLAUDE_IDLE.replace("❯ ", "❯ A draft"));
    // One frame can arrive in two reads.
    let (opens, closes) = ("\x1b[?2026h", format!("{works}\x1b[?2026l"));
    const KEY: &str = "x";
    const EXIT: &str = "exit";
    for (name, frames, expected) in [
        ("one read", vec![&*brief], Committed),
        ("several looks", [&long[..], &[&*rests]].concat(), Committed),
        ("two reads", vec![opens, &*closes, &*rests], Committed),
        ("no rest", vec![&*works], Exhausted),
        ("an exit", vec![&*works, EXIT], Exhausted),
        ("a question", vec![&*works, &*asks], Exhausted),
        ("a draft", vec![&*works, &*draft], Exhausted),
        ("a limit", vec![&*works, CLAUDE_LIMIT_MENU], Exhausted),
        // The person goes on in the client that has reached its limit.
        ("a key", vec![&*works, &*works, KEY], Withdrawn),
        ("a new conversation", vec![&*brief], Exhausted),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("original");
        fs::write(&log, "limit").unwrap();
        let mark = stage::capture_watermark(&log).unwrap();
        let login = |id| claude_account(id, dir.path(), AccountReadiness::Ready);
        let (mut active, _tx, _, pace) = idle_handoff_client();
        active.account = login("claude:a");
        active.draw(CLAUDE_LIMIT_MENU.as_bytes());
        let (mut rep, tx, _, _) = idle_handoff_client();
        rep.account = login("claude:b");
        rep.resumed =
            (name != "a new conversation").then(|| "11111111-2222-3333-4444-555555555555".into());
        let router = InputRouter::new(Arc::clone(&active.writer));
        let (polls, exited) = (Arc::new(AtomicUsize::new(0)), Arc::<AtomicBool>::default());
        let (seen, input, ends) = (
            Arc::clone(&polls),
            Arc::clone(&router.input),
            Arc::clone(&exited),
        );
        let frames: Vec<_> = frames.into_iter().map(str::to_owned).collect();
        rep.child = Box::new(FakeChild {
            each_poll: Some(Arc::new(move || {
                match frames.get(seen.fetch_add(1, Ordering::Relaxed)) {
                    Some(key) if key == KEY => {
                        let _ = input.observe(key.as_bytes());
                    }
                    Some(exit) if exit == EXIT => ends.store(true, Ordering::Relaxed),
                    Some(frame) => tx.send(PtyEvent::Output(frame.clone().into())).unwrap(),
                    None => {}
                }
            })),
            exited,
            ..FakeChild::default()
        });
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_string_lossy());
        config.handoff_dir = dir.path().join("handoffs");
        config.pace = pace;
        let lease = |key, account: &AccountRecord| vapor_proto::Lease {
            token: LeaseToken(key),
            session_id: config.session_id.clone(),
            host_id: vapor_proto::HostId("fixture".into()),
            account_id: account.id.clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Frontier,
            acquired_at_secs: 1,
            expires_at_secs: 300,
        };
        let mut rotation = InPlaceRotation::new(Some(lease(1, &active.account)));
        let _ = rotation.step(RotationInput::LimitDetected {
            now_secs: 2,
            watermark: Some(mark.clone()),
            reason: "limit".into(),
        });
        let _ = rotation.step(RotationInput::ReplacementLeased {
            now_secs: 3,
            lease: lease(2, &rep.account),
            handoff: vapor_proto::HandoffBundle {
                handoff_id: "fixture".into(),
                session_id: config.session_id.clone(),
                cwd: config.cwd.clone(),
                source_provider: ProviderKind::Claude,
                target_provider: ProviderKind::Claude,
                source_account: active.account.id.clone(),
                target_account: rep.account.id.clone(),
                active_prompt: None,
                recent_turns: vec![],
                last_final_answer_index: None,
                background_note: None,
                redacted_screen_tail: String::new(),
                staged_transcript_path: None,
                watermark: Some(mark),
                continuation_prompt: String::new(),
            },
        });
        let (effects, _) = rotation.step(RotationInput::ReplacementAdmitted { now_secs: 4 });
        let failures = FailureReader::new(&active, &config.cwd);
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        let mut tracker = StatusTracker::new(
            runner.config.session_id.clone(),
            Instant::now(),
            runner.config.pace,
        );
        let began = Instant::now();
        let (outcome, ..) = runner
            .drive_rotation_effects(
                effects,
                &LeaseHeartbeat::default(),
                &mut rotation,
                &mut active,
                &mut Some(rep),
                &mut Vec::new(),
                &mut None,
                &mut tracker,
                &mut Vec::new(),
                &router,
                WalkEvidence {
                    launch_request: None,
                    waiting: &[],
                    agy_snapshot: None,
                    forward: None,
                    checkpoint: None,
                    source: stage::HandoffSource {
                        path: None,
                        action: stage::HandoffAction::Resume,
                        previous: None,
                    },
                    warning: false,
                    failure_id: None,
                    reader: &failures,
                    use_reserve: false,
                    anew: false,
                    input_at_detection: router.input_generation(),
                },
            )
            .unwrap();
        assert!(outcome == expected, "{name}");
        // Only a client that goes on working is worth the whole wait.
        let (polls, waited) = (polls.load(Ordering::Relaxed), began.elapsed());
        assert_eq!(polls > 30, name == "no rest", "{name}: {polls} polls");
        assert!(polls <= 30 || waited >= pace.enter_delay * 20, "{waited:?}");
    }
}

#[test]
fn a_paste_drawn_after_forty_five_seconds_is_typed_and_sent_once() {
    check_late_paste(PasteResponse::LateEcho);
}

#[test]
fn a_silent_client_gets_no_second_paste_before_or_after_the_deadline() {
    check_late_paste(PasteResponse::Silent);
}

// [limit.other-client] The replacement can stay on its welcome screen without creating
// a conversation. A blank prompt tells the person nothing about the missing handoff.
#[test]
fn a_blank_client_after_the_handoff_deadline_says_whether_vapor_pressed_enter() {
    let rule = "─".repeat(164);
    let welcome = format!(
        "\x1b[?1049h\x1b[2J\x1b[H  >_ OpenAI Codex (v0.180.0)\r\n     ~/work\r\n\
         \r\n⚠ Heads up, you have less than 10% of your weekly limit left. Run /status for a breakdown.\r\n\
         \x1b[42;3HLocal  ⌃x b cycle\r\n  ⚠ weekly limit: 9% left · resets at 8:39 PM on 5 Jan · /status\r\n\
         {rule}\r\n› Ask Codex to do anything\r\n{rule}\r\n  GPT-6.3 Astra max · ~/work\r\n  \
         ← for agents · ? for shortcuts     ⚠ 7 warnings · f2 to view\x1b[45;3H"
    );
    use ProviderKind::{Antigravity, Claude, Codex};
    for (provider, cols, pasted, entered) in [
        (Codex, 40, false, false),
        (Codex, 60, true, false),
        (Codex, 80, true, true),
        (Codex, 164, false, false),
        (Codex, 164, true, false),
        (Codex, 164, true, true),
        (Claude, 80, true, true),
        (Antigravity, 80, true, false),
        (ProviderKind::Grok, 80, true, false),
    ] {
        let small = format!(
            "\x1b[?1049h{}",
            match provider {
                Claude => vapor_vt::samples::CLAUDE_IDLE,
                Codex => vapor_vt::samples::CODEX_IDLE,
                ProviderKind::Grok => vapor_vt::samples::GROK_IDLE,
                Antigravity => vapor_vt::samples::ANTIGRAVITY_IDLE,
            }
        );
        let welcome = if cols == 164 { &welcome } else { &small };
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.provider = provider;
        pty.screen = VtScreen::new(48, cols, SCREEN_SCROLLBACK);
        pty.draw(welcome.as_bytes());
        assert!(ScreenView::read(&pty).at_empty_prompt);
        let now = Instant::now();
        let text = "Read the previous conversation.";
        let id = "handoff-0123456789abcdef";
        let mut keep = keeper::Keeper::handoff(text, Some(id), 0, now);
        keep.wrote(pasted.then_some(pty.last_change), entered, now);
        pty.keeper = Some(Box::new(keep));
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let mut reader = FailureReader::new(&pty, "/work");
        let config = RunnerConfig::new(pty.provider, "/work");
        let mut tick = |pty: &mut LivePty, seconds| {
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(pty),
                now + keeper::DEADLINE + Duration::from_secs(seconds),
            )
            .unwrap()
        };
        assert!(tick(&mut pty, 0) == keeper::Update::Notice);
        let mut host = Vec::new();
        pty.show_saved_handoff(&mut host, &config.handoff_dir, id)
            .unwrap();
        assert!(
            host.is_empty(),
            "the recovery notice must survive on the alternate screen"
        );
        let status = pty.supervision_status(&ScreenView::read(&pty)).unwrap();
        let (kind, words) = status.attention.unwrap();
        assert_eq!(kind, AttentionKind::Error);
        assert!(words.contains("Handoff timed out"), "{words}");
        assert!(words.contains(&format!("/handoffs/{id}.json")), "{words}");
        assert!(words.contains("recap"), "{words}");
        assert_eq!(words.contains("last turn"), entered, "{words}");
        assert_eq!(words.contains("pressed Enter"), entered, "{words}");
        assert_eq!(
            words.contains("didn't press Enter"),
            pasted && !entered,
            "{words}"
        );
        assert_eq!(words.contains("didn't paste"), !pasted, "{words}");
        assert!(!words.contains(text));
        let mut notice = renewal::SwitchNotice::new();
        let mut shown = VtScreen::new(48, cols, SCREEN_SCROLLBACK);
        shown.feed(welcome.as_bytes());
        let cursor = shown.cursor();
        let original = shown.visible_lines();
        let mut show = |pty: &LivePty, host: &mut Vec<u8>| {
            pty.show_handoff_notice(&ScreenView::read(pty), &mut notice, host)
                .unwrap();
        };
        show(&pty, &mut host);
        shown.feed(&host);
        let expected = if cols == 164 { id } else { "Open Needs you." };
        assert!(
            shown
                .visible_lines()
                .iter()
                .any(|line| line.contains(expected)),
            "{cols}: {words}"
        );
        assert_eq!(shown.cursor(), cursor);
        assert_eq!(pty.screen.visible_lines(), original);
        host.clear();
        assert!(tick(&mut pty, 1) == keeper::Update::Waiting);
        show(&pty, &mut host);
        assert!(host.is_empty(), "a stable pane shouldn't redraw");
        let draft = match provider {
            Codex => {
                vapor_vt::samples::CODEX_IDLE.replace("Ask Codex to do anything", "My own draft")
            }
            Claude => vapor_vt::samples::CLAUDE_IDLE.replace("❯ ", "❯ My own draft"),
            ProviderKind::Grok => vapor_vt::samples::GROK_IDLE
                .replace("❯             ", "❯ My own draft")
                .replace("Shift+Tab:mode", "Enter:send"),
            Antigravity => vapor_vt::samples::ANTIGRAVITY_IDLE.replace(">", "> My own draft"),
        };
        pty.draw(draft.as_bytes());
        tick(&mut pty, 2);
        show(&pty, &mut host);
        assert!(!notice.is_shown());
        assert!(
            pty.screen
                .visible_lines()
                .iter()
                .any(|line| line.contains("My own draft"))
        );
        assert!(written.text().is_empty());
    }
}

#[test]
fn a_redraw_or_record_growth_allows_one_replacement_paste() {
    check_late_paste(PasteResponse::Welcome);
    check_late_paste(PasteResponse::LogGrew);
}

#[test]
fn a_lost_paste_is_retried_once_with_a_three_megabyte_record() {
    check_late_paste(PasteResponse::LongHistory);
}

#[test]
fn a_logged_prompt_before_a_burst_of_tool_output_prevents_a_second_paste() {
    check_late_paste(PasteResponse::LoggedBurst);
}

#[test]
fn a_first_handoff_can_retry_after_a_redraw_before_antigravity_creates_its_log() {
    check_late_paste(PasteResponse::FirstTurn);
}

enum PasteResponse {
    LateEcho,
    Silent,
    Welcome,
    LogGrew,
    LongHistory,
    LoggedBurst,
    FirstTurn,
}

fn check_late_paste(response: PasteResponse) {
    use vapor_vt::samples::{ANTIGRAVITY_IDLE, CODEX_IDLE, CODEX_WORKING};
    let text = "Run the checks";
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("rollout.jsonl");
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    let first_turn = matches!(response, PasteResponse::FirstTurn);
    let (provider, idle, kind) = if first_turn {
        (
            ProviderKind::Antigravity,
            ANTIGRAVITY_IDLE,
            keeper::Kind::Handoff,
        )
    } else {
        (ProviderKind::Codex, CODEX_IDLE, keeper::Kind::Queued)
    };
    pty.provider = provider;
    pty.draw(idle.as_bytes());
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let mut reader = FailureReader::new(&pty, "/work");
    let clean = "{\"type\":\"session_meta\"}\n";
    if first_turn {
        reader.child_pid = None;
        reader.native_id = None;
        reader.agy_brain = Some(dir.path().to_owned());
    } else {
        reader.child_pid = Some(42);
        reader.tree_path = Some(log.clone());
        if matches!(response, PasteResponse::LongHistory) {
            let large = "x".repeat(3 * 1024 * 1024);
            fs::write(
                &log,
                format!("{{\"type\":\"response_item\",\"data\":\"{large}\"}}\n{clean}"),
            )
            .unwrap();
        } else {
            fs::write(&log, clean).unwrap();
        }
    }
    let mut config = RunnerConfig::new(pty.provider, "/work");
    config.pace = pace;
    let now = Instant::now();
    let mut keep = keeper::Keeper::new(kind, text, 0, now);
    assert!(
        pty.write_handoff_part(
            text.as_bytes(),
            &mut io::sink(),
            false,
            Duration::ZERO,
            |_| true
        )
        .unwrap()
    );
    keep.wrote(pty.paste_screen.take(), false, now);
    pty.keeper = Some(Box::new(keep));
    let mut tick = |pty: &mut LivePty, seconds| {
        // The Codex writer stays open through every redraw.
        reader.probed_output = Some(pty.last_change);
        pty.keep_prompt(
            &mut io::sink(),
            router.typing(),
            &config,
            &mut reader,
            &ScreenView::read(pty),
            now + Duration::from_secs(seconds),
        )
        .unwrap()
    };
    tick(&mut pty, 0);
    pty.draw(b"\x1b]0;title only\x07");
    if matches!(response, PasteResponse::Welcome) {
        pty.draw(CODEX_IDLE.replace("Done.", "Welcome.").as_bytes());
    }
    tick(&mut pty, 19);
    assert_eq!(written.text(), text);
    if matches!(response, PasteResponse::Welcome) {
        // Even a visible redraw cannot authorize a retry on a partial record.
        fs::write(&log, format!("{clean}{{\"type\":")).unwrap();
    } else if matches!(
        response,
        PasteResponse::Silent | PasteResponse::LateEcho | PasteResponse::LogGrew
    ) {
        // Rewriting the same bytes is not growth.
        fs::write(&log, clean).unwrap();
    }
    tick(&mut pty, 20);
    assert_eq!(written.text(), text);
    match response {
        PasteResponse::LateEcho => {
            for second in 21..45 {
                assert!(tick(&mut pty, second) == keeper::Update::Waiting);
            }
            assert_eq!(written.text(), text);
            pty.draw(
                CODEX_IDLE
                    .replace("Ask Codex to do anything", text)
                    .as_bytes(),
            );
            assert!(tick(&mut pty, 45) == keeper::Update::Enter(keeper::Kind::Queued));
            pty.draw(CODEX_WORKING.as_bytes());
            assert!(tick(&mut pty, 46) == keeper::Update::Accepted(keeper::Kind::Queued));
            assert_eq!(written.text(), format!("{text}\r"));
            assert!(pty.keeper.is_none());
            return;
        }
        PasteResponse::Silent => {
            assert!(tick(&mut pty, 599) == keeper::Update::Waiting);
            assert!(pty.blocked_handoff.is_none());
            assert!(tick(&mut pty, 600) == keeper::Update::Notice);
            assert!(tick(&mut pty, 601) == keeper::Update::Waiting);
            assert!(pty.blocked_handoff.is_some());
            assert_eq!(written.text(), text);
            return;
        }
        PasteResponse::FirstTurn | PasteResponse::LongHistory => {
            pty.draw(idle.replace("\x1b[H", "\x1b[HWelcome.\r\n").as_bytes());
        }
        PasteResponse::LoggedBurst => {
            let user = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
            let tool = serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(DEFAULT_TAIL_BYTES)}});
            fs::write(&log, format!("{clean}{user}\n{tool}\n{clean}")).unwrap();
            assert!(tick(&mut pty, 22) == keeper::Update::Accepted(kind));
            assert!(pty.keeper.is_none());
            assert_eq!(written.text(), text);
            return;
        }
        PasteResponse::Welcome => fs::write(&log, clean).unwrap(),
        PasteResponse::LogGrew => {
            fs::write(&log, format!("{clean}{{\"type\":")).unwrap();
            tick(&mut pty, 21);
            assert_eq!(written.text(), text);
            fs::write(&log, clean.repeat(2)).unwrap();
        }
    }
    tick(&mut pty, 22);
    tick(&mut pty, 43);
    let expected = format!("{text}{text}\r");
    assert_eq!(written.text(), expected);
    assert!(pty.blocked_handoff.is_none());
    assert!(tick(&mut pty, 600) == keeper::Update::Notice);
    assert!(tick(&mut pty, 601) == keeper::Update::Waiting);
    assert!(pty.blocked_handoff.is_some());
    let working = if first_turn {
        vapor_vt::samples::ANTIGRAVITY_WORKING
    } else {
        CODEX_WORKING
    };
    pty.draw(working.as_bytes());
    assert!(matches!(tick(&mut pty, 602), keeper::Update::Accepted(_)));
    assert!(pty.blocked_handoff.is_none());
    assert_eq!(written.text(), expected);
}

#[test]
fn a_logged_request_alone_ends_delivery_even_with_a_stale_draft() {
    for (visible, late) in [(false, false), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("rollout.jsonl");
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.account.provider = ProviderKind::Codex;
        pty.account.id = AccountId("codex:late".into());
        pty.started_at = UNIX_EPOCH;
        let text = "Read the saved answer.";
        let idle = vapor_vt::samples::CODEX_IDLE;
        if visible {
            pty.draw(idle.replace("Ask Codex to do anything", text).as_bytes());
        } else {
            pty.draw(idle.as_bytes());
        }
        let mut reader = FailureReader::new(&pty, &pty.cwd);
        reader.child_pid = Some(42);
        reader.probed_output = Some(pty.last_change);
        reader.tree_path = Some(log.clone());
        let now = Instant::now();
        let mut keep = keeper::Keeper::new(keeper::Kind::Handoff, text, 0, now);
        keep.wrote(Some(pty.last_change), true, now);
        pty.keeper = Some(Box::new(keep));
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let config = RunnerConfig::new(pty.provider, "/work");
        let mut tick = |pty: &mut LivePty, elapsed| {
            pty.keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(pty),
                now + elapsed,
            )
            .unwrap()
        };
        let result = if late {
            fs::write(&log, "{\"type\":\"session_meta\"}\n").unwrap();
            assert!(tick(&mut pty, keeper::DEADLINE) == keeper::Update::Notice);
            assert!(pty.blocked_handoff.is_some());
            // Codex 0.180 can record the request without a user_message event.
            let user = serde_json::json!({"type":"response_item","payload":{
                "type":"message","role":"user","content":[{"type":"input_text","text":text}]
            }});
            fs::write(&log, format!("{user}\n")).unwrap();
            tick(&mut pty, keeper::DEADLINE + Duration::from_secs(1))
        } else {
            let user = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
            fs::write(&log, format!("{user}\n")).unwrap();
            tick(&mut pty, Duration::from_secs(88))
        };
        assert!(matches!(
            result,
            keeper::Update::Accepted(keeper::Kind::Handoff)
        ));
        assert!(pty.keeper.is_none());
        assert!(pty.blocked_handoff.is_none());
        assert!(written.text().is_empty());
    }
}

/// Claude queues a message that comes while it is busy, and the editor is empty again. Vapor would
/// type the message a second time.
#[test]
fn a_message_in_the_clients_own_queue_counts_as_delivered() {
    let text = "Read the saved answer.";
    for (queued_at, delivered) in [
        ("2100-01-01T00:00:00.000Z", true),
        // The same words from before the paste belong to an earlier message.
        ("2026-01-01T00:00:00.000Z", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        let id = "11111111-2222-4333-8444-000000000005";
        let project = dir
            .path()
            .join("projects")
            .join(claude::slug_for_cwd(&pty.cwd));
        fs::create_dir_all(&project).unwrap();
        let row = serde_json::json!({"type":"queue-operation","operation":"enqueue",
            "timestamp":queued_at,"sessionId":id,"content":text});
        fs::write(project.join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
        let mut reader = FailureReader::new(&pty, &pty.cwd);
        reader.child_pid = None;
        reader.native_id = Some(id.into());
        reader.config_dir = Some(dir.path().to_owned());
        let now = Instant::now();
        let mut keep = keeper::Keeper::new(keeper::Kind::Handoff, text, 0, now);
        keep.wrote(Some(pty.last_change), true, now);
        pty.keeper = Some(Box::new(keep));
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let config = RunnerConfig::new(pty.provider, "/work");
        let result = pty
            .keep_prompt(
                &mut io::sink(),
                router.typing(),
                &config,
                &mut reader,
                &ScreenView::read(&pty),
                now + Duration::from_secs(5),
            )
            .unwrap();
        let accepted = result == keeper::Update::Accepted(keeper::Kind::Handoff);
        assert_eq!(accepted, delivered);
        assert_eq!(pty.keeper.is_none(), delivered);
        assert!(written.text().is_empty());
    }
}

#[test]
fn a_logged_limit_must_wait_for_the_first_visible_frame() {
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.screen = VtScreen::new(24, 100, SCREEN_SCROLLBACK);
    pty.draw(b"\x1b]2;Starting\x07");
    assert!(!pty.transcript_limit_current(u64::MAX));
    pty.draw(b"Unrecognized layout");
    assert!(pty.transcript_limit_current(u64::MAX));
    pty.draw(b"\x1b[2J\x1b[H");
    assert!(!pty.transcript_limit_current(u64::MAX));
}

/// Claude Code says that it waits for the person when its sign-in is gone. Its turn is over then,
/// and its record named the failure before that report.
#[test]
fn a_logged_failure_counts_although_the_client_asks_for_a_sign_in() {
    use vapor_proto::ScreenDoubt;
    const SIGN_IN: &[u8] = b"\x1b]7501;state=blocked:app=claude-code:kind=auth:msg=TG9naW4=\x07";
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
    // Without a turn before it, the client can't take a request.
    pty.draw(SIGN_IN);
    assert!(pty.delivery_refusal(false, false).is_some());
    pty.draw(b"\x1b]7501;state=working:app=claude-code\x07");
    assert!(!pty.transcript_limit_current(u64::MAX));
    std::thread::sleep(Duration::from_millis(2));
    let failed_at = unix_ms(SystemTime::now());
    std::thread::sleep(Duration::from_millis(2));
    // It can say so more than once.
    for _ in 0..2 {
        pty.draw(SIGN_IN);
        assert_eq!(pty.native_activity(), SessionActivity::NeedsYou);
        assert!(pty.transcript_limit_current(failed_at));
        let view = ScreenView::read(&pty);
        assert!(view.at_empty_prompt);
        assert_eq!(pty.doubt(&view, |_| None, Instant::now()), None);
        // Once the person has signed in, the turn goes on right here.
        assert!(pty.can_continue(&view));
        assert_eq!(pty.delivery_refusal(false, false), None);
    }
    // Questions that only the person can answer hold the session, and so does a turn.
    let doubt = Some(ScreenDoubt::Dialog);
    for (report, doubt) in [
        ("state=blocked:app=claude-code:kind=permission", doubt),
        ("state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=", doubt),
        ("state=working:app=claude-code", None),
    ] {
        pty.draw(SIGN_IN);
        pty.draw(format!("\x1b]7501;{report}\x07").as_bytes());
        assert!(!pty.transcript_limit_current(u64::MAX), "{report}");
        let view = ScreenView::read(&pty);
        assert!(!pty.can_continue(&view), "{report}");
        let seen = pty.doubt(&view, |_| None, Instant::now());
        assert_eq!(seen.map(|(why, _)| why), doubt, "{report}");
    }
}

#[test]
fn a_known_full_writer_prevents_screen_review_while_the_preview_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    reader.child_pid = None;
    reader.agy_brain = Some(dir.path().to_owned());
    let id = "11111111-2222-4333-8444-000000000003";
    let logs = dir.path().join(id).join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let full = logs.join("transcript_full.jsonl");
    let output = pty.last_change;
    assert!(matches!(
        reader.read_completed_turn(output),
        CompletedTurnRead::NoTranscript
    ));
    let request = serde_json::json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "step_index":3,"content":"Wait for me."});
    fs::write(&full, format!("{request}\n")).unwrap();
    assert!(matches!(
        reader.antigravity_writer(vec![full.clone()]),
        Err(AntigravityWriterError::WaitingForPreview)
    ));
    // The earlier miss is cached. Neither the cache nor a closed writer
    // can turn the old answer on screen into the latest completed turn.
    for frame in [output, output + Duration::from_secs(1)] {
        assert!(matches!(
            reader.read_completed_turn(frame),
            CompletedTurnRead::NotCompleted
        ));
    }
    let primary = logs.join("transcript.jsonl");
    let reply = serde_json::json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":4,"created_at":"2026-12-13T01:00:02Z","content":"Waiting."});
    for file in [&primary, &full] {
        fs::write(file, format!("{request}\n{reply}\n")).unwrap();
    }
    assert!(matches!(
        reader.read_completed_turn(output + Duration::from_secs(2)),
        CompletedTurnRead::Found(turn) if turn.assistant_response == "Waiting."
    ));
}

#[test]
fn an_antigravity_sign_in_error_needs_a_complete_current_record() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("transcript.jsonl");
    let full = dir.path().join("transcript_full.jsonl");
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    reader.started_at = UNIX_EPOCH;
    let error = serde_json::json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE",
        "step_index":2,"created_at":"2026-12-13T01:00:02Z","error":"authentication expired; please sign in again"});
    assert!(reader.parse_failure(&error.to_string()).is_none());
    let mut held = error.clone();
    held["error"] =
        serde_json::json!("Your account is blocked due to a Terms of Service violation.");
    assert!(reader.parse_failure(&held.to_string()).is_none());
    let block = reader.parse_failure(&format!("{held}\n")).unwrap();
    assert_eq!(block.kind, FailureKind::AccountHeld);
    let row = format!("{error}\n");
    let failure = reader.parse_failure(&row).unwrap();
    fs::write(&primary, &row).unwrap();
    let current = || reader.verifies(Some(&primary), &failure.id);
    assert!(current());
    fs::write(&full, format!("{row}{{")).unwrap();
    assert!(!current());
    let next = serde_json::json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "step_index":3,"content":"Wait for me."});
    fs::write(&full, format!("{row}{next}\n")).unwrap();
    assert!(!current());
    fs::write(&full, &row).unwrap();
    assert!(current());
    reader.started_at = UNIX_EPOCH + Duration::from_millis(failure.at_ms);
    assert!(!reader.verifies(Some(&primary), &failure.id));
}

#[test]
fn a_newer_full_step_vetoes_an_antigravity_retry_at_paste_and_enter() {
    let dir = tempfile::tempdir().unwrap();
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    reader.child_pid = None;
    reader.agy_brain = Some(dir.path().to_owned());
    let id = "11111111-2222-4333-8444-000000000003";
    reader.set_native_id(Some(id));
    let logs = dir.path().join(id).join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let primary = logs.join("transcript.jsonl");
    let full = logs.join("transcript_full.jsonl");
    let error = serde_json::json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE",
        "step_index":2,"created_at":"2026-12-13T01:00:02Z","error":"UNAVAILABLE (code 503)"});
    fs::write(&primary, format!("{error}\n")).unwrap();
    let output = pty.last_change;
    for later in [
        serde_json::json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
            "step_index":3,"created_at":"2026-12-13T01:00:03Z","content":"Finished."}),
        serde_json::json!({"type":"USER_INPUT","source":"USER","status":"DONE",
            "step_index":3,"content":"Wait for me."}),
        serde_json::json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE",
            "step_index":3,"error":"quota exceeded"}),
    ] {
        fs::write(&full, format!("{error}\n")).unwrap();
        assert!(matches!(
            reader.continuation_failure(output),
            FailureRead::Ready(Some(f)) if f.kind == FailureKind::Transient
        ));
        fs::write(&full, format!("{error}\n{later}\n")).unwrap();
        assert!(matches!(
            reader.continuation_failure(output),
            FailureRead::Ready(None)
        ));
    }
    fs::write(&full, format!("{error}\n{{")).unwrap();
    assert!(matches!(
        reader.continuation_failure(output),
        FailureRead::Ready(None)
    ));
}

#[test]
fn a_server_error_after_work_of_any_length_is_tried_again() {
    use serde_json::{Value, json};
    let id = "11111111-2222-4333-8444-000000000003";
    let at = "2026-12-23T09:00:00Z";
    // Five megabytes of work, one step of them three megabytes long.
    let work = |row: &dyn Fn(String) -> Value| -> Vec<Value> {
        (std::iter::once(3_000_000).chain([20_000; 100]))
            .map(|size| row("x".repeat(size)))
            .collect()
    };
    let claude = |mut row: Value| {
        row["sessionId"] = id.into();
        row["timestamp"] = at.into();
        row
    };
    let codex = |kind: &str, payload: Value| json!({"type":kind,"timestamp":at,"payload":payload});
    let step = |kind: &str, source: &str, key: &str, text: &str| json!({"type":kind,"source":source,"status":"DONE","created_at":at,key:text});
    let claude_rows = [
        vec![claude(
            json!({"type":"user","message":{"role":"user","content":"Build it."}}),
        )],
        work(&|output| {
            claude(json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"one","content":output}]}}))
        }),
        vec![claude(json!({"type":"assistant","isApiErrorMessage":true,
            "error":"server_error","apiErrorStatus":503,
            "message":{"role":"assistant","content":[{"type":"text","text":"API Error"}]}}))],
    ];
    let codex_rows = |running: Vec<Value>| {
        [
            vec![
                codex("event_msg", json!({"type":"task_started","turn_id":"one"})),
                codex(
                    "event_msg",
                    json!({"type":"user_message","message":"Build it."}),
                ),
            ],
            work(&|output| {
                codex(
                    "response_item",
                    json!({"type":"function_call_output","call_id":"one","output":output}),
                )
            }),
            running,
            vec![codex(
                "event_msg",
                json!({"type":"task_complete","turn_id":"one","last_agent_message":null,
                    "error":{"message":"Try later","codex_error_info":"server_overloaded"}}),
            )],
        ]
    };
    let agent = codex(
        "event_msg",
        json!({"type":"item_completed","item":{"type":"CollabAgentToolCall",
            "agents_states":{"one":{"status":"running"}}}}),
    );
    let mut antigravity_rows = [
        vec![step(
            "USER_INPUT",
            "USER_EXPLICIT",
            "content",
            "<USER_REQUEST>\nBuild it.\n</USER_REQUEST>",
        )],
        work(&|output| step("GENERIC", "MODEL", "content", &output)),
        vec![step(
            "ERROR_MESSAGE",
            "SYSTEM",
            "error",
            "Deadline exceeded",
        )],
    ]
    .concat();
    for (number, row) in antigravity_rows.iter_mut().enumerate() {
        row["step_index"] = number.into();
    }
    for (provider, place, rows) in [
        (
            ProviderKind::Claude,
            format!("projects/{}/{id}.jsonl", claude::slug_for_cwd("/work")),
            claude_rows.concat(),
        ),
        (
            ProviderKind::Codex,
            "rollout.jsonl".into(),
            codex_rows(Vec::new()).concat(),
        ),
        // One of its agents goes on by itself.
        (
            ProviderKind::Codex,
            "rollout.jsonl".into(),
            codex_rows(vec![agent]).concat(),
        ),
        (
            ProviderKind::Antigravity,
            format!("{id}/.system_generated/logs/transcript.jsonl"),
            antigravity_rows,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(place);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        assert!(text.len() > 5_000_000);
        fs::write(&path, text).unwrap();
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.provider = provider;
        let output = pty.last_change;
        let mut reader = FailureReader::new(&pty, "/work");
        reader.set_native_id(Some(id));
        reader.config_dir = Some(dir.path().to_owned());
        reader.agy_brain = Some(dir.path().to_owned());
        reader.child_pid = None;
        if provider == ProviderKind::Codex {
            reader.child_pid = Some(42);
            reader.tree_path = Some(path);
            reader.probed_output = Some(output);
        }
        let failure = loop {
            match reader.continuation_failure(output) {
                FailureRead::Pending => std::thread::yield_now(),
                FailureRead::Ready(failure) => break failure,
                FailureRead::Reconnected { .. } => {
                    panic!("a transcript cannot verify connectivity")
                }
            }
        };
        let kind = failure.map(|failure| failure.kind);
        assert_eq!(kind, Some(FailureKind::Transient), "{provider:?}");
    }
}

#[test]
fn the_antigravity_log_and_full_reply_can_arrive_separately_without_output() {
    let dir = tempfile::tempdir().unwrap();
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    let id = "11111111-2222-4333-8444-000000000003";
    reader.child_pid = None;
    reader.agy_brain = Some(dir.path().to_owned());
    reader.set_native_id(Some(id));
    let output = pty.last_change;
    let now = Instant::now();
    let mut watch = TranscriptWatch::default();
    assert!(matches!(
        reader.read_completed_turn(output),
        CompletedTurnRead::NoTranscript
    ));
    assert!(!watch.changed(&mut reader, output, now, pace));

    let logs = dir.path().join(id).join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let primary = logs.join("transcript.jsonl");
    let full = logs.join("transcript_full.jsonl");
    let request = serde_json::json!({"type":"USER_INPUT","source":"USER","status":"DONE",
        "step_index":1,"content":"<USER_REQUEST>\nCheck both builds.\n</USER_REQUEST>"});
    let rest = " Which target should I deploy?";
    let mut reply = serde_json::json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":2,"created_at":"2026-12-13T01:00:02Z",
        "content":format!("Passed.\n<truncated {} bytes>\n", rest.len()),
        "truncated_fields":["content"]});
    fs::write(&primary, format!("{request}\n{reply}\n")).unwrap();
    reader.probe_finished = now.checked_sub(Duration::from_secs(6));
    assert!(watch.changed(&mut reader, output, now + Duration::from_secs(6), pace));
    assert!(matches!(
        reader.read_completed_turn(output),
        CompletedTurnRead::NotCompleted
    ));
    let revision = stage::TranscriptRevision::read(&primary).unwrap();
    assert!(
        AntigravityLimitSnapshot::read(&revision)
            .unwrap()
            .answer_ms
            .is_some()
    );
    reply["truncated_fields"] = serde_json::json!([]);
    reply["content"] = serde_json::json!(format!("Passed.{rest}"));
    fs::write(&full, reply.to_string()).unwrap();
    assert!(matches!(
        reader.read_completed_turn(output),
        CompletedTurnRead::NotCompleted
    ));
    fs::write(&full, format!("{reply}\n")).unwrap();
    assert!(watch.changed(&mut reader, output, now + Duration::from_secs(7), pace));
    let CompletedTurnRead::Found(turn) = reader.read_completed_turn(output) else {
        panic!("waiting despite the full reply")
    };
    assert_eq!(turn.assistant_response, reply["content"]);
    assert!(!watch.changed(&mut reader, output, now + Duration::from_secs(8), pace));
    assert!(written.text().is_empty());
}

#[test]
fn an_old_refusal_stays_history_until_somebody_asks_the_client_for_something() {
    let (mut pty, _reader, _written, _pace) = idle_handoff_client();
    let conversation = vapor_vt::samples::CLAUDE_LIMIT_HISTORY.as_bytes();
    let limited = |pty: &LivePty| is_limit_state(ScreenView::read(pty).classification).is_some();
    pty.draw(conversation);
    assert!(limited(&pty), "a client that opened nothing");
    pty.opening_history = Some((0, 0));
    // A client draws the conversation again after its window changed.
    for _ in 0..2 {
        pty.draw(conversation);
        assert!(!limited(&pty));
    }
    // A newer release of Vapor that takes the client over has to know it, too.
    assert!(pty.client_carry().only_opened);
    pty.enters_written.set(1);
    assert!(limited(&pty));
    assert!(!pty.client_carry().only_opened);
}

// [limit.switch] Claude Code can take its time after Enter. Until it draws something, its screen
// still ends in what another login refused, and this one isn't full.
#[test]
fn an_old_refusal_stays_history_until_claude_code_draws_after_an_enter() {
    let conversation = vapor_vt::samples::CLAUDE_LIMIT_HISTORY.as_bytes();
    let (mut pty, _reader, written, pace) = idle_handoff_client();
    pty.opening_history = Some((0, 0));
    pty.draw(conversation);
    let state = |pty: &LivePty| {
        let view = ScreenView::read(pty);
        let limited = is_limit_state(view.classification).is_some();
        (limited, view.at_empty_prompt)
    };
    assert_eq!(state(&pty), (false, true));
    let line = "Resume the guide check";
    let delivery = pty
        .deliver_prompt(line, &mut Vec::new(), &pace, false, || false)
        .unwrap();
    assert_eq!(written.text(), format!("{line}\r"));
    assert_eq!(delivery, PromptDelivery::Unconfirmed);
    // Neither full nor ready for another line.
    assert_eq!(state(&pty), (false, false));
    // Another size of the window is no answer.
    pty.resize(TermSize {
        rows: 26,
        cols: 100,
    });
    assert_eq!(state(&pty), (false, false));
    // The next release of Vapor couldn't tell what the client drew since.
    assert!(!pty.client_carry().only_opened);
    // This login refuses the turn, too. No later Enter turns that into history.
    pty.draw(conversation);
    assert_eq!(state(&pty), (true, false));
    pty.record_enter();
    assert_eq!(state(&pty), (true, false));
}

/// Codex keeps the refusal with the turn that it ended, and shows it again when it opens the
/// conversation. Each login would seem to be full.
#[test]
fn an_old_refusal_in_a_codex_conversation_is_history() {
    let (mut pty, _reader, _written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    let state = |pty: &LivePty| {
        let view = ScreenView::read(pty);
        let limited = is_limit_state(view.classification).is_some();
        (limited, view.at_empty_prompt)
    };
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert_eq!(state(&pty), (true, false), "a client that opened nothing");
    pty.opening_history = Some((0, 0));
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert_eq!(state(&pty), (false, true));
    assert!(
        pty.write_handoff_part(b"\r", &mut Vec::new(), false, Duration::ZERO, |_| true)
            .unwrap()
    );
    assert!(!pty.client_carry().only_opened);
    assert!(
        pty.delivery_refusal(true, true).is_none(),
        "writing Enter cannot turn the previous login's warning into a new refusal"
    );
    assert_eq!(state(&pty), (false, false));
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert_eq!(state(&pty), (true, false));
}

// [limit.switch]
#[test]
fn codex_history_stays_old_until_the_client_redraws_after_a_worker_turn() {
    let (mut pty, _reader, written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    pty.opening_history = Some((0, 0));
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert!(!pty.send_turn_if(b"\r", || false).unwrap());
    assert!(ScreenView::read(&pty).at_empty_prompt);
    assert!(pty.send_turn_if(b"\r", || true).unwrap());
    assert_eq!(written.text(), "\r");
    let view = ScreenView::read(&pty);
    assert!(is_limit_state(view.classification).is_none());
    assert!(!view.at_empty_prompt);
    pty.draw(b"\x1b[5;26Ht");
    let view = ScreenView::read(&pty);
    assert!(
        is_limit_state(view.classification).is_none(),
        "updating the folder in the footer cannot renew the old refusal"
    );
    assert!(!view.at_empty_prompt);
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert!(is_limit_state(ScreenView::read(&pty).classification).is_some());
}

// [limit.switch]
#[test]
fn codex_history_stays_old_when_the_composer_clears_after_a_handoff() {
    let (mut pty, _reader, written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    pty.opening_history = Some((0, 0));
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert!(ScreenView::read(&pty).at_empty_prompt);
    pty.draw(b"\x1b[3;3H\x1b[KCheck the tests");
    assert!(
        pty.write_handoff_part(b"\r", &mut Vec::new(), false, Duration::ZERO, |_| true)
            .unwrap()
    );
    assert_eq!(written.text(), "\r");
    pty.draw(b"\x1b[3;3H\x1b[KAsk Codex to do anything");
    assert!(
        pty.delivery_refusal(true, true).is_none(),
        "clearing the composer cannot renew the old refusal"
    );
    let view = ScreenView::read(&pty);
    assert!(is_limit_state(view.classification).is_none());
    assert!(!view.at_empty_prompt);
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    assert!(is_limit_state(ScreenView::read(&pty).classification).is_some());
}

// [limit.switch]
#[test]
fn codex_history_stays_old_until_the_notice_itself_is_written_again() {
    let (mut pty, _reader, _written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    // The final period occupies the last cell, where the cursor stays put.
    pty.screen = VtScreen::new(24, 52, 0);
    pty.opening_history = Some((0, 0));
    let history = vapor_vt::samples::CODEX_USAGE_LIMIT
        .strip_prefix("\x1b[2J\x1b[H")
        .unwrap()
        .replace(" · ", " • ");
    pty.draw(format!("\x1b[2J\x1b[H• Earlier output\r\n{history}").as_bytes());
    assert!(ScreenView::read(&pty).at_empty_prompt);
    assert!(pty.send_turn_if(b"\r", || true).unwrap());
    pty.draw("\x1b[H• Updated output".as_bytes());
    let view = ScreenView::read(&pty);
    assert!(is_limit_state(view.classification).is_none());
    assert!(!view.at_empty_prompt);

    // A new refusal can overwrite the old one without clearing it first.
    let epoch = pty.screen.screen_epoch();
    pty.draw(b"\x1b[2;1H");
    for byte in history.lines().next().unwrap().as_bytes().chunks(1) {
        pty.draw(byte);
    }
    assert_eq!(pty.screen.screen_epoch(), epoch);
    assert!(is_limit_state(ScreenView::read(&pty).classification).is_some());
}

fn codex_refusal_with_an_unchanged_mark(history: &str, update: &[u8]) {
    let (mut pty, _reader, written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    pty.opening_history = Some((0, 0));
    pty.draw(history.as_bytes());
    assert!(ScreenView::read(&pty).at_empty_prompt);
    assert!(pty.send_turn_if(b"\r", || true).unwrap());
    assert_eq!(written.text(), "\r");
    assert!(is_limit_state(ScreenView::read(&pty).classification).is_none());
    pty.draw(update);
    assert!(is_limit_state(classify(to_vt_provider(pty.provider), &pty.screen)).is_some());
    assert!(is_limit_state(ScreenView::read(&pty).classification).is_some());
}

// [limit.switch]
#[test]
fn codex_history_accepts_a_new_refusal_body_after_a_worker_turn() {
    codex_refusal_with_an_unchanged_mark(
        vapor_vt::samples::CODEX_USAGE_LIMIT,
        b"\x1b[1;3H\x1b[KYou've hit your usage limit. Try again at 5:42 PM.",
    );
}

// [limit.switch]
#[test]
fn codex_history_accepts_a_refusal_replacing_an_earlier_error() {
    let history = vapor_vt::samples::CODEX_USAGE_LIMIT.replace(
        "You’ve hit your usage limit. Try again at 3:13 PM.",
        "Earlier error",
    );
    assert!(history.contains("■ Earlier error"));
    codex_refusal_with_an_unchanged_mark(
        &history,
        b"\x1b[1;3H\x1b[KYou've hit your usage limit. Try again at 5:42 PM.",
    );
}

// [limit.switch]
#[test]
fn codex_history_accepts_a_changed_reset_time_on_the_original_row() {
    codex_refusal_with_an_unchanged_mark(vapor_vt::samples::CODEX_USAGE_LIMIT, b"\x1b[1;45H5:42");
}

// [limit.switch]
#[test]
fn codex_history_accepts_a_changed_reset_time_on_a_wrapped_row() {
    let history = vapor_vt::samples::CODEX_USAGE_LIMIT.replace("Try again at ", "Try again at\r\n");
    codex_refusal_with_an_unchanged_mark(&history, b"\x1b[2;1H5:42");
}

fn codex_updates_an_earlier_error(update: &str) {
    let (mut pty, _reader, _written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    pty.opening_history = Some((0, 0));
    let history =
        vapor_vt::samples::CODEX_USAGE_LIMIT.replace("\x1b[H", "\x1b[H■ Earlier output\r\n");
    pty.draw(history.as_bytes());
    assert!(ScreenView::read(&pty).at_empty_prompt);
    assert!(pty.send_turn_if(b"\r", || true).unwrap());
    pty.draw(update.as_bytes());
    assert!(is_limit_state(classify(to_vt_provider(pty.provider), &pty.screen)).is_some());
    let view = ScreenView::read(&pty);
    assert!(is_limit_state(view.classification).is_none());
    assert!(!view.at_empty_prompt);
}

// [limit.switch]
#[test]
fn codex_history_stays_old_after_scrolling_over_an_unrelated_error() {
    codex_updates_an_earlier_error("\x1b[H■ Updated output\x1b[1S");
}

// [limit.switch]
#[test]
fn codex_history_stays_old_when_an_identical_rewrite_is_on_another_row() {
    codex_updates_an_earlier_error("\x1b[H■ You’ve hit your usage limit. Try again at 3:13 PM.");
}

// [limit.switch]
#[test]
fn codex_history_stays_old_when_an_identical_rewrite_scrolls_away() {
    codex_updates_an_earlier_error(
        "\x1b[H■ You’ve hit your usage limit. Try again at 3:13 PM.\x1b[1S",
    );
}

fn codex_repeats_refusal_before_rows_move(motion: &str) {
    let history =
        vapor_vt::samples::CODEX_USAGE_LIMIT.replace("\x1b[H", "\x1b[H■ Earlier output\r\n");
    let update = format!("\x1b[2;1H■ You’ve hit your usage limit. Try again at 3:13 PM.{motion}");
    codex_refusal_with_an_unchanged_mark(&history, update.as_bytes());
}

// [limit.switch]
#[test]
fn codex_history_accepts_a_repeated_refusal_that_scrolls_but_stays_visible() {
    codex_repeats_refusal_before_rows_move("\x1b[1S");
}

// [limit.switch]
#[test]
fn codex_history_keeps_the_fresh_refusal_after_an_earlier_duplicate_scrolls_away() {
    codex_repeats_refusal_before_rows_move(
        "\x1b[H■ You’ve hit your usage limit. Try again at 3:13 PM.\x1b[1S",
    );
    // Recycling the first row repeatedly must not displace a visible copy.
    let mut repaint =
        "\x1b[H\x1b[2K■ You’ve hit your usage limit. Try again at 3:13 PM.".repeat(200);
    repaint.push_str("\x1b[1S");
    codex_repeats_refusal_before_rows_move(&repaint);
}

// [limit.switch]
#[test]
fn codex_history_accepts_a_repeated_refusal_before_a_row_insert_below_it() {
    codex_repeats_refusal_before_rows_move("\x1b[10;1H\x1b[L");
}

fn codex_turn_in_split_panes(left: &str, right: &str) -> LivePty {
    let (mut pty, _reader, _written, _pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.account.provider = ProviderKind::Codex;
    pty.screen = VtScreen::new(24, 122, 0);
    pty.opening_history = Some((0, 0));
    for (a, b) in [
        (left, right),
        ("", ""),
        ("» Ask Codex to do anything", "›"),
        ("", ""),
        (
            "  GPT-6.3 Astra max · ~/src/demo · Main [default]",
            "  GPT-6.3 Astra max · ~/src/demo · Side",
        ),
        ("  ← for agents · ? for shortcuts · ⌃/ for side", ""),
    ] {
        pty.draw(format!("{a:60}│{b}\r\n").as_bytes());
    }
    assert!(ScreenView::read(&pty).at_empty_prompt);
    assert!(pty.send_turn_if(b"\r", || true).unwrap());
    pty
}

// [limit.switch]
#[test]
fn codex_history_ignores_updates_in_the_other_pane_on_the_same_row() {
    let notice = "■ You’ve hit your usage limit. Try again at 3:13 PM.";
    let other = "■ Earlier error";
    for (left, right, update, reset) in [(notice, other, 62, 45), (other, notice, 1, 106)] {
        let mut pty = codex_turn_in_split_panes(left, right);
        pty.draw(format!("\x1b[1;{update}H■ Updated error").as_bytes());
        let view = ScreenView::read(&pty);
        assert!(is_limit_state(view.classification).is_none());
        assert!(!view.at_empty_prompt);
        pty.draw(format!("\x1b[1;{reset}H5:42").as_bytes());
        assert!(is_limit_state(ScreenView::read(&pty).classification).is_some());
    }
}

// [limit.switch]
#[test]
fn codex_history_accepts_an_identical_refusal_in_a_different_pane() {
    let notice = "■ You’ve hit your usage limit. Try again at 3:13 PM.";
    let mut pty = codex_turn_in_split_panes("■ Earlier error", notice);
    pty.draw("\x1b[1;3HYou’ve hit your usage limit. Try again at 3:13 PM.".as_bytes());
    assert_eq!(
        vapor_vt::codex_limit_notices_at_width(&pty.screen.visible_lines(), pty.screen.cols())
            .map(|item| item.map(|n| n.text)),
        [Some(notice.to_owned()), Some(notice.to_owned())]
    );
    assert!(is_limit_state(ScreenView::read(&pty).classification).is_some());
}

#[test]
fn a_client_with_the_same_conversation_hears_only_what_it_cannot_know() {
    let dir = tempfile::tempdir().unwrap();
    let source = claude_account("claude:first", dir.path(), AccountReadiness::Ready);
    let next = claude_account("claude:next", dir.path(), AccountReadiness::Ready);
    let bundle = |action, note: Option<String>| {
        let mut bundle = claude::ClaudeAdapter::build_session_handoff(
            &SessionId("fixture".into()),
            dir.path().to_str().unwrap(),
            &source,
            &next,
            "Limit reached",
            dir.path(),
            stage::HandoffSource {
                path: None,
                action,
                previous: None,
            },
        )
        .unwrap();
        bundle.background_note = note;
        bundle
    };
    let (cut_off, finished) = (stage::HandoffAction::Resume, stage::HandoffAction::Recap);
    let unread = || Some(stage::UNREAD.to_owned());
    let note = || Some("Two shells ended. Start them again.".to_owned());
    let long = || {
        Some(format!(
            "Two shells ended. {}.",
            "Start them again ".repeat(80)
        ))
    };
    for (action, note, typed) in [
        (cut_off, None, Some(CONTINUE_PROMPT.to_owned())),
        (cut_off, unread(), Some(CONTINUE_PROMPT.to_owned())),
        (finished, unread(), None),
        (
            cut_off,
            note(),
            Some(format!(
                "{CONTINUE_PROMPT} Two shells ended. Start them again."
            )),
        ),
        (
            cut_off,
            long(),
            Some(format!("{CONTINUE_PROMPT} Two shells ended.")),
        ),
        (finished, None, None),
        (
            finished,
            note(),
            Some("Vapor: Two shells ended. Start them again.".into()),
        ),
    ] {
        // The handoff leaves to the person what nobody could read.
        let saved = if note == unread() { finished } else { action };
        assert_eq!(recap::go_on(&bundle(saved, note), action), typed);
    }

    let mut waiting: Vec<claude::Waiting> = serde_json::from_value(serde_json::json!([
        {"text": "Also cover the timeout.", "typed": true},
        {"text": "<task-notification>done</task-notification>", "typed": false},
    ]))
    .unwrap();
    let typed = |waiting: &[claude::Waiting], in_the_handoff: &[_]| -> Vec<String> {
        recap::waiting(waiting, in_the_handoff)
            .map(|prompt| prompt.text)
            .collect()
    };
    // The file for another client holds what is not from the person.
    assert_eq!(typed(&waiting, &waiting), ["Also cover the timeout."]);
    let both = typed(&waiting, &[]);
    assert_eq!(both[0], "Also cover the timeout.");
    assert!(both[1].starts_with("Vapor: ") && both[1].contains("The person did not write it."));
    assert!(both[1].ends_with(&waiting.pop().unwrap().text));
}

#[test]
fn the_launch_request_survives_a_second_limit_without_replacing_a_recorded_turn() {
    let dir = tempfile::tempdir().unwrap();
    let source = claude_account("claude:first", dir.path(), AccountReadiness::Ready);
    let next = codex_account("codex:next", "Next", dir.path(), false);
    let action = stage::HandoffAction::Resume;
    let mut bundle = claude::ClaudeAdapter::build_session_handoff(
        &SessionId("fixture".into()),
        dir.path().to_str().unwrap(),
        &source,
        &next,
        "Limit reached",
        dir.path(),
        stage::HandoffSource {
            path: None,
            action,
            previous: None,
        },
    )
    .unwrap();
    let request = "Review the tests.";
    let turn = |role: &str, text: &str| vapor_proto::PublicTurn {
        role: role.into(),
        text: text.into(),
    };
    // A session that was opened again starts in a conversation with older answers.
    let earlier = [turn("user", "Fix the build."), turn("assistant", "Fixed.")];
    let on_record = |later: &[vapor_proto::PublicTurn], answer: Option<usize>| {
        let mut bundle = bundle.clone();
        bundle.recent_turns = [&earlier[..], later].concat();
        bundle.last_final_answer_index = answer;
        bundle.active_prompt = Some("Fix the build.".into());
        let missing = recap::keep_launch_request(&mut bundle, Some(request), dir.path()).unwrap();
        let named = bundle.active_prompt.as_deref() == Some(request);
        assert_eq!(missing, named);
        assert_eq!(missing, bundle.background_note.is_some());
        !missing
    };
    assert!(!on_record(&[], Some(1)));
    assert!(on_record(&[turn("user", request)], Some(1)));
    assert!(on_record(&[turn("user", "A later request")], Some(1)));
    let done = [turn("user", request), turn("assistant", "Tests passed.")];
    assert!(on_record(&done, Some(3)));

    let mut private = bundle.clone();
    private.source_provider = ProviderKind::Antigravity;
    let with_path = "Review the tests.\n.system_generated/logs/transcript.jsonl";
    assert!(recap::keep_launch_request(&mut private, Some(with_path), dir.path()).unwrap());
    let public = private.active_prompt.unwrap();
    assert!(public.contains(request));
    assert!(!public.contains("transcript.jsonl"));

    assert!(recap::keep_launch_request(&mut bundle, Some(request), dir.path()).unwrap());
    let forwarded = action.forward(&bundle, &source, dir.path()).unwrap();
    assert_eq!(forwarded.active_prompt.as_deref(), Some(request));
    assert!(
        forwarded
            .background_note
            .as_deref()
            .unwrap()
            .contains("unanswered")
    );
    assert!(!forwarded.continuation_prompt.contains(request));
}

#[test]
fn resetting_the_goal_discards_queued_and_partly_drawn_titles() {
    let mut config = RunnerConfig::new(ProviderKind::Codex, ".");
    config.initial_prompt = Some("x".repeat(19_001));
    let mut context = ConversationContext::new(&config);
    let mut followup = AutoFollowup::new(true, 1, 0, config.pace);
    let mut continuation = Continuation::new(true, 0);
    let mut inbox = InboxAtExit {
        inbox: Inbox::new(config.pace),
        link: None,
    };
    context
        .titles
        .feed(b"\x1b]2;Prior task\x07\x1b]2;Still old");
    followup.client_replaced(1, 0);
    assert_eq!(context.followup_goal(), config.initial_prompt.as_deref());
    context.reset(&mut inbox, &mut continuation, &mut followup, &mut None);
    context.titles.feed(b" text\x07");
    assert!(context.take_title(None).is_none());
    assert!(context.followup_goal().is_none());
    context.titles.feed(b"\x1b]2;New task\x07");
    context.facts.task = context.take_title(Some(Instant::now()));
    assert_eq!(context.followup_goal(), Some("New task"));
    assert!(context.initial_goal.is_none());
}

#[test]
fn the_session_goal_survives_title_changes() {
    let mut config = RunnerConfig::new(ProviderKind::Claude, ".");
    let title = Some("Build complete");
    let goal = |config: &RunnerConfig| {
        let mut context = ConversationContext::new(config);
        context.facts.task = title.map(str::to_owned);
        context.followup_goal().map(str::to_owned)
    };
    assert_eq!(goal(&config).as_deref(), title);
    config.initial_prompt = Some("  ".into());
    assert_eq!(goal(&config).as_deref(), title);
    config.initial_prompt = Some(format!("{} Ask first.", "line ".repeat(500)));
    assert_eq!(goal(&config), config.initial_prompt);
}

// [queue.first] [queue.changed] A preview has no key. Redrawing the
// pane must not transfer an old shortcut to the other editor.
#[test]
fn a_question_preview_tracks_the_client_and_its_active_pane() {
    use crate::client::question::Link;
    use vapor_notify::question::{Input, Value};
    let (mut pty, _tx, written, _) = idle_handoff_client();
    pty.resize(TermSize {
        rows: 30,
        cols: 160,
    });
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let link = Link::default();
    let mut questions = question::Questions::default();
    let mut draw = |client, text: &str| {
        pty.provider = client;
        pty.draw(format!("\x1b[2J\x1b[H{}", text.replace('\n', "\r\n")).as_bytes());
        pty.last_change = Instant::now().checked_sub(APPROVAL_REDRAW_SETTLE).unwrap();
        let view = ScreenView::read(&pty);
        questions.observe(&link, &mut pty, &view, router.selection());
        link.shown().0
    };
    let queue = "? Which build?\n\n• Working (11s • esc to interrupt)\n\n• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer\n\n› \x1b[2mAsk Codex to do anything\x1b[22m\n\n  GPT-6.3 Astra persistent · ~/demo";
    let split = |s: &str| {
        let other = format!("{}› My draft\n\n  GPT-6 high · ~", "\n".repeat(8));
        s.replace("\x1b[2m", "")
            .replace("\x1b[22m", "")
            .lines()
            .zip(other.lines())
            .map(|(l, r)| format!("{l:76}│{r}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let progress = queue.replace("? Which build?", "• Ran tests");
    let single = draw(ProviderKind::Codex, queue).unwrap();
    assert!(single.input == Input::Reveal);
    let divided = draw(ProviderKind::Codex, &split(&progress)).expect("split queue");
    assert_ne!(divided.id, single.id);
    assert_eq!(divided.original, "1 question waiting in Codex");
    assert!(divided.input == Input::InPane);
    assert!(!divided.accepts(&Value::Reveal));
    let named = draw(ProviderKind::Codex, &split(queue)).unwrap();
    assert_eq!(named.original, "Which build?");
    assert!(!named.accepts(&Value::Reveal));
    let plain = draw(ProviderKind::Codex, &progress).unwrap();
    assert!(plain.input == Input::Reveal);
    assert_eq!(plain.original, "1 question waiting in Codex");
    assert!(draw(ProviderKind::Codex, "").is_none());

    let page = "? Which format?\n? Which platform?\n\nQuestion\n────────────────────────────────────────────────────────────\n\nQuestion 1/2: Which format?\n\n> 1. PNG\n  2. JPEG\n  3. Write-in...\n\n  ↑/↓ navigate · enter next · esc skip\nesc to cancel                   ⚑ 1 needs you · alt+[ agents";
    let first = draw(ProviderKind::Antigravity, page).expect("first page");
    let next = page
        .replace("1/2: Which format?", "2/2: Which platform?")
        .replace("enter next", "← back · enter submit all");
    let second = draw(ProviderKind::Antigravity, &next).expect("next page");
    assert_eq!(first.original, "Which format?");
    assert_eq!(second.original, "Which platform?");
    assert!(second.input == Input::InPane);
    assert_ne!(first.id, second.id);
    assert!(!second.accepts(&Value::Choice(1)));
    assert!(draw(ProviderKind::Antigravity, "").is_none());
    assert!(written.text().is_empty());
}

// [queue.first] [queue.changed] The shortcut opens the queue from the
// main prompt. A draft can block that key while work scrolls the title away.
#[test]
fn a_draft_keeps_the_queued_title_without_offering_the_blocked_shortcut() {
    use crate::client::question::Link;
    use vapor_notify::question::{Answer, Input, Value};
    for (keys, draft) in [
        ("private", "private"),
        ("\x1b[A", "recalled"),
        ("\x1b[A", "Yes, keep both"),
        ("\x1b[A", "1. compare"),
        ("", "[2] compare\n  both versions"),
        ("\x1b[A", "Ask Codex to do anything"),
        ("\x1b[A\x01", "Ask Codex to do anything"),
        ("", "already here"),
        ("", "\x1b[2mAsk Codex to do anything\x1b[22m\n  second line"),
    ] {
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let link = Link::default();
        let mut questions = question::Questions::default();
        let mut draw = |above: &str, draft: &str| {
            let frame = format!(
                "\x1b[2J\x1b[H{above}\n\n• Working (11s • esc to interrupt)\n\n\
             • Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer\n\n\
             › {draft}\n\n  GPT-6.3 Astra persistent · ~/demo"
            );
            pty.draw(frame.replace('\n', "\r\n").as_bytes());
            pty.last_change = Instant::now().checked_sub(APPROVAL_REDRAW_SETTLE).unwrap();
            let view = ScreenView::read(&pty);
            for _ in 0..2 {
                questions.observe(&link, &mut pty, &view, router.selection());
            }
            link.shown().0.unwrap()
        };
        let (title, empty) = ("? Which build?", "\x1b[2mAsk Codex to do anything\x1b[22m");
        let first = draw(title, empty);
        assert!(first.input == Input::Reveal);
        if !keys.is_empty() {
            router.forward(keys.as_bytes());
        }
        let held = draw(
            if keys.is_empty() {
                "• Ran tests"
            } else {
                title
            },
            draft,
        );
        assert_eq!(held.original, "Which build?");
        assert!(held.input == Input::InPane, "{draft:?}");
        assert_ne!(held.id, first.id);
        assert!(!held.accepts(&Value::Reveal));
        for id in [first.id, held.id] {
            link.receive(Answer {
                id,
                value: Value::Reveal,
                issued_ms: continuous_millis().unwrap(),
            });
            assert!(draw("• Ran tests", draft) == held);
        }
        router.forward(b"\x15");
        let back = draw(title, empty);
        assert!(back.input == Input::Reveal);
        assert!(back.id > held.id);
        assert_eq!(written.text(), format!("{keys}\x15"));
    }
}

// [queue.unsure] The guard looks up to 18 rows above the menu. At
// 61 columns the earlier message is still there when the queue opens.
#[test]
fn a_usage_match_keeps_the_question_but_blocks_every_answer_key() {
    use crate::client::question::Link;
    use vapor_notify::question::{Answer, Input, Value};
    let (mut pty, _tx, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let link = Link::default();
    let mut questions = question::Questions::default();
    let mut draw = |text: &str, paid: bool| {
        pty.draw(format!("\x1b[2J\x1b[H{}", text.replace('\n', "\r\n")).as_bytes());
        pty.last_change = Instant::now().checked_sub(APPROVAL_REDRAW_SETTLE).unwrap();
        assert_eq!(offers_paid_usage(&pty.screen), paid);
        let view = ScreenView::read(&pty);
        questions.observe(&link, &mut pty, &view, router.selection());
        link.shown()
    };
    let answer = |id, value| {
        link.receive(Answer {
            id,
            value,
            issued_ms: continuous_millis().unwrap(),
        });
    };
    let queue = "› Buy extra\n\n? Which build?\n\n• Working (1s • esc to interrupt)\n\n\
        • Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer\n\n\
        › \x1b[2mAsk Codex to do anything\x1b[22m\n\n  GPT-6.3 Astra persistent · ~/demo";
    let before = draw(queue, false).0.unwrap();
    assert!(before.input == Input::Reveal);
    answer(before.id, Value::Reveal);
    draw(queue, false);
    assert_eq!(written.text(), "\x1b[1;2D");
    let open = "• Queued follow-up inputs\n\n  Which build?\n\n  › 1. Desktop\n    2. Phone\n    3. Other\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
    let guarded = format!("› Buy extra\n\n{open}");
    let (form, took) = draw(&guarded, true);
    assert!(took.is_some_and(|t| t.id == before.id && t.pressed));
    let form = form.unwrap();
    assert!(form.original.starts_with("Which build?"));
    assert!(!form.original.contains("Buy extra"));
    assert!(form.input == Input::InPane);
    assert!(!form.accepts(&Value::Choice(1)));
    answer(form.id, Value::Choice(1));
    assert!(draw(&guarded, true).0.as_ref() == Some(&form));

    // Scrolling the message away restores the controls. A payment
    // warning before the answer arrives must revoke them immediately.
    let clear = draw(open, false).0.unwrap();
    assert_ne!(form.id, clear.id);
    assert!(clear.accepts(&Value::Choice(2)));
    answer(clear.id, Value::Choice(2));
    let (closed, took) = draw(&guarded, true);
    assert!(closed.is_none());
    assert!(took.is_some_and(|t| t.id == clear.id && !t.pressed));
    assert!(draw(&guarded, true).0.unwrap().input == Input::InPane);
    let menu = "› 1. Keep waiting\n  2. Switch to usage credits\n  enter continue · esc back";
    assert!(draw(menu, true).0.is_none());
    assert_eq!(written.text(), "\x1b[1;2D");
}

// [queue.unsure] An option that mentions billing keeps the entire
// prompt in the pane, regardless of which choice the pointer is on.
#[test]
fn a_guarded_question_is_read_only_in_every_terminal_form() {
    use crate::client::question::Link;
    use vapor_notify::question::{Input, Value};
    for (client, text) in [
        (
            ProviderKind::Codex,
            "Question 1/1 (1 unanswered)\nWhich topic?\n› 1. Parser\n  2. Billing\ntab to add notes | enter to submit answer | esc to interrupt",
        ),
        (
            ProviderKind::Claude,
            "──────────────────────────────\n  Ask · Topic\n\n  Which topic?\n  ❯ 1. Parser\n    2. Billing\n    3. Type something else\n\n  ↑/↓ to navigate · enter to select · esc to cancel",
        ),
        (
            ProviderKind::Antigravity,
            "Question\n──────────────────────────────\n\nQuestion 1/1: Which topic?\n\n> 1. Parser\n  2. Billing\n  3. Write-in...\n\n  ↑/↓ navigate · enter submit · esc skip\nesc to cancel                   ⚑ 1 needs you · alt+[ agents",
        ),
    ] {
        let (mut pty, _tx, written, _) = idle_handoff_client();
        pty.provider = client;
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let link = Link::default();
        pty.draw(format!("\x1b[2J\x1b[H{}", text.replace('\n', "\r\n")).as_bytes());
        assert!(offers_paid_usage(&pty.screen));
        let view = ScreenView::read(&pty);
        question::Questions::default().observe(&link, &mut pty, &view, router.selection());
        let form = link.shown().0.unwrap_or_else(|| panic!("{client:?}"));
        let prompt = if client == ProviderKind::Codex {
            vapor_vt::question::codex_prompt(&form.original)
        } else {
            &form.original
        };
        assert!(prompt.starts_with("Which topic?"), "{client:?}");
        assert!(form.input == Input::InPane);
        assert!(!form.accepts(&Value::Choice(2)));
        assert!(written.text().is_empty());
    }
}

// [queue.first] [queue.changed] Work can scroll the announcement away
// while the same count stays above the editor. A new announcement must
// retire the previous action even if the count didn't move.
#[test]
fn a_queued_title_survives_progress_but_not_a_replacement() {
    use crate::client::question::Link;
    use vapor_notify::question::{Answer, Input, Value};
    let (mut pty, _tx, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let link = Link::default();
    let mut questions = question::Questions::default();
    let mut draw = |above: &str, count: &str| {
        let screen = format!(
            "\x1b[2J\x1b[H{above}\n\n• Working (11s • esc to interrupt)\n\n\
             • Queued follow-up inputs\n  ? {count}\n    ⇧← to answer\n\n\
             › \x1b[2mAsk Codex to do anything\x1b[22m\n\n  GPT-6.3 Astra persistent · ~/demo"
        );
        pty.draw(screen.replace('\n', "\r\n").as_bytes());
        pty.last_change = Instant::now().checked_sub(APPROVAL_REDRAW_SETTLE).unwrap();
        let view = ScreenView::read(&pty);
        assert!(view.working_question);
        questions.observe(&link, &mut pty, &view, router.selection());
        link.shown().0.unwrap()
    };
    let first = draw("? Which build?", "1 question");
    assert_eq!(first.original, "Which build?");
    assert!(first.input == Input::Reveal);
    assert!(draw("• Ran the tests", "1 question · 19s") == first);
    let second = draw("? Which project?", "1 question · 9s");
    assert_eq!(second.original, "Which project?");
    assert_ne!(first.id, second.id);
    link.receive(Answer {
        id: first.id,
        value: Value::Reveal,
        issued_ms: continuous_millis().unwrap(),
    });
    assert!(draw("• Ran the tests", "1 question") == second);
    assert!(written.text().is_empty());
    let conflict = draw("? Which project?\n\n? Which file?", "1 question");
    assert_eq!(conflict.original, "1 question waiting in Codex");
    assert_ne!(conflict.id, second.id);
    assert!(conflict.input == Input::Reveal);
    assert!(draw("• Ran the tests", "1 question") == conflict);
    assert_eq!(
        draw("• More work", "2 questions").original,
        "2 questions waiting in Codex"
    );
    // [queue.unsure] A wrap can divide a word as well as two words.
    for text in [
        "? password=example",
        "? passwor\n  d=example",
        "? Which ghp_Samp\n  le1Sample?",
        "? Use --password\n  example",
    ] {
        let hidden = draw(text, "1 question");
        assert_eq!(hidden.original, "1 question waiting in Codex");
        assert!(hidden.input == Input::Reveal);
        assert!(draw("• More work", "1 question") == hidden);
    }
    let group = draw("? Which build?\n\n? passwor\n  d=example", "2 questions");
    assert_eq!(group.original, "2 questions waiting in Codex");
    assert!(group.input == Input::Reveal);
}

#[test]
fn the_first_writer_can_close_while_the_terminal_is_still_busy() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("rollout.jsonl");
    fs::write(&log, "{}\n").unwrap();
    let (mut pty, _tx, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    let now = Instant::now();
    let output = pty.last_change;
    reader.child_pid = Some(42);
    reader.probe_finished = Some(now);
    reader.probed_output = Some(output);
    let (tx, result) = mpsc::sync_channel(1);
    reader.probe = Some(ConversationProbe { output, result });
    tx.send(Some(log.clone())).unwrap();
    reader.watch_first_writer(false, output, now);
    assert!(reader.last_verified_codex.is_none());
    // Redrawing cannot bypass the retry throttle or consume an older
    // generation. A result for the current frame is immediately usable.
    let repaint = output + Duration::from_millis(2);
    reader.watch_first_writer(true, repaint, now + Duration::from_millis(2));
    assert!(reader.last_verified_codex.is_none());
    assert!(reader.probe.is_some());
    let (tx, result) = mpsc::sync_channel(1);
    reader.probe = Some(ConversationProbe {
        output: repaint,
        result,
    });
    tx.send(Some(log.clone())).unwrap();
    reader.watch_first_writer(true, repaint, now + Duration::from_millis(4));
    assert!(reader.probe.is_none());
    assert_eq!(reader.last_verified_codex.as_ref(), Some(&log));
    // Another repaint after discovery cannot launch a background scan.
    reader.watch_first_writer(
        true,
        repaint + Duration::from_secs(1),
        now + Duration::from_secs(1),
    );
    assert!(reader.probe.is_none());
    assert!(reader.waiting_for_writer.is_none());
    assert!(written.text().is_empty());
}

#[test]
fn only_a_submission_can_shorten_a_missing_writer_retry() {
    let (mut pty, _tx, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    let now = Instant::now();
    let idle = Duration::from_secs(5);
    assert_eq!(reader.writer_retry_after(now), idle);
    for (elapsed, delay_ms) in [(0, 200), (6, 200), (12, 1_000), (94, 1_000), (120, 5_000)] {
        let at = now + Duration::from_secs(elapsed);
        reader.watch_first_writer(true, now, at);
        assert_eq!(
            reader.writer_retry_after(at),
            Duration::from_millis(delay_ms)
        );
    }
    let at = now + Duration::from_secs(121);
    reader.watch_first_writer(false, now, at);
    reader.watch_first_writer(true, now, at);
    assert_eq!(reader.writer_retry_after(at), Duration::from_millis(200));
    reader.watch_first_writer(false, now, at);
    assert_eq!(reader.writer_retry_after(at), idle);
    reader.last_verified_codex = Some(PathBuf::from("known.jsonl"));
    reader.watch_first_writer(true, now, at);
    assert_eq!(reader.writer_retry_after(at), idle);
    assert!(written.text().is_empty());
}

#[test]
fn a_late_write_to_a_verified_log_after_close_wakes_once_without_new_input() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("rollout.jsonl");
    let (mut pty, _tx, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let mut reader = FailureReader::new(&pty, &pty.cwd);
    reader.child_pid = Some(42);
    let now = Instant::now();
    let output = pty.last_change;
    reader.probed_output = Some(output);
    reader.probe_finished = Some(now);
    reader.last_verified_codex = Some(log.clone());
    // A previous scan verified this file. The process no longer holds it
    // open, so a failure lookup alone cannot report the new revision.
    let mut watch = TranscriptWatch::default();
    let step = Duration::from_secs(1);
    fs::write(&log, "first\n").unwrap();
    assert!(watch.changed(&mut reader, output, now, pace));
    assert!(!watch.changed(&mut reader, output, now + step, pace));
    fs::write(&log, "second\n").unwrap();
    for ms in 1..1_000 {
        assert!(!watch.changed(
            &mut reader,
            output,
            now + step + Duration::from_millis(ms),
            pace
        ));
    }
    assert!(watch.changed(&mut reader, output, now + step * 2, pace));
    assert!(!watch.changed(&mut reader, output, now + step * 3, pace));
    reader.last_verified_codex = None;
    fs::write(&log, "unowned\n").unwrap();
    assert!(!watch.changed(&mut reader, output, now + step * 4, pace));
    assert!(reader.last.is_none());
    assert!(written.text().is_empty());
}

#[test]
fn an_unfamiliar_failure_reports_one_error_without_a_switch_and_clears_on_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("rollout.jsonl");
    let (mut pty, _tx, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let mut reader = FailureReader::new(&pty, "/work");
    let now = Instant::now();
    reader.started_at = UNIX_EPOCH;
    reader.child_pid = Some(42);
    reader.probed_output = Some(now);
    reader.tree_path = Some(log.clone());
    let error = r#"{"type":"event_msg","timestamp":"2026-12-12T01:00:12.000Z","payload":{"type":"task_complete","error":{"message":"Request rejected\nby workspace","codex_error_info":"other"}}}"#;
    fs::write(&log, format!("{error}\n")).unwrap();
    let mut tracker = StatusTracker::new(SessionId("session".into()), now, Pace::default());
    let failure = reader.read_fresh_failure(now).unwrap();
    assert!(reader.read_fresh_usage_limit(now).is_none());
    assert!(!reader.verifies(Some(&log), &failure.id));
    let (limit, notice) = split_failure(Some(failure.clone()));
    assert!(limit.is_none());
    tracker.set_base(notice.unwrap());
    assert!(tracker.poll(now, 1, false).is_none());
    assert!(
        matches!(tracker.poll(now + Duration::from_secs(1), 2, false),
        Some(PoolEvent::SessionStatus { attention: Some(a), .. })
            if a.kind == AttentionKind::Error && a.message == "Request rejected by workspace")
    );
    assert!(
        tracker
            .poll(now + Duration::from_secs(2), 3, false)
            .is_none()
    );
    reader.started_at = UNIX_EPOCH + Duration::from_millis(failure.at_ms);
    assert!(reader.read_fresh_failure(now).is_none());
    reader.started_at = UNIX_EPOCH;
    fs::write(
        &log,
        format!("{error}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\"}}}}\n"),
    )
    .unwrap();
    assert!(reader.read_fresh_failure(now).is_none());
    tracker.set_base(Status::working());
    assert!(matches!(
        tracker.poll(now + Duration::from_secs(3), 4, false),
        Some(PoolEvent::SessionStatus {
            attention: None,
            ..
        })
    ));
    assert!(written.text().is_empty());
}

#[test]
fn a_same_length_replacement_with_the_same_timestamp_invalidates_failure_cache() {
    let dir = unique_temp_dir("refusal-cache");
    let log = dir.join("rollout.jsonl");
    let update = dir.join("new.jsonl");
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let mut reader = FailureReader::new(&pty, "/tmp/example");
    let output = Instant::now();
    reader.started_at = UNIX_EPOCH;
    reader.child_pid = Some(42);
    reader.probed_output = Some(output);
    reader.tree_path = Some(log.clone());
    let original = r#"{"type":"event_msg","timestamp":"2026-12-12T01:00:12.000Z","payload":{"type":"task_complete","error":{"codex_error_info":"usage_limit_exceeded"}}}"#;
    let other = original.replace("usage_limit_exceeded", "other_error_reported");
    assert_eq!(original.len(), other.len());
    for (row, limited) in [(&other[..], false), (original, true), (&other[..], false)] {
        fs::write(&update, format!("{row}\n")).unwrap();
        fs::File::options()
            .write(true)
            .open(&update)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        fs::rename(&update, &log).unwrap();
        assert_eq!(reader.read_fresh_usage_limit(output).is_some(), limited);
    }
}

#[test]
fn a_new_conversation_cannot_inherit_a_verified_writer_or_its_pending_probe() {
    let (mut pty, _tx, _, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    let mut reader = FailureReader::new(&pty, "/tmp/example");
    let output = Instant::now();
    let (_sender, result) = mpsc::sync_channel(1);
    reader.set_native_id(Some("first"));
    reader.tree_path = Some("previous.jsonl".into());
    reader.last_verified_codex = reader.tree_path.clone();
    reader.probed_output = Some(output);
    reader.probe = Some(ConversationProbe { output, result });
    reader.probe_finished = Some(output);
    reader.waiting_for_writer = Some(output);
    let dir = unique_temp_dir("previous-conversation");
    let previous = dir.join("previous.jsonl");
    fs::write(&previous, "{}\n").unwrap();
    reader.last = Some((stage::TranscriptRevision::read(&previous).unwrap(), None));
    reader.set_native_id(Some("first"));
    assert!(reader.probe.is_some());
    reader.set_native_id(Some("second"));
    assert!(reader.tree_path.is_none() && reader.last_verified_codex.is_none());
    assert!(reader.probe.is_none() && reader.probe_finished.is_none());
    assert!(reader.waiting_for_writer.is_none());
    assert!(reader.probed_output.is_none() && reader.last.is_none());
}

#[test]
#[ignore = "waits for the editor to settle across 12 handoffs (scripts/long-tests.sh)"]
fn a_title_at_the_writer_lock_does_not_strand_the_handoff() {
    for typed in [false, true] {
        for case in ["title", "burst", "editor", "dialog", "mode", "person"] {
            let (mut pty, reader, written, pace) = idle_handoff_client();
            let target = Arc::clone(&pty.writer);
            let injected = Cell::new(0);
            let line = "Resume the guide check";
            let outcome = pty
                .deliver_prompt(line, &mut Vec::new(), &pace, false, || {
                    if case == "person" && injected.get() > 0 {
                        return true;
                    }
                    if written.text().is_empty() != typed
                        && target.try_lock().is_err()
                        && injected.get() < if case == "burst" { 3 } else { 1 }
                    {
                        injected.set(injected.get() + 1);
                        let send =
                            |bytes: &[u8]| reader.send(PtyEvent::Output(bytes.to_vec())).unwrap();
                        // A title arrives after the last drain but before
                        // the writer commits to a paste or an Enter.
                        send(b"\x1b]0;waiting ");
                        send(b"1\x07");
                        match case {
                            "editor" => send(b"\x1b[4;3Hnew text"),
                            "dialog" => {
                                send(vapor_vt::samples::CLAUDE_FOLDER_QUESTION.as_bytes());
                                send(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
                            }
                            "mode" => send(b"\x1b[?2004h"),
                            _ => {}
                        }
                    }
                    false
                })
                .unwrap();
            assert!(injected.get() > 0, "{typed} {case}");
            let sent = matches!(case, "title" | "burst");
            let text = written.text();
            assert_eq!(
                text.matches(line).count(),
                usize::from(typed || sent),
                "{case} {outcome:?}"
            );
            assert_eq!(
                text.matches('\r').count(),
                usize::from(sent),
                "{case} {outcome:?}"
            );
            assert_eq!(
                pty.enters_written.get(),
                u64::from(sent),
                "{case} {outcome:?}"
            );
        }
    }
}

#[test]
fn a_rollout_check_rejects_an_old_worker_after_changing_files_or_appending() {
    use std::io::Write as _;
    let dir = unique_temp_dir("rollout-validation");
    let a = dir.join("first.jsonl");
    let b = dir.join("second.jsonl");
    let old = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"old","last_agent_message":"Earlier."}}"#;
    let history = |id: &str| {
        format!(
            "{old}\n{}\n{}\n{}\n{}\n{}\n",
            serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(DEFAULT_TAIL_BYTES)}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"latest","last_agent_message":"Earlier."}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Check it."}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Earlier."}}),
        )
    };
    std::fs::write(&a, history("new")).unwrap();
    std::fs::write(&b, history("old")).unwrap();
    let (wake, receiver) = mpsc::channel();
    let done = || {
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(5)),
            Ok(PtyEvent::Wake)
        ))
    };
    let mut validation = RolloutValidation::default();
    assert!(matches!(
        validation.completed(&a, &wake),
        CompletedTurnRead::Pending
    ));
    done();
    // The reader of B must reject an in-flight result from A,
    // including a reply with the same text and timestamp.
    assert!(matches!(
        validation.completed(&b, &wake),
        CompletedTurnRead::Pending
    ));
    done();
    assert!(matches!(
        validation.completed(&b, &wake),
        CompletedTurnRead::NotCompleted
    ));
    assert!(matches!(
        validation.completed(&a, &wake),
        CompletedTurnRead::Pending
    ));
    done();
    assert!(matches!(
        validation.completed(&a, &wake),
        CompletedTurnRead::Found(_)
    ));
    // No second scan for an unchanged file. Discard the previous
    // decision as soon as another write starts, even mid-record.
    let mut file = std::fs::OpenOptions::new().append(true).open(&a).unwrap();
    writeln!(
        file,
        "{}",
        serde_json::json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"old"}})
    )
    .unwrap();
    file.write_all(old.as_bytes()).unwrap();
    assert!(matches!(
        validation.completed(&a, &wake),
        CompletedTurnRead::NotCompleted
    ));
    file.write_all(b"\n").unwrap();
    assert!(matches!(
        validation.completed(&a, &wake),
        CompletedTurnRead::Pending
    ));
    done();
    assert!(matches!(
        validation.completed(&a, &wake),
        CompletedTurnRead::NotCompleted
    ));
}

#[test]
fn two_writable_codex_roots_are_ambiguous_even_when_one_is_newer() {
    let dir = unique_temp_dir("active-roots");
    let sessions = dir.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let make = |name: &str, source: &str, time| {
        let path = sessions.join(format!("rollout-{name}.jsonl"));
        fs::write(&path, format!(r#"{{"type":"session_meta","payload":{{"source":"cli","thread_source":"{source}","cwd":"/app"}}}}"#)).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(time))
            .unwrap();
        path.canonicalize().unwrap()
    };
    let primary = make("one", "user", 1);
    let second = make("two", "user", 2);
    let side = make("side", "tui_side_chat", 3);
    let choose = owned_conversation;
    assert_eq!(
        choose(vec![primary.clone(), primary.clone(), side.clone()]),
        Some(primary.clone())
    );
    assert_eq!(choose(vec![second, side, primary]), None);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn router_tracks_live_drafts_and_ignores_stale_resumed_limit() {
    let dir = unique_temp_dir("router-drafts-and-stale-limit");
    let mut retired = codex_account(
        &format!("codex:managed:{}", "a".repeat(64)),
        "Retired",
        &dir,
        true,
    );
    retired.config_dir = None;
    assert_eq!(provider_config_dir(&retired, ProviderKind::Codex), None);
    let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
    let router = InputRouter::new(sink);
    assert!(!router.has_draft());
    router.forward(b"\x1b[A");
    assert!(!router.has_draft(), "navigation keys draft nothing");
    router.forward(b"draft text");
    assert!(router.has_draft(), "printable input sets draft guard");
    router.forward(b"\x03");
    assert!(!router.has_draft(), "Ctrl+C clears draft guard");
    router.forward(b"draft again");
    assert!(router.has_draft());
    router.forward(b"\x15");
    assert!(!router.has_draft(), "Ctrl+U clears draft guard");
    router.forward(b"final draft");
    assert!(router.has_draft());
    router.forward(b"\r");
    assert!(!router.has_draft(), "submitting clears draft guard");

    // Pre-existing UsageLimit at the tail of a resumed conversation is ignored at launch,
    // while a newer UsageLimit written after launch is reported.
    let sessions = dir.join("sessions/2026/12/12");
    fs::create_dir_all(&sessions).unwrap();
    let rollout =
        sessions.join("rollout-2026-12-12T00-00-00-11111111-2222-4333-8444-000000000001.jsonl");
    let cwd_str = dir.to_string_lossy().into_owned();
    fs::write(
        &rollout,
        format!(
            "{{\"timestamp\":\"2026-12-12T01:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"11111111-2222-4333-8444-000000000001\",\"cwd\":\"{cwd_str}\",\"source\":\"cli\"}}}}\n\
             {{\"timestamp\":\"2026-12-12T01:00:05.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"last_agent_message\":null,\"error\":{{\"message\":\"limit\",\"codex_error_info\":\"usage_limit_exceeded\"}}}}}}\n"
        ),
    )
    .unwrap();
    let initial_tail = read_tail(&rollout, DEFAULT_TAIL_BYTES).unwrap();
    let initial_failure = codex_turn_failure(&initial_tail).unwrap();
    let started_after = UNIX_EPOCH + Duration::from_millis(initial_failure.at_ms + 1_000);
    let (wake_tx, _wake_rx) = mpsc::channel();
    let mut reader = FailureReader {
        provider: ProviderKind::Codex,
        child_pid: None,
        config_dir: Some(dir.to_path_buf()),
        agy_brain: None,
        agy_pending_full: RefCell::default(),
        agy_scan_blocked: false,
        native_id: None,
        wake_tx,
        cwd: cwd_str.clone(),
        started_at: started_after,
        opened_at: None,
        probed_output: None,
        probe: None,
        probe_finished: None,
        waiting_for_writer: None,
        tree_path: None,
        last_verified_codex: None,
        validation: RolloutValidation::default(),
        last: None,
        reading: false,
    };
    // A quota in an unnamed Claude log or an Antigravity log cannot start a walk.
    reader.started_at = UNIX_EPOCH;
    for other in [ProviderKind::Claude, ProviderKind::Antigravity] {
        reader.provider = other;
        assert!(reader.fresh_limit(initial_failure.clone(), 1024).is_none());
    }
    reader.provider = ProviderKind::Codex;
    reader.started_at = started_after;
    assert!(reader.fresh_limit(initial_failure.clone(), 1024).is_none());
    let file = fs::File::options().write(true).open(&rollout).unwrap();
    file.set_modified(started_after).unwrap();
    drop(file);
    assert_eq!(
        reader.read_fresh_usage_limit(Instant::now()),
        None,
        "pre-existing UsageLimit from before launch must not trigger rotation"
    );

    // A command started before the refusal fails one second later. Its
    // rollout row arrives another eight milliseconds after the exit.
    let refusal_ms = initial_failure.at_ms + 7_000;
    let command_start = refusal_ms - 1_000;
    let command_end = refusal_ms + 1_000;
    let mut append = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    writeln!(
        append,
        r#"{{"timestamp":"2026-12-12T01:00:10.000Z","type":"event_msg","payload":{{"type":"task_started","turn_id":"new"}}}}
{{"timestamp":"2026-12-12T01:00:12.000Z","type":"event_msg","payload":{{"type":"task_complete","turn_id":"new","last_agent_message":null,"error":{{"message":"limit","codex_error_info":"usage_limit_exceeded"}}}}}}
{{"timestamp":"2026-12-12T01:00:13.008Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"new","started_at_ms":{command_start},"completed_at_ms":{command_end},"item":{{"type":"CommandExecution","source":"unified_exec_startup","status":"failed","id":"build","process_id":"123"}}}}}}"#
    )
    .unwrap();
    append
        .set_modified(UNIX_EPOCH + Duration::from_millis(command_end + 8))
        .unwrap();
    drop(append);
    let output = Instant::now();
    // A completed process query is the only source of a Codex path.
    reader.child_pid = Some(42);
    let (tx, result) = mpsc::sync_channel(1);
    tx.send(Some(rollout.clone())).unwrap();
    reader.probe = Some(ConversationProbe { output, result });
    let fresh = reader
        .read_fresh_usage_limit(output)
        .expect("fresh UsageLimit after launch must be reported");
    assert_eq!(fresh.at_ms, refusal_ms);
    let mut undated = fresh.clone();
    undated.at_ms = 0;
    assert!(reader.fresh_limit(undated, 1024).is_none());
    assert_eq!(reader.active_path().as_deref(), Some(rollout.as_path()));
    let (tx, result) = mpsc::sync_channel(1);
    tx.send(None).unwrap();
    reader.probe = Some(ConversationProbe { output, result });
    assert!(reader.read_fresh_usage_limit(output).is_none());
    assert!(
        reader.active_path().is_none(),
        "lost ownership invalidates the cached file"
    );
    reader.child_pid = None;
    assert_ne!(fresh.id, initial_failure.id);
    assert_eq!(fresh.kind, FailureKind::UsageLimit);
    assert_eq!(
        reader.resolve_path(Instant::now()),
        None,
        "a profile directory does not prove that this client owns the recording"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn agy_brain_dir_never_falls_through_from_custom_config_dir() {
    let mut custom = claude_account(
        "agy:isolated",
        Path::new("/tmp/vapor-isolated-agy"),
        AccountReadiness::Ready,
    );
    custom.provider = ProviderKind::Antigravity;
    assert_eq!(agy_brain_dir(&custom), None);

    let mut standard = claude_account(
        "agy:standard",
        Path::new("/Users/dev/.gemini/antigravity-cli"),
        AccountReadiness::Ready,
    );
    standard.provider = ProviderKind::Antigravity;
    assert_eq!(
        agy_brain_dir(&standard),
        Some(PathBuf::from("/Users/dev/.gemini/antigravity-cli/brain"))
    );
}

#[test]
fn codex_in_flight_probe_returns_pending_not_no_transcript() {
    let output = Instant::now();
    let (_tx, result) = mpsc::sync_channel::<Option<PathBuf>>(1);
    let (wake_tx, _wake_rx) = mpsc::channel();
    let mut reader = FailureReader {
        provider: ProviderKind::Codex,
        child_pid: Some(42),
        config_dir: None,
        agy_brain: None,
        agy_pending_full: RefCell::default(),
        agy_scan_blocked: false,
        native_id: None,
        wake_tx,
        cwd: "/Users/dev/src/vapor".into(),
        started_at: UNIX_EPOCH,
        opened_at: None,
        probed_output: Some(output),
        probe: Some(ConversationProbe { output, result }),
        probe_finished: Some(output),
        waiting_for_writer: None,
        tree_path: None,
        last_verified_codex: Some(PathBuf::from("/Users/dev/stale-rollout.jsonl")),
        validation: RolloutValidation::default(),
        last: None,
        reading: false,
    };
    assert!(matches!(
        reader.read_completed_turn(output),
        CompletedTurnRead::Pending
    ));
}
#[test]
fn a_conflict_cannot_hide_behind_idle_before_a_paste_or_enter() {
    let idle = vapor_vt::samples::CLAUDE_IDLE;
    let menu = vapor_vt::samples::CLAUDE_LIMIT_MENU;
    for data in [
        "\x1b]7501;state=blocked:kind=question\x07\x1b]7501;state=idle\x07".to_owned(),
        format!("\x1b[?2026h{menu}\x1b[?2026l{idle}"),
        format!("{menu}{idle}"),
        format!("{menu}\x1b[?2026h{idle}\x1b[?2026l"),
        format!("{menu}{}", idle.replace("\x1b[2J\x1b[H", "\x1b[H\x1b[J")),
    ] {
        for after_paste in [false, true] {
            let (mut pty, tx, written, pace) = idle_handoff_client();
            let sent = Cell::new(false);
            let outcome = pty
                .deliver_prompt(
                    "Resume the guide check",
                    &mut Vec::new(),
                    &pace,
                    false,
                    || {
                        if written.text().is_empty() != after_paste && !sent.replace(true) {
                            tx.send(PtyEvent::Output(data.as_bytes().to_vec())).unwrap();
                        }
                        false
                    },
                )
                .unwrap();
            assert!(sent.get());
            assert_eq!(written.text().is_empty(), !after_paste, "{outcome:?}");
            assert_eq!(pty.enters_written.get(), 0, "{outcome:?}");
        }
    }
}

#[test]
fn a_blank_between_two_codex_editor_frames_is_not_a_failed_replacement() {
    let idle = vapor_vt::samples::CODEX_IDLE;
    let draft = idle.replace("Ask Codex to do anything", "Keep my draft");
    for (extra, finish, expected) in [
        ("", idle, true),
        ("", "", false),
        (draft.as_str(), idle, false),
        (vapor_vt::samples::CODEX_WORKING, idle, false),
        (vapor_vt::samples::CODEX_USAGE_LIMIT, idle, false),
        (vapor_vt::samples::CODEX_FOLDER_QUESTION, idle, false),
        ("\x1b]7501;state=blocked:kind=question\x07", idle, false),
    ] {
        let (mut client, tx, output, _) = idle_handoff_client();
        client.provider = ProviderKind::Codex;
        client.draw(idle.as_bytes());
        assert!(client.ready_for_swap().unwrap());
        for frame in [
            extra,
            "\x1b[2J",
            "\x1b[H",
            finish.trim_start_matches("\x1b[2J\x1b[H"),
        ] {
            if !frame.is_empty() {
                tx.send(PtyEvent::Output(frame.as_bytes().to_vec()))
                    .unwrap();
            }
        }
        assert_eq!(
            client.ready_for_swap().unwrap(),
            expected,
            "{extra:?} {finish:?}"
        );
        assert!(output.text().is_empty());
    }
}

#[test]
fn a_conflict_cannot_hide_behind_idle_in_one_read_after_admission() {
    let idle = vapor_vt::samples::CLAUDE_IDLE;
    let menu = vapor_vt::samples::CLAUDE_LIMIT_MENU;
    let draft = idle.replace("❯ ", "❯ My draft");
    for (kind, data, expected) in [
        (
            "question",
            "\x1b]7501;state=blocked:kind=question\x07\x1b]7501;state=idle\x07".to_owned(),
            false,
        ),
        (
            "working",
            "\x1b]7501;state=working\x07\x1b]7501;state=idle\x07".to_owned(),
            false,
        ),
        ("menu", format!("\x1b[?2026h{menu}\x1b[?2026l{idle}"), false),
        ("clear", format!("{menu}{idle}"), false),
        (
            "clear",
            format!("{menu}\x1b[?2026h{idle}\x1b[?2026l"),
            false,
        ),
        (
            "clear",
            format!("{menu}\x1b[?25;2026h{idle}\x1b[?2026l"),
            false,
        ),
        (
            "clear",
            format!("{menu}{}", idle.replace("\x1b[2J\x1b[H", "\x1b[H\x1b[J")),
            false,
        ),
        (
            "clear",
            format!(
                "{menu}{}",
                idle.replace("\x1b[2J\x1b[H", "\x1b[1;1f\x1b[0J")
            ),
            false,
        ),
        (
            "draft",
            format!("\x1b[?2026h{draft}\x1b[?2026l{idle}"),
            false,
        ),
        (
            "one repaint",
            format!("\x1b[?2026h{menu}{idle}\x1b[?2026l"),
            true,
        ),
        ("title", format!("\x1b]0;waiting 1\x07{idle}"), true),
    ] {
        let mut splits = vec![0, 1, data.len() / 2, data.len() - 1];
        if kind == "clear" {
            splits.extend(menu.len()..=menu.len() + 12);
        }
        for split in splits {
            let (mut client, tx, output, _) = idle_handoff_client();
            assert!(client.ready_for_swap().unwrap());
            let (first, second) = data.as_bytes().split_at(split);
            for chunk in [first, second]
                .into_iter()
                .filter(|chunk| !chunk.is_empty())
            {
                tx.send(PtyEvent::Output(chunk.to_vec())).unwrap();
            }
            assert_eq!(
                client.ready_for_swap().unwrap(),
                expected,
                "{kind} at {split}"
            );
            assert!(output.0.lock().unwrap().is_empty());
        }
    }
}

const MODEL_CHANGE: &str = "\x1b[2J\x1b[H\r\n  GPT-5.4 is no longer available\r\n\r\n  Codex now uses GPT-6 Sol in place of GPT-5.4. Switch to GPT-6 Sol to continue.\r\n  enter/esc continue · ⌃c quit";

#[test]
fn a_hidden_replacement_cannot_wait_for_a_person_to_answer_its_folder_question() {
    for (enabled, allowed) in [(true, "/other"), (false, "/tmp/vapor-fixture/project")] {
        let (mut pty, reader, written, pace) = idle_handoff_client();
        reader
            .send(PtyEvent::Output(
                vapor_vt::samples::CLAUDE_FOLDER_QUESTION
                    .as_bytes()
                    .to_vec(),
            ))
            .unwrap();
        // A wake marks the next loop iteration without changing the screen.
        // Leave it unread when the displayed question cannot be answered.
        reader.send(PtyEvent::Wake).unwrap();
        drop(reader);
        let result = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::new(enabled, vec![allowed.into()], Instant::now(), pace),
            |_, _| true,
        );
        assert!(matches!(
            result,
            AdmissionResult::Asks(StartQuestion::Folder)
        ));
        assert!(written.0.lock().unwrap().is_empty());
        assert!(matches!(pty.rx.try_recv(), Ok(PtyEvent::Wake)));
    }
}

/// The client can write something at the very moment when Vapor has a key for its question. The key
/// stays back then. Nobody else can answer a hidden client, so Vapor reads and decides again.
#[test]
fn a_hidden_client_gets_every_key_although_it_writes_at_the_same_moment() {
    use vapor_vt::samples::{
        CLAUDE_ACCOUNT_COPY_CONFIRM as CONFIRM, CLAUDE_ACCOUNT_COPY_QUESTION as COPY,
        CLAUDE_FOLDER_QUESTION as FOLDER, CLAUDE_IDLE as IDLE,
    };
    const DOWN: &str = "\x1b[B";
    const UP: &str = "\x1b[A";
    let point = |frame: &str, to: &str| {
        let frame = frame.replace('❯', " ");
        frame.replace(&format!("  {to}"), &format!("❯ {to}"))
    };
    let copy = [
        (COPY.to_owned(), DOWN),
        (point(COPY, "Change login"), DOWN),
        (point(COPY, "Copy to"), "\r"),
        (CONFIRM.to_owned(), UP),
        (point(CONFIRM, "Continue\r"), "\r"),
    ];
    let folder = [
        (FOLDER.to_owned(), DOWN),
        (point(FOLDER, "Yes, I trust"), "\r"),
    ];
    let pace = Pace {
        deadline: Duration::from_secs(30),
        ..Pace::default().faster(20)
    };
    for pictures in [&copy[..], &folder] {
        let (mut pty, reader, written, _) = idle_handoff_client();
        let now = Instant::now();
        let login = Some("user@example.com".to_owned());
        pty.copier = AccountCopier::new(true, login, now, pace);
        let project = vec!["/tmp/vapor-fixture/project".to_owned()];
        let answerer = FolderAnswerer::new(true, project, now, pace);
        let mut next = pictures.iter();
        let (mut got, mut needs) = (String::new(), "");
        // How often Vapor has looked at this picture. A key is due after the third time.
        let mut looks = 0;
        let result = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(30),
            &SessionApproval::new(true),
            answerer,
            |_, _| {
                looks += 1;
                if !needs.is_empty() && written.text() == got {
                    if looks == 5 {
                        let title = PtyEvent::Output(b"\x1b]0;made up\x07".to_vec());
                        reader.tx.send(title).unwrap();
                    }
                    return true;
                }
                got.push_str(needs);
                assert_eq!(written.text(), got);
                looks = 0;
                if let Some((picture, key)) = next.next() {
                    needs = key;
                    reader
                        .send(PtyEvent::Output(picture.clone().into()))
                        .unwrap();
                    // It has written more, and that is still on its way.
                    reader.reads.fetch_add(1, Ordering::Release);
                } else {
                    needs = "";
                    reader.send(PtyEvent::Output(IDLE.into())).unwrap();
                }
                true
            },
        );
        assert!(matches!(result, AdmissionResult::Admitted), "{got:?}");
        assert_eq!(written.text(), got);
        assert!(next.next().is_none());
    }
}

/// The service can be away for a moment while a hidden client asks. That is no choice of the
/// person, so the question waits. Only when they turn answers off does the client count as lost.
#[test]
fn a_hidden_client_keeps_its_question_while_the_service_is_away() {
    use vapor_vt::samples;
    for (question, accept) in [
        (samples::CLAUDE_ACCOUNT_COPY_QUESTION, "Copy to"),
        (samples::CLAUDE_FOLDER_QUESTION, "Yes, I trust"),
        (samples::CLAUDE_ADDED_FOLDER_QUESTION, "Yes, add it"),
    ] {
        let question = question.replace('❯', " ");
        let question = question.replace(&format!("  {accept}"), &format!("❯ {accept}"));
        for (away_from, allowed) in [(1, true), (2, true), (2, false)] {
            // Without an answer, the wait for this one ends only with the client's time.
            if !allowed && question.contains("Yes, add it") {
                continue;
            }
            let (mut pty, reader, written, _) = idle_handoff_client();
            let gate = SessionApproval::new(true);
            // The eight looks take as long as the machine needs. A question from before the
            // service went away has no time left then, and gets it anew.
            let (now, mut pace) = (Instant::now(), Pace::default().faster(20));
            pace.deadline = Duration::from_secs(if away_from == 1 { 30 } else { 0 });
            pty.copier = AccountCopier::new(true, Some("user@example.com".into()), now, pace);
            let project = vec![samples::FOLDER.to_owned()];
            pty.adds = vec![AddedAnswerer::new(true, project.clone(), now, pace)];
            let mut looks = 0;
            let result = wait_for_replacement_admission(
                &mut pty,
                Duration::from_secs(30),
                &gate,
                FolderAnswerer::new(true, project, now, pace),
                |_, _| {
                    looks += 1;
                    if looks == away_from {
                        gate.disconnected();
                    }
                    match looks {
                        1 => reader
                            .send(PtyEvent::Output(question.clone().into()))
                            .unwrap(),
                        8 => {
                            assert_eq!(written.text(), "");
                            gate.set_enabled(allowed);
                        }
                        _ if !written.text().is_empty() => reader
                            .send(PtyEvent::Output(samples::CLAUDE_IDLE.into()))
                            .unwrap(),
                        _ => {}
                    }
                    true
                },
            );
            assert_eq!(matches!(result, AdmissionResult::Admitted), allowed);
            assert_eq!(written.text(), if allowed { "\r" } else { "" });
            assert!(looks >= 8);
        }
    }
}

/// Before Vapor answers whether to copy a conversation, it looks up the login. The time of that
/// isn't the client's. The service goes away meanwhile, and nobody takes the result.
#[test]
fn a_hidden_client_whose_login_is_looked_up_never_waits_for_good_either() {
    use vapor_vt::samples;
    let (mut pty, reader, written, _) = idle_handoff_client();
    let gate = SessionApproval::new(true);
    let (now, pace) = (Instant::now(), Pace::default().faster(20));
    pty.copier = AccountCopier::new(true, None, now, pace);
    let (found, rx) = mpsc::channel();
    pty.login_lookup = Some(LoginLookup {
        deadline: Some(now + Duration::from_secs(1)),
        rx: Some(rx),
        file: None,
        client: None,
        active: Arc::new(AtomicUsize::new(0)),
    });
    pty.copier.await_login();
    let mut looks = 0;
    let result = wait_for_replacement_admission(
        &mut pty,
        Duration::from_millis(600),
        &gate,
        FolderAnswerer::finished(now),
        |_, _| {
            looks += 1;
            match looks {
                1 => {
                    let question = samples::CLAUDE_ACCOUNT_COPY_QUESTION;
                    reader.send(PtyEvent::Output(question.into())).unwrap();
                }
                3 => gate.disconnected(),
                4 => {
                    let login = StatusLogin::SignedIn("user@example.com".into());
                    found.send(login).unwrap();
                }
                _ => {}
            }
            now.elapsed() < Duration::from_secs(6)
        },
    );
    assert_eq!(written.text(), "");
    assert!(
        matches!(result, AdmissionResult::TimedOut),
        "ten times as long as any other client gets, and it still waits"
    );
}

/// After a passing error a session waits up to half an hour for its next try, and the service
/// can restart in that time. Only the person's own change of the setting ends the wait.
#[test]
fn a_waiting_retry_and_a_question_outlive_a_service_that_was_away() {
    use crate::autopilot::LeftToPerson::Disabled;
    use vapor_providers::interrupted::{FailureKind, TurnFailure};
    for by_person in [false, true] {
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        let now = Instant::now();
        pty.copier = AccountCopier::new(true, Some("user@example.com".into()), now, pace);
        let question = AccountCopyQuestion {
            stage: vapor_vt::AccountCopyStage::OtherAccount,
            login: "user@example.com".into(),
            selected: 2,
            accept: 2,
            choice_count: 3,
        };
        pty.answer_copy(now, Some(&question), None);
        let mut answerer = FolderAnswerer::new(true, Vec::new(), now, pace);

        let failed_at = 60_000;
        let look = |retry: &mut Continuation, secs: u64, working: bool| {
            let seen = Observed {
                now: now + Duration::from_secs(secs),
                now_ms: failed_at + secs * 1_000,
                at_empty_prompt: !working,
                working,
                last_typed_ms: None,
                clear_to_submit: !working,
            };
            let failure = TurnFailure {
                id: "failure".into(),
                kind: FailureKind::Transient,
                at_ms: failed_at,
                summary: "API error: overloaded".into(),
                recent: 1,
            };
            retry.tick(seen, &TermModes::default(), &mut || Some(failure.clone()))
        };
        let mut retry = Continuation::new(true, 1);
        for (secs, working) in [(0, true), (1, false), (4, false)] {
            assert_eq!(look(&mut retry, secs, working), ContinueAction::Nothing);
        }
        assert!(!retry.is_quiet(), "the next try waits for its time");

        let gate = SessionApproval::new(true);
        let mut earlier = gate.current();
        for back in [false, true] {
            if back || by_person {
                gate.set_enabled(back);
            } else {
                gate.disconnected();
            }
            let policy = gate.current();
            let copier = &mut pty.copier;
            end_if_person_changed(
                policy,
                earlier,
                failed_at + 5_000,
                &mut retry,
                &mut answerer,
                copier,
            );
            earlier = policy;
        }
        let (typed, left) = if by_person {
            (ContinueAction::Nothing, Some(Disabled))
        } else {
            let sentence = CONTINUE_PROMPT.as_bytes().to_vec();
            (ContinueAction::Type(sentence), None)
        };
        assert_eq!(look(&mut retry, 60, false), typed);
        assert_eq!(pty.copier.left_to_person(), left);
    }
}

/// In a pane that the person sees, a key that stayed back goes out only if they haven't typed.
#[test]
fn a_key_that_stayed_back_waits_for_the_output_and_never_follows_the_person() {
    use crate::autopilot::LeftToPerson::{Stuck, Typed};
    for (types, arrives, secs, sent, left) in [
        ("", true, 2, "\r", None),
        ("x", true, 2, "x", Some(Typed)),
        ("", false, 7, "", None),
        // The time for a question is over.
        ("", false, 20, "", Some(Stuck)),
    ] {
        let (mut pty, reader, written, pace) = idle_handoff_client();
        let now = Instant::now();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        pty.copier = AccountCopier::new(true, Some("user@example.com".into()), now, pace);
        let question = AccountCopyQuestion {
            stage: vapor_vt::AccountCopyStage::OtherAccount,
            login: "user@example.com".into(),
            selected: 2,
            accept: 2,
            choice_count: 3,
        };
        let look = |pty: &mut LivePty, secs| {
            let at = now + Duration::from_secs(secs);
            pty.answer_copy(at, Some(&question), Some(router.selection()));
        };
        look(&mut pty, 0);
        reader.reads.fetch_add(1, Ordering::Release);
        look(&mut pty, 1);
        assert_eq!(written.text(), "");
        assert_eq!(pty.copier.left_to_person(), None);
        if !types.is_empty() {
            router.forward(types.as_bytes());
        }
        pty.absorbed_reads += u64::from(arrives);
        look(&mut pty, secs);
        assert_eq!(written.text(), sent);
        assert_eq!(pty.copier.left_to_person(), left);
    }
}

/// A busy computer starts a client slowly, and an empty terminal doesn't tell a slow client
/// from one that hangs.
#[test]
fn the_time_for_a_new_client_runs_from_its_first_words() {
    let start = |first: &str, wanted: bool| {
        let (mut pty, reader, ..) = idle_handoff_client();
        pty.screen = VtScreen::new(24, 100, SCREEN_SCROLLBACK);
        pty.draw(first.as_bytes());
        reader
            .send(PtyEvent::Output(vapor_vt::samples::CLAUDE_IDLE.into()))
            .unwrap();
        wait_for_replacement_admission(
            &mut pty,
            Duration::ZERO,
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |_, _| wanted,
        )
    };
    assert!(matches!(start("", true), AdmissionResult::Admitted));
    assert!(matches!(start("Starting", true), AdmissionResult::TimedOut));
    assert!(matches!(start("", false), AdmissionResult::Unwanted));
}

#[test]
fn a_new_client_that_has_ended_is_given_up_at_once() {
    let (mut pty, _reader, ..) = idle_handoff_client();
    pty.screen = VtScreen::new(24, 100, SCREEN_SCROLLBACK);
    let child = FakeChild::default();
    child.exited.store(true, Ordering::Relaxed);
    pty.child = Box::new(child);
    let begun = Instant::now();
    let result = wait_for_replacement_admission(
        &mut pty,
        Duration::from_secs(10),
        &SessionApproval::new(true),
        FolderAnswerer::finished(Instant::now()),
        |_, _| true,
    );
    assert!(matches!(result, AdmissionResult::TimedOut));
    assert!(begun.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_newer_frame_can_clear_a_hidden_replacements_folder_question() {
    let (mut pty, reader, written, pace) = idle_handoff_client();
    for frame in [
        vapor_vt::samples::CLAUDE_FOLDER_QUESTION,
        vapor_vt::samples::CLAUDE_IDLE,
    ] {
        reader
            .send(PtyEvent::Output(frame.as_bytes().to_vec()))
            .unwrap();
    }
    drop(reader);
    let result = wait_for_replacement_admission(
        &mut pty,
        Duration::from_secs(1),
        &SessionApproval::new(true),
        FolderAnswerer::new(true, vec!["/other".into()], Instant::now(), pace),
        |_, _| true,
    );
    assert!(matches!(result, AdmissionResult::Admitted));
    assert!(written.0.lock().unwrap().is_empty());
}

#[test]
fn a_queued_redraw_cannot_turn_a_hidden_advisory_into_a_quota_refusal() {
    use vapor_vt::samples::{CODEX_IDLE, CODEX_RATE_WARNING};
    for redraw in [false, true] {
        let (mut pty, reader, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        reader
            .send(PtyEvent::Output(CODEX_RATE_WARNING.as_bytes().to_vec()))
            .unwrap();
        if redraw {
            reader
                .send(PtyEvent::Output(CODEX_IDLE.as_bytes().to_vec()))
                .unwrap();
        }
        drop(reader);
        let admission = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |_, _| true,
        );
        assert!(written.text().is_empty());
        assert!(matches!(
            (redraw, admission),
            (true, AdmissionResult::Admitted)
                | (false, AdmissionResult::Asks(StartQuestion::Model))
        ));
    }
}

#[test]
fn a_question_that_a_hidden_codex_asks_is_named_at_once_and_never_answered() {
    // Codex 0.179 reports this question to its terminal, and clears it when it is answered.
    const HOOKS: &str = "\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/hooks\x1b\\";
    const ANSWERED: &str = "\x1b]7501;state=clear:id=startup/hooks\x1b\\";
    for (output, expected) in [
        (MODEL_CHANGE.to_owned(), Some(StartQuestion::Model)),
        (HOOKS.to_owned(), Some(StartQuestion::Hooks)),
        (
            format!("{HOOKS}{ANSWERED}{}", vapor_vt::samples::CODEX_IDLE),
            None,
        ),
    ] {
        let (mut pty, reader, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        reader.send(PtyEvent::Output(output.into_bytes())).unwrap();
        // It names the question before it reads this.
        reader.send(PtyEvent::Wake).unwrap();
        let admission = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |_, _| true,
        );
        assert!(written.text().is_empty());
        let asked = match admission {
            AdmissionResult::Asks(question) => Some(question),
            AdmissionResult::Admitted => None,
            _ => panic!("expected {expected:?}"),
        };
        assert_eq!(asked, expected);
        assert!(matches!(pty.rx.try_recv(), Ok(PtyEvent::Wake)));
    }
}

/// Claude Code at its question about a project that imports files from outside. It draws what
/// each key does.
struct AsksAboutImports {
    screen: ScriptedReader,
    on_yes: bool,
    keys: BufWriter,
}

impl AsksAboutImports {
    fn draw(&self) {
        let (no, yes) = if self.on_yes {
            (' ', '❯')
        } else {
            ('❯', ' ')
        };
        let rows = format!(
            "\x1b[2J\x1b[H  Allow external CLAUDE.md file imports?\r\n\r\n  \
             {no} No, disable external imports\r\n  {yes} Yes, allow external imports\r\n\r\n  \
             enter to confirm · esc to disable"
        );
        let sent = self.screen.send(PtyEvent::Output(rows.into_bytes()));
        sent.unwrap();
    }
}

impl Write for AsksAboutImports {
    fn write(&mut self, key: &[u8]) -> io::Result<usize> {
        if key == b"\r" {
            let editor = vapor_vt::samples::CLAUDE_IDLE.as_bytes().to_vec();
            self.screen.send(PtyEvent::Output(editor)).unwrap();
        } else {
            self.on_yes = key == b"\x1b[B";
            self.draw();
        }
        self.keys.write(key)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Claude Code asks once on each login, and nobody sees the next client.
#[test]
fn a_hidden_claude_gets_the_answer_about_imports_from_the_login_before() {
    let dir = unique_temp_dir("asks-about-imports");
    let project = dir.canonicalize().unwrap().display().to_string();
    let (allowed, asked) = (
        "hasClaudeMdExternalIncludesApproved",
        "hasClaudeMdExternalIncludesWarningShown",
    );
    for (said, keys) in [
        (Some(true), Some("\x1b[B\r")),
        (Some(false), Some("\r")),
        (None, None),
    ] {
        let said = said.map(|said| serde_json::json!({allowed: said, asked: true}));
        let record = serde_json::json!({"projects": {project.as_str(): said}});
        fs::write(dir.join(".claude.json"), record.to_string()).unwrap();
        let (mut pty, screen, written, pace) = idle_handoff_client();
        pty.cwd = project.clone();
        pty.leaves = Some(claude_account(
            "claude:before",
            &dir,
            AccountReadiness::Ready,
        ));
        let client = AsksAboutImports {
            screen,
            on_yes: false,
            keys: written.clone(),
        };
        client.draw();
        pty.writer = Arc::new(Mutex::new(Box::new(client)));
        let admission = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(5),
            &SessionApproval::new(true),
            FolderAnswerer::new(true, Vec::new(), Instant::now(), pace.faster(20)),
            |_, _| true,
        );
        assert_eq!(written.text(), keys.unwrap_or_default(), "{record}");
        assert!(match admission {
            AdmissionResult::Admitted => keys.is_some(),
            AdmissionResult::Asks(StartQuestion::Imports) => keys.is_none(),
            _ => false,
        });
    }
}

#[test]
fn codex_model_change_waits_for_the_person_and_clears_at_the_editor() {
    let (mut pty, _reader, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;

    pty.draw(MODEL_CHANGE.as_bytes());
    let start = Instant::now();
    let view = ScreenView::read(&pty);
    assert!(matches!(
        pty.approval_frame(&view, start),
        ApprovalFrame::OtherDialog
    ));
    let mut tracker = StatusTracker::new(SessionId("fixture".into()), start, pace);
    let mut last = None;
    let mut out = Vec::new();
    let mut poll = |pty: &mut LivePty, seconds| {
        let view = ScreenView::read(pty);
        assert!(view.approval.is_none() && view.folder_question.is_none());
        assert!(is_limit_state(view.classification).is_none());
        if let Some(base) = pty.supervision_status(&view) {
            tracker.set_base(base);
        }
        pty.sync_permission(
            &mut tracker,
            pty.pending_question(&view, false),
            None,
            &mut out,
            &mut last,
        )
        .unwrap();
        tracker.poll(start + Duration::from_secs(seconds), seconds, false)
    };
    assert!(!pty.ready_for_swap().unwrap());
    assert!(poll(&mut pty, 0).is_none());
    let Some(PoolEvent::SessionStatus {
        activity: SessionActivity::NeedsYou,
        attention: Some(why),
        ..
    }) = poll(&mut pty, 1)
    else {
        panic!("Codex is waiting for a model decision");
    };
    assert!(why.message.contains("model") && why.message.contains("terminal"));
    assert!(poll(&mut pty, 2).is_none());
    pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());
    assert!(matches!(
        poll(&mut pty, 3),
        Some(PoolEvent::SessionStatus {
            activity: SessionActivity::Idle,
            attention: None,
            ..
        })
    ));
    assert!(pty.ready_for_swap().unwrap());
    assert!(written.text().is_empty());
}

#[test]
fn a_completed_read_before_enqueue_withholds_a_paste_or_enter() {
    for typed in [false, true] {
        let (mut pty, reader, written, pace) = idle_handoff_client();
        let target = Arc::clone(&pty.writer);
        let injected = std::cell::Cell::new(false);
        let outcome = pty
            .deliver_prompt(
                "Resume the guide check",
                &mut Vec::new(),
                &pace,
                false,
                || {
                    // The writer has the lock and the reader just returned a
                    // new frame. It has not sent that frame to the channel.
                    if written.text().is_empty() != typed
                        && target.try_lock().is_err()
                        && !injected.replace(true)
                    {
                        reader.reads.fetch_add(1, Ordering::Release);
                    }
                    false
                },
            )
            .unwrap();
        assert!(injected.get());
        assert_eq!(pty.enters_written.get(), 0, "{outcome:?}");
        assert_eq!(written.text().is_empty(), !typed);
        assert_eq!(outcome, PromptDelivery::Withheld { typed });
    }
}

#[test]
fn native_work_or_a_question_before_the_handoff_gets_no_keys() {
    for report in [
        b"\x1b]7501;state=working\x07".as_slice(),
        b"\x1b]7501;state=blocked:kind=question\x07".as_slice(),
    ] {
        let (mut pty, _tx, written, pace) = idle_handoff_client();
        pty.draw(report);
        let outcome = pty
            .deliver_prompt(
                "Resume the guide check",
                &mut Vec::new(),
                &pace,
                false,
                || false,
            )
            .unwrap();
        assert!(written.text().is_empty(), "{outcome:?}");
        assert_eq!(outcome, PromptDelivery::EditorChanged { typed: false });
    }
}

#[test]
fn a_queued_paid_menu_cancels_the_handoff_before_the_first_enter() {
    // The reader thread already delivered the frame. Force the scheduler
    // interleaving between the settling predicate and the first key write.
    let (mut pty, tx, written, pace) = idle_handoff_client();
    let mut host = Vec::new();
    let outcome = pty
        .deliver_prompt("Resume the guide check", &mut host, &pace, false, || {
            if !written.text().is_empty() {
                tx.send(PtyEvent::Wake).unwrap();
                tx.send(PtyEvent::Output(
                    vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes().to_vec(),
                ))
                .unwrap();
            }
            false
        })
        .unwrap();
    assert_eq!(
        pty.enters_written.get(),
        0,
        "Enter reached a menu the reader had already delivered"
    );
    assert_eq!(outcome, PromptDelivery::Withheld { typed: true });
    assert!(offers_paid_usage(&pty.screen));
    assert_eq!(host, vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
}

// [settings.now] An empty prompt can appear before its transcript.
#[test]
fn a_missing_transcript_cannot_authorize_a_step() {
    assert!(matches!(
        TurnRead::from(CompletedTurnRead::NoTranscript),
        TurnRead::None
    ));
    assert!(matches!(
        TurnRead::from(CompletedTurnRead::NotCompleted),
        TurnRead::None
    ));
    assert!(matches!(
        TurnRead::from(CompletedTurnRead::Pending),
        TurnRead::Pending
    ));
}
