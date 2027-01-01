// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pure delivery etiquette for courteous session messaging: decides when a
//! queued message may be typed into a wrapped session, whether to route it
//! through `/btw` side-chat, and how to attach bidirectional reply handles.

use vapor_proto::{
    InboxMessage, MessageDeliveryMode, ProviderKind, SessionDeliveryState,
    selection_effects::PREFIX,
};

/// Who queues lines for a session, by the first segment of a line's key. Add a
/// new sender here, and the daemon's test that goes through every line asks
/// which of them are work and which are notices.
pub const SENDERS: [&str; 12] = [
    "ask",
    crate::landing::MESSAGE_SOURCE,
    "landing-ended",
    "landing-queue",
    "landing-recall",
    "mission",
    crate::monitors::MESSAGE_SOURCE,
    "msg",
    "reply",
    "shepherd",
    "unclaimed",
    "work",
];

/// Keep a message's stopping point within the range a landing can watch.
pub fn message_pull_request(raw: &str) -> Option<String> {
    let pr = crate::forge::parse_change_request_url(raw, None).ok()?;
    u32::try_from(pr.number).ok().map(|_| pr.url)
}

/// Whether a line that Vapor typed only tells the session something. Every other
/// line is work, and a session goes on with it after a limit. A merge is the one
/// piece of news that asks for no action beyond reporting the result.
#[must_use]
pub fn is_notice(prompt: &str) -> bool {
    prompt.trim().strip_prefix(PREFIX).is_some_and(|line| {
        // A single fixed response format must not start another follow-up.
        crate::landing::is_merged_line(
            line.strip_suffix(crate::landing::MERGE_SUMMARY)
                .unwrap_or(line),
        )
    })
}

/// Decision taken when a wrapper session polls for its next inbox message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryDecision {
    /// Type and submit on the main turn prompt.
    DeliverMain,
    /// Type as a non-interrupting `/btw` side question.
    DeliverBtw,
    /// Leave queued until the session reaches a courteous delivery window.
    Defer,
}

/// Decides whether a message with `mode` can be delivered right now given the
/// session's current `state` and whether the harness supports `/btw` side-chat.
///
/// Etiquette invariants:
/// - `HumanActive` (human typing a draft or reviewing an approval) always defers.
/// - `MainTurn` never interrupts `ActivelyWorking`; it delivers at `IdlePrompt`
///   or `TurnDoneBackgroundRunning`.
/// - `BtwSideChat` delivers via `/btw` during `IdlePrompt`,
///   `TurnDoneBackgroundRunning`, and `ActivelyWorking` when supported so the
///   recipient can answer without derailing its active plan. When `/btw` is not
///   supported, it falls back to `MainTurn` etiquette.
/// - `UrgentInterrupt` delivers in every non-human-active state.
#[must_use]
pub const fn can_deliver(
    mode: MessageDeliveryMode,
    state: SessionDeliveryState,
    supports_btw: bool,
) -> DeliveryDecision {
    if matches!(state, SessionDeliveryState::HumanActive) {
        return DeliveryDecision::Defer;
    }
    match mode {
        MessageDeliveryMode::MainTurn => match state {
            SessionDeliveryState::IdlePrompt | SessionDeliveryState::TurnDoneBackgroundRunning => {
                DeliveryDecision::DeliverMain
            }
            SessionDeliveryState::ActivelyWorking | SessionDeliveryState::HumanActive => {
                DeliveryDecision::Defer
            }
        },
        MessageDeliveryMode::BtwSideChat => {
            if supports_btw {
                DeliveryDecision::DeliverBtw
            } else {
                match state {
                    SessionDeliveryState::IdlePrompt
                    | SessionDeliveryState::TurnDoneBackgroundRunning => {
                        DeliveryDecision::DeliverMain
                    }
                    SessionDeliveryState::ActivelyWorking | SessionDeliveryState::HumanActive => {
                        DeliveryDecision::Defer
                    }
                }
            }
        }
        MessageDeliveryMode::UrgentInterrupt => DeliveryDecision::DeliverMain,
    }
}

/// How the message `id`, sent with `mode`, reaches a session of `client`.
///
/// A question goes on the side when the session's wrapper says that its client can take it there,
/// and otherwise waits for the main prompt.
///
/// Claude Code has `/btw`, but answers it in a panel. The panel holds the keyboard until the
/// person closes it, the conversation gets neither the question nor the answer, and the answer
/// can't run `vapor msg reply`. A prompt typed during a turn does reach the model there, with the
/// next tool result. So Claude Code gets a question that expires as an urgent message. A reminder
/// doesn't expire and waits for the main prompt.
#[must_use]
pub fn mode_in_session(
    id: &str,
    mode: MessageDeliveryMode,
    client: Option<ProviderKind>,
    supports_btw: bool,
) -> MessageDeliveryMode {
    match (mode, client) {
        (MessageDeliveryMode::BtwSideChat, Some(ProviderKind::Claude))
            if InboxMessage::is_live(id, mode) =>
        {
            MessageDeliveryMode::UrgentInterrupt
        }
        (MessageDeliveryMode::BtwSideChat, client)
            if !supports_btw || client.is_some_and(|client| !client.supports_btw()) =>
        {
            MessageDeliveryMode::MainTurn
        }
        _ => mode,
    }
}

