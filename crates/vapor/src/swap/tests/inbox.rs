// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Inbox delivery during a turn and across conversation resets.

use super::*;

// [missions.reserve]
#[test]
fn real_pty_finishes_the_turn_and_waits_for_room_before_sending_the_queue() {
    use vapor_core::Renewal::{Kept, Leave};
    use vapor_proto::{InboxSettle, Lease};
    use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_WORKING};

    struct Pool {
        store: LocalPoolStore,
        renewals: AtomicU64,
        keys: mpsc::Sender<HostInput>,
        progress: Arc<InputProgress>,
    }
    impl Pool {
        fn send(&self, bytes: &[u8]) {
            let _ = self.keys.send(self.progress.observe(bytes));
        }
    }
    impl PoolTransport for Pool {
        fn acquire_lease(&self, req: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
            self.store.acquire_lease(req)
        }
        fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
            panic!("a boolean would discard Leave")
        }
        fn renew_or_leave(&self, _: LeaseToken, _: u64) -> Result<vapor_core::Renewal, String> {
            match self.renewals.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(Leave),
                1 => {
                    // The heartbeat has recorded Leave. A focus report lets the
                    // child finish its turn without simulating a keystroke.
                    self.send(b"\x1b[I");
                    Ok(Leave)
                }
                _ => Ok(Kept),
            }
        }
        fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
            self.store.release_lease(token)
        }
        fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
            self.store.list_accounts()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let login = claude_account("claude:a", dir.path(), AccountReadiness::Ready);
    let store = LocalPoolStore::in_memory();
    store.upsert_account(login.clone()).unwrap();
    frame_file(dir.path(), "working", CLAUDE_WORKING);
    frame_file(dir.path(), "idle", CLAUDE_IDLE);
    frame_file(
        dir.path(),
        "draft",
        &CLAUDE_IDLE.replace("❯ ", "❯ Vapor: Next"),
    );
    let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_string_lossy());
    config.pace.idle_settle = Duration::ZERO;
    config.pace.enter_delay = Duration::ZERO;
    config.auto_continue = false;
    config.auto_followup = false;
    config.primer = false;
    let ttl = config.lease_ttl_secs;
    let (keys, receiver) = mpsc::channel();
    let input = HostInputQueue {
        progress: Arc::default(),
        receiver,
    };
    let pool = Pool {
        store,
        renewals: AtomicU64::new(0),
        keys,
        progress: Arc::clone(&input.progress),
    };
    let runner = PtySessionRunner::new(config, pool).with_spawn_customizer(|_, mut spec| {
        spec.program = "python3".into();
        spec.argv = vec![
            "-I".into(),
            "-S".into(),
            "-c".into(),
            r#"
import signal, sys, tty
signal.alarm(15)
tty.setraw(0)
def show(name):
    sys.stdout.buffer.write(open(name + ".frame", "rb").read())
    sys.stdout.buffer.flush()
def expect(keys):
    received = sys.stdin.buffer.read(len(keys))
    assert received == keys, (received, keys)
show("working")
expect(b"\x1b[I")
show("idle")
expect(b"mine\r")
show("working")
expect(b"\x1b[I")
show("idle")
expect(b"\x1b[I")
expect(b"Vapor: Next")
show("draft")
expect(b"\r")
show("working")
expect(b"\x1b[I")
"#
            .into(),
        ];
        spec
    });
    let (clock, ticks) = mpsc::channel();
    runner.heartbeat_ticks.set(Some(ticks));
    let (lease, active) = runner.lease_and_spawn().unwrap();
    let first = lease.expires_at_secs;
    let (queue, messages) = mpsc::channel();
    let host = BufWriter::default();
    let (settle, settled) = mpsc::channel();
    let pool = Arc::clone(&runner.transport);
    let client = Arc::clone(&pool);
    let receipt = Arc::clone(&pool);
    let stage = AtomicU64::new(0);
    let runner = runner
        .with_event_callback(move |event| {
            let PoolEvent::SessionStatus { activity, .. } = event else {
                return;
            };
            match (stage.load(Ordering::SeqCst), activity) {
                (0, SessionActivity::Working) => {
                    queue.send(InboxMessage::simple("queued", "Next")).unwrap();
                    clock.send(first).unwrap();
                    clock.send(first + ttl).unwrap();
                }
                (1, SessionActivity::Idle) => client.send(b"mine\r"),
                (2, SessionActivity::Working) => {
                    // End the typing grace period before the next idle frame.
                    client.progress.typed_long_ago();
                    client.send(b"\x1b[I");
                }
                (3, SessionActivity::Idle) => {
                    // The person's Enter did not release the queue. Mark the
                    // second idle prompt before letting the heartbeat return Kept.
                    client.send(b"\x1b[I");
                    clock.send(first + 2 * ttl).unwrap();
                }
                _ => return,
            }
            stage.fetch_add(1, Ordering::SeqCst);
        })
        .with_inbox(
            messages,
            move |id, outcome| {
                let _ = settle.send((id, outcome));
                receipt.send(b"\x1b[I");
            },
            Arc::default(),
        );
    let result = runner
        .run_active(host.clone(), Some(input), None, lease, active)
        .unwrap();
    let text = host.text();
    assert_eq!(result.exit_code, 0, "{text}");
    assert_eq!(pool.renewals.load(Ordering::SeqCst), 3);
    assert_eq!(text.matches("mission reserve").count(), 1);
    let (_, idle) = text.split_once("Done.").unwrap();
    assert!(
        idle.split_once("Thinking")
            .unwrap()
            .0
            .contains("mission reserve")
    );
    assert_eq!(
        settled.try_iter().collect::<Vec<_>>(),
        [("queued".to_owned(), InboxSettle::SENT)]
    );
    assert_eq!(result.active_account_id, login.id);
    assert_eq!(result.swap_epoch, SwapEpoch(0));
}

