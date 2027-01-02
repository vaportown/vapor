// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Approval keys, menu redraws and terminal notices.

use super::*;

// [approvals.judge] A folded diff can open with the permanent grant selected.
#[test]
fn an_outside_edit_in_antigravity_auto_gets_only_the_reviewed_change() {
    use crate::approvals::ApprovalMode;
    let menu = [
        "\x1b[2J\x1b[HPending edit",
        "────────────────────────────────────────",
        "/sibling/src/lib.rs  +2 -1",
        "   1  +  added",
        "   2     above",
        "      @@ 14 lines hidden @@",
        "  17     below",
        "  18  -  old",
        "  18  +  new",
        "Reason: outside workspace",
        "Accept this file edit?",
        "  1. Yes, accept this change",
        "> 2. Yes, and always allow non-workspace access",
        "  3. No, reject this change",
        "  ↑/↓ Navigate · f full diff",
        "esc to cancel          auto · Gemini Neon · xhigh · ⚑ 1 needs you",
    ]
    .join("\r\n");
    let (mut pty, _reader, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    pty.draw(menu.as_bytes());
    let mut approver =
        Approver::new(ApprovalMode::Auto, SessionId("fixture".into()), pace).with_fast_allow(true);
    let start = Instant::now() + Duration::from_secs(60);
    let at = |ms| start + Duration::from_millis(ms);
    let first = sample_step(&mut approver, &pty, start);
    assert!(first.keys.is_none());
    let (id, prompt) = first.judge.expect("review the edit outside the workspace");
    assert!(prompt.contains("Pending edit: /sibling/src/lib.rs"));
    assert!(prompt.contains("outside workspace"));
    assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
    let arrow = sample_step(&mut approver, &pty, at(400)).keys.unwrap();
    assert_eq!(arrow, b"\x1b[A");
    pty.send_approval_key(arrow, || true, &mut approver);
    assert!(sample_step(&mut approver, &pty, at(420)).keys.is_none());
    assert_eq!(written.text(), "\x1b[A");

    let once = menu.replace("  1. Yes", "> 1. Yes").replace("> 2.", "  2.");
    pty.draw(once.as_bytes());
    assert!(sample_step(&mut approver, &pty, at(440)).keys.is_none());
    let enter = sample_step(&mut approver, &pty, at(460)).keys.unwrap();
    assert_eq!(enter, b"\r");
    pty.send_approval_key(enter, || true, &mut approver);
    assert_eq!(written.text(), "\x1b[A\r");
}

fn reviewing_second_choice(pty: &mut LivePty, start: Instant) -> Approver {
    use crate::approvals::ApprovalMode;
    let menu = vapor_vt::samples::CLAUDE_COMMAND_APPROVAL
        .replace("❯ 1.", "  1.")
        .replace("  2.", "❯ 2.");
    pty.draw(menu.as_bytes());
    let mut approver = Approver::new(
        ApprovalMode::Auto,
        SessionId("fixture".into()),
        Pace::default(),
    );
    let (id, prompt) = sample_step(&mut approver, pty, start).judge.unwrap();
    assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
    approver
}

#[test]
fn approval_arrow_withheld_for_output_does_not_spend_a_move() {
    let (mut pty, reader, written, _) = idle_handoff_client();
    let start = Instant::now() + Duration::from_secs(60);
    let mut approver = reviewing_second_choice(&mut pty, start);
    let at = |ms| start + Duration::from_millis(ms);
    // More redraws than the move limit. None reached the writer.
    for frame in 0..=5 {
        let step = sample_step(&mut approver, &pty, at(400 + frame * 20));
        assert_eq!(step.keys, Some(&b"\x1b[A"[..]), "frame {frame}");
        pty.send_approval_key(
            step.keys.unwrap(),
            || {
                if frame < 5 {
                    reader
                        .send(PtyEvent::Output(b"\x1b[?2026h\x1b[?2026l".to_vec()))
                        .unwrap();
                }
                true
            },
            &mut approver,
        );
        assert!(pty.drain_before_key(&mut io::sink(), false).unwrap());
    }
    assert_eq!(written.text(), "\x1b[A");
    assert!(approver.written_answer().is_none());
    pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
    assert!(sample_step(&mut approver, &pty, at(520)).keys.is_none());
    let key = sample_step(&mut approver, &pty, at(540)).keys.unwrap();
    assert_eq!(key, b"\r");
    pty.send_approval_key(key, || true, &mut approver);
    assert_eq!(written.text(), "\x1b[A\r");
    assert!(approver.written_answer().is_some());
}

#[test]
fn approval_arrow_failed_flush_cannot_lead_to_enter() {
    let (mut pty, _, written, _) = idle_handoff_client();
    pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
    let start = Instant::now() + Duration::from_secs(60);
    let mut approver = reviewing_second_choice(&mut pty, start);
    let at = |ms| start + Duration::from_millis(ms);
    let arrow = sample_step(&mut approver, &pty, at(400)).keys.unwrap();
    assert_eq!(arrow, b"\x1b[A");
    pty.send_approval_key(arrow, || true, &mut approver);
    // The pointer moves despite the failed flush. Delivery is uncertain.
    pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
    for ms in [420, 440, 1_900, 3_400] {
        assert!(sample_step(&mut approver, &pty, at(ms)).keys.is_none());
    }
    assert_eq!(written.text(), "\x1b[A");
    assert!(approver.waiting_on_person().is_some());
    assert!(approver.written_answer().is_none());
}

struct FlushFails(BufWriter);

impl Write for FlushFails {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("fixture failed to flush"))
    }
}

