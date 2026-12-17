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

// spec[verify session.rotation.at-limit] spec[verify health.sample.evidence]
#[test]
fn an_overdue_handoff_sees_the_receipt_before_the_next_idle_poll() {
    for signal in ["silent", "redraw", "idle_reader"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("rollout.jsonl");
        let (mut pty, _tx, written, pace) = idle_handoff_client();
        let source = pty.account.clone();
        pty.provider = ProviderKind::Codex;
        pty.account.provider = ProviderKind::Codex;
        pty.account.id = AccountId("codex:late".into());
        pty.started_at = UNIX_EPOCH;
        pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());
        let action = stage::HandoffAction::Recap;
        let mut bundle = claude::ClaudeAdapter::build_session_handoff(
            &SessionId("fixture".into()),
            &pty.cwd,
            &source,
            &pty.account,
            "Check both builds.",
            dir.path(),
            stage::HandoffSource {
                path: None,
                action,
                previous: None,
            },
        )
        .unwrap();
        bundle.continuation_prompt = "Read the saved answer.".into();
        let health = health::Health::default();
        let mut timing = health.switching(0, false);
        let check = DeliveryCheck::after(
            health.watch(),
            &mut timing,
            PromptDelivery::Sent { enters: 1 },
            &pty,
            pace,
            true,
        );
        assert!(check.is_some());
        let mut pending = PendingHandoff {
            bundle: Box::new(bundle),
            check,
            action,
            completed: None,
            generation: 0,
            submission: Submission::Submitted,
        };
        let mut reader = FailureReader::new(&pty, &pty.cwd);
        reader.child_pid = Some(42);
        reader.probed_output = Some(pty.last_change);
        reader.tree_path = Some(log.clone());
        let idle = ScreenView::read(&pty);
        let now = Instant::now();
        let write = |prompt: &str| {
            let user = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":prompt}});
            let end = serde_json::json!({"type":"event_msg","timestamp":"2026-12-12T01:00:12.000Z","payload":{"type":"task_complete","turn_id":"new","last_agent_message":"The first build passed."}});
            fs::write(&log, format!("{user}\n{end}\n")).unwrap();
        };
        write("A different request.");
        let due = now + Duration::from_secs(88);
        assert!(matches!(
            pending.verify(&pty, &idle, &mut reader, due, pace),
            HandoffNotice::Show
        ));
        assert!(pending.check.is_some());
        // Default pacing has switched from the first 86 seconds of watching
        // to a 20 second idle delay. The client can finish during that gap.
        write("Read the saved answer.");
        let arrived = now + Duration::from_secs(94);
        let probe = match signal {
            "silent" => arrived,
            "redraw" => {
                pty.last_output = due + Duration::from_secs(1);
                pty.last_output + pace.output_quiet
            }
            _ => {
                assert!(reader.read_fresh_usage_limit(pty.last_change).is_none());
                due + Duration::from_secs(1)
            }
        };
        assert!(
            matches!(
                pending.verify(&pty, &idle, &mut reader, probe, pace),
                HandoffNotice::Clear
            ),
            "{signal}"
        );
        assert!(pending.check.is_none());
        assert!(written.text().is_empty());
    }
}

// spec[verify session.rotation.at-limit] spec[verify health.sample.evidence]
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
        "step_index":1,"content":"Check both builds."});
    let mut reply = serde_json::json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
        "step_index":2,"created_at":"2026-12-13T01:00:02Z",
        "content":"Passed.","truncated_fields":["content"]});
    fs::write(&primary, format!("{request}\n{reply}\n")).unwrap();
    reader.probe_finished = now.checked_sub(Duration::from_secs(6));
    assert!(watch.changed(&mut reader, output, now + Duration::from_secs(6), pace));
    assert!(matches!(
        reader.read_completed_turn(output),
        CompletedTurnRead::NotCompleted
    ));
    assert!(antigravity_last_possible_answer_ms(&primary).is_some());
    reply["truncated_fields"] = serde_json::json!([]);
    reply["content"] = serde_json::json!("Passed. Which target should I deploy?");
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

// spec[verify session.rotation.at-limit]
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
        reader.watch_first_writer(true, at);
        assert_eq!(
            reader.writer_retry_after(at),
            Duration::from_millis(delay_ms)
        );
    }
    let at = now + Duration::from_secs(121);
    reader.watch_first_writer(false, at);
    reader.watch_first_writer(true, at);
    assert_eq!(reader.writer_retry_after(at), Duration::from_millis(200));
    reader.watch_first_writer(false, at);
    assert_eq!(reader.writer_retry_after(at), idle);
    reader.last_verified_codex = Some(PathBuf::from("known.jsonl"));
    reader.watch_first_writer(true, at);
    assert_eq!(reader.writer_retry_after(at), idle);
    assert!(written.text().is_empty());
}

// spec[verify session.rotation.at-limit]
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