#[tokio::test(start_paused = true)]
async fn an_inbox_hint_during_a_draft_survives_until_the_next_free_editor() {
    use SessionDeliveryState::{
        ActivelyWorking, HumanActive, IdlePrompt, TurnDoneBackgroundRunning,
    };
    let watch = InboxWatch::default();
    // Redraws alone cannot turn the working indicator into a polling loop.
    assert!(!watch.retry_on_open(HumanActive, ActivelyWorking));
    watch.host_hint();
    tokio::time::timeout(Duration::from_secs(1), watch.wake.notified())
        .await
        .unwrap();
    assert!(!watch.retry_on_open(HumanActive, HumanActive));
    assert!(watch.retry_on_open(HumanActive, ActivelyWorking));
    assert!(watch.retry_on_open(HumanActive, TurnDoneBackgroundRunning));
    assert!(!watch.retry_on_open(ActivelyWorking, ActivelyWorking));
    // A redraw can hide the free editor before the coalesced poll runs.
    assert!(watch.retry_on_open(HumanActive, IdlePrompt));
    let client = crate::client::VaporClient::standalone(LocalPoolStore::in_memory());
    assert!(
        watch
            .claim_notice(&client, "recipient", 0, ActivelyWorking, true, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!watch.retry_on_open(HumanActive, ActivelyWorking));
}

#[test]
fn a_wrapped_codex_side_question_requires_the_whole_draft() {
    let expected = "/btw Vapor: Which checks passed on the current branch before the next release?";
    let screen = |draft: &str| {
        let mut vt = VtScreen::new(30, 67, 0);
        let (first, second) = draft.split_at(63);
        vt.feed(format!(
            "• Working (2m 31s • esc to interrupt) · 2 background terminals\r\n\
             ──────────────────────────\r\n› {first}\r\n  {second}\r\n\
             ──────────────────────────\r\n  GPT-6.3-Astra persistent · ~ · Review the build · Main\r\n  [default]\r\n  ← for agents       ∞ Persistent (2m 31s)"
        ).as_bytes());
        vt
    };
    for (text, complete) in [
        (expected, true),
        (expected.trim_end_matches('?'), false),
        (expected.replace("current", "another").as_str(), false),
    ] {
        assert_eq!(
            vapor_vt::prompt_echo_while_working(
                vapor_vt::ProviderKind::Codex,
                &screen(text),
                expected
            ) == Some(vapor_vt::PromptEcho::Complete),
            complete,
        );
    }
}

#[test]
fn a_background_update_cannot_release_a_refused_handoff() {
    let (mut pty, _reader, written, _) = idle_handoff_client();
    pty.draw(b"\x1b]7501;state=done:app=claude-code\x07");
    pty.blocked_handoff = PromptDelivery::Refused(TypedTextRefused::Control).blocked("test", false);
    let since = pty.blocked_handoff.as_ref().unwrap().since;
    pty.draw(b"\x1b]7501;state=working:app=claude-code:id=b6kwclo75\x07");
    pty.last_output = since + Duration::from_secs(1);
    let view = ScreenView::read(&pty);
    assert!(view.at_empty_prompt);
    assert_eq!(
        pty.supervision_status(&view).unwrap().activity,
        SessionActivity::NeedsYou
    );
    assert!(pty.blocked_handoff.is_some());
    pty.draw(b"\x1b]7501;state=working:app=claude-code\x07");
    pty.last_output = since + Duration::from_secs(2);
    let view = ScreenView::read(&pty);
    assert_eq!(
        pty.supervision_status(&view).unwrap().activity,
        SessionActivity::Working
    );
    assert!(pty.blocked_handoff.is_none());
    assert!(written.text().is_empty());
}

#[test]
fn a_monitor_can_wake_a_finished_turn_beside_another_job_once() {
    check_monitor_receipt(
        None,
        vapor_vt::samples::CLAUDE_IDLE,
        Some(AfterEnter::Report("state=working:app=claude-code")),
        vapor_proto::InboxSettle::SENT,
    );
}

// [missions.recover] A named job can keep working while the person opens it.
// Once the hint disappears, only the list says who will receive the keys.
pub(super) fn reviewer_frame(editor: &str) -> String {
    format!("{editor}\x1b[9;1H  ◯ main\r\n  ⏺ reviewer  Look for empty input\x1b[4;3H")
}

#[test]
fn a_reviewer_cannot_receive_a_main_wake() {
    let (mut pty, _reader, _, pace) = idle_handoff_client();
    let session = SessionId("monitor".into());
    let approver = Approver::new(crate::approvals::ApprovalMode::Off, session.clone(), pace);
    let mut tracker = StatusTracker::new(session, Instant::now(), pace);
    let inbox = Inbox::new(pace);
    let idle = vapor_vt::samples::CLAUDE_IDLE;
    pty.draw(b"\x1b]7501;state=done:app=claude-code\x07");
    for background in [false, true] {
        if background {
            pty.draw(b"\x1b]7501;state=working:app=claude-code:id=b6kwclo75\x07");
        }
        for (frame, agent, picker) in [
            (reviewer_frame(idle), true, false),
            (
                format!("{idle}\x1b[9;1H❯ ⏺ main\r\n  ◯ reviewer  Look\x1b[9;1H"),
                false,
                true,
            ),
            (
                format!("{idle}\x1b[9;1H  ⏺ main\r\n  ◯ reviewer  Look\x1b[4;3H"),
                false,
                false,
            ),
        ] {
            pty.draw(frame.as_bytes());
            assert_eq!(pty.screen.claude_shows_agent(), agent);
            assert_eq!(pty.screen.claude_lists_agents(), picker);
            let view = ScreenView::read(&pty);
            tracker.set_base(pty.supervision_status(&view).unwrap());
            let activity = pty.inbox_activity(&view, &tracker, &approver, &inbox);
            assert_eq!(
                activity == SessionDeliveryState::HumanActive,
                agent || picker,
                "{frame:?}"
            );
        }
    }
}

#[test]
fn a_reviewer_opened_after_the_paste_cannot_receive_enter() {
    check_monitor_receipt(
        None,
        &reviewer_frame(vapor_vt::samples::CLAUDE_IDLE),
        None,
        vapor_proto::InboxSettle::LEFT_IN_EDITOR,
    );
}

#[test]
fn a_reviewer_working_after_enter_cannot_confirm_a_main_wake() {
    check_monitor_receipt(
        None,
        vapor_vt::samples::CLAUDE_IDLE,
        Some(AfterEnter::Frame(&reviewer_frame(
            vapor_vt::samples::CLAUDE_WORKING,
        ))),
        crate::autopilot::INBOX_UNCONFIRMED,
    );
    check_monitor_receipt(
        None,
        vapor_vt::samples::CLAUDE_IDLE,
        Some(AfterEnter::Frame(vapor_vt::samples::CLAUDE_WORKING)),
        vapor_proto::InboxSettle::SENT,
    );
}

#[test]
fn a_reviewer_working_cannot_release_a_refused_handoff() {
    let (mut pty, _reader, _, _) = idle_handoff_client();
    pty.draw(b"\x1b]7501;state=done:app=claude-code\x07");
    pty.draw(b"\x1b]7501;state=working:app=claude-code:id=b6kwclo75\x07");
    pty.blocked_handoff = PromptDelivery::Refused(TypedTextRefused::Control).blocked("test", false);
    let since = pty.blocked_handoff.as_ref().unwrap().since;
    pty.draw(reviewer_frame(vapor_vt::samples::CLAUDE_WORKING).as_bytes());
    pty.last_output = since + Duration::from_secs(1);
    let view = ScreenView::read(&pty);
    assert!(pty.screen.claude_shows_agent());
    assert_eq!(
        pty.supervision_status(&view).unwrap().activity,
        SessionActivity::NeedsYou
    );
    assert!(pty.blocked_handoff.is_some());
}

#[test]
fn a_reviewer_title_cannot_confirm_a_main_wake() {
    let draft = vapor_vt::samples::CLAUDE_IDLE.replace("❯ \r\n", "❯ Vapor: Check result\r\n");
    let frame =
        format!("{draft}\x1b[9;1H  ⏺ main\r\n  ◯ reviewer  Check esc to interrupt\x1b[4;3H");
    check_monitor_receipt(
        None,
        vapor_vt::samples::CLAUDE_IDLE,
        Some(AfterEnter::MainDraft(&frame)),
        crate::autopilot::INBOX_UNCONFIRMED,
    );
}

#[test]
fn a_reviewer_keeps_the_keys_when_a_limit_frame_goes_stale() {
    check_monitor_receipt(
        None,
        vapor_vt::samples::CLAUDE_IDLE,
        Some(AfterEnter::StaleLimit),
        crate::autopilot::INBOX_UNCONFIRMED,
    );
}

#[test]
fn a_foreign_report_cannot_confirm_a_monitor_wake() {
    for report in [
        "state=working:app=other:id=unrelated",
        "state=idle:app=other",
    ] {
        check_monitor_receipt(
            None,
            vapor_vt::samples::CLAUDE_IDLE,
            Some(AfterEnter::Report(report)),
            crate::autopilot::INBOX_UNCONFIRMED,
        );
    }
}

#[test]
fn a_refusal_that_arrives_with_the_monitor_draft_prevents_enter() {
    use vapor_vt::samples::{CLAUDE_LIMIT_HISTORY, CLAUDE_LIMIT_WAIT};
    for (opened, draft) in [
        (None, CLAUDE_LIMIT_WAIT),
        (None, CLAUDE_LIMIT_HISTORY),
        (Some(CLAUDE_LIMIT_HISTORY), CLAUDE_LIMIT_WAIT),
    ] {
        check_monitor_receipt(
            opened,
            draft,
            None,
            vapor_proto::InboxSettle::LEFT_IN_EDITOR,
        );
    }
}

#[test]
fn a_refusal_in_a_reopened_conversation_does_not_stop_the_first_wake() {
    check_monitor_receipt(
        Some(vapor_vt::samples::CLAUDE_LIMIT_HISTORY),
        vapor_vt::samples::CLAUDE_LIMIT_HISTORY,
        Some(AfterEnter::Report("state=working:app=claude-code")),
        vapor_proto::InboxSettle::SENT,
    );
}

#[derive(Debug, Clone, Copy)]
enum AfterEnter<'a> {
    Report(&'a str),
    Frame(&'a str),
    MainDraft(&'a str),
    StaleLimit,
}

fn check_monitor_receipt(
    opened: Option<&str>,
    editor: &str,
    after_enter: Option<AfterEnter<'_>>,
    outcome: &'static str,
) {
    use vapor_core::messaging::{DeliveryDecision, can_deliver};
    use vapor_proto::MessageDeliveryMode;

    let (mut pty, _reader, _writer, pace) = idle_handoff_client();
    if let Some(history) = opened {
        pty.opening_history = Some((0, 0));
        pty.draw(history.as_bytes());
        assert!(ScreenView::read(&pty).at_empty_prompt);
    }
    let start = Instant::now();
    let session = SessionId("monitor".into());
    let approver = Approver::new(crate::approvals::ApprovalMode::Off, session.clone(), pace);
    let mut tracker = StatusTracker::new(session, start, pace);
    let mut inbox = Inbox::new(pace);
    let mut observe = |pty: &mut LivePty, inbox: &Inbox, after: Duration| {
        let view = ScreenView::read(pty);
        tracker.set_base(pty.supervision_status(&view).unwrap());
        let seen = Observed {
            now: start + after,
            now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
            at_empty_prompt: false,
            working: tracker.is_working(),
            last_typed_ms: None,
            clear_to_submit: false,
        };
        compute_inbox_readiness(
            seen,
            view.at_empty_prompt,
            view.at_empty_working_composer,
            pty.screen.frame_complete(),
            view.inbox_open(&tracker, &approver),
            pty.inbox_activity(&view, &tracker, &approver, inbox),
            false,
            true,
        )
    };
    let main = |state| can_deliver(MessageDeliveryMode::MainTurn, state, false);
    let report = |pty: &mut LivePty, fields: &str| {
        pty.draw(format!("\x1b]7501;{fields}\x07").as_bytes());
    };
    report(&mut pty, "state=working:app=claude-code:id=b6kwclo75");
    report(&mut pty, "state=working:app=claude-code:id=bfinished");
    for fields in [
        "state=clear:id=bfinished",
        "state=idle:app=other",
        "state=working:app=claude-code",
        "state=error:app=claude-code",
        "state=blocked:app=claude-code:kind=question",
        "state=blocked:app=claude-code:kind=permission",
        "state=blocked:app=claude-code:kind=auth",
        "state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=",
        "state=blocked:app=claude-code:id=bjob",
        "state=idle:app=claude-code",
        "state=clear:id=other",
    ] {
        report(&mut pty, fields);
        let (_, state, _) = observe(&mut pty, &inbox, Duration::ZERO);
        assert_eq!(main(state), DeliveryDecision::Defer, "{fields}");
    }
    report(&mut pty, "state=clear:id=bjob");
    assert_eq!(
        observe(&mut pty, &inbox, Duration::ZERO).1,
        SessionDeliveryState::TurnDoneBackgroundRunning
    );
    pty.refused.set(true);
    assert_eq!(
        main(observe(&mut pty, &inbox, Duration::ZERO).1),
        DeliveryDecision::Defer
    );
    pty.refused.set(false);
    // An input claim from an earlier idle prompt cannot use this new window.
    let mut claimed = Inbox::new(pace);
    let mut reply = InboxMessage::simple("person/0123456789abcdef0123456789abcdef", "Check result");
    reply.selection_binding = Some(vapor_proto::selection_effects::SelectionBinding {
        pid: std::process::id(),
        child_pid: 42,
        provider: ProviderKind::Claude,
        payer: "fixture".into(),
    });
    claimed.offer(reply);
    let (blocked, state, _) = observe(&mut pty, &claimed, Duration::ZERO);
    assert_eq!(state, SessionDeliveryState::HumanActive);
    assert!(matches!(
        claimed.tick(blocked, &pty.modes, &mut |_| false),
        InboxAction::Settled {
            outcome: crate::autopilot::INBOX_REFUSED,
            ..
        }
    ));
    report(&mut pty, "state=done:app=claude-code");
    let (seen, state, poll) = observe(&mut pty, &inbox, Duration::ZERO);
    assert_eq!(state, SessionDeliveryState::TurnDoneBackgroundRunning);
    assert!(poll);
    assert_eq!(main(state), DeliveryDecision::DeliverMain);
    let wake = InboxMessage::simple("monitor/wait/1", "Check result");
    inbox.offer(wake.clone());
    assert_eq!(
        inbox.tick(seen, &pty.modes, &mut |_| false),
        InboxAction::Nothing
    );
    let mut tick = |pty: &mut LivePty, inbox: &mut Inbox, after| {
        let (seen, _, _) = observe(pty, inbox, after);
        inbox.tick(seen, &pty.modes, &mut |line| {
            vapor_vt::prompt_echo(vapor_vt::ProviderKind::ClaudeCode, &pty.screen, line)
                == Some(vapor_vt::PromptEcho::Complete)
        })
    };
    let line = "Vapor: Check result";
    assert_eq!(
        tick(&mut pty, &mut inbox, pace.idle_settle),
        InboxAction::Type(line.as_bytes().to_vec())
    );
    inbox.written(start + pace.idle_settle);
    let mut enter = pace.idle_settle + pace.enter_delay;
    pty.draw(
        editor
            .replace("❯ \r\n", &format!("❯ {line}\r\n"))
            .as_bytes(),
    );
    if let Some(response) = after_enter {
        assert_eq!(
            tick(&mut pty, &mut inbox, enter),
            InboxAction::Type(b"\r".to_vec())
        );
        inbox.written(start + enter);
        pty.enters_written.set(1);
        // The same background job cannot confirm that the client took Enter.
        assert_eq!(tick(&mut pty, &mut inbox, enter), InboxAction::Nothing);
        match response {
            AfterEnter::Report(fields) => report(&mut pty, fields),
            AfterEnter::Frame(frame) => pty.draw(frame.as_bytes()),
            AfterEnter::MainDraft(frame) => {
                pty.draw(frame.as_bytes());
                // This is the same main editor with the same draft. Give
                // it the normal grace period for an echo after Enter.
                assert_eq!(tick(&mut pty, &mut inbox, enter), InboxAction::Nothing);
                enter += pace.echo_wait;
            }
            AfterEnter::StaleLimit => {
                pty.draw(reviewer_frame(vapor_vt::samples::CLAUDE_LIMIT_WAIT).as_bytes());
                assert!(pty.screen.claude_shows_agent());
                report(&mut pty, "state=working:app=claude-code");
                assert_eq!(
                    ScreenView::read(&pty).classification,
                    ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
                );
            }
        }
    }
    let receipt = InboxAction::Settled {
        id: wake.id.clone(),
        outcome,
    };
    assert_eq!(
        tick(&mut pty, &mut inbox, enter),
        receipt,
        "{after_enter:?}"
    );
    let mut reconnected = Inbox::new(pace);
    reconnected.goes_on(Some(&inbox.outcomes()));
    reconnected.offer(wake);
    assert_eq!(tick(&mut pty, &mut reconnected, enter), receipt);
}

#[test]
fn actively_working_at_empty_composer_polls_and_types_btw_side_chat() {
    let start = Instant::now();
    let pace = Pace::default();
    let mut inbox = Inbox::new(pace);
    let mut btw = InboxMessage::simple("msg/btw-live", "Status on PR #295?");
    btw.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
    inbox.offer(btw);

    // Simulate swap.rs when tracker.is_working() == true (so tracker.is_idle() == false),
    // which makes base `seen.at_empty_prompt` and `seen.clear_to_submit` false, while the
    // composer itself is physically empty and no dialog is open.
    let make_working = |after: Duration| {
        let base_seen = Observed {
            now: start + after,
            now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
            at_empty_prompt: false,
            working: true,
            last_typed_ms: None,
            clear_to_submit: false,
        };
        compute_inbox_readiness(
            base_seen,
            false,
            true,
            true,
            true,
            SessionDeliveryState::ActivelyWorking,
            false,
            true,
        )
    };

    let (seen0, state0, poll0) = make_working(Duration::ZERO);
    assert_eq!(state0, SessionDeliveryState::ActivelyWorking);
    assert!(poll0, "wrapper must poll /inbox for /btw while working");
    assert_eq!(
        inbox.tick(seen0, &TermModes::default(), &mut |_| false),
        InboxAction::Type(b"/btw Vapor: Status on PR #295?".to_vec())
    );

    // When an approval dialog is open (no_dialogs_or_block = false), readiness drops to
    // HumanActive and polling stops.
    let base_blocked = Observed {
        now: start + Duration::from_secs(5),
        now_ms: 15_000,
        at_empty_prompt: false,
        working: true,
        last_typed_ms: None,
        clear_to_submit: false,
    };
    let (_, blocked_state, blocked_poll) = compute_inbox_readiness(
        base_blocked,
        false,
        true,
        true,
        false,
        SessionDeliveryState::ActivelyWorking,
        false,
        true,
    );
    assert_eq!(blocked_state, SessionDeliveryState::HumanActive);
    assert!(!blocked_poll);
}

/// Claude Code 2.1.358 during a turn: `held` stands above the editor, and `editor` in it.
fn claude_at_work(cols: usize, held: &[&str], editor: &str) -> VtScreen {
    let rule = "─".repeat(cols);
    let mut screen = VtScreen::new(24, cols, 16);
    let held = held.iter().fold(String::new(), |rows, message| {
        format!("{rows}❯ {message}\r\n\r\n")
    });
    screen.feed(
        format!(
            "⏺ Bash(count the parts)\r\n  ⎿  Running…\r\n\r\n{held}✳ Counting… (4s · ↓ 40 tokens)\r\n\r\n\
             {rule}\r\n❯\u{a0}\x1b7{editor}\r\n{rule}\r\n  ⏵⏵ auto mode on · esc to interrupt\x1b8"
        )
        .as_bytes(),
    );
    screen
}

// Claude Code holds a prompt typed during a turn above its editor, and gives it to the model with
// the next tool result. Its editor shows a hint until then.
#[test]
fn claude_code_holds_messages_for_its_turn_and_takes_the_next_one() {
    const HINT: &str = "\x1b[7mP\x1b[27m\x1b[2mress up to edit queued messages\x1b[22m";
    let claude = vapor_vt::ProviderKind::ClaudeCode;
    let start = Instant::now();
    let pace = Pace::default();
    let mut inbox = Inbox::new(pace);
    for (id, text) in [
        ("msg/first", "Which failed?"),
        ("msg/next", "And which passed?"),
    ] {
        let mut message = InboxMessage::simple(id, text);
        message.delivery_mode = vapor_proto::MessageDeliveryMode::UrgentInterrupt;
        inbox.offer(message);
    }
    let mut tick = |after: Duration, screen: &VtScreen, free: bool| {
        // The session asks for its next message while the editor is free.
        let empty = vapor_vt::has_empty_working_composer(claude, screen);
        assert_eq!(empty, free);
        let seen = Observed {
            now: start + after,
            now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
            at_empty_prompt: empty,
            working: true,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        inbox.tick(seen, &TermModes::default(), &mut |text| {
            vapor_vt::prompt_echo_while_working(claude, screen, text)
                == Some(vapor_vt::PromptEcho::Complete)
        })
    };
    let first = "Vapor: Which failed?";
    let next = "Vapor: And which passed?";
    let mut at = Duration::ZERO;
    let mut held: Vec<&str> = Vec::new();
    let mut editor = "";
    for (id, text) in [("msg/first", first), ("msg/next", next)] {
        let free = claude_at_work(80, &held, editor);
        assert_eq!(
            tick(at, &free, true),
            InboxAction::Type(text.as_bytes().to_vec())
        );
        at += pace.enter_delay;
        let typed = claude_at_work(80, &held, text);
        assert_eq!(tick(at, &typed, false), InboxAction::Type(b"\r".to_vec()));
        held.push(text);
        editor = HINT;
        at += Duration::from_millis(50);
        let entered = claude_at_work(80, &held, editor);
        assert_eq!(
            tick(at, &entered, true),
            InboxAction::Settled {
                id: id.to_owned(),
                outcome: vapor_proto::InboxSettle::SENT,
            }
        );
        at += Duration::from_millis(50);
    }
}

// The daemon decides by the client that the session has at that moment. Another one can be in the
// pane before the message is typed.
#[test]
fn a_waiting_side_question_is_an_ordinary_message_once_claude_code_has_the_session() {
    use vapor_proto::MessageDeliveryMode::BtwSideChat;
    let start = Instant::now();
    for (id, client, working, typed) in [
        (
            "msg/q",
            ProviderKind::Codex,
            true,
            Some("/btw Vapor: Status?"),
        ),
        ("msg/q", ProviderKind::Claude, true, Some("Vapor: Status?")),
        (
            "reply/q/1",
            ProviderKind::Claude,
            true,
            Some("Vapor: Status?"),
        ),
        // A reminder doesn't expire, and waits for the prompt.
        ("shepherd/q", ProviderKind::Claude, true, None),
        (
            "shepherd/q",
            ProviderKind::Claude,
            false,
            Some("Vapor: Status?"),
        ),
    ] {
        let pace = Pace::default();
        let mut inbox = Inbox::new(pace);
        let mut message = InboxMessage::simple(id, "Status?");
        message.delivery_mode = BtwSideChat;
        inbox.offer(message);
        inbox.client_replaced();
        let mut last = InboxAction::Nothing;
        for after in [Duration::ZERO, pace.idle_settle] {
            // As in every pass of the session's loop.
            inbox.suit(client);
            assert!(client == ProviderKind::Codex || !inbox.next_is_btw());
            let seen = Observed {
                now: start + after,
                now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
                at_empty_prompt: true,
                working,
                last_typed_ms: None,
                clear_to_submit: true,
            };
            if last == InboxAction::Nothing {
                last = inbox.tick(seen, &TermModes::default(), &mut |_| false);
            }
        }
        let expected = typed.map_or(InboxAction::Nothing, |text| {
            InboxAction::Type(text.as_bytes().to_vec())
        });
        assert_eq!(last, expected, "{id} {client:?} working={working}");
    }
}

#[test]
fn antigravity_working_screen_delivers_and_submits_btw_with_real_vt_readback() {
    check_working_side_question(80, "Quick status check on #478?");
    let limit =
        vapor_core::messaging::max_inbox_text_chars(vapor_proto::MessageDeliveryMode::BtwSideChat);
    let body = format!(
        "{}?",
        &"Which checks passed on this build ".repeat(16)[..limit - 1]
    );
    for cols in [40, 64, 120] {
        check_working_side_question(cols, &body);
    }
}

fn check_working_side_question(cols: usize, body: &str) {
    let start = Instant::now();
    let pace = Pace::default();
    let mut inbox = Inbox::new(pace);
    let mut btw = InboxMessage::simple("msg/btw-agy", body);
    btw.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
    inbox.offer(btw);

    let rule = "─".repeat(cols - 1);
    let working_footer = "esc to cancel · auto · Gemini 4";
    let screen_for = |text: &str| {
        let wrapped = text
            .as_bytes()
            .chunks(cols - 4)
            .map(|part| std::str::from_utf8(part).unwrap())
            .collect::<Vec<_>>()
            .join("\r\n  ");
        let composer = format!("> {wrapped}");
        let mut rows = vec!["● Ran 2 commands", &rule, &composer, &rule];
        rows.push(working_footer);
        let mut screen = VtScreen::new(24, cols, 16);
        screen.feed(rows.join("\r\n").as_bytes());
        screen
    };

    // 1. Working with empty composer -> ActivelyWorking, types /btw.
    let empty_screen = screen_for("");
    assert!(vapor_vt::has_empty_working_composer(
        vapor_vt::ProviderKind::Antigravity,
        &empty_screen
    ));
    let make_seen = |after: Duration, empty_working: bool, holding: bool| {
        let base = Observed {
            now: start + after,
            now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
            at_empty_prompt: false,
            working: true,
            last_typed_ms: None,
            clear_to_submit: false,
        };
        compute_inbox_readiness(
            base,
            false,
            empty_working,
            true,
            true,
            SessionDeliveryState::ActivelyWorking,
            holding,
            true,
        )
    };

    let (seen0, _, _) = make_seen(Duration::ZERO, true, inbox.holding());
    let expected = format!("/btw Vapor: {body}");
    assert_eq!(
        inbox.tick(seen0, &TermModes::default(), &mut |_| false),
        InboxAction::Type(expected.as_bytes().to_vec())
    );
    assert!(inbox.typing_allows_working());

    // 2. Client draws the /btw draft while still working -> prompt_echo_while_working
    // confirms it and Inbox presses Enter (previously stuck in LEFT_IN_EDITOR).
    let draft_screen = screen_for(&expected);
    assert!(!vapor_vt::has_empty_working_composer(
        vapor_vt::ProviderKind::Antigravity,
        &draft_screen
    ));
    // With no message in hand, these words are the person's, and the session asks for no message.
    let (_, state, poll) = make_seen(Duration::ZERO, false, false);
    assert_eq!((state, poll), (SessionDeliveryState::HumanActive, false));
    let (seen2, _, _) = make_seen(pace.enter_delay, false, inbox.holding());
    let draft_shown = |screen: &VtScreen, text: &str| {
        matches!(
            vapor_vt::prompt_echo_while_working(vapor_vt::ProviderKind::Antigravity, screen, text,),
            Some(vapor_vt::PromptEcho::Complete)
        )
    };
    // Withhold Enter until even the last character has been drawn.
    let partial = screen_for(expected.strip_suffix('?').unwrap());
    assert_eq!(
        inbox.tick(seen2, &TermModes::default(), &mut |s| draft_shown(
            &partial, s
        )),
        InboxAction::Nothing
    );
    assert_eq!(
        inbox.tick(seen2, &TermModes::default(), &mut |s| draft_shown(
            &draft_screen,
            s
        )),
        InboxAction::Type(b"\r".to_vec())
    );

    // 3. After Enter, client clears composer while still working -> settles SENT.
    let (seen3, _, _) = make_seen(pace.enter_delay + pace.answer_grace, true, inbox.holding());
    let mut cleared = |text: &str| {
        matches!(
            vapor_vt::prompt_echo_while_working(
                vapor_vt::ProviderKind::Antigravity,
                &empty_screen,
                text,
            ),
            Some(vapor_vt::PromptEcho::Complete)
        )
    };
    assert_eq!(
        inbox.tick(seen3, &TermModes::default(), &mut cleared),
        InboxAction::Settled {
            id: "msg/btw-agy".to_string(),
            outcome: vapor_proto::InboxSettle::SENT,
        }
    );

    // MainTurn must never slip into a working composer even if seen.working lags false.
    let mut main_inbox = Inbox::new(pace);
    main_inbox.offer(InboxMessage::simple("msg/main-wait", "Wait for idle."));
    let lagging_base = Observed {
        now: start + pace.idle_settle,
        now_ms: 20_000,
        at_empty_prompt: false,
        working: false,
        last_typed_ms: None,
        clear_to_submit: false,
    };
    let (lagging_seen, lagging_state, _) = compute_inbox_readiness(
        lagging_base,
        false,
        true,
        true,
        true,
        SessionDeliveryState::IdlePrompt,
        false,
        true,
    );
    assert_eq!(lagging_state, SessionDeliveryState::ActivelyWorking);
    assert!(lagging_seen.working);
    assert_eq!(
        main_inbox.tick(lagging_seen, &TermModes::default(), &mut |_| false),
        InboxAction::Nothing
    );
}

#[test]
fn inbox_reset_clears_recipient_claim_and_retires_pre_reset_stamped_messages() {
    let watch = Arc::new(InboxWatch::default());
    {
        let mut rec = watch.recipient.lock().unwrap();
        rec.observe(42, ProviderKind::Codex, "codex:a", true);
    }
    let seen = watch.snapshot();
    assert!(watch.accept_claim(&seen, "person/req-1"));

    let (tx, rx) = mpsc::channel();
    let settled = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&settled);
    let link = InboxLink {
        inbox_recipient: Some(Arc::clone(&watch)),
        messages: InboxReceiver::Stamped(rx),
        settle: Box::new(move |id, outcome| sink.lock().unwrap().push((id, outcome))),
        idle: Arc::new(AtomicBool::new(true)),
        readiness: None,
        supports_btw: None,
    };

    // Queue three pre-reset messages stamped at epoch 0: person input, selection, and landing.
    let epoch0 = watch.current_reset_epoch();
    tx.send((epoch0, InboxMessage::simple("person/req-1", "hi")))
        .unwrap();
    tx.send((epoch0, InboxMessage::simple("selection/req-2", "choose")))
        .unwrap();
    tx.send((epoch0, InboxMessage::simple("landing/l-1/merged", "merged")))
        .unwrap();

    // Request reset AND complete the daemon DELETE before `receive` runs.
    link.request_reset();
    let epoch1 = watch.pending_reset().unwrap();
    watch.complete_reset(epoch1, crate::client::InboxReset::Cleared);
    assert_eq!(watch.pending_reset(), None);
    // Recipient claim must be cleared and revision bumped so new person input is accepted.
    let after = watch.snapshot();
    assert_ne!(after.revision, seen.revision);
    assert!(watch.accept_claim(&after, "person/req-new"));

    // Drain pre-reset messages: person/selection settle as `refused` (Untyped), landing as `stale`.
    let mut inbox = Inbox::new(Pace::default());
    link.receive(&mut inbox);
    assert!(!inbox.holding());
    assert_eq!(
        *settled.lock().unwrap(),
        vec![
            ("person/req-1".to_owned(), crate::autopilot::INBOX_REFUSED),
            (
                "selection/req-2".to_owned(),
                crate::autopilot::INBOX_REFUSED
            ),
            (
                "landing/l-1/merged".to_owned(),
                crate::autopilot::INBOX_STALE
            ),
        ]
    );
}

#[test]
fn the_mission_reserve_blocks_automatic_turns_but_not_answers() {
    let (mut pty, _reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let heartbeat = LeaseHeartbeat::default();
    pty.heartbeat = Some(Arc::clone(&heartbeat.shared));
    let renew = |answer| {
        heartbeat.shared.0.lock().unwrap().renewal = Some(renewal::test_renewal(answer));
    };
    let send = |bytes: &[u8]| {
        pty.send_turn(bytes, &router, router.input_generation())
            .unwrap()
    };
    assert!(send(b"First"));
    renew(Some(vapor_core::Renewal::Leave));
    assert!(!send(b"\r"));
    assert!(!send(b"Second"));
    assert!(pty.send_keys_if(b"y", || true).unwrap());
    assert_eq!(written.text(), "Firsty");
    assert_eq!(pty.enters_written.get(), 0);

    router.forward(b"\r");
    assert_eq!(written.text(), "Firsty\r");
    assert!(!send(b"Second"));
    renew(Some(vapor_core::Renewal::Kept));
    assert!(send(b"Second"));
    assert_eq!(written.text(), "Firsty\rSecond");
    assert_eq!(heartbeat.current().unwrap().token, LeaseToken(7));

    renew(Some(vapor_core::Renewal::Leave));
    renew(None);
    assert!(send(b"Third"));
    assert_eq!(written.text(), "Firsty\rSecondThird");
}

#[test]
fn only_a_standalone_enter_at_a_parked_limit_can_request_the_reserve() {
    struct ReserveOnly(AccountRecord);
    impl PoolTransport for ReserveOnly {
        fn acquire_lease(
            &self,
            _: AcquireLeaseRequest,
        ) -> Result<Option<vapor_proto::Lease>, String> {
            Ok(None)
        }
        fn acquire_next(
            &self,
            req: AcquireLeaseRequest,
            use_reserve: bool,
            _: u32,
        ) -> Result<Option<vapor_proto::Lease>, String> {
            assert_eq!(req.exclude_accounts, [AccountId("codex:empty".into())]);
            Ok(use_reserve.then(|| renewal::test_renewal(None).lease))
        }
        fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
            Ok(vec![self.0.clone()])
        }
        fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
            unreachable!()
        }
        fn release_lease(&self, _: LeaseToken) -> Result<(), String> {
            unreachable!()
        }
    }

    let mut spare = codex_account("codex:a", "A", Path::new("/work"), false);
    spare.facets.insert("mission_reserve".into(), true.into());
    let config = RunnerConfig::new(ProviderKind::Codex, "/work");
    let runner = PtySessionRunner::new(config, ReserveOnly(spare.clone()));
    let (mut pty, _reader, written, _) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
    let view = ScreenView::read(&pty);
    let router = InputRouter::new(Arc::clone(&pty.writer));
    router.set_at_limit(true);
    let mut before = availability::Snapshot::default();
    let mut empty = runner.park_at_limit(&pty.account, false, 0, &before);
    assert!(!empty.offer_reserve(&view, &pty, router.typing()));

    spare.usage.as_mut().unwrap().five_hour = Some(vapor_proto::QuotaWindow {
        used: vapor_proto::BasisPoints(9_500),
        resets_at_secs: Some(18_000),
        window_secs: 18_000,
    });
    before.accounts.push(spare);
    let mut park = runner.park_at_limit(&pty.account, false, 0, &before);
    assert!(park.offer_reserve(&view, &pty, router.typing()));
    let mut menu = runner.park_at_limit(&pty.account, false, 0, &before);
    let mut lost = runner.park_at_limit(&pty.account, false, 0, &before);
    assert!(lost.offer_reserve(&view, &pty, router.typing()));
    lost.watch.reserve = false;
    assert!(!lost.offer_reserve(&view, &pty, router.typing()));
    let empty = AccountId("codex:empty".into());
    let mut ask = || {
        let reserve = park.reserve_enter(&view, &pty, router.typing());
        let req = AcquireLeaseRequest {
            session_id: SessionId("session".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Frontier,
            exclude_accounts: vec![empty.clone()],
            allow_cross_provider: false,
            allow_model_fallback: false,
            has_queued_images: false,
            ttl_secs: 300,
        };
        runner
            .acquire(req, Some((&empty, &mut before, reserve)))
            .unwrap()
    };
    assert!(ask().is_none());
    router.forward(b"\x1b[I");
    assert!(ask().is_none());
    router.forward(b"\r");
    router.forward(b"\x1b[<35;9;8M");
    assert_eq!(written.text(), "\x1b[I\r\x1b[<35;9;8M");
    assert!(!lost.reserve_enter(&view, &pty, router.typing()));
    assert_eq!(ask().unwrap().token, LeaseToken(7));
    router.forward(b"x");
    assert!(ask().is_none());

    for keys in [
        b"\x1b[200~\r\x1b[201~".as_slice(),
        b"\x1b[B\r",
        b"x\r",
        b"\r\r",
    ] {
        let router = InputRouter::new(Arc::clone(&pty.writer));
        router.set_at_limit(true);
        router.forward(keys);
        assert!(!park.reserve_enter(&view, &pty, router.typing()));
    }
    pty.provider = ProviderKind::Claude;
    pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
    let router = InputRouter::new(Arc::clone(&pty.writer));
    assert!(!menu.offer_reserve(&ScreenView::read(&pty), &pty, router.typing()));

    // The empty editor of an open agent leaves Enter to Vapor, too. A draft there doesn't, and in
    // the list of agents, Enter opens one of them.
    let frame = vapor_vt::samples::CLAUDE_IDLE;
    let draft = format!("{frame}\x1b[4;3HLook again.\x1b[4;3H");
    let hint = format!("{frame}\x1b[4;3H\x1b[2mMessage @reviewer…\x1b[22m\x1b[4;3H");
    let list = format!("{hint}\x1b[9;1H  ◯ main\r\n❯ ⏺ reviewer  Look for empty input\r");
    let main = format!("{frame}\x1b[9;1H  ⏺ main\r\n❯ ◯ reviewer  Look for empty input\r");
    for (drawn, elsewhere, free) in [
        (&draft, false, false),
        (&list, true, false),
        (&main, true, false),
        (&hint, true, true),
    ] {
        pty.draw(drawn.as_bytes());
        let mut view = ScreenView::read(&pty);
        assert_eq!(view.elsewhere, elsewhere, "{drawn:?}");
        // The limit is only in the client's record, or Vapor stopped a paid turn at it.
        let stopped = ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait);
        for state in [stopped, view.classification] {
            view.classification = state;
            menu.offered = None;
            let offered = menu.offer_reserve(&view, &pty, router.typing());
            assert_eq!(offered, free, "{state:?} {drawn:?}");
        }
    }
    router.forward(b"\r");
    assert!(menu.reserve_enter(&ScreenView::read(&pty), &pty, router.typing()));
    // They went into the list after the offer.
    pty.draw(list.as_bytes());
    assert!(!menu.reserve_enter(&ScreenView::read(&pty), &pty, router.typing()));
}

#[test]
fn a_completed_read_before_enqueue_withholds_an_inbox_turn() {
    let (pty, reader, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    reader.reads.fetch_add(1, Ordering::Release);
    assert!(
        !pty.send_turn(b"Check the guide\r", &router, router.input_generation())
            .unwrap()
    );
    assert!(written.text().is_empty());
}

#[test]
fn backspace_releases_only_an_erased_plain_draft() {
    for erase in [0x7f, 0x08] {
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(std::io::sink()))));
        router.forward(b"x");
        router.forward(&[erase]);
        assert!(!router.has_draft());
        router.forward(b"\r");
        assert_eq!(router.enters(), 0);
        for keys in [
            b"ab".as_slice(),
            b"x\x1b[D",
            b"x\x1b[M\x20\x29\x28",
            b"\x1b[200~x\x1b[201~",
            "ñ".as_bytes(),
            b"0123456789abcdefg",
        ] {
            router.forward(keys);
            router.forward(&[erase]);
            assert!(router.has_draft(), "{keys:?}");
            router.forward(b"\x15");
        }
    }
}

