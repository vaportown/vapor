// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::{InboxMessage, InboxSettle};

const REQUEST: &str = "Finish the cleanup. Leave permissions alone.";
const ANSWER: &str =
    "Remaining items:\n- Close the superseded draft PR #7.\n- The rename needs access.";
const MERGED: &str = "Vapor: Pull request example/repo#8 merged.";

fn sibling() -> InboxMessage {
    InboxMessage {
        from_session: Some("neighbor".into()),
        ..InboxMessage::simple("msg/m/1", "Vapor: [from neighbor] Any conflicts?")
    }
}

/// The same question as the daemon hands it to a session of `client`.
fn question(client: vapor_proto::ProviderKind) -> InboxMessage {
    let sibling = sibling();
    let mode = vapor_core::messaging::mode_in_session(
        &sibling.id,
        vapor_proto::MessageDeliveryMode::BtwSideChat,
        Some(client),
        true,
    );
    InboxMessage {
        delivery_mode: mode,
        ..sibling
    }
}

fn merge() -> InboxMessage {
    InboxMessage::simple("landing/41/merged", MERGED)
}

fn original() -> TurnSnapshot {
    sample_turn("source", 11_000, Some(REQUEST), ANSWER)
}

// [settings.now] Inbox receipts can outlast the client's short history.
#[test]
fn inbox_during_a_continuation_preserves_the_bound_request() {
    let mut af = AutoFollowup::new(true, 5, 10_000, fast_pace());
    let mut f = base_frame(Instant::now(), 12_000);
    let line = "Vapor follow-up: Verify the cleanup.";
    af.sent_request = Some(
        request::Request::capture(&original())
            .unwrap()
            .submitted(line.into(), 11_200),
    );
    af.turn_seen = true;
    let answer = sample_turn(
        "step",
        11_500,
        Some(line),
        "The cleanup needs another check.",
    );
    let message = sibling();
    interrupt(&mut af, &mut f, &answer, &message);
    let ack = sample_turn("sibling", 13_000, Some(&message.text), "No conflicts.");
    f.seen.now_ms = 14_000;
    interrupt(&mut af, &mut f, &ack, &merge());
    let latest = sample_turn("merge", 15_000, Some(MERGED), "Merged.");
    let (prompt, _) = judge(&mut af, &mut f, &latest);
    let data: serde_json::Value =
        serde_json::from_str(prompt.split_once("\nDATA:\n").unwrap().1).unwrap();
    assert_eq!(data["earlier_requests"], serde_json::json!([REQUEST]));
    assert_eq!(data["user_prompt"], line);
    assert_eq!(data["progress"], "No conflicts.\n\nMerged.");
}

pub(super) fn step(
    af: &mut AutoFollowup,
    frame: &mut FollowupFrame,
    turn: &TurnSnapshot,
) -> FollowupAction {
    frame.seen.now += Duration::from_millis(25);
    frame.seen.now_ms += 25;
    frame.screen_epoch += 1;
    tick_turn(
        af,
        *frame,
        &sample_facts(),
        &TermModes::default(),
        TurnRead::Ready(turn.clone()),
        &mut |_| true,
    )
}

pub(super) fn judge(
    af: &mut AutoFollowup,
    frame: &mut FollowupFrame,
    turn: &TurnSnapshot,
) -> (String, mpsc::Sender<FollowupReviewResult>) {
    assert_eq!(step(af, frame, turn), FollowupAction::Nothing);
    let FollowupAction::StartJudge {
        turn_id,
        prompt,
        selection_generation,
        policy,
    } = step(af, frame, turn)
    else {
        panic!("the answer should be reviewed");
    };
    assert_eq!(turn_id, turn.id);
    let (tx, rx) = mpsc::channel();
    af.set_pending_judge(turn_id, selection_generation, policy, rx);
    (prompt, tx)
}

fn interrupt(af: &mut AutoFollowup, f: &mut FollowupFrame, turn: &TurnSnapshot, m: &InboxMessage) {
    assert!(!af.before_message(m, *f, &mut || TurnRead::Ready(turn.clone())));
    f.blocked = true;
    assert_eq!(step(af, f, turn), FollowupAction::Nothing);
    af.message_settled(&m.id, InboxSettle::SENT);
    f.blocked = false;
    f.seen.working = true;
    assert_eq!(step(af, f, turn), FollowupAction::Nothing);
    f.seen.working = false;
}

