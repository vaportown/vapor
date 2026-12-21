// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use vapor_proto::QuotaGroup;

const WEEK: u64 = 7 * 24 * 60 * 60;
const FIVE_HOURS: u64 = 5 * 60 * 60;
const NOW: u64 = 1_800_000_000;

fn id() -> AccountId {
    AccountId("codex:team".into())
}

fn window(used: u16, resets_at: Option<u64>, window_secs: u64) -> QuotaWindow {
    QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: resets_at,
        window_secs,
    }
}

fn weekly(at: u64, used: u16, resets_at: Option<u64>) -> UsageSnapshot {
    UsageSnapshot {
        observed_at_secs: at,
        weekly: Some(window(used, resets_at, WEEK)),
        ..UsageSnapshot::default()
    }
}

fn observed(before: &UsageSnapshot, after: &UsageSnapshot) -> Vec<HarnessQuotaMark> {
    detect_resets(
        &id(),
        ProviderKind::Codex,
        Some(before),
        after,
        after.observed_at_secs,
        QuotaResetCause::Observed,
    )
}

#[test]
fn a_weekly_rollover_is_one_reset_on_time() {
    // (a) The scheduled time passes and the next reading starts a later window.
    let due = NOW - 30;
    let before = weekly(NOW - 60, 7_200, Some(due));
    let after = weekly(NOW, 0, Some(NOW + WEEK));
    let marks = observed(&before, &after);
    assert_eq!(
        marks,
        vec![HarnessQuotaMark {
            account_id: id(),
            provider: ProviderKind::Codex,
            kind: QuotaMarkKind::Reset,
            window: Some(QuotaWindowName::Weekly),
            group: None,
            observed_at_secs: NOW,
            previous_observed_at_secs: Some(NOW - 60),
            scheduled_reset_at_secs: Some(due),
            used_before: Some(BasisPoints(7_200)),
            used_after: Some(BasisPoints(0)),
            early_by_secs: None,
            cause: Some(QuotaResetCause::Observed),
        }]
    );
}

#[test]
fn a_rollover_of_a_lightly_used_window_counts_below_the_drop() {
    let before = weekly(NOW - 60, 100, Some(NOW - 10));
    let after = weekly(NOW, 0, Some(NOW + WEEK));
    assert_eq!(observed(&before, &after).len(), 1);
}

#[test]
fn an_early_provider_wide_reset_records_how_early() {
    // (b) Full use falls to zero three days before the scheduled time.
    let due = NOW + 3 * 24 * 60 * 60;
    let before = weekly(NOW - 60, 10_000, Some(due));
    let after = weekly(NOW, 0, Some(NOW + WEEK));
    let marks = observed(&before, &after);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].early_by_secs, Some(due - NOW));
    assert_eq!(marks[0].scheduled_reset_at_secs, Some(due));
    assert_eq!(marks[0].used_before, Some(BasisPoints::FULL));
}

#[test]
fn a_reset_within_the_grace_of_its_time_is_not_early() {
    let due = NOW + EARLY_GRACE_SECS - 1;
    let before = weekly(NOW - 60, 9_000, Some(due));
    let after = weekly(NOW, 0, Some(NOW + WEEK));
    let marks = observed(&before, &after);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].early_by_secs, None);
}

#[test]
fn an_unused_window_whose_reset_time_slides_is_not_a_reset() {
    // (c) Use stays at zero; each reading moves the reset time a minute on.
    let mut before = weekly(NOW - 60, 0, Some(NOW - 60 + WEEK));
    for step in 0..5 {
        let at = NOW + step * 60;
        let after = weekly(at, 0, Some(at + WEEK));
        assert!(observed(&before, &after).is_empty(), "step {step}");
        before = after;
    }
    // Even after an old scheduled time has passed.
    let stale = weekly(NOW - 60, 0, Some(NOW - 30));
    assert!(observed(&stale, &weekly(NOW, 0, Some(NOW + WEEK))).is_empty());
}

#[test]
fn jitter_in_use_is_not_a_reset() {
    // (d) A small fall in the same window before its scheduled time.
    let due = NOW + 2 * 24 * 60 * 60;
    let before = weekly(NOW - 60, 6_000, Some(due));
    for used in [5_990, 5_700, 6_000 - RESET_DROP + 1, 6_100] {
        assert!(
            observed(&before, &weekly(NOW, used, Some(due))).is_empty(),
            "{used}"
        );
    }
    assert_eq!(
        observed(&before, &weekly(NOW, 6_000 - RESET_DROP, Some(due))).len(),
        1
    );
}