#[test]
fn failed_approval_write_before_and_at_the_answer_deadline() {
    for still_open in [false, true] {
        let (mut pty, _reader, attempts, pace) = idle_handoff_client();
        // Fail inside the writer, after checking the screen under the lock.
        let mut tried = attempts.clone();
        pty.writer = Arc::new(Mutex::new(Box::new(FailingHost(move |bytes: &[u8]| {
            tried.write_all(bytes).unwrap();
            true
        }))));
        // Keep the writer's clock behind both synthetic observations.
        let start = Instant::now() + Duration::from_secs(60);
        let mut approver = approved_sample(&mut pty, start, pace);
        let offered = start + Duration::from_millis(400);
        let key = sample_step(&mut approver, &pty, offered).keys.unwrap();
        assert_eq!(key, b"\r");
        pty.send_approval_key(key, || true, &mut approver);
        assert!(approver.written_answer().is_none());

        // The client either clears the menu before expiry or leaves
        // it on screen for the first observation at the deadline.
        let deadline = offered + pace.answer_grace;
        assert_eq!(approver.key_deadline(), Some(deadline));
        let before = deadline - Duration::from_nanos(1);
        let waiting = sample_step(&mut approver, &pty, before);
        assert!(waiting.records.is_empty() && waiting.keys.is_none());
        assert_eq!(
            approver.current_record().unwrap().state,
            ApprovalState::Reviewing
        );
        if still_open {
            let expired = sample_step(&mut approver, &pty, deadline);
            assert!(expired.keys.is_none());
            let [record] = expired.records.as_slice() else {
                panic!("expected one handoff");
            };
            assert_eq!(record.state, ApprovalState::Escalated);
        }
        let id = &approver.current_record().unwrap().approval_id;
        assert_eq!(
            approver.review_cause(id),
            still_open.then_some(crate::approvals::ReviewCause::DeliveryFailed)
        );
        pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        let clear = sample_step(
            &mut approver,
            &pty,
            if still_open { deadline } else { before },
        );
        assert!(clear.keys.is_none());
        assert_eq!(clear.records.len(), 1);
        assert_eq!(clear.records[0].state, ApprovalState::Withdrawn);
        assert!(approver.current_record().is_none());
        assert_eq!(attempts.text(), "\r");
    }
}

#[test]
fn a_failed_approval_flush_never_writes_again_on_a_redrawn_menu() {
    use crate::approvals::ApprovalMode;
    let (mut pty, _reader, written, _) = idle_handoff_client();
    pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
    let mut approver = Approver::new(
        ApprovalMode::Auto,
        SessionId("fixture".into()),
        Pace::default(),
    );
    let first = vapor_vt::samples::CLAUDE_COMMAND_APPROVAL;
    let moved = first.replace("❯ 1.", "  1.").replace("  2.", "❯ 2.");
    let start = Instant::now();
    for (ms, frame, selected) in [
        (0, first, 0),
        (400, first, 0),
        (420, moved.as_str(), 1),
        (440, moved.as_str(), 1),
        (460, first, 0),
        (480, first, 0),
        (3_400, first, 0),
    ] {
        pty.draw(frame.as_bytes());
        let view = ScreenView::read(&pty);
        let request = view.approval.as_ref().unwrap();
        assert_eq!(request.selected, selected);
        let now = start + Duration::from_millis(ms);
        let step = sample_step(&mut approver, &pty, now);
        if let Some((id, prompt)) = step.judge {
            assert_eq!(ms, 0);
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
        }
        if let Some(key) = step.keys {
            pty.send_approval_key(key, || true, &mut approver);
        }
    }
    assert_eq!(written.text(), "\r");
    assert!(approver.waiting_on_person().is_some());
    let done = approver.client_exited(1_005, LastScreen::Prompt).unwrap();
    assert_eq!(done.state, ApprovalState::Withdrawn);
}