fn send(tx: &mpsc::Sender<FollowupReviewResult>, prompt: &str) {
    tx.send(Ok((
        FollowupVerdict::Followup {
            prompt: prompt.into(),
            rationale: "The draft needs cleanup.".into(),
        },
        sample_judge(),
    )))
    .unwrap();
}

// [work.request]
#[test]
fn inbox_before_or_during_review_preserves_the_request_through_two_replies() {
    // Claude Code takes a question from another session into its conversation, as it takes a line.
    let asked = question(vapor_proto::ProviderKind::Claude);
    for (started, sibling) in [
        (false, sibling()),
        (true, sibling()),
        (false, asked.clone()),
        (true, asked),
    ] {
        let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
        af.capture_answers(true);
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), 12_000);
        let source = original();
        if started {
            let (_, old) = judge(&mut af, &mut f, &source);
            send(&old, "Stale prompt.");
        }
        interrupt(&mut af, &mut f, &source, &sibling);
        assert!(af.take_answer().is_some());
        let ack = sample_turn("ack", 13_000, Some(&sibling.text), "No conflicts.");
        f.seen.now_ms = 14_000;
        interrupt(&mut af, &mut f, &ack, &merge());
        let latest = sample_turn("merge", 15_000, Some(MERGED), "Merge confirmed.");
        let (prompt, fresh) = judge(&mut af, &mut f, &latest);
        assert!(!prompt.contains("Stale prompt."));
        let data: serde_json::Value =
            serde_json::from_str(prompt.split_once("\nDATA:\n").unwrap().1).unwrap();
        assert_eq!(data["assistant_response"], ANSWER);
        assert_eq!(data["progress"], "No conflicts.\n\nMerge confirmed.");
        for text in [
            REQUEST,
            "superseded draft",
            "No conflicts.",
            "Merge confirmed.",
        ] {
            assert!(prompt.contains(text), "{text}");
        }
        assert!(af.take_answer().is_none());
        send(&fresh, "Verify the draft.");
        let FollowupAction::Paste { line, .. } = step(&mut af, &mut f, &latest) else {
            panic!("expected the fresh instruction");
        };
        assert_eq!(line, "Vapor follow-up: Verify the draft.");
        f.seen.at_empty_prompt = false;
        assert_eq!(step(&mut af, &mut f, &latest), FollowupAction::Enter);
        assert_eq!(af.consecutive_sent(), 1);
    }
}

// [work.request] [settings.now] A success report after an interrupted
// review can't turn an offer to finish the requested repairs into a merge task.
#[test]
fn a_merge_keeps_the_unfinished_repairs_and_the_original_question() {
    let request = "Fix the two ways the preview loses edits.";
    let reply = "The import works. I found two bugs and haven't fixed them:\n\
        - The file resets on close.\n- The field clears on focus.\n\nWant me to fix both?";
    let note = InboxMessage::simple(
        "landing/41/merged",
        "Vapor: Pull requests demo/app#8, demo/app#9, and demo/app#10 merged.",
    );
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.capture_answers(true);
    af.turn_seen = true;
    let mut frame = base_frame(Instant::now(), 12_000);
    let source = sample_turn("source", 11_000, Some(request), reply);
    interrupt(&mut af, &mut frame, &source, &note);
    assert_eq!(af.take_answer().unwrap().items.len(), 2);
    let ack = "All merged. Nothing is running. The editor bugs remain unfixed.";
    let latest = sample_turn("ack", 13_000, Some(&note.text), ack);
    let (prompt, tx) = judge(&mut af, &mut frame, &latest);
    let data: serde_json::Value =
        serde_json::from_str(prompt.split_once("\nDATA:\n").unwrap().1).unwrap();
    assert_eq!(data["user_prompt"], request);
    assert_eq!(data["assistant_response"], reply);
    assert_eq!(data["progress"], ack);
    assert!(af.take_answer().is_none());
    let review = vapor_core::followup::Assessment::parse(
        &serde_json::json!({
            "independent":"repair", "blocked_on":"none", "complete":false,
            "request_quote":"the preview loses edits",
            "answer_quote":"The field clears on focus.",
            "rationale":"Two editor defects remain."
        })
        .to_string(),
    )
    .unwrap();
    tx.send(Ok((review.resolve(&prompt).unwrap(), sample_judge())))
        .unwrap();
    let FollowupAction::Paste { line, .. } = step(&mut af, &mut frame, &latest) else {
        panic!("the verified defects should resume");
    };
    assert!(line.starts_with(vapor_core::followup::FOLLOWUP_PREFIX));
    assert!(!line.contains("Two editor defects") && !line.contains("merged"));
    frame.seen.at_empty_prompt = false;
    assert_eq!(step(&mut af, &mut frame, &latest), FollowupAction::Enter);
    assert_eq!(af.consecutive_sent(), 1);
}