#[test]
fn the_first_reading_is_never_a_reset() {
    let after = weekly(NOW, 0, Some(NOW + WEEK));
    assert!(
        detect_resets(
            &id(),
            ProviderKind::Codex,
            None,
            &after,
            NOW,
            QuotaResetCause::Observed
        )
        .is_empty()
    );
    // A window that appears for the first time has nothing to compare with.
    let before = UsageSnapshot {
        observed_at_secs: NOW - 60,
        ..UsageSnapshot::default()
    };
    assert!(observed(&before, &after).is_empty());
}

#[test]
fn a_five_hour_window_resets_apart_from_the_weekly_one() {
    let mut before = weekly(NOW - 60, 4_000, Some(NOW + WEEK / 2));
    before.five_hour = Some(window(9_500, Some(NOW - 20), FIVE_HOURS));
    let mut after = weekly(NOW, 4_010, Some(NOW + WEEK / 2));
    after.five_hour = Some(window(0, Some(NOW + FIVE_HOURS), FIVE_HOURS));
    let marks = observed(&before, &after);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].window, Some(QuotaWindowName::FiveHour));
    assert_eq!(marks[0].used_before, Some(BasisPoints(9_500)));
    assert_eq!(marks[0].early_by_secs, None);
}

#[test]
fn model_groups_reset_under_their_own_name() {
    let group = |used: u16, due: u64| QuotaGroup {
        name: "Pro".into(),
        models: vec!["pro".into()],
        five_hour: Some(window(used, Some(due), FIVE_HOURS)),
        weekly: None,
    };
    let before = UsageSnapshot {
        observed_at_secs: NOW - 60,
        groups: vec![group(8_000, NOW - 5)],
        ..UsageSnapshot::default()
    };
    let after = UsageSnapshot {
        observed_at_secs: NOW,
        groups: vec![group(0, NOW + FIVE_HOURS)],
        ..UsageSnapshot::default()
    };
    let marks = observed(&before, &after);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].group.as_deref(), Some("Pro"));
    assert_eq!(marks[0].window, Some(QuotaWindowName::FiveHour));
}

fn claimed(before: &UsageSnapshot, after: &UsageSnapshot) -> Vec<HarnessQuotaMark> {
    detect_resets(
        &id(),
        ProviderKind::Codex,
        Some(before),
        after,
        after.observed_at_secs,
        QuotaResetCause::Claimed,
    )
}

#[test]
fn a_claimed_reset_needs_the_same_fall_as_an_observed_one_or_a_full_window() {
    let due = NOW + 2 * 24 * 60 * 60;
    // A window the claim barely moved is not the one that reset.
    let before = weekly(NOW - 60, 1_000, Some(due));
    assert!(claimed(&before, &weekly(NOW, 999, Some(due))).is_empty());
    assert!(claimed(&before, &weekly(NOW, 1_000 - RESET_DROP + 1, Some(due))).is_empty());
    let marks = claimed(&before, &weekly(NOW, 1_000 - RESET_DROP, Some(due)));
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].cause, Some(QuotaResetCause::Claimed));
    // A full window that falls at all was emptied by the claim.
    let full = weekly(NOW - 60, 10_000, Some(due));
    assert_eq!(claimed(&full, &weekly(NOW, 9_900, Some(due))).len(), 1);
}

#[test]
fn a_reading_older_than_the_stored_one_is_not_a_reset() {
    // An older cached reading after a newer one looks like a fall in use.
    let due = NOW + 3 * 24 * 60 * 60;
    let before = weekly(NOW, 6_000, Some(due));
    for at in [NOW - 600, NOW - 1] {
        let older = weekly(at, 3_000, Some(due));
        assert!(
            detect_resets(
                &id(),
                ProviderKind::Codex,
                Some(&before),
                &older,
                at,
                QuotaResetCause::Observed,
            )
            .is_empty(),
            "{at}"
        );
    }
    // Two fresh readings in the same second compare: the second one can be the reset.
    let same_second = weekly(NOW, 3_000, Some(due));
    assert_eq!(observed(&before, &same_second).len(), 1);
}

#[test]
fn a_reset_is_timed_by_the_probe_not_the_reading() {
    // A reading can carry an older clock forward; the reset is seen at the probe.
    let due = NOW + 3 * 24 * 60 * 60;
    let before = weekly(NOW - 600, 9_000, Some(due));
    let carried = weekly(NOW - 600, 0, Some(NOW + WEEK));
    let marks = detect_resets(
        &id(),
        ProviderKind::Codex,
        Some(&before),
        &carried,
        NOW,
        QuotaResetCause::Observed,
    );
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].observed_at_secs, NOW);
    assert_eq!(marks[0].previous_observed_at_secs, Some(NOW - 600));
    assert_eq!(marks[0].early_by_secs, Some(due - NOW));
}