/// Decorates `text` with optional sender attribution and a bidirectional reply
/// command placed ahead of the body so wrapper line truncation never drops the
/// reply handle.
#[must_use]
pub fn format_courteous_message(
    text: &str,
    from_session: Option<&str>,
    correlation_id: Option<&str>,
    expects_reply: bool,
) -> String {
    let body = text.trim();
    let sender = from_session.map(str::trim).filter(|s| !s.is_empty());
    let corr = if expects_reply {
        correlation_id.map(str::trim).filter(|c| !c.is_empty())
    } else {
        None
    };
    let mut out = String::new();
    if let Some(sender) = sender {
        out.push_str("[from ");
        out.push_str(sender);
        out.push_str(if corr.is_some() { " | " } else { "] " });
    } else if corr.is_some() {
        out.push('[');
    }
    if let Some(corr) = corr {
        out.push_str("reply: vapor msg reply ");
        if corr.starts_with('-') {
            out.push_str("-- ");
        }
        out.push_str(corr);
        out.push_str(" \"<answer>\"] ");
    }
    out.push_str(body);
    out
}

/// Maximum sanitized character length of an inbox payload (before the wrapper's
/// `Vapor: ` or `/btw Vapor: ` prefix) that fits within
/// [`vapor_proto::selection_effects::MAX_TYPED`] without truncation.
#[must_use]
pub const fn max_inbox_text_chars(mode: MessageDeliveryMode) -> usize {
    let base = vapor_proto::selection_effects::MAX_TYPED - PREFIX.len();
    match mode {
        MessageDeliveryMode::BtwSideChat => base - "/btw ".len(),
        MessageDeliveryMode::MainTurn | MessageDeliveryMode::UrgentInterrupt => base,
    }
}