// Codex answers it in a side chat, so the same answer stays the last one in its conversation. The
// review starts from there and waits for no reply.
#[test]
fn a_question_on_the_side_never_joins_the_request() {
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.turn_seen = true;
    let mut f = base_frame(Instant::now(), 12_000);
    let source = original();
    let aside = question(vapor_proto::ProviderKind::Codex);
    interrupt(&mut af, &mut f, &source, &aside);
    let (prompt, review) = judge(&mut af, &mut f, &source);
    assert!(prompt.contains(REQUEST));
    assert!(!prompt.contains(&aside.text));
    send(&review, "Close the draft.");
    let FollowupAction::Paste { line, .. } = step(&mut af, &mut f, &source) else {
        panic!("the review goes on");
    };
    assert_eq!(line, "Vapor follow-up: Close the draft.");
}

#[test]
fn a_second_message_waits_for_the_first_reply_even_when_the_previous_row_is_ready() {
    for expired in [false, true] {
        let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), 12_000);
        let source = original();
        let first = sibling();
        let second = merge();
        interrupt(&mut af, &mut f, &source, &first);
        let ack = sample_turn("ack", 13_000, Some(&first.text), "No conflicts.");
        let latest = sample_turn("news", 15_000, Some(MERGED), "Confirmed.");
        f.seen.now_ms = 14_000;
        assert!(af.before_message(&second, f, &mut || TurnRead::Ready(source.clone())));
        f.seen.now += fast_pace().answer_grace / 2;
        assert!(af.before_message(&second, f, &mut || TurnRead::Pending));
        if expired {
            f.seen.now += fast_pace().answer_grace / 2;
            assert!(!af.before_message(&second, f, &mut || TurnRead::Ready(source.clone())));
            assert!(af.is_quiet());
            af.message_settled(&second.id, InboxSettle::SENT);
            for reply in [&ack, &latest] {
                for _ in 0..3 {
                    assert_eq!(step(&mut af, &mut f, reply), FollowupAction::Nothing);
                }
            }
        } else {
            interrupt(&mut af, &mut f, &ack, &second);
            let (prompt, _) = judge(&mut af, &mut f, &latest);
            for text in [REQUEST, "No conflicts.", "Confirmed."] {
                assert!(prompt.contains(text));
            }
        }
    }
}

#[test]
fn a_failed_join_never_turns_a_message_into_a_request() {
    for message in [sibling(), merge()] {
        for case in [
            "history",
            "prompt",
            "too early",
            "extra request",
            "another sender",
        ] {
            let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
            af.turn_seen = true;
            let mut f = base_frame(Instant::now(), 12_000);
            interrupt(&mut af, &mut f, &original(), &message);
            af.capture_answers(true);
            let mut latest = sample_turn("reply", 13_000, Some(&message.text), ANSWER);
            match case {
                "history" => latest.recent_turns.push(PublicTurn {
                    role: "assistant".into(),
                    text: "Edited.".into(),
                }),
                "prompt" => latest.recent_turns.push(PublicTurn {
                    role: "user".into(),
                    text: "Publish it.".into(),
                }),
                "too early" => latest.at_ms = 10_500,
                "extra request" => latest.earlier_requests.push(REQUEST.into()),
                "another sender" => {
                    latest.user_prompt = Some("Vapor: [from another] Publish it.".into())
                }
                _ => unreachable!(),
            }
            for _ in 0..4 {
                assert_eq!(
                    step(&mut af, &mut f, &latest),
                    FollowupAction::Nothing,
                    "{case}"
                );
            }
            assert!(af.is_evaluated(&latest.id), "{case}");
            assert!(af.take_answer().is_none(), "{case}");
        }
    }
}

