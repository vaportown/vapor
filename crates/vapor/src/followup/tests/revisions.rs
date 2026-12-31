// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::deferred::{judge, step};
use super::*;
use vapor_proto::home::TurnEnd;

fn idle() -> (AutoFollowup, FollowupFrame, TurnSnapshot) {
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.capture_answers(true);
    af.turn_seen = true;
    let f = base_frame(Instant::now(), 12_000);
    (
        af,
        f,
        sample_turn("t", 11_000, Some("Fix the archive."), "The archive opens."),
    )
}

fn changed(original: &TurnSnapshot) -> TurnSnapshot {
    let mut turn = original.clone();
    turn.assistant_response
        .push_str("\nRemaining work:\n- Fix the index.\nWhich format should I use?");
    turn
}

#[test]
fn the_first_frame_can_already_contain_a_submitted_answer() {
    let (mut af, mut f, prior) = idle();
    af.turn_seen = false;
    f.selection_generation = 1;
    f.person_submit_ms = Some(11_500);
    f.seen.last_typed_ms = None;
    let mut next = changed(&prior);
    next.at_ms = 11_510;
    review(&mut af, &mut f, &next);
}

// [sessions.by-hand] The first read ends with Enter and half a focus
// report. The report finishes without changing the key generation.
#[test]
fn a_split_focus_report_can_confirm_a_submit_only_once() {
    for case in ["startup", "later", "modal", "working", "blocked", "expired"] {
        let (mut af, mut f, prior) = idle();
        af.turn_seen = false;
        if case != "startup" {
            step(&mut af, &mut f, &prior);
        }
        f.selection_generation = 1;
        f.seen.last_typed_ms = Some(12_025);
        f.idle_non_modal = case != "modal";
        f.seen.working = case == "working";
        f.blocked = case == "blocked";
        assert_eq!(step(&mut af, &mut f, &prior), FollowupAction::Nothing);
        let mut next = changed(&prior);
        next.at_ms = 12_030;
        next.id = "after".into();
        f.person_submit_ms = Some(12_025);
        f.idle_non_modal = true;
        f.seen.working = false;
        f.blocked = false;
        if case == "expired" {
            f.seen.now_ms += 60_000;
            f.seen.now += Duration::from_secs(60);
        }
        if matches!(case, "startup" | "later" | "working") {
            let tx = review(&mut af, &mut f, &next);
            tx.send(Ok((
                FollowupVerdict::NeedsPerson {
                    rationale: "Choose a format.".into(),
                },
                sample_judge(),
            )))
            .unwrap();
            step(&mut af, &mut f, &next);
            assert_eq!(af.turn_end(f.seen.now), Some(TurnEnd::Input));
            f.person_submit_ms = None;
            step(&mut af, &mut f, &next);
            f.person_submit_ms = Some(12_025);
            step(&mut af, &mut f, &next);
            assert_eq!(af.turn_end(f.seen.now), Some(TurnEnd::Input));
        } else {
            for _ in 0..5 {
                assert_eq!(
                    step(&mut af, &mut f, &next),
                    FollowupAction::Nothing,
                    "{case}"
                );
            }
        }
    }
}

// [settings.now] Some providers retain form replies until the next
// person-authored request. Preserve the order when the histories overlap.
#[test]
fn retained_choices_fit_the_review_once_across_automatic_replies() {
    let (_, _, mut first) = idle();
    let answer = |s: &str| PublicTurn {
        role: "user".into(),
        text: format!("<send_user_message_question_reply>{s}</send_user_message_question_reply>"),
    };
    let a = answer("First");
    let b = answer(&"B".repeat(3100));
    let c = answer("Correction");
    first.recent_turns = vec![a.clone(), b.clone()];
    let line = "Vapor follow-up: Finish the check.";
    let mut sent = request::Request::capture(&first)
        .unwrap()
        .submitted(line.into(), 12_000);
    for overlap in 0..=2 {
        let (mut af, mut f, mut reply) = idle();
        reply.id = "second".into();
        reply.user_prompt = Some(line.into());
        reply.at_ms = 12_005;
        reply
            .recent_turns
            .extend_from_slice(&first.recent_turns[2 - overlap..]);
        reply.recent_turns.push(c.clone());
        sent.include(&mut reply);
        assert_eq!(reply.recent_turns.len(), 3, "overlap {overlap}");
        assert_eq!(reply.recent_turns, [a.clone(), b.clone(), c.clone()]);
        let (prompt, _) = judge(&mut af, &mut f, &reply);
        assert_eq!(prompt.matches(&b.text).count(), 1);
    }
}

