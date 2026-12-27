// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A paced mission waits inside the range its creator chose.

use super::*;

fn paced() -> Bed {
    let mut bed = Bed::checked();
    bed.mission.limit = Some(1_150);
    bed.manager.plan.target = Some(1_000);
    bed.uses([0; 7]);
    bed
}

// [missions.limit]
#[test]
fn missing_prices_and_a_full_window_wait_without_a_question() {
    let mut bed = paced();
    bed.seen.week = None;
    bed.seen.count_fails = true;
    bed.act(Author::Chat, start("Test.")).unwrap();
    assert!(bed.manager.pace.waiting);
    assert_eq!(bed.manager.pace.used, None);
    assert!(bed.asks.is_empty());
    assert!(!bed.starts("w1"));
    bed.seen.week = Some(Week {
        unsure: true,
        ..week(bed.now, [0; 7])
    });
    bed.look();
    assert!(!bed.starts("w1"));
    bed.uses([0, 0, 0, 0, 0, 0, 1_151]);
    assert!(bed.holds());
    assert!(bed.asks.is_empty());
    assert_eq!(bed.manager.pace.until, Some((bed.now / DAY + 1) * DAY));
    bed.uses([0; 7]);
    assert!(!bed.manager.pace.waiting);
    assert!(bed.starts("w1"));
}

#[test]
fn a_request_after_a_fresh_result_earns_one_step_within_the_ceiling() {
    let mut bed = paced();
    bed.hire();
    bed.uses([960, 0, 0, 0, 0, 0, 0]);
    bed.finishes(W1, "t1", "Tests passed.");
    bed.wait(REST);
    bed.answer(T0 + DAY, false, vec![tell("w1", "Verify.")]);
    assert_eq!(bed.manager.pace.allowance, 1_100);
    assert!(bed.types_into(W1));
    bed.delivered();
    bed.does(W1, Doing::Working);
    bed.look();
    bed.uses([1_100, 0, 0, 0, 0, 0, 0]);
    bed.finishes(W1, "t2", "Verified.");
    bed.wait(REST);
    bed.answer(T0 + DAY, false, vec![start("Ship.")]);
    assert_eq!(bed.manager.pace.allowance, 1_150);
    assert!(bed.starts("w2"));
    bed.uses([1_150, 0, 0, 0, 0, 0, 0]);
    assert!(!bed.starts("w2"));
    assert!(bed.asks.is_empty());
}

#[test]
fn a_flexible_start_gets_one_window_even_across_daemon_restarts() {
    let mut bed = paced();
    bed.manager.plan.flex_secs = 3600;
    bed.uses([200, 0, 0, 0, 0, 0, 0]);
    bed.act(Author::Chat, start("Review.")).unwrap();
    let until = bed.now + 3600;
    assert_eq!(bed.manager.pace.until, Some(until));
    assert_eq!(bed.mission.check_at, Some(until));
    assert!(!bed.starts("w1"));
    bed.wait(3599);
    assert_eq!(bed.manager.pace.until, Some(until));
    bed.wait(1);
    assert!(bed.starts("w1"));
    assert!(!bed.manager.pace.waiting);
}

#[test]
fn the_first_idle_worker_leaves_room_for_a_reserved_turn() {
    let mut bed = paced();
    bed.uses([0, 850, 0, 0, 0, 0, 0]);
    bed.hire();
    bed.act(Author::Chat, start("More.")).unwrap();
    assert!(!bed.starts("w2"));
    assert_eq!(bed.manager.pace.reserved, 100);
    bed.uses([0, 890, 0, 0, 0, 0, 0]);
    bed.finishes(W1, "t1", "One.");
    bed.wait(REST);
    assert!(bed.starts("w2"));
    assert_eq!(bed.manager.pace.estimate, 70);
    assert_eq!(bed.manager.pace.reserved, 70);
}

#[test]
fn one_result_cannot_spend_twice_or_raise_the_limit_without_prices() {
    for partial in [false, true] {
        let mut bed = paced();
        bed.hire();
        bed.seen.week = Some(Week {
            at_least: partial,
            ..week(bed.now, [960, 0, 0, 0, 0, 0, 0])
        });
        bed.finishes(W1, "t1", "Tests passed.");
        bed.wait(REST);
        if !partial {
            bed.manager.pace.result = bed.mission.last_line;
        }
        bed.answer(T0 + DAY, false, vec![start("Confirm.")]);
        assert_eq!(bed.manager.pace.allowance, 1_000);
        assert_eq!(bed.manager.pace.at_least, partial);
    }
}

