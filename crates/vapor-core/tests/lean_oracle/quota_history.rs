// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Differential property-based parity suite between `vapor_core::quota_history`
//! and the compiled Lean 4 reference oracle (`vapor-proofs-oracle`).

use super::*;
use vapor_core::quota_history::{
    EARLY_GRACE_SECS, RESET_DROP, detect_resets, limit_reached, summarize,
};
use vapor_proto::{
    HarnessQuotaMark, HarnessQuotaSummary, QuotaGroup, QuotaMarkKind, QuotaResetCause,
    QuotaWindowName,
};

fn encode_cause(c: QuotaResetCause) -> &'static str {
    match c {
        QuotaResetCause::Observed => "observed",
        QuotaResetCause::Claimed => "claimed",
    }
}

fn encode_kind(k: QuotaMarkKind) -> &'static str {
    match k {
        QuotaMarkKind::Reset => "reset",
        QuotaMarkKind::LimitReached => "limit_reached",
    }
}

fn encode_window_name(w: Option<QuotaWindowName>) -> &'static str {
    match w {
        None => "-",
        Some(QuotaWindowName::FiveHour) => "five_hour",
        Some(QuotaWindowName::Weekly) => "weekly",
    }
}

fn encode_opt_u64(v: Option<u64>) -> String {
    v.map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn encode_opt_bps(v: Option<BasisPoints>) -> String {
    v.map_or_else(|| "-".to_string(), |bp| bp.0.to_string())
}

fn encode_snapshot(snap: Option<&UsageSnapshot>) -> String {
    let Some(s) = snap else {
        return "-".to_string();
    };
    let mut parts = vec![
        s.observed_at_secs.to_string(),
        encode_window(s.five_hour.as_ref()),
        encode_window(s.weekly.as_ref()),
    ];
    for g in &s.groups {
        parts.push(format!(
            "{}|{}|{}",
            g.name,
            encode_window(g.five_hour.as_ref()),
            encode_window(g.weekly.as_ref()),
        ));
    }
    parts.join(";")
}

fn encode_mark(m: &HarnessQuotaMark) -> String {
    [
        m.account_id.0.clone(),
        encode_provider(m.provider).to_string(),
        encode_kind(m.kind).to_string(),
        encode_window_name(m.window).to_string(),
        m.group.clone().unwrap_or_else(|| "-".to_string()),
        m.observed_at_secs.to_string(),
        encode_opt_u64(m.previous_observed_at_secs),
        encode_opt_u64(m.scheduled_reset_at_secs),
        encode_opt_bps(m.used_before),
        encode_opt_bps(m.used_after),
        encode_opt_u64(m.early_by_secs),
        m.cause
            .map_or_else(|| "-".to_string(), |c| encode_cause(c).to_string()),
    ]
    .join(";")
}

fn encode_summary(s: &HarnessQuotaSummary) -> String {
    [
        s.account_id.0.clone(),
        encode_provider(s.provider).to_string(),
        encode_window_name(s.window).to_string(),
        s.group.clone().unwrap_or_else(|| "-".to_string()),
        s.resets.to_string(),
        s.early_resets.to_string(),
        s.claimed_resets.to_string(),
        s.limits_reached.to_string(),
        encode_opt_bps(s.average_used_before),
        encode_opt_u64(s.last_reset_at_secs),
        encode_opt_u64(s.last_limit_at_secs),
    ]
    .join(";")
}

fn expected_detect_reply(marks: &[HarnessQuotaMark]) -> String {
    let mut parts = vec![format!("OK\tDETECT_RESETS\t{}", marks.len())];
    parts.extend(marks.iter().map(encode_mark));
    parts.join("\t")
}

fn expected_limit_reply(mark: &HarnessQuotaMark) -> String {
    format!("OK\tLIMIT_REACHED\t{}", encode_mark(mark))
}

fn expected_summarize_reply(summaries: &[HarnessQuotaSummary]) -> String {
    let mut parts = vec![format!("OK\tSUMMARIZE_MARKS\t{}", summaries.len())];
    parts.extend(summaries.iter().map(encode_summary));
    parts.join("\t")
}

fn compare_detect(
    oracle: &mut OracleClient,
    account_id: &AccountId,
    provider: ProviderKind,
    before: Option<&UsageSnapshot>,
    after: &UsageSnapshot,
    at_secs: u64,
    cause: QuotaResetCause,
) -> Result<Vec<HarnessQuotaMark>, TestCaseError> {
    let rust_marks = detect_resets(account_id, provider, before, after, at_secs, cause);
    let cmd = format!(
        "DETECT_RESETS\t{}\t{}\t{}\t{}\t{}\t{}",
        account_id.0,
        encode_provider(provider),
        at_secs,
        encode_cause(cause),
        encode_snapshot(before),
        encode_snapshot(Some(after)),
    );
    let reply = oracle.request(&cmd);
    prop_assert_eq!(reply, expected_detect_reply(&rust_marks), "cmd={}", cmd);
    Ok(rust_marks)
}

fn compare_limit(
    oracle: &mut OracleClient,
    account_id: &AccountId,
    provider: ProviderKind,
    usage: Option<&UsageSnapshot>,
    at_secs: u64,
) -> Result<HarnessQuotaMark, TestCaseError> {
    let rust_mark = limit_reached(account_id, provider, usage, at_secs);
    let cmd = format!(
        "LIMIT_REACHED\t{}\t{}\t{}\t{}",
        account_id.0,
        encode_provider(provider),
        at_secs,
        encode_snapshot(usage),
    );
    let reply = oracle.request(&cmd);
    prop_assert_eq!(reply, expected_limit_reply(&rust_mark), "cmd={}", cmd);
    Ok(rust_mark)
}

fn compare_summarize(
    oracle: &mut OracleClient,
    marks: &[HarnessQuotaMark],
) -> Result<Vec<HarnessQuotaSummary>, TestCaseError> {
    let rust_summaries = summarize(marks);
    let mut parts = vec!["SUMMARIZE_MARKS".to_string()];
    parts.extend(marks.iter().map(encode_mark));
    let cmd = parts.join("\t");
    let reply = oracle.request(&cmd);
    prop_assert_eq!(
        reply,
        expected_summarize_reply(&rust_summaries),
        "cmd={}",
        cmd
    );
    Ok(rust_summaries)
}

fn qh_bps_strategy() -> impl Strategy<Value = BasisPoints> {
    prop_oneof![
        Just(BasisPoints(0)),
        Just(BasisPoints(1)),
        Just(BasisPoints(RESET_DROP - 1)),
        Just(BasisPoints(RESET_DROP)),
        Just(BasisPoints(RESET_DROP + 1)),
        Just(BasisPoints(5_000)),
        Just(BasisPoints(10_000 - RESET_DROP)),
        Just(BasisPoints(10_000 - RESET_DROP + 1)),
        Just(BasisPoints(9_999)),
        Just(BasisPoints(10_000)),
        (0u16..=10_000u16).prop_map(BasisPoints),
    ]
}

const BASE_TIME: u64 = 1_800_000_000;

fn qh_time_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0u64),
        Just(BASE_TIME - 60),
        Just(BASE_TIME - 1),
        Just(BASE_TIME),
        Just(BASE_TIME + 1),
        Just(BASE_TIME + EARLY_GRACE_SECS - 1),
        Just(BASE_TIME + EARLY_GRACE_SECS),
        Just(BASE_TIME + EARLY_GRACE_SECS + 1),
        Just(u64::MAX - EARLY_GRACE_SECS - 1),
        Just(u64::MAX - EARLY_GRACE_SECS),
        Just(u64::MAX - 1),
        Just(u64::MAX),
        (BASE_TIME - 10_000)..=(BASE_TIME + 100_000),
    ]
}