#[test]
fn an_approval_repaint_cannot_offer_the_working_editor_to_the_inbox() {
    use crate::approvals::ApprovalMode;
    for mode in [ApprovalMode::Auto, ApprovalMode::Off] {
        check_approval_repaint(mode, ApprovalDraw::Complete);
    }
}

#[test]
fn a_clipped_approval_owns_the_editor_before_review_starts() {
    use crate::approvals::ApprovalMode;
    for mode in [ApprovalMode::Auto, ApprovalMode::Off] {
        check_approval_repaint(mode, ApprovalDraw::Clipped);
    }
}

#[test]
fn a_queued_approval_redraw_stays_closed_until_the_client_confirms_progress() {
    check_approval_repaint(
        crate::approvals::ApprovalMode::Auto,
        ApprovalDraw::RedrawQueued,
    );
}

#[derive(Debug, PartialEq, Eq)]
enum ApprovalDraw {
    Complete,
    Clipped,
    RedrawQueued,
}

fn check_approval_repaint(mode: crate::approvals::ApprovalMode, draw: ApprovalDraw) {
    use crate::approvals::ApprovalMode;
    let (mut pty, reader, _written, pace) = idle_handoff_client();
    let (provider, menu, work, _) = approval_screens()[1];
    pty.provider = provider;
    let start = Instant::now();
    let session = SessionId("approval".into());
    let mut approver = Approver::new(mode, session.clone(), pace);
    let mut tracker = StatusTracker::new(session, start, pace);
    tracker.set_base(Status::working());
    let mut inbox = Inbox::new(pace);
    let mut message = InboxMessage::simple("msg/approval", "Status?");
    message.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
    let first = if draw == ApprovalDraw::Clipped {
        menu.replace("$ cargo test", "$ cargo test\r\n  [… 3 lines] ⌃g view all")
    } else {
        menu.to_owned()
    };
    pty.draw(first.as_bytes());
    ScreenView::read(&pty).track_menu_input(&mut approver, 0);
    if draw == ApprovalDraw::RedrawQueued {
        reader.reads.fetch_add(1, Ordering::Release);
    }
    let step = terminal_step(&mut approver, &mut pty, start);
    assert_eq!(
        step.judge.is_some(),
        mode == ApprovalMode::Auto && draw == ApprovalDraw::Complete
    );
    if draw != ApprovalDraw::Complete && mode == ApprovalMode::Auto {
        assert!(approver.notice().is_none());
    }
    inbox.offer(message);
    for (ms, screen, ready) in [
        (2, work, false),
        (4, menu, false),
        (8, work, false),
        (25, work, true),
    ] {
        let now = start + Duration::from_millis(ms);
        if draw == ApprovalDraw::RedrawQueued && ms == 2 {
            pty.absorb(screen.as_bytes(), false);
        } else {
            pty.draw(screen.as_bytes());
        }
        ScreenView::read(&pty).track_menu_input(&mut approver, 0);
        terminal_step(&mut approver, &mut pty, now);
        tracker.sync_permission(None, approver.notice(), true);
        let view = ScreenView::read(&pty);
        let observed = Observed {
            now,
            now_ms: 10_000 + ms,
            at_empty_prompt: false,
            working: true,
            last_typed_ms: None,
            clear_to_submit: false,
        };
        let (seen, state, poll) = compute_inbox_readiness(
            observed,
            view.at_empty_prompt,
            view.at_empty_working_composer,
            pty.screen.frame_complete(),
            view.inbox_open(&tracker, &approver),
            pty.inbox_activity(&view, &tracker, &approver, &inbox),
            false,
            true,
        );
        assert_eq!(poll, ready, "{mode:?} {draw:?} at {ms} ms, {state:?}");
        assert_eq!(
            inbox.tick(seen, &pty.modes, &mut |_| false),
            if ready {
                InboxAction::Type(b"/btw Vapor: Status?".to_vec())
            } else {
                InboxAction::Nothing
            },
            "{ms} ms",
        );
    }
}