/// Formats a sanitized one-line inbox payload for typing into the harness PTY.
///
/// For `MessageDeliveryMode::BtwSideChat`, prefixes `/btw ` so harnesses route
/// the message into a side question instead of hijacking the main turn.
#[must_use]
pub fn format_wrapper_prompt(prefix: &str, line: &str, mode: MessageDeliveryMode) -> String {
    let trimmed = line.trim();
    match mode {
        MessageDeliveryMode::BtwSideChat => {
            if trimmed.starts_with("/btw ") {
                trimmed.to_owned()
            } else if trimmed.is_empty() {
                format!("/btw {}", prefix.trim_end())
            } else {
                format!("/btw {prefix}{trimmed}")
            }
        }
        MessageDeliveryMode::MainTurn | MessageDeliveryMode::UrgentInterrupt => {
            format!("{prefix}{trimmed}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn human_active_always_defers_every_mode() {
        for mode in [
            MessageDeliveryMode::MainTurn,
            MessageDeliveryMode::BtwSideChat,
            MessageDeliveryMode::UrgentInterrupt,
        ] {
            for supports_btw in [false, true] {
                assert_eq!(
                    can_deliver(mode, SessionDeliveryState::HumanActive, supports_btw),
                    DeliveryDecision::Defer
                );
            }
        }
    }

    #[test]
    fn turn_done_background_running_accepts_main_and_btw() {
        assert_eq!(
            can_deliver(
                MessageDeliveryMode::MainTurn,
                SessionDeliveryState::TurnDoneBackgroundRunning,
                true
            ),
            DeliveryDecision::DeliverMain
        );
        assert_eq!(
            can_deliver(
                MessageDeliveryMode::BtwSideChat,
                SessionDeliveryState::TurnDoneBackgroundRunning,
                true
            ),
            DeliveryDecision::DeliverBtw
        );
    }

    #[test]
    fn actively_working_defers_main_turn_but_allows_btw_side_chat() {
        assert_eq!(
            can_deliver(
                MessageDeliveryMode::MainTurn,
                SessionDeliveryState::ActivelyWorking,
                true
            ),
            DeliveryDecision::Defer
        );
        assert_eq!(
            can_deliver(
                MessageDeliveryMode::BtwSideChat,
                SessionDeliveryState::ActivelyWorking,
                true
            ),
            DeliveryDecision::DeliverBtw
        );
        assert_eq!(
            can_deliver(
                MessageDeliveryMode::BtwSideChat,
                SessionDeliveryState::ActivelyWorking,
                false
            ),
            DeliveryDecision::Defer
        );
    }

    #[test]
    fn clients_with_a_blocking_panel_never_get_a_side_question() {
        use MessageDeliveryMode::{BtwSideChat, MainTurn, UrgentInterrupt};
        use ProviderKind::{Antigravity, Claude, Codex};
        for (id, client, supports_btw, reached) in [
            ("msg/a", Some(Claude), true, UrgentInterrupt),
            ("msg/a", Some(Claude), false, UrgentInterrupt),
            ("reply/a/1", Some(Claude), true, UrgentInterrupt),
            ("shepherd/a/review/1", Some(Claude), true, MainTurn),
            ("shepherd/a/review/1", Some(Claude), false, MainTurn),
            ("msg/a", Some(Codex), true, BtwSideChat),
            ("shepherd/a/review/1", Some(Codex), true, BtwSideChat),
            ("msg/a", Some(Antigravity), true, BtwSideChat),
            ("msg/a", Some(Antigravity), false, MainTurn),
            ("msg/a", Some(ProviderKind::Grok), true, MainTurn),
            ("msg/a", Some(ProviderKind::Grok), false, MainTurn),
            ("msg/a", None, true, BtwSideChat),
            ("msg/a", None, false, MainTurn),
        ] {
            assert_eq!(
                mode_in_session(id, BtwSideChat, client, supports_btw),
                reached,
                "{id} {client:?} {supports_btw}"
            );
            // Only a side question changes.
            for mode in [MainTurn, UrgentInterrupt] {
                assert_eq!(mode_in_session(id, mode, client, supports_btw), mode);
            }
        }
        for client in ProviderKind::ALL {
            assert_eq!(
                mode_in_session("msg/a", BtwSideChat, Some(client), true) == BtwSideChat,
                client.supports_btw(),
            );
        }
    }

    #[test]
    fn a_blank_side_message_keeps_the_same_prompt_when_formatted_twice() {
        let mode = MessageDeliveryMode::BtwSideChat;
        let message = format_courteous_message(" ", None, None, false);
        let prompt = format_wrapper_prompt(PREFIX, &message, mode);
        assert_eq!(format_wrapper_prompt(PREFIX, &prompt, mode), prompt);
        assert_eq!(prompt, "/btw Vapor:");
    }

    #[test]
    fn courteous_message_formats_sender_and_reply_command() {
        let msg = format_courteous_message(
            "Did the schema migration land",
            Some("sess-asker"),
            Some("corr-42"),
            true,
        );
        assert_eq!(
            msg,
            "[from sess-asker | reply: vapor msg reply corr-42 \"<answer>\"] Did the schema migration land"
        );
        assert_eq!(
            format_wrapper_prompt("Vapor: ", &msg, MessageDeliveryMode::BtwSideChat),
            format!("/btw Vapor: {msg}")
        );
        assert_eq!(
            format_wrapper_prompt(
                "Vapor: ",
                "/btw already prefixed",
                MessageDeliveryMode::BtwSideChat
            ),
            "/btw already prefixed"
        );
    }

    proptest! {
        #[test]
        fn a_merge_notice_allows_only_its_fixed_summary_format(
            prs in proptest::collection::vec(("[a-z]{1,6}/[a-z.-]{1,6}|[a-z]{0,6}", 1u64..999), 1..6),
            more in "[a-z#,. ]{0,20}[a-z]",
        ) {
            let labels: Vec<String> = prs.iter().map(|(repo, pr)| format!("{repo}#{pr}")).collect();
            let line = crate::landing::merged_line(&labels);
            let typed = format!("{PREFIX}{line}");
            prop_assert!(is_notice(&typed), "{}", typed);
            let recap = format!("{typed}{}", crate::landing::MERGE_SUMMARY);
            prop_assert!(is_notice(&recap));
            prop_assert!(!is_notice(&format!("{recap} {more}")), "unexpected work in a receipt");
            for work in [line.clone(), format!("{typed} {more}"), format!("{PREFIX}{more}{line}")] {
                prop_assert!(!is_notice(&work), "{}", work);
            }
        }

        #[test]
        fn actively_working_never_delivers_main_turn_and_human_active_never_delivers(
            mode_idx in 0u8..3,
            state_idx in 0u8..4,
            supports_btw in any::<bool>(),
        ) {
            let mode = match mode_idx {
                0 => MessageDeliveryMode::MainTurn,
                1 => MessageDeliveryMode::BtwSideChat,
                _ => MessageDeliveryMode::UrgentInterrupt,
            };
            let state = SessionDeliveryState::from_u8(state_idx);
            let decision = can_deliver(mode, state, supports_btw);
            if state == SessionDeliveryState::HumanActive {
                prop_assert_eq!(decision, DeliveryDecision::Defer);
            }
            if state == SessionDeliveryState::ActivelyWorking && mode == MessageDeliveryMode::MainTurn {
                prop_assert_eq!(decision, DeliveryDecision::Defer);
            }
            if decision == DeliveryDecision::DeliverBtw {
                prop_assert!(supports_btw && mode == MessageDeliveryMode::BtwSideChat);
            }
        }
    }
}