fn qh_window_strategy() -> impl Strategy<Value = QuotaWindow> {
    (
        qh_bps_strategy(),
        prop::option::of(qh_time_strategy()),
        prop_oneof![Just(18_000u64), Just(604_800u64)],
    )
        .prop_map(|(used, resets_at_secs, window_secs)| QuotaWindow {
            used,
            resets_at_secs,
            window_secs,
        })
}

fn qh_group_name_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("Gemini".to_string()),
        Just("3p".to_string()),
        Just("Pro".to_string()),
        Just("Flash".to_string()),
    ]
}

fn qh_group_strategy() -> impl Strategy<Value = QuotaGroup> {
    (
        qh_group_name_strategy(),
        prop::option::of(qh_window_strategy()),
        prop::option::of(qh_window_strategy()),
    )
        .prop_map(|(name, five_hour, weekly)| QuotaGroup {
            name,
            models: Vec::new(),
            five_hour,
            weekly,
        })
}

fn qh_snapshot_strategy() -> impl Strategy<Value = UsageSnapshot> {
    (
        qh_time_strategy(),
        prop::option::of(qh_window_strategy()),
        prop::option::of(qh_window_strategy()),
        prop::collection::vec(qh_group_strategy(), 0..=3),
    )
        .prop_map(
            |(observed_at_secs, five_hour, weekly, groups)| UsageSnapshot {
                observed_at_secs,
                five_hour,
                weekly,
                groups,
                earned_reset_available: false,
            },
        )
}