// [sessions.open] A Grok pane can start or select another conversation.
#[test]
fn grok_new_clear_and_session_pickers_invalidate_the_previous_turn() {
    let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
    let router = InputRouter::new(sink);
    let commands = [
        &b"/new\r"[..],
        b"/clear\r",
        b"/resume\r",
        b"/resume other\r",
        b"/resume 0b0f4d3e-6b1f-4d7c-9a55-0d6f0f1c2a3b\r",
        b"/sessions\r",
        b"/fork\r",
        b"/home\r",
        b"/welcome\r",
        b"/dashboard\r",
        b"/delete\r",
        b"\x06",
        b"\x0e",
        b"\x12",
        b"\x1c",
    ];
    for (index, command) in commands.into_iter().enumerate() {
        router.forward(command);
        assert_eq!(
            router.conversation_resets(ProviderKind::Grok),
            index as u64 + 1
        );
    }
    router.forward(b"\x1b[200~/new\x1b[201~\r");
    router.forward(b"Explain /new\r");
    router.forward(b"/ne\x0ew\r");
    assert_eq!(
        router.conversation_resets(ProviderKind::Grok),
        commands.len() as u64 + 1
    );
    assert_eq!(router.conversation_resets(ProviderKind::Claude), 1);
    assert_eq!(router.conversation_resets(ProviderKind::Codex), 1);
}