// [queue.changed] [queue.answer-once]
#[test]
fn a_title_update_between_question_selection_and_write_requires_a_fresh_read() {
    let (mut pty, reader, written, _) = idle_handoff_client();
    let send = || pty.write_key_if_current(b"\r", || true).unwrap();
    let pending = pty.write_key_if_current(b"\r", || {
        assert!(pty.writer.try_lock().is_err());
        reader
            .send(PtyEvent::Output(b"\x1b]0;New title\x07".to_vec()))
            .unwrap();
        true
    });
    assert!(matches!(pending, Ok(KeyWrite::ReadAgain)));
    assert!(matches!(send(), KeyWrite::ReadAgain));
    assert!(matches!(
        pty.write_key_if_current(b"\r", || false),
        Ok(KeyWrite::Cancelled)
    ));
    assert_eq!(written.text(), "");
    assert!(pty.drain_before_key(&mut io::sink(), false).unwrap());
    assert!(matches!(
        pty.write_key_if_current(b"\r", || true),
        Ok(KeyWrite::Written)
    ));
    assert_eq!(written.text(), "\r");

    pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
    assert!(pty.write_key_if_current(b"\n", || true).is_err());
    assert_eq!(written.text(), "\r\n");
    pty.eof_seen = true;
    assert!(matches!(
        pty.write_key_if_current(b"\r", || true),
        Ok(KeyWrite::Cancelled)
    ));
}

#[test]
fn only_unread_output_can_defer_an_approval_key_before_the_write() {
    let (mut pty, reader, written, _) = idle_handoff_client();
    pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
    let do_not_retry = || panic!("only a read before any write can defer the key");
    pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
    assert!(
        pty.send_keys_or_defer(b"\r", || true, do_not_retry)
            .is_err()
    );
    assert_eq!(written.text(), "\r");
    reader.reads.fetch_add(1, Ordering::Release);
    assert!(
        !pty.send_keys_or_defer(b"\r", || false, do_not_retry)
            .unwrap()
    );
    let mut deferred = false;
    assert!(
        !pty.send_keys_or_defer(b"\r", || true, || deferred = true)
            .unwrap()
    );
    assert!(deferred);
    pty.eof_seen = true;
    assert!(
        !pty.send_keys_or_defer(b"\r", || true, do_not_retry)
            .unwrap()
    );
    assert_eq!(written.text(), "\r");
}

#[test]
fn a_delayed_writer_checks_again_before_both_paste_and_enter() {
    let (pty, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let input = router.input_generation();
    for bytes in [b"Go on".as_slice(), b"\r"] {
        let checked = std::cell::Cell::new(false);
        let sent = pty
            .send_turn_while(bytes, &router, input, || {
                assert!(matches!(
                    pty.writer.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                ));
                checked.set(true);
                false
            })
            .unwrap();
        assert!(checked.get());
        assert!(!sent);
        assert!(written.text().is_empty());
        assert_eq!(pty.enters_written.get(), 0);
    }
    assert!(pty.send_turn_while(b"\r", &router, input, || true).unwrap());
    assert_eq!(written.text(), "\r");
    assert_eq!(pty.enters_written.get(), 1);
}

#[test]
fn snapshots_during_queued_input_stay_stale_after_the_writer_catches_up() {
    let out = BufWriter::default();
    let router = InputRouter::new(Arc::new(Mutex::new(Box::new(out.clone()))));
    router.forward(b"");
    let before = router.selection();
    let report = router.input.observe(b"\x1b[15;6R");
    assert!(before.current());
    assert!(router.input_current(router.input_generation()));
    let arrow = router.input.observe(b"\x1b[B");
    let click = router.input.observe(b"\x1b[<0;9;8M");
    let during = router.selection();
    let input = router.input_generation();
    assert!(!before.current() && !during.current());
    router.forward_observed(report);
    assert!(!router.input_current(router.input_generation()));
    router.forward_observed(arrow);
    assert!(router.input_current(router.input_generation()));
    assert!(!router.selection().current(), "the click is on its way");
    router.forward_observed(click);
    assert!(!router.input_current(input));
    assert!(!before.current() && !during.current());
    assert!(router.selection().current());
    assert!(router.input_current(router.input_generation()));
    assert_eq!(out.text(), "\x1b[15;6R\x1b[B\x1b[<0;9;8M");
    assert!(!router.has_draft());
}

#[test]
fn failed_input_flush_cannot_confirm_a_choice_or_release_an_automated_enter() {
    let (mut pty, _reader, out, _) = idle_handoff_client();
    pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(out.clone()))));
    let router = InputRouter::new(Arc::clone(&pty.writer));
    router.forward(b"\x1b[B");
    assert!(!router.selection().current());
    assert!(!router.input_current(router.input_generation()));
    assert!(
        !pty.send_turn(b"\r", &router, router.input_generation())
            .unwrap()
    );
    assert_eq!(out.text(), "\x1b[B");
}