fn cause_strategy() -> impl Strategy<Value = QuotaResetCause> {
    prop_oneof![
        Just(QuotaResetCause::Observed),
        Just(QuotaResetCause::Claimed),
    ]
}

fn window_name_strategy() -> impl Strategy<Value = Option<QuotaWindowName>> {
    prop_oneof![
        Just(None),
        Just(Some(QuotaWindowName::FiveHour)),
        Just(Some(QuotaWindowName::Weekly)),
    ]
}

fn mark_strategy() -> impl Strategy<Value = HarnessQuotaMark> {
    (
        account_id_strategy(),
        provider_strategy(),
        prop_oneof![
            Just(QuotaMarkKind::Reset),
            Just(QuotaMarkKind::LimitReached),
        ],
        window_name_strategy(),
        prop::option::of(qh_group_name_strategy()),
        qh_time_strategy(),
        prop::option::of(qh_time_strategy()),
        prop::option::of(qh_time_strategy()),
        prop::option::of(qh_bps_strategy()),
        prop::option::of(qh_bps_strategy()),
        prop::option::of(prop_oneof![
            Just(EARLY_GRACE_SECS + 1),
            Just(3_600u64),
            Just(259_200u64),
        ]),
        prop::option::of(cause_strategy()),
    )
        .prop_map(
            |(
                account_id,
                provider,
                kind,
                window,
                group,
                observed_at_secs,
                previous_observed_at_secs,
                scheduled_reset_at_secs,
                used_before,
                used_after,
                early_by_secs,
                cause,
            )| HarnessQuotaMark {
                account_id: AccountId(account_id),
                provider,
                kind,
                window,
                group,
                observed_at_secs,
                previous_observed_at_secs,
                scheduled_reset_at_secs,
                used_before,
                used_after,
                early_by_secs,
                cause,
            },
        )
}