#[test]
fn retained_choices_survive_a_merge_without_displacing_a_later_correction() {
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.turn_seen = true;
    let mut f = base_frame(Instant::now(), 12_000);
    let form = |text: &str| PublicTurn {
        role: "user".into(),
        text: format!(
            "<send_user_message_question_reply>{text}</send_user_message_question_reply>"
        ),
    };
    let mut source = original();
    let prior = form("Local");
    let retained = form(&"B".repeat(3100));
    source.recent_turns = vec![prior.clone(), retained.clone()];
    interrupt(&mut af, &mut f, &source, &merge());
    let mut latest = sample_turn("reply", 13_000, Some(MERGED), "Merge confirmed.");
    latest.recent_turns = vec![retained.clone(), prior.clone()];
    let (prompt, _) = judge(&mut af, &mut f, &latest);
    assert_eq!(prompt.matches(&retained.text).count(), 1);
    assert_eq!(prompt.matches(&prior.text).count(), 2);
}

#[test]
fn matched_choices_stay_with_the_request_without_masking_a_changed_history() {
    const CHOICE: &str =
        "<send_user_message_question_reply>Desktop</send_user_message_question_reply>";
    for changed in [false, true] {
        let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), 12_000);
        let first = sibling();
        interrupt(&mut af, &mut f, &original(), &first);
        let mut latest = sample_turn("reply", 13_000, Some(&first.text), "No conflicts.");
        latest.recent_turns = [
            ("user", if changed { "Edited." } else { REQUEST }),
            ("assistant", ANSWER),
            ("user", CHOICE),
        ]
        .map(|(role, text)| PublicTurn {
            role: role.into(),
            text: text.into(),
        })
        .into();
        if changed {
            for _ in 0..3 {
                assert_eq!(step(&mut af, &mut f, &latest), FollowupAction::Nothing);
            }
        } else {
            let (prompt, _) = judge(&mut af, &mut f, &latest);
            assert!(prompt.contains(REQUEST) && prompt.contains(CHOICE));
            assert!(!prompt.contains(&first.text));
        }
    }
}

#[test]
fn a_message_claimed_before_the_first_byte_discards_the_verdict_but_keeps_the_request() {
    for chain in [false, true] {
        let mut af = AutoFollowup::new(true, 1, 10_000, fast_pace());
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), 12_000);
        let mut source = original();
        if chain {
            let first = sibling();
            interrupt(&mut af, &mut f, &source, &first);
            source = sample_turn("reply", 13_000, Some(&first.text), "No conflicts.");
        }
        f.seen.now_ms = 14_000;
        let (_, old) = judge(&mut af, &mut f, &source);
        send(&old, "Stale prompt.");
        assert!(matches!(
            step(&mut af, &mut f, &source),
            FollowupAction::Paste { .. }
        ));
        af.inbox_preempted_paste(Some(&merge()));
        assert!(!af.typing());
        assert_eq!(af.consecutive_sent(), 0);
        interrupt(&mut af, &mut f, &source, &merge());
        let latest = sample_turn("news", 15_000, Some(MERGED), "Confirmed.");
        let (prompt, _) = judge(&mut af, &mut f, &latest);
        assert!(prompt.contains(REQUEST) && !prompt.contains("Stale prompt."));
        assert_eq!(prompt.contains("No conflicts."), chain);
    }
}

#[test]
fn only_an_idle_session_can_exhaust_the_wait_for_a_missing_transcript() {
    for case in ["none", "previous", "screen", "busy"] {
        let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), 12_000);
        let source = original();
        interrupt(&mut af, &mut f, &source, &merge());
        let latest = sample_turn("news", 13_000, Some(MERGED), "Confirmed.");
        let mut screen = latest.clone();
        screen.from_screen_tail = true;
        screen.id = "screen:123".into();
        screen.user_prompt = None;
        f.seen.working = case == "busy";
        for _ in 0..4 {
            let read = match case {
                "none" => TurnRead::None,
                "screen" => TurnRead::Ready(screen.clone()),
                _ => TurnRead::Ready(source.clone()),
            };
            assert_eq!(
                tick_turn(
                    &mut af,
                    f,
                    &sample_facts(),
                    &TermModes::default(),
                    read,
                    &mut |_| true
                ),
                FollowupAction::Nothing
            );
            f.seen.now += Duration::from_secs(90);
        }
        if f.seen.working {
            f.seen.working = false;
            let (prompt, _) = judge(&mut af, &mut f, &latest);
            assert!(prompt.contains(REQUEST));
        } else {
            assert!(af.is_quiet(), "{case}");
        }
    }
}