#[test]
fn a_lost_review_of_an_amendment_has_its_own_bounded_retry() {
    let (mut af, mut f, first) = idle();
    let (_, tx) = judge(&mut af, &mut f, &first);
    tx.send(Ok((
        FollowupVerdict::Done {
            rationale: "Done.".into(),
        },
        sample_judge(),
    )))
    .unwrap();
    step(&mut af, &mut f, &first);
    let next = changed(&first);
    drop(review(&mut af, &mut f, &next));
    assert_eq!(step(&mut af, &mut f, &next), FollowupAction::Nothing);
    drop(review(&mut af, &mut f, &next));
    assert_eq!(step(&mut af, &mut f, &next), FollowupAction::Nothing);
    assert_eq!(
        af.idle_detail(f.seen.now),
        Some(LiveActivity::ReviewUnavailable)
    );
    for _ in 0..6 {
        assert_eq!(step(&mut af, &mut f, &next), FollowupAction::Nothing);
    }
}

#[test]
fn the_verified_request_outlives_short_history_only_on_its_own_submissions() {
    let (mut af, mut f, mut turn) = idle();
    af.max_consecutive = 5;
    let restriction = "Do not publish anything.";
    turn.earlier_requests.push(restriction.into());
    let choice =
        "<send_user_message_question_reply>Only test locally.</send_user_message_question_reply>";
    turn.recent_turns.push(PublicTurn {
        role: "user".into(),
        text: choice.into(),
    });
    for n in 0..4 {
        let (prompt, tx) = judge(&mut af, &mut f, &turn);
        let data: serde_json::Value =
            serde_json::from_str(prompt.split_once("\nDATA:\n").unwrap().1).unwrap();
        assert!(
            prompt.contains("Fix the archive.")
                && prompt.contains(restriction)
                && prompt.contains(choice),
            "lost the request at {n}"
        );
        let verdict = vapor_core::followup::Assessment::parse(
            &serde_json::json!({
                "independent":"verify", "blocked_on":"none","complete":false,
                "request_quote":"Fix the archive.", "answer_quote":"The archive opens.",
                "rationale":"Check the next format."
            })
            .to_string(),
        )
        .unwrap()
        .resolve(&prompt)
        .unwrap();
        assert!(matches!(verdict, FollowupVerdict::Followup { .. }));
        assert_eq!(data["user_prompt"], turn.user_prompt.clone().unwrap());
        tx.send(Ok((verdict, sample_judge()))).unwrap();
        let FollowupAction::Paste { line, .. } = step(&mut af, &mut f, &turn) else {
            panic!("no follow-up")
        };
        af.written(Some(Ok(true)), Duration::ZERO);
        f.seen.at_empty_prompt = false;
        if n == 0 {
            assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Enter);
            af.written(Some(Ok(false)), Duration::ZERO);
            assert!(af.sent_request.is_none());
        }
        assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Enter);
        af.written(Some(Ok(true)), Duration::ZERO);
        f.seen.working = true;
        assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Nothing);
        f.seen.working = false;
        f.seen.at_empty_prompt = true;
        turn = sample_turn(
            &format!("reply-{n}"),
            f.seen.now_ms,
            Some(&line),
            "The archive opens. Another format remains.",
        );
        turn.recent_turns = (0..4)
            .map(|i| PublicTurn {
                role: "assistant".into(),
                text: format!("Progress {i}."),
            })
            .collect();
    }
}