#[test]
fn removing_or_lowering_the_limit_clamps_the_operating_allowance() {
    let mut bed = paced();
    bed.manager.pace.allowance = 1_100;
    bed.uses([0, 1_020, 0, 0, 0, 0, 0]);
    assert!(!bed.manager.pace.waiting);
    bed.sets(None);
    assert_eq!(bed.manager.pace.allowance, 1_000);
    assert!(bed.manager.pace.waiting);
    bed.uses([0, 940, 0, 0, 0, 0, 0]);
    assert!(!bed.manager.pace.waiting);
    bed.sets(Some(900));
    assert_eq!(bed.manager.pace.allowance, 900);
    assert!(bed.manager.pace.waiting);
    assert!(bed.asks.is_empty());
    bed.manager.plan.target = None;
    bed.look();
    assert_eq!(bed.manager.pace, Default::default());
    assert_eq!(bed.asks[0].key, LIMIT);
}

#[test]
fn a_scheduled_worker_moves_forward_when_capacity_returns() {
    let mut bed = paced();
    bed.manager.plan.flex_secs = 1800;
    bed.mission.run_at = Some(bed.now);
    bed.mission.every_secs = Some(HOUR);
    bed.seen.room = Room::Empty {
        until: Some(bed.now + 600),
    };
    bed.look();
    assert!(!bed.starts("w1"));
    assert_eq!(bed.manager.pace.until, Some(bed.now + 600));
    bed.seen.room = Room::Free(login("a"));
    bed.wait(5);
    assert!(bed.starts("w1"));
}

#[test]
fn a_reservation_does_not_cancel_its_own_opening() {
    let mut bed = paced();
    bed.manager.plan.flex_secs = 1800;
    bed.uses([136, 0, 0, 0, 0, 0, 0]);
    bed.mission.max_workers = 1;
    bed.mission.check_at = Some(bed.now);
    bed.look();
    bed.answer(T0 + DAY, false, vec![start("One."), start("Two.")]);
    assert!(bed.starts("w1"));
    assert!(!bed.starts("w2"));
}

#[test]
fn a_paid_increase_expires_and_a_new_result_before_consumption_cannot_stack() {
    let mut bed = paced();
    bed.hire();
    bed.uses([970, 0, 0, 0, 0, 0, 0]);
    bed.finishes(W1, "t1", "Tests passed.");
    bed.wait(REST);
    bed.answer(T0 + DAY, false, vec![start("Confirm.")]);
    let expires = bed.now + 7 * DAY;
    assert_eq!(bed.manager.pace.expires, Some(expires));
    bed.open("w2");
    bed.uses([1_020, 0, 0, 0, 0, 0, 0]);
    bed.finishes(W2, "t2", "Verified.");
    bed.wait(REST);
    bed.answer(T0 + DAY, false, vec![start("Review.")]);
    assert_eq!(bed.manager.pace.allowance, 1_100);
    assert_eq!(bed.manager.pace.expires, Some(expires));
    bed.now = expires;
    bed.uses([0; 7]);
    assert_eq!(bed.manager.pace.expires, None);
    assert_eq!(bed.manager.pace.allowance, 1_000);
}

#[test]
fn a_changed_brief_voids_the_pending_increase() {
    let mut bed = paced();
    bed.hire();
    bed.uses([1_000, 0, 0, 0, 0, 0, 0]);
    bed.finishes(W1, "t1", "Tests passed.");
    bed.wait(REST);
    bed.edit("Stop after verification.");
    bed.answer(T0 + DAY, false, vec![start("More.")]);
    assert_eq!(bed.manager.pace.allowance, 1_000);
    assert_eq!(bed.manager.pace.result, 0);
    assert!(!bed.starts("w2"));
}

proptest! {
    // [missions.limit]
    #[test]
    fn the_allowance_stays_under_the_limit_and_one_request_adds_at_most_a_tenth(
        target in 1..=u32::MAX, headroom in any::<u32>()
    ) {
        let mut bed = paced();
        let limit = target.saturating_add(headroom);
        bed.mission.limit = Some(limit);
        bed.manager.plan.target = Some(target);
        bed.hire();
        bed.uses([target, 0, 0, 0, 0, 0, 0]);
        bed.finishes(W1, "done", "Tests passed.");
        bed.wait(REST);
        bed.answer(T0 + DAY, false, vec![start("Verify."), start("Confirm.")]);
        let expected = target.saturating_add(target / 10).min(limit);
        prop_assert_eq!(bed.manager.pace.allowance, expected);
        prop_assert!(bed.asks.is_empty());
    }
}