#[test]
fn deferred_review_requires_exact_delivery_and_unchanged_evidence() {
    for case in [
        "keys",
        "setting",
        "switch",
        "unsent",
        "person",
        "early",
        "newer",
        "question",
        "changed",
        "background",
        "screen",
        "after_paste",
    ] {
        let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
        af.capture_answers(true);
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), 12_000);
        let mut source = original();
        let mut message = merge();
        if case == "person" {
            message.id = "input/1".into();
        }
        if case == "screen" {
            source.from_screen_tail = true;
        }
        if case == "question" {
            source.has_pending_question = true;
        }
        if case == "background" {
            source.has_active_background = true;
        }
        if case == "unsent" {
            af.before_message(&message, f, &mut || TurnRead::Ready(source.clone()));
            af.message_settled(&message.id, InboxSettle::LEFT_IN_EDITOR);
        } else {
            interrupt(&mut af, &mut f, &source, &message);
        }
        let mut latest = sample_turn("news", 13_000, Some(MERGED), "Confirmed.");
        match case {
            "keys" => f.selection_generation += 1,
            "setting" => af.policy_changed(12_500),
            "switch" => af.client_replaced(12_500, 0),
            "early" => latest.at_ms = 10_500,
            "newer" => {
                latest.user_prompt = Some("Vapor: Pull request example/repo#9 merged.".into())
            }
            "changed" | "after_paste" => {
                let (_, fresh) = judge(&mut af, &mut f, &latest);
                send(&fresh, "Check the draft.");
                if case == "after_paste" {
                    assert!(matches!(
                        step(&mut af, &mut f, &latest),
                        FollowupAction::Paste { .. }
                    ));
                    f.seen.at_empty_prompt = false;
                }
                latest.assistant_response = "Edited.".into();
            }
            _ => {}
        }
        for _ in 0..4 {
            assert_eq!(
                step(&mut af, &mut f, &latest),
                FollowupAction::Nothing,
                "{case}"
            );
        }
    }
}

// [work.request] [settings.now]
#[test]
fn capture_without_automatic_input_is_local_and_once_per_verified_answer() {
    for policy in [false, true] {
        let mut af = AutoFollowup::new(false, 0, 10_000, fast_pace());
        af.capture_answers(true);
        let mut f = base_frame(Instant::now(), 12_000);
        f.policy.enabled = policy;
        let source = original();
        f.seen.working = true;
        assert_eq!(step(&mut af, &mut f, &source), FollowupAction::Nothing);
        f.seen.working = false;
        for case in [
            "screen",
            "old",
            "form",
            "background",
            "notice",
            "ready",
            "duplicate",
        ] {
            let mut turn = source.clone();
            match case {
                "screen" => turn.from_screen_tail = true,
                "old" => turn.at_ms = 500,
                "form" => turn.has_pending_question = true,
                "background" => turn.has_active_background = true,
                "notice" => turn.user_prompt = Some(MERGED.into()),
                _ => {}
            }
            for _ in 0..3 {
                assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Nothing);
                assert_eq!(af.turn_end(f.seen.now), None);
            }
            assert_eq!(af.take_answer().is_some(), case == "ready", "{case}");
        }
    }
}