#[test]
fn only_the_matching_reply_can_inherit_a_request() {
    let (mut af, mut f, first) = idle();
    let line = "Vapor follow-up: Finish the check.";
    let mut sent = request::Request::capture(&first)
        .unwrap()
        .submitted(line.into(), 12_010);
    let reply = sample_turn("ack", 12_011, Some(line), "Done.");
    for case in ["before", "earlier", "different line", "steering", "screen"] {
        let mut wrong = reply.clone();
        match case {
            "before" => wrong.id.clone_from(&first.id),
            "earlier" => wrong.at_ms = 12_005,
            "different line" => wrong.user_prompt = Some("Vapor follow-up: Different.".into()),
            "steering" => wrong.earlier_requests.push("Stop here.".into()),
            "screen" => wrong.from_screen_tail = true,
            _ => unreachable!(),
        }
        let prior = wrong.clone();
        sent.include(&mut wrong);
        assert_eq!(wrong, prior);
    }
    let mut matching = reply.clone();
    sent.include(&mut matching);
    assert_eq!(matching.earlier_requests, ["Fix the archive."]);
    let mut different_id = reply.clone();
    different_id.id = "another".into();
    sent.include(&mut different_id);
    assert!(different_id.earlier_requests.is_empty());
    af.sent_request = Some(sent);
    step(&mut af, &mut f, &first);
    f.selection_generation += 1;
    step(&mut af, &mut f, &first);
    assert!(af.sent_request.is_none());
}

#[test]
fn a_recent_unrelated_request_cannot_authorize_an_automatic_reply() {
    let (mut af, mut f, mut turn) = idle();
    turn.user_prompt = Some("Vapor follow-up: Finish the remaining work.".into());
    turn.recent_turns.push(PublicTurn {
        role: "user".into(),
        text: "Deploy to production.".into(),
    });
    for _ in 0..5 {
        if let FollowupAction::StartJudge { prompt, .. } = step(&mut af, &mut f, &turn) {
            let review = vapor_core::followup::Assessment::parse(
                &serde_json::json!({
                    "independent":"finish","blocked_on":"none","complete":false,
                    "request_quote":"Deploy to production.", "answer_quote":"The archive opens.",
                    "rationale":"Deployment requested."
                })
                .to_string(),
            )
            .unwrap();
            assert!(review.resolve(&prompt).is_err());
        }
    }
}

#[test]
fn the_work_source_is_stable_only_for_the_same_message() {
    let (mut af, _, mut turn) = idle();
    turn.assistant_response = "Next steps:\n- Deploy the preview".into();
    af.observe_answer(&turn);
    let first = af.take_answer().unwrap().source;
    assert!(first.is_some());
    turn.assistant_response.push_str(" only after review.");
    af.observe_answer(&turn);
    assert_eq!(af.take_answer().unwrap().source, first);
    turn.id.push('2');
    af.observe_answer(&turn);
    assert_ne!(af.take_answer().unwrap().source, first);
}

// [settings.now] The whole response can arrive in a single terminal read.
#[test]
fn a_quick_reply_can_be_verified_without_ever_seeing_a_spinner() {
    for case in [
        "fresh",
        "stale",
        "ambiguous",
        "draft",
        "modal",
        "screen",
        "message",
        "later input",
        "late",
    ] {
        let (mut af, mut f, prior) = idle();
        af.turn_seen = false;
        step(&mut af, &mut f, &prior);
        f.selection_generation += 1;
        f.person_submit_ms = (case != "draft").then_some(f.seen.now_ms);
        f.seen.last_typed_ms = Some(f.seen.now_ms);
        f.idle_non_modal = case != "modal";
        let mut next = changed(&prior);
        next.id = "fast".into();
        next.at_ms = f.seen.now_ms + 5;
        match case {
            "stale" => next.at_ms = 11_000,
            "ambiguous" => next.at_ms = f.seen.now_ms,
            "screen" => next.from_screen_tail = true,
            "message" => next.user_prompt = Some("Vapor: message".into()),
            _ => {}
        }
        assert_eq!(step(&mut af, &mut f, &prior), FollowupAction::Nothing);
        f.person_submit_ms = None;
        f.idle_non_modal = true;
        if case == "later input" {
            f.selection_generation += 1;
        }
        if case == "late" {
            f.seen.now += Duration::from_secs(90);
        }
        let mut judged = false;
        for _ in 0..6 {
            let action = step(&mut af, &mut f, &next);
            if let FollowupAction::StartJudge { turn_id, .. } = action {
                assert_eq!(turn_id, "fast");
                judged = true;
                break;
            }
            assert_eq!(action, FollowupAction::Nothing);
        }
        assert_eq!(judged, case == "fresh", "{case}");
        assert_eq!(af.take_answer().is_some(), case == "fresh", "{case}");
    }
}

