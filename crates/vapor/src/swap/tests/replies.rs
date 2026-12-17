// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

// spec[verify session.commands.durable+2]
#[test]
fn person_reply_cannot_cross_a_busy_frame_in_the_pty_channel() {
    let watch = Arc::new(InboxWatch::default());
    let (tx, messages) = mpsc::channel();
    let (settle, outcomes) = mpsc::channel();
    let link = InboxLink {
        inbox_recipient: Some(watch.clone()),
        messages: InboxReceiver::Plain(messages),
        settle: Box::new(move |id, outcome| settle.send((id, outcome)).unwrap()),
        idle: Arc::new(AtomicBool::new(false)),
        readiness: None,
        supports_btw: None,
    };
    let observe = |idle| {
        watch
            .recipient
            .lock()
            .unwrap()
            .observe(41, ProviderKind::Claude, "same", idle);
    };
    let mut inbox = Inbox::new(Pace::default());
    observe(true);
    let offer = |id: &str| {
        let previous = watch.snapshot();
        let mut item = InboxMessage::simple(id, "Check the fixtures.");
        item.selection_binding = previous.binding.clone();
        assert!(watch.accept_claim(&previous, id));
        tx.send(item).unwrap();
    };

    // The poll completed after this frame's drain and before its busy observation.
    link.receive(&mut inbox);
    let stale = "person/0123456789abcdef0123456789abcdef";
    offer(stale);
    observe(false);
    observe(true);
    link.receive(&mut inbox);
    assert!(
        !inbox.holding(),
        "the interrupted claim could reach another prompt"
    );
    assert_eq!(
        outcomes.try_recv().unwrap(),
        (stale.to_owned(), crate::autopilot::INBOX_REFUSED)
    );

    // Do not carry a reply past another message that took the same prompt.
    let raced = "person/2123456789abcdef0123456789abcdef";
    tx.send(InboxMessage::simple("agent/1", "Review.")).unwrap();
    offer(raced);
    link.receive(&mut inbox);
    assert_eq!(
        outcomes.try_recv().unwrap(),
        (raced.to_owned(), crate::autopilot::INBOX_REFUSED)
    );
    assert_eq!(
        inbox.session_ended(),
        vec![("agent/1".to_owned(), crate::autopilot::INBOX_SESSION_ENDED)]
    );

    // A new claim for the same child and payer can use the fresh prompt.
    offer("person/1123456789abcdef0123456789abcdef");
    observe(true);
    link.receive(&mut inbox);
    assert!(inbox.holding());
    assert!(outcomes.try_recv().is_err());
}

#[test]
fn person_reply_requires_an_uninterrupted_idle_child_and_payer() {
    let mut recipient = InboxRecipient::default();
    let provider = ProviderKind::Claude;
    recipient.observe(42, provider, "first", true);
    let offered = recipient.clone();
    recipient.observe(42, provider, "first", true);
    assert!(offered == recipient);
    recipient.observe(42, provider, "first", false);
    assert!(!recipient.idle);
    recipient.observe(42, provider, "first", true);
    assert!(
        offered != recipient,
        "a late claim cannot outlive a busy frame"
    );
    recipient.observe(42, provider, "second", false);
    assert_eq!(recipient.binding.as_ref().unwrap().payer, "second");
    assert!(!recipient.idle);
    recipient.observe(43, provider, "second", true);
    assert_eq!(recipient.binding.as_ref().unwrap().child_pid, 43);
    recipient.observe(0, provider, "second", true);
    assert!(recipient.binding.is_none() && !recipient.idle);
}