#[test]
fn a_merge_cannot_answer_a_request_for_the_person() {
    use vapor_proto::home::TurnEnd;
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.turn_seen = true;
    let mut f = base_frame(Instant::now(), 12_000);
    let source = original();
    let (_, judge) = judge(&mut af, &mut f, &source);
    judge
        .send(Ok((
            FollowupVerdict::NeedsPerson {
                rationale: "Access required.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
    assert_eq!(step(&mut af, &mut f, &source), FollowupAction::Nothing);
    assert_eq!(af.turn_end(f.seen.now), Some(TurnEnd::Input));
    interrupt(&mut af, &mut f, &source, &merge());
    let latest = sample_turn("news", 13_000, Some(MERGED), "Confirmed.");
    for _ in 0..3 {
        assert_eq!(step(&mut af, &mut f, &latest), FollowupAction::Nothing);
    }
    assert_eq!(af.turn_end(f.seen.now), Some(TurnEnd::Input));
    f.selection_generation += 1;
    assert_eq!(step(&mut af, &mut f, &latest), FollowupAction::Nothing);
    assert_eq!(af.turn_end(f.seen.now), None);
}

#[test]
fn pending_read_and_a_refused_first_write_preserve_the_same_request() {
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.turn_seen = true;
    let mut f = base_frame(Instant::now(), 12_000);
    let source = original();
    let (_, old) = judge(&mut af, &mut f, &source);
    af.yield_to_message(&merge());
    f.blocked = true;
    assert_eq!(step(&mut af, &mut f, &source), FollowupAction::Nothing);
    assert!(!af.judging());
    drop(old);
    f.blocked = false;
    assert!(af.before_message(&merge(), f, &mut || TurnRead::Pending));
    assert!(!af.before_message(&merge(), f, &mut || TurnRead::Ready(source.clone())));
    interrupt(&mut af, &mut f, &source, &merge());
    let latest = sample_turn("news", 13_000, Some(MERGED), "Confirmed.");
    let (prompt, _) = judge(&mut af, &mut f, &latest);
    assert!(prompt.contains(REQUEST));
}

#[test]
fn native_transcripts_recover_work_without_turning_a_message_into_a_request() {
    use serde_json::json;
    use vapor_providers::completed_turn::{
        antigravity_completed_turn, claude_completed_turn, codex_completed_turn,
    };
    for provider in [
        ProviderKind::Antigravity,
        ProviderKind::Claude,
        ProviderKind::Codex,
    ] {
        let mut log = String::new();
        let mut write = |n: usize, request: &str, answer: &str| -> TurnSnapshot {
            let time = format!("2026-12-13T01:00:0{n}Z");
            let id = format!("t{n}");
            let rows = match provider {
                ProviderKind::Grok => unreachable!("only clients with line-oriented transcripts"),
                ProviderKind::Antigravity => vec![
                    json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","step_index":n*2,"created_at":time,"content":format!("<USER_REQUEST>\n{request}\n</USER_REQUEST>")}),
                    json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","step_index":n*2+1,"created_at":time,"content":answer}),
                ],
                ProviderKind::Claude => vec![
                    json!({"type":"user","timestamp":time,"message":{"role":"user","content":request}}),
                    json!({"type":"assistant","timestamp":time,"message":{"id":id,"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":answer}]}}),
                ],
                ProviderKind::Codex => vec![
                    json!({"type":"event_msg","timestamp":time,"payload":{"type":"task_started","turn_id":id}}),
                    json!({"type":"event_msg","timestamp":time,"payload":{"type":"user_message","message":request}}),
                    json!({"type":"event_msg","timestamp":time,"payload":{"type":"task_complete","turn_id":id,"last_agent_message":answer}}),
                ],
            };
            for row in rows {
                log.push_str(&row.to_string());
                log.push('\n');
            }
            match provider {
                ProviderKind::Grok => unreachable!("only clients with line-oriented transcripts"),
                ProviderKind::Antigravity => antigravity_completed_turn(&log, Some(&log)),
                ProviderKind::Claude => claude_completed_turn(&log),
                ProviderKind::Codex => codex_completed_turn(&log),
            }
            .unwrap()
            .into()
        };
        let source = write(1, REQUEST, ANSWER);
        let mut sender = sibling();
        sender.text.push_str(" Publish the release.");
        let ack = write(3, &sender.text, "No conflicts.");
        let latest = write(5, MERGED, "Confirmed.");
        let mut af = AutoFollowup::new(true, 2, source.at_ms - 10, fast_pace());
        af.capture_answers(true);
        af.turn_seen = true;
        let mut f = base_frame(Instant::now(), source.at_ms + 100);
        interrupt(&mut af, &mut f, &source, &sender);
        f.seen.now_ms = ack.at_ms + 100;
        interrupt(&mut af, &mut f, &ack, &merge());
        f.seen.now_ms = latest.at_ms + 100;
        let (prompt, _) = judge(&mut af, &mut f, &latest);
        let data: serde_json::Value =
            serde_json::from_str(prompt.split_once("\nDATA:\n").unwrap().1).unwrap();
        assert_eq!(data["user_prompt"], REQUEST);
        assert!(!prompt.contains("Publish the release."));
        assert!(af.take_answer().is_some());
    }
}