#[test]
fn a_checkpoint_cannot_exit_over_buffered_input() {
    let (pty, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let queued = router.input.observe(b"draft");
    assert!(
        !pty.send_turn(b"\x04", &router, router.input_generation())
            .unwrap()
    );
    router.forward_observed(queued);
    assert!(
        !pty.send_turn(b"\x04", &router, router.input_generation())
            .unwrap()
    );
    assert_eq!(written.text(), "draft");
}

#[test]
fn a_selection_change_during_lookup_withholds_the_judge() {
    use crate::approvals::ApprovalMode;
    let (mut pty, _reader, _, pace) = idle_handoff_client();
    pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
    let mut approver = Approver::new(ApprovalMode::Auto, SessionId("fixture".into()), pace);
    let (id, _) = sample_step(&mut approver, &pty, Instant::now())
        .judge
        .unwrap();
    let gate = SessionApproval::new(true);
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let selection = router.selection();
    let (_, pending) = approver.watch_judgment(&id).unwrap();
    let mut queued = None;
    let result = judge_with_accounts(
        &gate,
        gate.current(),
        selection.while_current(pending),
        || {
            queued = Some(router.input.observe(b"\x1b[B"));
            Ok(Vec::new())
        },
        |_, _| panic!("a key arrived before judging"),
    );
    assert!(result.is_none());
    assert!(!selection.current());
    router.forward_observed(queued.unwrap());
}

#[test]
fn a_completed_read_before_enqueue_withholds_a_limit_menu_enter() {
    let (mut pty, reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let wait = vapor_vt::samples::CLAUDE_LIMIT_MENU
        .replace("❯ 1.", "  1.")
        .replace("  2.", "❯ 2.");
    pty.draw(wait.as_bytes());
    assert_eq!(
        vapor_vt::read_claude_limit_menu(&pty.screen)
            .unwrap()
            .step_to_wait(),
        vapor_vt::FolderStep::Confirm
    );
    reader.reads.fetch_add(1, Ordering::Release);
    assert_eq!(pty.step_to_limit_wait(router.selection()).unwrap(), None);
    assert!(written.text().is_empty());
}

#[test]
fn menu_input_between_quiet_ticks_leaves_the_choice_with_the_person() {
    let mut screen = VtScreen::new(24, 80, 0);
    screen.feed(vapor_vt::samples::CODEX_FOLDER_QUESTION.as_bytes());
    let question = vapor_vt::read_folder_question(vapor_vt::ProviderKind::Codex, &screen).unwrap();
    let modes = TermModes::default();
    let now = Instant::now();
    let quiet = Duration::from_secs(1);
    for (input, person) in [
        (&b"\x1b[15;6R"[..], false),
        (b"\x1b[?25;1$y", false),
        (b"\x1b[?1;2c\x1b[I\x1b[?3u", false),
        (b"\x1b[B", true),
        (b"\x1bOB", true),
        (b"\x1b[M\x20\x29\x28", true),
        (b"\x1b[M\x61\x29\x28", true),
        (b"\x1b[32;9;8M", true),
        (b"\x1b[<0;9;8M", true),
        (b"\x1b[<0;9;8m", true),
        (b"\x1b[<32;9;8M", true),
        (b"\x1b[<65;9;8M", true),
        (b"\x1b[I\x1b[<0;9;8M\x1b[?1;2c", true),
    ] {
        let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
        let router = InputRouter::new(sink);
        let mut answerer = FolderAnswerer::new(
            true,
            vec!["/tmp/vapor-fixture/project".into()],
            now,
            Pace::default(),
        );
        assert!(
            answerer
                .observe(now, Some(&question), Duration::ZERO, false, &modes)
                .is_none()
        );
        router.forward(input);
        let key = answerer.observe(
            now + quiet,
            Some(&question),
            quiet,
            router.selection().since_last().is_some(),
            &modes,
        );
        let expected = if person { None } else { Some(&b"\r"[..]) };
        assert_eq!(key, expected, "input {input:?}");
    }
}

#[test]
fn menu_input_does_not_create_a_draft() {
    for input in [
        &b"\x1b[M\x20\x29\x28"[..],
        b"\x1b[32;9;8M",
        b"\x1b[<0;9;8M",
        b"\x1b[I\x1b[<65;9;8M\x1b[?1;2c",
    ] {
        for split in 0..=input.len() {
            let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
            let router = InputRouter::new(sink);
            for part in [&input[..split], &input[split..]] {
                router.forward_observed(router.input.observe(part));
            }
            assert!(!router.has_draft(), "split {split} of {input:?}");
            assert!(router.selection().since_last().is_some());
            assert!(router.since_last_typed().is_none());
            router.forward(b"\r");
            assert_eq!(router.enters(), 0);
        }
    }
}

#[test]
fn an_expired_confirmation_never_reaches_the_writer() {
    for deferred in [false, true] {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let start = Instant::now() - Duration::from_secs(10);
        let mut approver = approved_sample(&mut pty, start, Pace::default());
        let offered = start + Duration::from_millis(400);
        let first = sample_step(&mut approver, &pty, offered).keys.unwrap();
        assert_eq!(first, b"\r");
        let key = if deferred {
            approver.key_deferred_for_output();
            let selected = start + Duration::from_millis(3_399);
            sample_step(&mut approver, &pty, selected).keys.unwrap()
        } else {
            first
        };
        // The frame was on time. The writer became available too late.
        pty.send_approval_key(key, || true, &mut approver);
        assert!(written.text().is_empty());
        let expired = sample_step(&mut approver, &pty, Instant::now());
        assert_eq!(expired.records[0].state, ApprovalState::Escalated);
        assert!(expired.keys.is_none());
    }
}

#[test]
fn approval_notice_in_the_terminal_carries_only_the_fixed_reason() {
    use crate::approvals::ApprovalMode;
    let (mut pty, _reader, written, _) = idle_handoff_client();
    let start = Instant::now();
    pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
    let mut approver = Approver::new(
        ApprovalMode::Auto,
        SessionId("fixture".into()),
        Pace::default(),
    )
    .with_judge_deadline(Duration::from_secs(5));
    let first = sample_step(&mut approver, &pty, start);
    assert!(first.judge.is_some());
    let mut end = sample_step(&mut approver, &pty, start + Duration::from_secs(5));
    assert!(end.keys.is_none());
    let record = end.records.pop().unwrap();
    assert_eq!(record.state, ApprovalState::Escalated);
    let config = RunnerConfig::new(ProviderKind::Claude, "/work");
    let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
    let guard = runner.guard_approver(approver);
    let mut notice = Vec::new();
    guard
        .report_approval(record, &pty, &mut notice, &mut None)
        .unwrap();
    assert_eq!(
        String::from_utf8(notice).unwrap(),
        encode_osc_7501(
            ProgramStatus::Blocked,
            "Review timed out. Decide in the session."
        )
    );
    assert!(written.text().is_empty());
}

#[test]
fn approval_notice_tracks_the_terminal_across_a_replacement() {
    approval_redraw(true);
}

#[test]
fn approval_notice_cannot_return_after_the_menu_was_erased() {
    approval_redraw(false);
}

fn approval_redraw(replace: bool) {
    use crate::approvals::ApprovalMode;
    use vapor_vt::samples::ANTIGRAVITY_COMMAND_APPROVAL as MENU;
    let (mut pty, _reader, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    let start = Instant::now();
    let session = SessionId("fixture".into());
    let mut tracker = StatusTracker::new(session.clone(), start, Pace::default());
    let runner = PtySessionRunner::new(
        RunnerConfig::new(pty.provider, "/work"),
        LocalPoolStore::in_memory(),
    );
    let mut guard = runner.guard_approver(
        Approver::new(ApprovalMode::Auto, session, Pace::default())
            .with_judge_deadline(Duration::from_secs(5)),
    );
    let mut output = Vec::new();
    let mut last = None;
    let mut poll = |pty: &mut LivePty, seconds, output: &mut Vec<u8>| {
        let now = start + Duration::from_secs(seconds);
        let step = sample_step(&mut guard, pty, now);
        assert!(step.keys.is_none());
        for record in step.records {
            guard
                .report_approval(record, pty, output, &mut last)
                .unwrap();
        }
        if let Some(base) = pty.supervision_status(&ScreenView::read(pty)) {
            tracker.set_base(base);
        }
        pty.sync_permission(&mut tracker, None, guard.notice(), output, &mut last)
            .unwrap();
        tracker.poll(now, seconds, guard.engaged())
    };
    pty.draw(MENU.as_bytes());
    let _ = poll(&mut pty, 0, &mut output);
    assert!(matches!(
        poll(&mut pty, 5, &mut output),
        Some(PoolEvent::SessionStatus {
            activity: SessionActivity::NeedsYou,
            ..
        })
    ));
    assert!(
        String::from_utf8(std::mem::take(&mut output))
            .unwrap()
            .contains(&encode_osc_7501(
                ProgramStatus::Blocked,
                "Review timed out. Decide in the session."
            ))
    );
    let next = if replace {
        MENU.replace("ls", "pwd")
    } else {
        "\x1b[2J\x1b[HWaiting for next turn".into()
    };
    pty.draw(next.as_bytes());
    let events = [6, 7, 8].map(|at| poll(&mut pty, at, &mut output));
    let statuses: Vec<_> = events
        .iter()
        .flatten()
        .filter_map(|e| match e {
            PoolEvent::SessionStatus { activity, .. } => Some(*activity),
            _ => None,
        })
        .collect();
    assert_eq!(statuses, [SessionActivity::Working]);
    assert_eq!(
        String::from_utf8(output).unwrap(),
        encode_osc_7501(ProgramStatus::Working, "")
    );
    assert!(written.text().is_empty());
}

#[test]
fn approval_notice_does_not_clear_another_wait_or_an_incomplete_redraw() {
    let (mut pty, _reader, written, _) = idle_handoff_client();
    let start = Instant::now();
    let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
    let mut output = Vec::new();
    let mut last = Some(TerminalNotice::Approval);
    let review = Some(ApprovalNotice::Reviewing);

    pty.draw(b"\x1b[?2026h\x1b[2J");
    pty.sync_permission(&mut tracker, None, None, &mut output, &mut last)
        .unwrap();
    assert!(output.is_empty());
    pty.draw(b"\x1b[?2026l");

    tracker.set_hold(Some(Status::needs_you(AttentionKind::Limit, "Limit")));
    pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
        .unwrap();
    assert_eq!(tracker.hold_kind(), Some(AttentionKind::Limit));
    assert!(output.is_empty());
    tracker.set_hold(None);
    pty.sync_permission(
        &mut tracker,
        Some(ScreenQuestion::Permission("Folder".into())),
        None,
        &mut output,
        &mut last,
    )
    .unwrap();
    assert_eq!(
        std::mem::take(&mut output),
        encode_osc_7501(ProgramStatus::Blocked, "Folder").as_bytes()
    );
    pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
        .unwrap();
    assert_eq!(
        std::mem::take(&mut output),
        encode_osc_7501(ProgramStatus::Working, "").as_bytes()
    );

    last = Some(TerminalNotice::Status(ProgramStatus::Blocked));
    pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
        .unwrap();
    assert!(output.is_empty());
    last = Some(TerminalNotice::Approval);
    pty.native_status = true;
    pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
        .unwrap();
    assert!(output.is_empty());
    assert!(written.text().is_empty());
}

const UNNAMED: Option<ScreenQuestion> = Some(ScreenQuestion::Permission(
    std::borrow::Cow::Borrowed("Open the session to review the choices."),
));

/// A recording of Claude Code 2.1.357. The person opens the pane in two other sizes while
/// its request waits, and allows it from Vapor's screen, once too early and once in time.
#[test]
fn an_answer_is_pressed_once_after_the_pane_changed_its_size_twice() {
    use crate::approvals::{ApprovalMode, answers::Answers};
    use vapor_notify::menu::Answer;
    let recording =
        include_bytes!("../../../../vapor-vt/tests/fixtures/claude-tall-request-80x24.raw");
    let (mut pty, _reader, written, pace) = idle_handoff_client();
    let answers = Answers::default();
    let reports = answers.subscribe();
    let mut approver =
        Approver::new(ApprovalMode::Off, SessionId("s".into()), pace).with_answers(answers.clone());
    let start = Instant::now();
    let mut now = 0;
    // The session loop reads each write of the client by itself, and looks twice.
    let mut show = |pty: &mut LivePty, approver: &mut Approver, bytes: &[u8]| {
        pty.reads.fetch_add(1, Ordering::Release);
        LimitTurns::default().absorb_output(pty, bytes, false, approver);
        for _ in 0..2 {
            now += 20;
            let at = start + Duration::from_millis(now);
            terminal_step(approver, pty, at);
            let view = ScreenView::read(pty);
            let frame = pty.approval_frame(&view, at);
            if let Some(key) = approver.person_key(|| Some(now), frame, true, &pty.modes) {
                let sent = pty.send_keys_if(key, || approver.person_key_current(|| Some(now)));
                approver.person_key_written(sent);
            }
        }
        now
    };
    let offered = || reports.borrow().menu.as_ref().map(|menu| menu.id);
    let took = || reports.borrow().took.map(|took| (took.id, took.pressed));

    let mut drawn = 4625;
    pty.resize(TermSize { rows: 24, cols: 80 });
    show(&mut pty, &mut approver, &recording[..drawn]);
    assert_eq!(offered(), None, "only the end of the request can be seen");
    let mut early = None;
    for (cols, rows, until) in [(80, 60, 9127), (120, 60, 14606)] {
        approver.withdraw_offer();
        pty.resize(TermSize { rows, cols });
        let half = drawn + (until - drawn) / 2;
        show(&mut pty, &mut approver, &recording[drawn..half]);
        assert_eq!((offered(), written.text().as_str()), (None, ""));
        assert_eq!(took(), early.map(|id| (id, false)));
        let now = show(&mut pty, &mut approver, &recording[half..until]);
        drawn = until;
        // The next size comes before the loop can press this one.
        let id = offered().expect("the whole request has answers");
        answers.give(Answer::new(id, true, now));
        early = Some(id);
    }
    assert_eq!(written.text(), "");
    for _ in 0..3 {
        show(&mut pty, &mut approver, b"");
        assert_eq!(written.text(), "\r");
    }
    assert_eq!((offered(), took()), (None, early.map(|id| (id, true))));
}

/// `menu` in a pane that has room only for its rows from `from` on.
fn cut(menu: &str, from: &str) -> String {
    let (_, end) = menu.split_once(from).unwrap();
    format!("\x1b[2J\x1b[H{from}{end}")
}

// [queue.unsure]
#[test]
fn a_menu_that_no_reader_can_name_waits_for_the_person() {
    use vapor_vt::samples;
    let plan = "\x1b[2J\x1b[H   Step 39: count the parts.\r\n\r\n   Would you like to proceed?\r\n\r\n   ❯ 1. Yes, and use auto mode\r\n     2. Yes, manually approve edits\r\n     3. No, keep planning\r\n\r\n   ctrl-g to edit in Vim · ~/plans/parts.md";
    let hooks = "\x1b[2J\x1b[H  Hooks need review\r\n\r\n› 1. Review hooks\r\n  2. Continue without trusting them\r\n\r\n  Press enter to confirm or esc to go back";
    for (provider, menu) in [
        (ProviderKind::Claude, plan.to_owned()),
        (
            ProviderKind::Claude,
            cut(samples::CLAUDE_FOLDER_QUESTION, " ❯ No, exit"),
        ),
        (
            ProviderKind::Claude,
            cut(samples::CLAUDE_ACCOUNT_COPY_QUESTION, "  ❯ Exit"),
        ),
        (ProviderKind::Codex, hooks.to_owned()),
        (
            ProviderKind::Codex,
            cut(samples::CODEX_FOLDER_QUESTION, "› 1. Trust"),
        ),
        (
            ProviderKind::Antigravity,
            cut(samples::ANTIGRAVITY_FOLDER_QUESTION, "> Yes, I trust"),
        ),
    ] {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        pty.provider = provider;
        pty.draw(menu.as_bytes());
        // Only a report that names the wait makes these words superfluous.
        for (report, expected) in [
            ("", UNNAMED),
            ("\x1b]7501;state=working:app=tool\x07", UNNAMED),
            // "dialog open"
            (
                "\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07",
                UNNAMED,
            ),
            ("\x1b]7501;state=blocked:app=tool:kind=permission\x07", None),
        ] {
            pty.draw(report.as_bytes());
            let view = ScreenView::read(&pty);
            assert!(view.menu && view.asks(), "{provider:?}\n{menu}");
            let question = pty.pending_question(&view, false);
            assert_eq!(question, expected, "{report:?}\n{menu}");
            assert_eq!(pty.pending_question(&view, true), None, "Vapor answers");
        }
        assert!(written.text().is_empty());
    }
}

#[test]
fn a_screen_that_a_reader_can_name_is_no_unknown_menu() {
    use ProviderKind::{Antigravity, Claude, Codex};
    use vapor_vt::samples::*;
    for (provider, screen) in [
        (Claude, CLAUDE_IDLE),
        (Claude, CLAUDE_WORKING),
        (Claude, CLAUDE_LIMIT_WAIT),
        (Claude, CLAUDE_LIMIT_MENU),
        (Claude, CLAUDE_FOLDER_QUESTION),
        (Claude, CLAUDE_COMMAND_APPROVAL),
        (Claude, CLAUDE_ACCOUNT_COPY_QUESTION),
        (Claude, CLAUDE_ACCOUNT_COPY_CONFIRM),
        (Codex, CODEX_IDLE),
        (Codex, CODEX_WORKING),
        (Codex, CODEX_RATE_WARNING),
        (Codex, CODEX_USAGE_LIMIT),
        (Codex, CODEX_FOLDER_QUESTION),
        (Antigravity, ANTIGRAVITY_IDLE),
        (Antigravity, ANTIGRAVITY_WORKING),
        (Antigravity, ANTIGRAVITY_USAGE_LIMIT),
        (Antigravity, ANTIGRAVITY_PRO_LIMIT),
        (Antigravity, ANTIGRAVITY_FOLDER_QUESTION),
        (Antigravity, ANTIGRAVITY_COMMAND_APPROVAL),
    ] {
        let (mut pty, _reader, _, _) = idle_handoff_client();
        pty.provider = provider;
        pty.draw(screen.as_bytes());
        let view = ScreenView::read(&pty);
        assert!(!view.menu, "{screen}");
        assert_ne!(pty.pending_question(&view, false), UNNAMED, "{screen}");
    }
}

/// The pane grows until the question shows its top, and gets smaller again. The daemon
/// keeps one item for one kind of wait.
// [queue.unsure]
#[test]
fn a_menu_that_gets_a_name_stays_one_wait() {
    let whole = vapor_vt::samples::CLAUDE_FOLDER_QUESTION.to_owned();
    let end = cut(&whole, " ❯ No, exit");
    let (mut pty, _reader, _, _) = idle_handoff_client();
    let start = Instant::now();
    let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
    let mut last = None;
    let mut output = Vec::new();
    let mut said = Vec::new();
    for (second, frame) in (0..).zip([&end, &end, &whole, &whole, &end, &end]) {
        pty.draw(frame.as_bytes());
        let view = ScreenView::read(&pty);
        if let Some(base) = pty.supervision_status(&view) {
            tracker.set_base(base);
        }
        let question = pty.pending_question(&view, false);
        pty.sync_permission(&mut tracker, question, None, &mut output, &mut last)
            .unwrap();
        match tracker.poll(start + Duration::from_secs(second), second, false) {
            Some(PoolEvent::SessionStatus {
                activity: SessionActivity::NeedsYou,
                attention: Some(why),
                ..
            }) => {
                assert_eq!(why.kind, AttentionKind::Permission);
                said.push(why.message);
            }
            other => assert_eq!(other, None),
        }
    }
    assert_eq!(
        said,
        [
            "Open the session to review the choices.",
            "Trust the folder /tmp/vapor-fixture/project? Files here can run code without asking.",
            "Open the session to review the choices."
        ]
    );
}

#[test]
fn approval_notice_for_an_unknown_menu_ends_with_the_menu() {
    use vapor_vt::samples::ANTIGRAVITY_COMMAND_APPROVAL as MENU;
    let (mut pty, _reader, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Antigravity;
    // Only its end says that the client waits. No approval has this first choice.
    let unknown = MENU.replace("Yes, run command", "Run it");
    for replace in [false, true] {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        let mut last = None;
        let mut output = Vec::new();
        let mut poll = |pty: &mut LivePty, seconds, output: &mut Vec<u8>| {
            let view = ScreenView::read(pty);
            let reviewing = view.approval.is_some();
            if let Some(status) = view.terminal_status(true) {
                emit_osc(output, status, "Blocked", &mut last).unwrap();
            }
            if let Some(base) = pty.supervision_status(&view) {
                tracker.set_base(base);
            }
            pty.sync_permission(
                &mut tracker,
                pty.pending_question(&view, reviewing),
                reviewing.then_some(ApprovalNotice::Reviewing),
                output,
                &mut last,
            )
            .unwrap();
            tracker
                .poll(start + Duration::from_secs(seconds), seconds, reviewing)
                .map(|event| match event {
                    PoolEvent::SessionStatus { activity, .. } => activity,
                    _ => panic!("expected session status"),
                })
        };
        pty.draw(unknown.as_bytes());
        let view = ScreenView::read(&pty);
        assert!(view.approval.is_none() && view.menu);
        assert_eq!(poll(&mut pty, 0, &mut output), None);
        assert_eq!(
            poll(&mut pty, 1, &mut output),
            Some(SessionActivity::NeedsYou)
        );
        assert!(
            String::from_utf8(std::mem::take(&mut output))
                .unwrap()
                .contains("state=blocked")
        );
        pty.draw(b"\x1b[?2026h\x1b[2J");
        assert_eq!(poll(&mut pty, 2, &mut output), None);
        assert!(output.is_empty());
        if replace {
            pty.draw(MENU.as_bytes());
        }
        pty.draw(b"\x1b[?2026l");
        assert_eq!(
            poll(&mut pty, 3, &mut output),
            Some(SessionActivity::Working)
        );
        assert_eq!(
            std::mem::take(&mut output),
            encode_osc_7501(ProgramStatus::Working, "").as_bytes()
        );
        pty.draw(b"\x1b[2J\x1b[H");
        assert_eq!(poll(&mut pty, 4, &mut output), None);
        assert_eq!(poll(&mut pty, 5, &mut output), None);
        assert!(output.is_empty());
    }
    assert!(written.text().is_empty());
}

#[test]
fn approval_notice_cannot_replace_an_unresolved_handoff() {
    let (mut pty, _reader, written, _) = idle_handoff_client();
    let start = Instant::now();
    pty.blocked_handoff = Some(BlockedHandoff {
        since: start,
        kind: AttentionKind::Question,
        message: "Review the handoff".into(),
    });
    let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
    let mut last = Some(TerminalNotice::Status(ProgramStatus::Blocked));
    let mut output = Vec::new();
    for (second, notice) in [
        (0, None),
        (1, None),
        (2, Some(ApprovalNotice::Reviewing)),
        (
            3,
            Some(ApprovalNotice::Waiting {
                sequence: 1,
                message: "Review this request",
            }),
        ),
        (4, None),
    ] {
        let view = ScreenView::read(&pty);
        tracker.set_base(pty.supervision_status(&view).unwrap());
        pty.sync_permission(&mut tracker, None, notice, &mut output, &mut last)
            .unwrap();
        let update = tracker.poll(
            start + Duration::from_secs(second),
            second,
            notice == Some(ApprovalNotice::Reviewing),
        );
        if second == 1 {
            assert!(matches!(update,Some(PoolEvent::SessionStatus{
                activity:SessionActivity::NeedsYou,attention:Some(a),..
            }) if a.kind==AttentionKind::Question&&a.message=="Review the handoff"));
        } else {
            assert!(update.is_none(), "{notice:?} hid the unresolved handoff");
        }
    }
    assert!(output.is_empty());
    assert!(written.text().is_empty());
}
