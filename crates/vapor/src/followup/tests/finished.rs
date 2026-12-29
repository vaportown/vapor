// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::InboxSettle;

const REQUEST: &str = "Ship and verify";
const REPLY: &str = "All requested work is complete. I verified the published build.";
const QUIET: Option<(u64, u64)> = Some((6, 8));

fn latest() -> TurnSnapshot {
    sample_turn("verified", 11_000, Some(REQUEST), REPLY)
}

fn reviewed(turn: &TurnSnapshot, deferred: bool) -> (AutoFollowup, FollowupFrame) {
    judged(
        turn,
        deferred,
        FollowupVerdict::Finished {
            rationale: "Delivery verified.".into(),
        },
    )
}

fn judged(
    turn: &TurnSnapshot,
    deferred: bool,
    decision: FollowupVerdict,
) -> (AutoFollowup, FollowupFrame) {
    let mut af = AutoFollowup::new(true, 2, 10_000, fast_pace());
    af.capture_finished(true);
    af.turn_seen = true;
    let mut f = base_frame(Instant::now(), 12_000);
    if deferred {
        let note = vapor_proto::InboxMessage::simple(
            "landing/41/merged",
            "Vapor: Pull request example/repo#8 merged.",
        );
        assert!(!af.before_message(&note, f, &mut || TurnRead::Ready(latest())));
        af.message_settled(&note.id, InboxSettle::SENT);
    }
    let (_, verdict) = deferred::judge(&mut af, &mut f, turn);
    verdict.send(Ok((decision, sample_judge()))).unwrap();
    assert_eq!(
        deferred::step(&mut af, &mut f, turn),
        FollowupAction::Nothing
    );
    (af, f)
}

// [sessions.open]
#[test]
fn waiting_or_uncertainty_cannot_start_a_close() {
    for decision in [
        FollowupVerdict::Done {
            rationale: "Waiting on CI.".into(),
        },
        FollowupVerdict::Done {
            rationale: "Rate limit.".into(),
        },
        FollowupVerdict::Finished {
            rationale: "CI is pending.".into(),
        },
    ] {
        let (mut followup, frame) = judged(&latest(), false, decision);
        assert!(!followup.checking_finish());
        assert!(followup.finish_check(frame, QUIET).is_none());
    }
}

// [sessions.open]
#[test]
fn a_finished_verdict_needs_a_full_quiet_minute_and_the_same_reply_once() {
    let turn = latest();
    let (mut af, mut f) = reviewed(&turn, false);
    assert!(matches!(
        af.finish_check(f, QUIET),
        Some(FinishCheck::Start)
    ));
    // The normal idle polls must neither rejudge nor retire the same answer.
    for _ in 0..59 {
        f.seen.now += Duration::from_secs(1);
        f.seen.now_ms += 1_000;
        assert_eq!(
            tick_turn(
                &mut af,
                f,
                &sample_facts(),
                &TermModes::default(),
                TurnRead::Ready(turn.clone()),
                &mut |_| false,
            ),
            FollowupAction::Nothing
        );
        assert!(af.finish_check(f, QUIET).is_none());
        assert!(af.checking_finish());
    }
    f.seen.now += Duration::from_millis(999);
    assert!(af.finish_check(f, QUIET).is_none());
    f.seen.now += Duration::from_millis(1);
    let Some(FinishCheck::Verify(proof)) = af.finish_check(f, QUIET) else {
        panic!("missing completed review")
    };
    let result = proof.candidate(&turn).unwrap();
    assert!(result.reviewed);
    assert_eq!(result.reply, REPLY);
    assert!(af.finish_check(f, QUIET).is_none());
    assert!(!af.typing());
    assert_eq!(af.consecutive_sent(), 0);
}