#[test]
fn input_router_detects_new_and_clear_conversation_reset_commands() {
    let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
    let router = InputRouter::new(sink);

    // Plain `/new` and padded `/new`, plus Backspace correction and standalone Esc before `/new`.
    router.forward(b"/new\r");
    assert_eq!(router.conversation_resets(ProviderKind::Codex), 1);
    assert_eq!(router.conversation_resets(ProviderKind::Antigravity), 1);
    assert_eq!(router.conversation_resets(ProviderKind::Claude), 0);

    router.forward(b"  /nex\x7fw  \r");
    assert_eq!(router.conversation_resets(ProviderKind::Codex), 2);

    // Pressing Esc to interrupt a turn and then typing `/new` still counts.
    router.forward(b"\x1b");
    router.forward(b"/new\r");
    assert_eq!(router.conversation_resets(ProviderKind::Codex), 3);

    // Claude uses `/clear`.
    router.forward(b"/clear\r");
    assert_eq!(router.conversation_resets(ProviderKind::Claude), 1);
    assert_eq!(router.conversation_resets(ProviderKind::Codex), 3);

    // Longer prompts, cancelled drafts, editing controls, bracketed paste, and limit pickers do not trigger resets.
    router.forward(b"/new feature\r");
    router.forward(b"/new\x03\r");
    router.forward(b"/new\x15hello\r");
    router.forward(b"/new\x17\r");
    router.forward(b"/new\x1b\x7f\r");
    router.forward(b"\x1b[200~/new\x1b[201~\r");
    router.set_at_limit(true);
    router.forward(b"/new\r");
    router.forward(b"/clear\r");
    router.set_at_limit(false);
    assert_eq!(router.conversation_resets(ProviderKind::Codex), 3);
    assert_eq!(router.conversation_resets(ProviderKind::Claude), 1);
}

