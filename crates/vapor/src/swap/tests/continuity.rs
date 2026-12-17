// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Real screen reads and synthetic clients for handoff and input races.

use super::*;

// spec[verify session.rotation.none-left]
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

// spec[verify session.rotation.at-limit]
#[test]
fn only_a_flushed_submission_advances_the_limit_menu_boundary() {
    let router = InputRouter::new(Arc::new(Mutex::new(Box::new(std::io::sink()))));
    let old = router.selection();
    let mut turns = LimitTurns::default();
    router.forward(b"run checks");
    assert!(!turns.observe(router.selection(), || true));
    router.forward(b"\r");
    let sent = router.selection();
    assert!(turns.observe(sent, || true));
    assert_eq!(turns.first(sent, Some(0)), 2);
    assert_eq!(turns.first(old, Some(0)), 0);
    assert!(!old.current());
    router.forward(b"\x1b[B");
    assert!(!turns.observe(router.selection(), || true));
    assert!(!sent.current());
    router.set_at_limit(true);
    router.forward(b"2\r");
    assert!(!turns.observe(router.selection(), || true));
    router.set_at_limit(false);
    router.forward(b"fix\r\x1b[B");
    assert!(!turns.observe(router.selection(), || true));
    router.forward(b"one more\r");
    assert!(turns.observe(router.selection(), || true));
    assert_eq!(turns.first(router.selection(), Some(0)), 6);
}

// spec[verify session.rotation.at-limit]
#[test]
fn a_menu_selection_cannot_become_a_request_when_the_editor_reappears() {
    for split in 0..=2 {
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(std::io::sink()))));
        let mut turns = LimitTurns::default();
        for part in [&b"2\r"[..split], &b"2\r"[split..]] {
            router.forward(part);
            assert!(!turns.observe(router.selection(), || false));
        }
        assert!(!turns.observe(router.selection(), || true));
        assert_eq!(turns.first(router.selection(), Some(0)), 0);
        let pending = router.input.observe(b"3\r".to_vec());
        assert!(!turns.observe(router.selection(), || false));
        router.forward_observed(pending);
        assert!(!turns.observe(router.selection(), || true));
        router.forward(b"2\r");
        assert!(turns.observe(router.selection(), || true));
    }
}

// spec[verify session.rotation.at-limit]
#[test]
fn a_return_to_the_editor_retires_only_the_escape_that_dismissed_the_menu() {
    let router = InputRouter::new(Arc::new(Mutex::new(Box::new(std::io::sink()))));
    router.forward(b"\x1b");
    router.menu_dismissed(router.input_generation());
    router.forward(b"2\r");
    assert_eq!(router.enters(), 1);
    let stale = router.input_generation();
    router.forward(b"\x1b");
    router.menu_dismissed(stale);
    router.forward(b"[B\r");
    assert_eq!(router.enters(), 1);
    router.forward(b"\x1b[200~hello\x1b");
    router.menu_dismissed(router.input_generation());
    router.forward(b"[201~\r");
    assert_eq!(router.enters(), 2);
}

// spec[verify session.rotation.at-limit]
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
    assert!(!LimitTurns::default().observe(router.selection(), || true));
    assert!(!router.selection().current());
}

// spec[verify session.rotation.at-limit]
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
            &mut health::RecoveryWatch::default(),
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
            .deliver_prompt(
                "Check the build",
                &mut Vec::new(),
                &pace,
                false,
                &mut health::RecoveryWatch::default(),
                || !written.text().is_empty(),
            )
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
            &mut health::RecoveryWatch::default(),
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
        .deliver_prompt("Resume the guide check", &mut Vec::new(), &pace, false, &mut health::RecoveryWatch::default(), || {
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

// spec[verify notification.needs-you.withdrawn]
// spec[verify session.rotation.at-limit]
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
        pty.blocked_handoff = PromptDelivery::Unconfirmed.blocked("fixture", false);
        assert!(matches!(
            pty.pending_question(&view, false),
            Some(ScreenQuestion::Answer)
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
        }) if why.kind == AttentionKind::Question && why.message == ScreenQuestion::Answer.message()));
        pty.draw(b"\x1b[?2026h\x1b[2J\x1b[H");
        assert!(poll(&mut pty, 4).is_none());
        pty.draw(b"\x1b[?2026l");
        pty.draw(idle.as_bytes());
        assert!(poll(&mut pty, 5).is_none());
        assert!(matches!(poll(&mut pty, 8), Some(PoolEvent::SessionStatus {
            activity: SessionActivity::NeedsYou, attention: Some(why), ..
        }) if why.message != ScreenQuestion::Answer.message()));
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
fn native_status_without_a_redraw_cannot_repeat_a_handoff_enter() {
    struct Reports {
        tx: ScriptedReader,
        after_enter: &'static [u8],
    }
    impl Write for Reports {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let output = if bytes == b"\r" {
                self.after_enter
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
    for (report, expected) in [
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
            after_enter: report,
        })));
        let delivery = pty
            .deliver_prompt(
                "Resume the guide check",
                &mut Vec::new(),
                &pace,
                false,
                &mut health::RecoveryWatch::default(),
                || false,
            )
            .unwrap();
        assert_eq!(pty.enters_written.get(), 1, "{delivery:?}");
        assert_eq!(delivery, expected);
    }
}

