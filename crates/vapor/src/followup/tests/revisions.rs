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
        f.person_submit = case != "draft";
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
        f.person_submit = false;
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
