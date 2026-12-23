// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the wrapper tells the daemon about a session at its limit.

use super::*;

fn runner() -> PtySessionRunner<LocalPoolStore> {
    let config = RunnerConfig::new(ProviderKind::Claude, "/tmp/example");
    PtySessionRunner::new(config, LocalPoolStore::in_memory())
}

fn status() -> PoolEvent {
    PoolEvent::SessionStatus {
        session_id: SessionId("example".into()),
        activity: SessionActivity::Idle,
        attention: None,
        detail: None,
    }
}

/// The daemon adds a limit from these facts when it missed the report. So they name the client
/// from that report on, and a hold or a lost sign-in on the next login changes nothing.
#[test]
fn only_the_report_of_a_limit_names_its_client() {
    let (pty, _reader, _written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let runner = runner();
    let hit = |account: &AccountId, provider| PoolEvent::LimitHit {
        session_id: SessionId("example".into()),
        account_id: account.clone(),
        provider,
        reason: "limit".into(),
        resolved_by_reset: false,
    };
    runner.start_limit(&pty, router.typing());
    assert_eq!(runner.limit_progress(&status()).unwrap().provider, None);
    let facts = runner
        .limit_progress(&hit(&pty.account.id, ProviderKind::Claude))
        .unwrap();
    assert_eq!(facts.provider, Some(ProviderKind::Claude));

    let next = AccountId("codex:next".into());
    assert_eq!(
        runner.limit_progress(&hit(&next, ProviderKind::Codex)),
        None
    );
    let facts = runner.limit_progress(&status()).unwrap();
    assert_eq!(facts.provider, Some(ProviderKind::Claude));
    assert_eq!(facts.from_account.as_ref(), Some(&pty.account.id));
}

/// A session at its limit gets the person's words from another window, so it didn't go on
/// without them. The words of another agent are not theirs.
#[test]
fn a_reply_from_another_window_is_the_persons_own_step() {
    let (pty, _reader, _written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&pty.writer));
    let pace = Pace::default();
    for (id, theirs) in [
        ("person/0123456789abcdef0123456789abcdef", true),
        ("agent/1", false),
    ] {
        let runner = runner();
        runner.start_limit(&pty, router.typing());
        let mut inbox = Inbox::new(pace);
        let start = Instant::now();
        let step = |inbox: &mut Inbox, after: Duration, at_empty_prompt: bool| {
            let seen = Observed {
                now: start + after,
                now_ms: 1_800_000_000_000 + after.as_millis() as u64,
                at_empty_prompt,
                working: false,
                last_typed_ms: None,
                clear_to_submit: true,
            };
            let action = inbox.tick(seen, &TermModes::default(), &mut |_| true);
            runner.note_reply(inbox);
            action
        };
        step(&mut inbox, Duration::ZERO, true);
        let mut message = InboxMessage::simple(id, "Go on.");
        // The person's words name the client that they are for.
        message.selection_binding =
            theirs.then(|| vapor_proto::selection_effects::SelectionBinding {
                pid: std::process::id(),
                child_pid: 41,
                provider: ProviderKind::Claude,
                payer: "sample".into(),
            });
        inbox.offer(message);
        let typed = step(&mut inbox, pace.idle_settle, true);
        assert!(matches!(typed, InboxAction::Type(_)), "{typed:?}");
        assert!(!runner.limit_progress(&status()).unwrap().person_typed);
        let entered = step(&mut inbox, pace.idle_settle + pace.enter_delay, false);
        assert_eq!(entered, InboxAction::Type(b"\r".to_vec()));
        let facts = runner.limit_progress(&status()).unwrap();
        assert_eq!(facts.person_typed, theirs, "{id}");
    }
}