// [sessions.open] [limit.safe] A stalled paste can leave the prompt looking empty
// even after the quiet interval. Neither a message nor a switch can take it then.
#[test]
fn an_open_paste_keeps_the_editor_until_its_end_marker() {
    for body in [b"".as_slice(), b"my first line\rmy next line"] {
        let (client, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        for part in [b"\x1b[2".as_slice(), b"00~"] {
            router.forward_observed(router.input.observe(part));
        }
        router.input.typed_long_ago();
        assert!(ScreenView::read(&client).at_empty_prompt);
        let send = |bytes| {
            client
                .send_turn(bytes, &router, router.input_generation())
                .unwrap()
        };
        assert!(!send(b"queued message"));
        assert!(!send(b"\r"));
        assert!(router.has_draft());
        for provider in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            assert!(!router.can_leave_limit(provider));
        }
        // A malformed marker is not the end. Even an interrupt belongs to
        // the client and cannot by itself release the editor to Vapor.
        router.forward(b"\x1b[201x");
        router.forward(b"\x03");
        assert!(written.text().ends_with("\x03"));
        assert!(router.has_draft());
        router.forward(body);
        for part in [b"\x1b[201".as_slice(), b"~"] {
            router.forward_observed(router.input.observe(part));
        }
        assert_eq!(router.enters(), 0);
        assert_eq!(router.has_draft(), !body.is_empty());
        if !body.is_empty() {
            assert!(!send(b"\r"));
            router.forward(b"\x15");
        }
        assert!(!router.has_draft());
        assert!(send(b"queued message"));
        assert_eq!(written.text().matches("queued message").count(), 1);
    }
}