fn review(
    af: &mut AutoFollowup,
    f: &mut FollowupFrame,
    turn: &TurnSnapshot,
) -> mpsc::Sender<FollowupReviewResult> {
    for _ in 0..5 {
        match step(af, f, turn) {
            FollowupAction::Nothing => {}
            FollowupAction::StartJudge {
                turn_id,
                prompt,
                selection_generation,
                policy,
            } => {
                assert!(prompt.contains("Which format should I use?"));
                let (tx, rx) = mpsc::channel();
                af.set_pending_judge(turn_id, selection_generation, policy, rx);
                return tx;
            }
            other => panic!("the earlier verdict reached the editor: {other:?}"),
        }
    }
    panic!("the changed answer never received its own review");
}

// [settings.now] [work.request] A client can append its last paragraph silently.
#[test]
fn an_amended_answer_is_reviewed_even_if_the_first_verdict_arrives_late() {
    for first_settled in [false, true] {
        let (mut af, mut f, first) = idle();
        let (_, tx) = judge(&mut af, &mut f, &first);
        let next = changed(&first);
        let verdict = if first_settled {
            FollowupVerdict::Done {
                rationale: "Complete".into(),
            }
        } else {
            FollowupVerdict::Followup {
                prompt: "Continue.".into(),
                rationale: "Unfinished".into(),
            }
        };
        tx.send(Ok((verdict, sample_judge()))).unwrap();
        assert_eq!(
            step(&mut af, &mut f, if first_settled { &first } else { &next }),
            FollowupAction::Nothing
        );
        let tx = review(&mut af, &mut f, &next);
        assert!(af.take_answer().is_some());
        tx.send(Ok((
            FollowupVerdict::NeedsPerson {
                rationale: "A format is required.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        assert_eq!(step(&mut af, &mut f, &next), FollowupAction::Nothing);
        assert_eq!(af.turn_end(f.seen.now), Some(TurnEnd::Input));
        for row in [&next, &first, &next] {
            assert_eq!(step(&mut af, &mut f, row), FollowupAction::Nothing);
            assert!(af.take_answer().is_none());
        }
    }
}

#[test]
fn local_work_sees_a_new_revision_once_even_with_auto_continue_off() {
    let (mut af, _, first) = idle();
    af.set_limit(0, 10_000);
    let next = changed(&first);
    for (turn, expected) in [
        (&first, false),
        (&next, true),
        (&first, false),
        (&next, false),
    ] {
        af.observe_answer(turn);
        assert_eq!(af.take_answer().is_some(), expected);
    }
}

// [settings.now] Keep visibly different reasons for stopping, even when
// both leave the prompt empty and offer no decision to the person.
#[test]
fn the_session_identifies_a_size_or_attempt_limit_and_retires_it_on_input() {
    for reason in [LiveActivity::ReviewTooLong, LiveActivity::FollowupLimit] {
        let (mut af, mut f, mut turn) = idle();
        if reason == LiveActivity::FollowupLimit {
            af.consecutive = af.max_consecutive;
            turn.user_prompt = Some("Vapor follow-up: Finish the check.".into());
        } else {
            turn.assistant_response = "x".repeat(vapor_core::followup::MAX_REVIEW_CHARS);
        }
        for _ in 0..3 {
            assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Nothing);
        }
        assert_eq!(af.idle_detail(f.seen.now), Some(reason));
        f.selection_generation += 1;
        assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Nothing);
        assert_eq!(af.idle_detail(f.seen.now), None);
    }
}

#[test]
fn repeated_changes_under_one_id_cannot_start_unbounded_reviews() {
    let (mut af, mut f, mut turn) = idle();
    for n in 0..3 {
        turn.assistant_response = format!("Answer {n}");
        let (_, tx) = judge(&mut af, &mut f, &turn);
        tx.send(Ok((
            FollowupVerdict::Done {
                rationale: "Done.".into(),
            },
            sample_judge(),
        )))
        .unwrap();
        assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Nothing);
    }
    for n in 3..20 {
        turn.assistant_response = format!("Answer {n}");
        assert_eq!(step(&mut af, &mut f, &turn), FollowupAction::Nothing);
    }
}

// [sessions.live] A lost review is different from a decision by the person.
#[test]
fn a_lost_review_leaves_a_reason_without_a_question_or_an_automatic_write() {
    use crate::autopilot::{Status, StatusTracker};
    let (mut af, mut f, first) = idle();
    let (_, tx) = judge(&mut af, &mut f, &first);
    drop(tx);
    assert_eq!(step(&mut af, &mut f, &first), FollowupAction::Nothing);
    let (_, tx) = judge(&mut af, &mut f, &first);
    drop(tx);
    assert_eq!(step(&mut af, &mut f, &first), FollowupAction::Nothing);
    let mut tracker =
        StatusTracker::new(vapor_proto::SessionId("s".into()), f.seen.now, fast_pace());
    tracker.set_base(Status::idle());
    tracker.idle_detail(af.idle_detail(f.seen.now));
    assert!(matches!(tracker.poll(f.seen.now,f.seen.now_ms,false),
        Some(vapor_proto::PoolEvent::SessionStatus{activity:vapor_proto::SessionActivity::Idle,attention:None,detail:Some(d),..}) if d.contains("review")));
    f.selection_generation += 1;
    assert_eq!(step(&mut af, &mut f, &first), FollowupAction::Nothing);
    assert_eq!(af.turn_end(f.seen.now), None);
}

#[test]
fn replays_cannot_restart_an_answer_after_input_or_a_write() {
    for change in ["typing", "switch", "newer", "paste", "different request"] {
        let (mut af, mut f, first) = idle();
        let (_, tx) = judge(&mut af, &mut f, &first);
        let verdict = if change == "paste" {
            FollowupVerdict::Followup {
                prompt: "Finish the check.".into(),
                rationale: "Check pending.".into(),
            }
        } else {
            FollowupVerdict::Done {
                rationale: "Checked.".into(),
            }
        };
        tx.send(Ok((verdict, sample_judge()))).unwrap();
        let action = step(&mut af, &mut f, &first);
        assert_eq!(
            matches!(action, FollowupAction::Paste { .. }),
            change == "paste"
        );
        let mut amended = changed(&first);
        match change {
            "switch" => af.client_replaced(11_000, 0),
            "typing" => {
                f.selection_generation += 1;
                step(&mut af, &mut f, &first);
            }
            "newer" => {
                let mut later = first.clone();
                later.id = "later".into();
                // The first idle frame settles before the transcript is read.
                let (_, tx) = judge(&mut af, &mut f, &later);
                tx.send(Ok((
                    FollowupVerdict::Done {
                        rationale: "Verified.".into(),
                    },
                    sample_judge(),
                )))
                .unwrap();
                assert_eq!(step(&mut af, &mut f, &later), FollowupAction::Nothing);
            }
            "paste" => af.withheld(),
            "different request" => amended.user_prompt = Some("Just inspect.".into()),
            _ => unreachable!(),
        }
        for _ in 0..4 {
            assert_eq!(
                step(&mut af, &mut f, &amended),
                FollowupAction::Nothing,
                "{change}"
            );
        }
    }
}