// spec[verify session.rotation.at-limit]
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

// spec[verify session.rotation.at-limit]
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
    let dir = unique_temp_dir("previous-conversation");
    let previous = dir.join("previous.jsonl");
    fs::write(&previous, "{}\n").unwrap();
    reader.last = Some((stage::TranscriptRevision::read(&previous).unwrap(), None));
    reader.set_native_id(Some("first"));
    assert!(reader.probe.is_some());
    reader.set_native_id(Some("second"));
    assert!(reader.tree_path.is_none() && reader.last_verified_codex.is_none());
    assert!(reader.probe.is_none() && reader.probe_finished.is_none());
    assert!(reader.probed_output.is_none() && reader.last.is_none());
}

// spec[verify session.rotation.at-limit]
#[test]
fn a_title_at_the_writer_lock_does_not_strand_the_handoff() {
    for typed in [false, true] {
        for case in ["title", "burst", "editor", "dialog", "mode", "person"] {
            let (mut pty, reader, written, pace) = idle_handoff_client();
            let target = Arc::clone(&pty.writer);
            let injected = Cell::new(0);
            let line = "Resume the guide check";
            let outcome = pty
                .deliver_prompt(
                    line,
                    &mut Vec::new(),
                    &pace,
                    false,
                    &mut health::RecoveryWatch::default(),
                    || {
                        if case == "person" && injected.get() > 0 {
                            return true;
                        }
                        if written.text().is_empty() != typed
                            && target.try_lock().is_err()
                            && injected.get() < if case == "burst" { 3 } else { 1 }
                        {
                            injected.set(injected.get() + 1);
                            let send = |bytes: &[u8]| {
                                reader.send(PtyEvent::Output(bytes.to_vec())).unwrap()
                            };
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
                    },
                )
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

// spec[verify session.rotation.at-limit]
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

// spec[verify notification.needs-you.detected]
#[test]
fn idle_mission_after_a_confirmed_switch_needs_no_person_input() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId("fixture".into());
    let source = claude_account("claude:first", dir.path(), AccountReadiness::Ready);
    let target = claude_account("claude:next", dir.path(), AccountReadiness::Ready);
    let action = stage::HandoffAction::Resume;
    let bundle = claude::ClaudeAdapter::build_session_handoff(
        &session,
        dir.path().to_str().unwrap(),
        &source,
        &target,
        "Earlier edit",
        dir.path(),
        stage::HandoffSource {
            path: None,
            action,
            previous: None,
        },
    )
    .unwrap();
    // Confirmation clears the delivery check. Retain the bundle for a later limit.
    let history = PendingHandoff {
        bundle: Box::new(bundle),
        check: None,
        action,
        completed: None,
        generation: 0,
        submission: Submission::Submitted,
    };
    let start = Instant::now();
    let mut tracker = StatusTracker::new(session, start, Pace::default());
    tracker.set_base(Status::idle());
    let mut poll = |seconds| {
        let now = start + Duration::from_secs(seconds);
        let verified = !handoff_verification_pending(Some(&history));
        let seen = Observed {
            now,
            now_ms: seconds * 1000,
            at_empty_prompt: verified,
            working: false,
            last_typed_ms: None,
            clear_to_submit: verified,
        };
        tracker.observe_mission_idle(seen, start, true, || false);
        tracker.poll(now, seconds, false)
    };
    poll(0);
    poll(7200);
    assert!(matches!(poll(7203), Some(PoolEvent::SessionStatus {
        activity: SessionActivity::NeedsYou, attention: Some(note), ..
    }) if note.kind == AttentionKind::Error));
}

#[test]
fn terminal_reports_and_focus_events_do_not_abort_handoff_as_person_takeover() {
    let (mut pty, tx, _written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Claude;
    pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let observed = router.input_generation();

    // Terminal focus events and query replies arrive between limit detection and prompt delivery.
    for report in [
        b"\x1b[I".as_slice(),
        b"\x1b[O".as_slice(),
        b"\x1b[24;1R".as_slice(),
        b"\x1b[?62;22c".as_slice(),
        b"\x1bP>|xterm(390)\x1b\\".as_slice(),
        b"\x1b_Gi=31;OK\x1b\\".as_slice(),
        b"\x1b[?2026;2$y".as_slice(),
    ] {
        router.forward(report);
    }
    assert!(
        router.input_current(observed),
        "terminal reports must not mark person takeover"
    );

    struct EchoAndWork(ScriptedReader);
    impl Write for EchoAndWork {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes == b"\r" {
                self.0
                    .send(PtyEvent::Output(
                        vapor_vt::samples::CLAUDE_WORKING.as_bytes().to_vec(),
                    ))
                    .unwrap();
            } else {
                let text = std::str::from_utf8(bytes).unwrap_or("");
                let clean = text
                    .trim_start_matches("\x1b[200~")
                    .trim_end_matches("\x1b[201~");
                let frame = vapor_vt::samples::CLAUDE_IDLE.replace("❯ ", &format!("❯ {clean}"));
                self.0.send(PtyEvent::Output(frame.into_bytes())).unwrap();
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pty.writer = Arc::new(Mutex::new(Box::new(EchoAndWork(tx))));
    let delivery = pty
        .deliver_prompt(
            "Resume the guide check",
            &mut Vec::new(),
            &pace,
            false,
            &mut health::RecoveryWatch::default(),
            || !router.input_current(observed),
        )
        .unwrap();
    assert_eq!(delivery, PromptDelivery::Sent { enters: 1 });
}

#[test]
fn upper_screen_logo_animation_does_not_withhold_handoff_delivery() {
    let (mut pty, tx, _written, mut pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.screen = VtScreen::new(30, 90, SCREEN_SCROLLBACK);
    pace.enter_delay = Duration::from_millis(50);

    let idle_frame = |logo: &str| {
        format!(
            "\x1b[2J\x1b[H>_ OpenAI Codex (v0.178.0)\r\n\r\n  {logo}\r\n\r\n\r\n\
             › Ask Codex to do anything\r\n\r\n  GPT-6.3-Astra persistent · ~/src/vapor\r\n  ← for agents · ? for shortcuts"
        )
    };
    pty.draw(idle_frame("⣀⣤⣶⣿").as_bytes());

    let stop = Arc::new(AtomicBool::new(false));
    let pasted = Arc::new(AtomicBool::new(false));
    let stop_anim = Arc::clone(&stop);
    let pasted_anim = Arc::clone(&pasted);
    let tx_anim = tx.clone();
    let animator = std::thread::spawn(move || {
        let mut tick = 0u64;
        while !stop_anim.load(Ordering::Relaxed) {
            tick += 1;
            let logo = if tick.is_multiple_of(2) {
                "⣀⣤⣶⣿"
            } else {
                "⣿⠿⠋⠉"
            };
            let chunk = if pasted_anim.load(Ordering::Acquire) {
                format!("\x1b[?2026h\x1b[3;3H{logo}\x1b[?25h\x1b[?2026l")
            } else {
                format!("\x1b[?2026h\x1b[3;3H{logo}\x1b[6;3H\x1b[?25h\x1b[?2026l")
            };
            if tx_anim.send(PtyEvent::Output(chunk.into_bytes())).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    });

    struct AnimatedCodexWriter {
        tx: ScriptedReader,
        pasted: Arc<AtomicBool>,
    }
    impl Write for AnimatedCodexWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes == b"\r" {
                self.tx
                    .send(PtyEvent::Output(
                        vapor_vt::samples::CODEX_WORKING.as_bytes().to_vec(),
                    ))
                    .unwrap();
            } else {
                self.pasted.store(true, Ordering::Release);
                let frame = "\x1b[?2026h\x1b[6;1H› Resume the guide check\x1b[K\r\n\r\n  GPT-6.3-Astra persistent · ~/src/vapor\x1b[K\r\n  ← for agents · ? for shortcuts\x1b[K\x1b[?2026l";
                self.tx
                    .send(PtyEvent::Output(frame.as_bytes().to_vec()))
                    .unwrap();
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pty.writer = Arc::new(Mutex::new(Box::new(AnimatedCodexWriter {
        tx,
        pasted: Arc::clone(&pasted),
    })));
    let delivery = pty
        .deliver_prompt(
            "Resume the guide check",
            &mut Vec::new(),
            &pace,
            false,
            &mut health::RecoveryWatch::default(),
            || false,
        )
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    animator.join().unwrap();
    assert_eq!(delivery, PromptDelivery::Sent { enters: 1 });
}

#[test]
fn claude_startup_banner_redraw_after_paste_waits_for_draft_instead_of_editor_changed() {
    let (mut pty, tx, _written, mut pace) = idle_handoff_client();
    pty.provider = ProviderKind::Claude;
    pty.screen = VtScreen::new(24, 90, SCREEN_SCROLLBACK);
    pace.enter_delay = Duration::from_millis(30);
    pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());

    struct ClaudeBannerEcho {
        tx: ScriptedReader,
    }
    impl Write for ClaudeBannerEcho {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes == b"\r" {
                self.tx
                    .send(PtyEvent::Output(
                        vapor_vt::samples::CLAUDE_WORKING.as_bytes().to_vec(),
                    ))
                    .unwrap();
            } else {
                // Startup banner notice lands immediately after paste while composer briefly
                // stays empty, then the draft echoes 80ms later (> enter_delay=30ms).
                let banner = "\x1b[2J\x1b[H~/.claude/CLAUDE.md and rules no longer load with CLAUDE_CONFIG_DIR\r\n\r\n────────────────────────────────────────\r\n❯ \r\n────────────────────────────────────────\r\n  ? for shortcuts";
                self.tx
                    .send(PtyEvent::Output(banner.as_bytes().to_vec()))
                    .unwrap();
                let tx2 = self.tx.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    let echoed = banner.replace("❯ ", "❯ Resume the guide check");
                    let _ = tx2.send(PtyEvent::Output(echoed.into_bytes()));
                });
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pty.writer = Arc::new(Mutex::new(Box::new(ClaudeBannerEcho { tx })));
    let delivery = pty
        .deliver_prompt(
            "Resume the guide check",
            &mut Vec::new(),
            &pace,
            false,
            &mut health::RecoveryWatch::default(),
            || false,
        )
        .unwrap();
    assert_eq!(delivery, PromptDelivery::Sent { enters: 1 });
}

#[test]
fn transient_welcome_redraw_before_typing_resettles_instead_of_failing_editor_changed() {
    let (mut pty, tx, _written, mut pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pace.enter_delay = Duration::from_millis(20);
    pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());

    struct EchoCodex(ScriptedReader);
    impl Write for EchoCodex {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes == b"\r" {
                self.0
                    .send(PtyEvent::Output(
                        vapor_vt::samples::CODEX_WORKING.as_bytes().to_vec(),
                    ))
                    .unwrap();
            } else {
                let frame = vapor_vt::samples::CODEX_IDLE
                    .replace("Ask Codex to do anything", "Resume the guide check");
                self.0.send(PtyEvent::Output(frame.into_bytes())).unwrap();
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    pty.writer = Arc::new(Mutex::new(Box::new(EchoCodex(tx.clone()))));

    let injected = Cell::new(false);
    let delivery = pty
        .deliver_prompt(
            "Resume the guide check",
            &mut Vec::new(),
            &pace,
            false,
            &mut health::RecoveryWatch::default(),
            || {
                // Inject a transient loading screen right before drain_while + typing check,
                // then restore CODEX_IDLE 40ms later.
                if !injected.replace(true) {
                    tx.send(PtyEvent::Output(
                        b"\x1b[2J\x1b[H>_ OpenAI Codex (v0.178.0) loading...".to_vec(),
                    ))
                    .unwrap();
                    let tx2 = tx.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(40));
                        let _ = tx2.send(PtyEvent::Output(
                            vapor_vt::samples::CODEX_IDLE.as_bytes().to_vec(),
                        ));
                    });
                }
                false
            },
        )
        .unwrap();
    assert_eq!(delivery, PromptDelivery::Sent { enters: 1 });
}