#[test]
fn a_limit_names_the_full_window_weekly_first() {
    let mut usage = weekly(NOW - 30, 10_000, Some(NOW + 3_600));
    usage.five_hour = Some(window(10_000, Some(NOW + 600), FIVE_HOURS));
    let mark = limit_reached(&id(), ProviderKind::Codex, Some(&usage), NOW);
    assert_eq!(mark.kind, QuotaMarkKind::LimitReached);
    assert_eq!(mark.window, Some(QuotaWindowName::Weekly));
    assert_eq!(mark.scheduled_reset_at_secs, Some(NOW + 3_600));
    assert_eq!(mark.used_before, Some(BasisPoints::FULL));
    assert_eq!(mark.observed_at_secs, NOW);

    usage.weekly = Some(window(4_000, Some(NOW + 3_600), WEEK));
    let mark = limit_reached(&id(), ProviderKind::Codex, Some(&usage), NOW);
    assert_eq!(mark.window, Some(QuotaWindowName::FiveHour));
    assert_eq!(mark.scheduled_reset_at_secs, Some(NOW + 600));

    usage.five_hour = Some(window(3_000, Some(NOW + 600), FIVE_HOURS));
    let mark = limit_reached(&id(), ProviderKind::Codex, Some(&usage), NOW);
    assert_eq!(mark.window, None);
    assert_eq!(mark.used_before, None);
    assert_eq!(
        limit_reached(&id(), ProviderKind::Codex, None, NOW).window,
        None
    );
}

#[test]
fn summaries_count_resets_and_limits_per_window() {
    let early = weekly(NOW - 60, 10_000, Some(NOW + 3 * 24 * 60 * 60));
    let mut marks = observed(&early, &weekly(NOW, 0, Some(NOW + WEEK)));
    let on_time = weekly(NOW + WEEK, 6_000, Some(NOW + WEEK - 10));
    marks.extend(observed(
        &on_time,
        &weekly(NOW + WEEK + 60, 0, Some(NOW + 2 * WEEK)),
    ));
    let mut full = weekly(NOW + 100, 10_000, Some(NOW + WEEK));
    marks.push(limit_reached(
        &id(),
        ProviderKind::Codex,
        Some(&full),
        NOW + 100,
    ));
    full.weekly = None;
    marks.push(limit_reached(
        &id(),
        ProviderKind::Codex,
        Some(&full),
        NOW + 200,
    ));
    let summaries = summarize(&marks);
    assert_eq!(summaries.len(), 2);
    // No window sorts first.
    assert_eq!(summaries[0].window, None);
    assert_eq!(summaries[0].limits_reached, 1);
    assert_eq!(summaries[0].resets, 0);
    assert_eq!(summaries[0].average_used_before, None);
    let week = &summaries[1];
    assert_eq!(week.window, Some(QuotaWindowName::Weekly));
    assert_eq!(week.resets, 2);
    assert_eq!(week.early_resets, 1);
    assert_eq!(week.claimed_resets, 0);
    assert_eq!(week.limits_reached, 1);
    assert_eq!(week.average_used_before, Some(BasisPoints(8_000)));
    assert_eq!(week.last_reset_at_secs, Some(NOW + WEEK + 60));
    assert_eq!(week.last_limit_at_secs, Some(NOW + 100));
}

proptest! {
    /// Use that never falls is never a reset, whatever the reset times do.
    #[test]
    fn use_that_never_falls_is_never_a_reset(
        used in 0u16..=10_000,
        rise in 0u16..=10_000,
        due in prop::option::of(NOW - WEEK..NOW + WEEK),
        next_due in prop::option::of(NOW - WEEK..NOW + 2 * WEEK),
    ) {
        let after_used = used.saturating_add(rise).min(10_000);
        let before = weekly(NOW - 60, used, due);
        let after = weekly(NOW, after_used, next_due);
        prop_assert!(observed(&before, &after).is_empty());
    }

    /// A reset never claims more use after than before, and an early reset is
    /// always one seen before its scheduled time.
    #[test]
    fn every_reset_falls_and_early_means_before_its_time(
        used in 0u16..=10_000,
        next in 0u16..=10_000,
        due in prop::option::of(NOW - WEEK..NOW + WEEK),
        next_due in prop::option::of(NOW - WEEK..NOW + 2 * WEEK),
    ) {
        let before = weekly(NOW - 60, used, due);
        let after = weekly(NOW, next, next_due);
        for mark in observed(&before, &after) {
            prop_assert!(mark.used_after < mark.used_before);
            if let Some(early) = mark.early_by_secs {
                prop_assert!(early > EARLY_GRACE_SECS);
                prop_assert_eq!(Some(NOW + early), due);
            }
        }
    }
}
