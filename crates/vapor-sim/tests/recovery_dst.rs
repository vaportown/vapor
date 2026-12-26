// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Deterministic Simulation Testing (DST) integration suite for Rex pane
//! recovery, wrapper lifecycle, and idempotent session starts.

use std::time::Instant;

use vapor_sim::{
    InvariantKind, RecoveryBug, RecoveryFaults, run_recovery_seed, try_run_recovery_seed,
};

// [sessions.reopen] [prompt.start] [missions.start-once]
#[test]
fn dst_recovery_200_seeds_keep_all_invariants_fast() {
    let start = Instant::now();
    let mut duplicate_starts_deduped = 0u32;
    let mut late_panes_fenced = 0u32;
    let mut lost_open_replies = 0u32;
    let mut open_refusals = 0u32;
    let mut wrapper_sigkills = 0u32;
    let mut wrapper_sigterms = 0u32;
    let mut crashes_before_attach = 0u32;
    let mut pid_recycles = 0u32;
    let mut manual_closes = 0u32;
    let mut clean_exits = 0u32;
    let mut rex_restarts = 0u32;
    let mut daemon_restarts = 0u32;
    let mut rex_inplace_restores = 0u32;
    let mut daemon_reopens = 0u32;
    let mut recovery_caps_hit = 0u32;
    let mut retained_upgrades_admitted = 0u32;
    let mut retained_same_server_refused = 0u32;
    let mut starting_timeouts = 0u32;
    let mut closing_timeouts = 0u32;

    for seed in 0..200u64 {
        let faults = if seed % 5 == 0 {
            RecoveryFaults::none()
        } else {
            RecoveryFaults::aggressive()
        };
        let report = run_recovery_seed(seed, faults);
        assert_eq!(report.converged_sessions, 4, "seed {seed}");
        assert!(!report.trace.is_empty(), "seed {seed}");

        duplicate_starts_deduped += report.duplicate_starts_deduped;
        late_panes_fenced += report.late_panes_fenced;
        lost_open_replies += report.lost_open_replies;
        open_refusals += report.open_refusals;
        wrapper_sigkills += report.wrapper_sigkills;
        wrapper_sigterms += report.wrapper_sigterms;
        crashes_before_attach += report.crashes_before_attach;
        pid_recycles += report.pid_recycles;
        manual_closes += report.manual_closes;
        clean_exits += report.clean_exits;
        rex_restarts += report.rex_restarts;
        daemon_restarts += report.daemon_restarts;
        rex_inplace_restores += report.rex_inplace_restores;
        daemon_reopens += report.daemon_reopens;
        recovery_caps_hit += report.recovery_caps_hit;
        retained_upgrades_admitted += report.retained_upgrades_admitted;
        retained_same_server_refused += report.retained_same_server_refused;
        starting_timeouts += report.starting_timeouts;
        closing_timeouts += report.closing_timeouts;
    }

    let elapsed = start.elapsed();
    let max_secs = if cfg!(debug_assertions) { 1.0 } else { 0.5 };
    assert!(
        elapsed.as_secs_f64() < max_secs,
        "200 recovery DST seeds took {:.3}s (must be < {max_secs:.1}s)",
        elapsed.as_secs_f64()
    );

    // Confirm aggressive fault injection exercised every modeled mechanism.
    assert!(
        duplicate_starts_deduped > 0,
        "expected deduped duplicate starts"
    );
    assert!(late_panes_fenced > 0, "expected fenced late pane opens");
    assert!(lost_open_replies > 0, "expected lost Rex open replies");
    assert!(open_refusals > 0, "expected refused Rex opens");
    assert!(wrapper_sigkills > 0, "expected wrapper SIGKILL crashes");
    assert!(wrapper_sigterms > 0, "expected wrapper SIGTERM crashes");
    assert!(crashes_before_attach > 0, "expected crashes before attach");
    assert!(pid_recycles > 0, "expected OS PID recycles");
    assert!(manual_closes > 0, "expected manual closes");
    assert!(clean_exits > 0, "expected clean exits");
    assert!(rex_restarts > 0, "expected Rex restarts");
    assert!(daemon_restarts > 0, "expected daemon restarts");
    assert!(rex_inplace_restores > 0, "expected Rex in-place restores");
    assert!(daemon_reopens > 0, "expected daemon-initiated reopens");
    assert!(
        recovery_caps_hit > 0,
        "expected recovery retry cap enforcement"
    );
    assert!(
        retained_upgrades_admitted > 0,
        "expected legacy retained_terminal upgrades admitted"
    );
    assert!(
        retained_same_server_refused > 0,
        "expected legacy retained_terminal refused on same Rex server"
    );
    assert!(starting_timeouts > 0, "expected STARTING timer settlements");
    assert!(closing_timeouts > 0, "expected CLOSING timer exits");
}

#[test]
fn dst_recovery_same_seed_produces_identical_report_and_trace() {
    for seed in [0u64, 42, 0x5E55_10AA_CAFE_1234] {
        let a = run_recovery_seed(seed, RecoveryFaults::aggressive());
        let b = run_recovery_seed(seed, RecoveryFaults::aggressive());
        assert_eq!(a, b, "seed {seed} must be bit-for-bit deterministic");
    }
}

#[test]
fn dst_recovery_negative_controls_catch_every_injected_bug() {
    let steady = RecoveryFaults {
        daemon_restart: 0.0,
        rex_restart: 0.0,
        manual_close: 0.0,
        ..RecoveryFaults::aggressive()
    };
    let cases = [
        (
            RecoveryFaults::aggressive(),
            RecoveryBug::SkipReceiptFence,
            InvariantKind::SingleLiveOwner,
        ),
        (
            RecoveryFaults::aggressive(),
            RecoveryBug::ResurrectClosed,
            InvariantKind::NoResurrectClosedOrRefused,
        ),
        (
            RecoveryFaults::aggressive(),
            RecoveryBug::SkipRecoveryLimit,
            InvariantKind::BoundedRecoveries,
        ),
        (
            RecoveryFaults::aggressive(),
            RecoveryBug::HijackRecycledPid,
            InvariantKind::WrapperOwnershipSound,
        ),
        (
            steady,
            RecoveryBug::DropSettleFollowup,
            InvariantKind::EventualConvergence,
        ),
        (
            RecoveryFaults::aggressive(),
            RecoveryBug::KeepStaleEndedOnRestore,
            InvariantKind::NoStaleEndedOnLive,
        ),
        (
            RecoveryFaults::aggressive(),
            RecoveryBug::AllowRetainedSameServer,
            InvariantKind::RetainedUpgradeOnly,
        ),
    ];

    for (faults, bug, expected) in cases {
        let hit = (0..64).find_map(|seed| {
            try_run_recovery_seed(seed, faults.clone(), bug)
                .err()
                .filter(|v| v.kind == expected)
        });
        assert!(
            hit.is_some(),
            "negative control failed: {bug:?} was not caught by {expected:?}"
        );
    }
}