#[test]
fn boundary_resets_limits_and_summaries() {
    let Some(oracle_mutex) = shared_oracle() else {
        return;
    };
    let mut oracle = oracle_mutex.lock().expect("oracle mutex");
    let id = AccountId("codex:team".into());
    let win = |used: u16, reset: Option<u64>| QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: reset,
        window_secs: 604_800,
    };
    let snap = |obs: u64, five: Option<QuotaWindow>, week: Option<QuotaWindow>| UsageSnapshot {
        observed_at_secs: obs,
        five_hour: five,
        weekly: week,
        groups: Vec::new(),
        earned_reset_available: false,
    };

    let mut collected = Vec::new();

    // 1. First reading (`before = None`) emits no resets.
    let after0 = snap(BASE_TIME, None, Some(win(0, Some(BASE_TIME + 604_800))));
    let m = compare_detect(
        &mut oracle,
        &id,
        ProviderKind::Codex,
        None,
        &after0,
        BASE_TIME,
        QuotaResetCause::Observed,
    )
    .unwrap();
    assert!(m.is_empty());

    // 2. Backwards clock rejects reset; same-second accepts reset.
    let before = snap(BASE_TIME, None, Some(win(6_000, Some(BASE_TIME + 100_000))));
    let lower = snap(BASE_TIME - 1, None, Some(win(0, Some(BASE_TIME + 604_800))));
    assert!(
        compare_detect(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&before),
            &lower,
            BASE_TIME - 1,
            QuotaResetCause::Observed,
        )
        .unwrap()
        .is_empty()
    );
    collected.extend(
        compare_detect(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&before),
            &lower,
            BASE_TIME,
            QuotaResetCause::Observed,
        )
        .unwrap(),
    );

    // 3. Zero-use sliding window immunity (before and after due time).
    let zero_before = snap(BASE_TIME - 60, None, Some(win(0, Some(BASE_TIME - 10))));
    let zero_after = snap(BASE_TIME, None, Some(win(0, Some(BASE_TIME + 604_800))));
    for cause in [QuotaResetCause::Observed, QuotaResetCause::Claimed] {
        assert!(
            compare_detect(
                &mut oracle,
                &id,
                ProviderKind::Codex,
                Some(&zero_before),
                &zero_after,
                BASE_TIME,
                cause,
            )
            .unwrap()
            .is_empty()
        );
    }

    // 4. Jitter (499 bp) vs exact RESET_DROP (500 bp), plus Claimed drop from 10000 bp.
    let due_far = Some(BASE_TIME + 100_000);
    let mid_before = snap(BASE_TIME - 60, None, Some(win(6_000, due_far)));
    let jitter_after = snap(BASE_TIME, None, Some(win(6_000 - RESET_DROP + 1, due_far)));
    let drop_after = snap(BASE_TIME, None, Some(win(6_000 - RESET_DROP, due_far)));
    for cause in [QuotaResetCause::Observed, QuotaResetCause::Claimed] {
        assert!(
            compare_detect(
                &mut oracle,
                &id,
                ProviderKind::Codex,
                Some(&mid_before),
                &jitter_after,
                BASE_TIME,
                cause,
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            compare_detect(
                &mut oracle,
                &id,
                ProviderKind::Codex,
                Some(&mid_before),
                &drop_after,
                BASE_TIME,
                cause,
            )
            .unwrap()
            .len(),
            1
        );
    }
    let full_before = snap(BASE_TIME - 60, None, Some(win(10_000, due_far)));
    let full_small_drop = snap(BASE_TIME, None, Some(win(9_999, due_far)));
    assert!(
        compare_detect(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&full_before),
            &full_small_drop,
            BASE_TIME,
            QuotaResetCause::Observed,
        )
        .unwrap()
        .is_empty()
    );
    collected.extend(
        compare_detect(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&full_before),
            &full_small_drop,
            BASE_TIME,
            QuotaResetCause::Claimed,
        )
        .unwrap(),
    );

    // 5. Early-grace boundary including u64::MAX saturating addition boundary.
    for (obs, due, expect_early) in [
        (BASE_TIME, BASE_TIME + EARLY_GRACE_SECS, None),
        (
            BASE_TIME,
            BASE_TIME + EARLY_GRACE_SECS + 1,
            Some(EARLY_GRACE_SECS + 1),
        ),
        (u64::MAX - EARLY_GRACE_SECS, u64::MAX, None),
        (
            u64::MAX - EARLY_GRACE_SECS - 1,
            u64::MAX,
            Some(EARLY_GRACE_SECS + 1),
        ),
        (u64::MAX - 10, u64::MAX, None),
    ] {
        let b = snap(obs - 1, None, Some(win(5_000, Some(due))));
        let a = snap(obs, None, Some(win(0, None)));
        let marks = compare_detect(
            &mut oracle,
            &id,
            ProviderKind::Claude,
            Some(&b),
            &a,
            obs,
            QuotaResetCause::Observed,
        )
        .unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].early_by_secs, expect_early);
    }

    // 6. Limit reached weekly-first precedence and none-full fallback.
    let both_full = snap(
        BASE_TIME,
        Some(win(10_000, Some(BASE_TIME + 600))),
        Some(win(10_000, Some(BASE_TIME + 3_600))),
    );
    let only_five = snap(
        BASE_TIME,
        Some(win(10_000, Some(BASE_TIME + 600))),
        Some(win(9_999, Some(BASE_TIME + 3_600))),
    );
    let none_full = snap(
        BASE_TIME,
        Some(win(9_999, Some(BASE_TIME + 600))),
        Some(win(9_999, Some(BASE_TIME + 3_600))),
    );
    collected.push(
        compare_limit(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&both_full),
            BASE_TIME + 10,
        )
        .unwrap(),
    );
    collected.push(
        compare_limit(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&only_five),
            BASE_TIME + 20,
        )
        .unwrap(),
    );
    collected.push(
        compare_limit(
            &mut oracle,
            &id,
            ProviderKind::Codex,
            Some(&none_full),
            BASE_TIME + 30,
        )
        .unwrap(),
    );
    collected
        .push(compare_limit(&mut oracle, &id, ProviderKind::Codex, None, BASE_TIME + 40).unwrap());

    // 7. Summary parity on empty and collected marks + wire error rejection.
    assert!(compare_summarize(&mut oracle, &[]).unwrap().is_empty());
    let summaries = compare_summarize(&mut oracle, &collected).unwrap();
    assert_eq!(summaries.len(), 3);
    assert_eq!(
        oracle.request("DETECT_RESETS\ta\tcodex\t10\tobserved\tbad\t10;-;-"),
        "ERR\tBAD_SNAPSHOT"
    );
    assert_eq!(oracle.request("SUMMARIZE_MARKS\tbad"), "ERR\tBAD_MARK");
    println!("quota_history boundary suite matched Lean");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 200,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn differential_detect_resets_matches_lean_oracle(
        account_id in account_id_strategy(),
        provider in provider_strategy(),
        before in prop::option::of(qh_snapshot_strategy()),
        after in qh_snapshot_strategy(),
        at_secs in qh_time_strategy(),
        cause in cause_strategy(),
    ) {
        let Some(oracle_mutex) = shared_oracle() else {
            return Ok(());
        };
        let mut oracle = oracle_mutex.lock().expect("oracle mutex");
        compare_detect(
            &mut oracle,
            &AccountId(account_id),
            provider,
            before.as_ref(),
            &after,
            at_secs,
            cause,
        )?;
    }

    #[test]
    fn differential_limit_reached_and_summarize_match_lean_oracle(
        account_id in account_id_strategy(),
        provider in provider_strategy(),
        usage in prop::option::of(qh_snapshot_strategy()),
        at_secs in qh_time_strategy(),
        marks in prop::collection::vec(mark_strategy(), 0..=16),
    ) {
        let Some(oracle_mutex) = shared_oracle() else {
            return Ok(());
        };
        let mut oracle = oracle_mutex.lock().expect("oracle mutex");
        let lim = compare_limit(
            &mut oracle,
            &AccountId(account_id),
            provider,
            usage.as_ref(),
            at_secs,
        )?;
        let mut all_marks = marks;
        all_marks.push(lim);
        compare_summarize(&mut oracle, &all_marks)?;
    }
}