// [sessions.open]
#[test]
fn an_intervention_permanently_retires_this_verdict() {
    for case in [
        "active",
        "draft",
        "busy",
        "modal",
        "partial",
        "screen",
        "key",
        "input",
        "output",
        "uncertain",
        "disabled",
        "revision",
        "settings",
        "switch",
        "transcript",
    ] {
        let (mut af, mut f) = reviewed(&latest(), false);
        assert!(matches!(
            af.finish_check(f, QUIET),
            Some(FinishCheck::Start)
        ));
        let mut seen = f;
        let mut host = QUIET;
        match case {
            "active" => seen.seen.working = true,
            "draft" => seen.seen.at_empty_prompt = false,
            "busy" => seen.blocked = true,
            "modal" => seen.idle_non_modal = false,
            "partial" => seen.screen_settled = false,
            "screen" => seen.screen_epoch += 1,
            "key" => seen.selection_generation += 1,
            "input" => host = Some((7, 8)),
            "output" => host = Some((6, 9)),
            "uncertain" => host = None,
            "disabled" => seen.policy.enabled = false,
            "revision" => seen.policy.revision += 1,
            "settings" => af.policy_changed(15_000),
            "switch" => af.client_replaced(15_000, 0),
            "transcript" => af.transcript_changed(f.seen.now),
            _ => unreachable!(),
        }
        assert!(af.finish_check(seen, host).is_none(), "{case}");
        f.seen.now += Duration::from_secs(65);
        assert!(af.finish_check(f, QUIET).is_none(), "{case}");
    }
}

// [sessions.open]
#[test]
fn a_verdict_for_a_notice_form_or_handoff_cannot_finish_the_session() {
    for case in [
        "deferred",
        "notice",
        "assistant",
        "retry",
        "screen",
        "earlier",
        "choice",
        "reply",
    ] {
        let mut turn = latest();
        match case {
            "deferred" => {
                turn = sample_turn(
                    "ack",
                    13_000,
                    Some("Vapor: Pull request example/repo#8 merged."),
                    REPLY,
                )
            }
            "notice" => turn.user_prompt = Some("Vapor: The monitor finished.".into()),
            "assistant" => turn.user_prompt = Some("Vapor follow-up: Ship and verify".into()),
            "retry" => {
                turn.user_prompt = Some(vapor_providers::interrupted::CONTINUE_PROMPT.into())
            }
            "screen" => {
                turn.from_screen_tail = true;
                turn.user_prompt = None;
            }
            "earlier" => turn.earlier_requests.push("Wait for review.".into()),
            "choice" => turn.recent_turns.push(PublicTurn {
                role: "user".into(),
                text: "<send_user_message_question_reply>Wait</send_user_message_question_reply>"
                    .into(),
            }),
            "reply" => {
                turn.user_prompt = Some(
                    "<send_user_message_question_reply>Yes</send_user_message_question_reply>"
                        .into(),
                )
            }
            _ => unreachable!(),
        }
        let (mut af, f) = reviewed(&turn, case == "deferred");
        assert!(af.finish_check(f, QUIET).is_none(), "{case}");
    }
}

// [sessions.open]
#[test]
fn a_fresh_read_must_match_the_whole_review_and_show_no_background_work() {
    for case in [
        "edited",
        "request",
        "question",
        "background",
        "screen",
        "open",
    ] {
        let mut turn = latest();
        if case == "open" {
            turn.assistant_response
                .push_str(" Another PR is waiting in CI.");
        }
        let (mut af, mut f) = reviewed(&turn, false);
        assert!(matches!(
            af.finish_check(f, QUIET),
            Some(FinishCheck::Start)
        ));
        f.seen.now += Duration::from_secs(60);
        let Some(FinishCheck::Verify(proof)) = af.finish_check(f, QUIET) else {
            panic!("missing completed review")
        };
        match case {
            "edited" => turn.assistant_response.push_str(" Done."),
            "request" => turn.user_prompt = Some("Ship only".into()),
            "question" => turn.has_pending_question = true,
            "background" => turn.has_active_background = true,
            "screen" => turn.from_screen_tail = true,
            _ => (),
        }
        assert!(proof.candidate(&turn).is_none(), "{case}");
    }
}
