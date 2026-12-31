// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Deterministic Simulation Testing (DST) integration suite for `vapor-sim`.

use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use vapor_core::landing::NotifyKind;
use vapor_proto::LandingPhase;
use vapor_sim::{FaultConfig, LandingFaults, run_landing_seed, run_seed, write_trace_jsonl};

#[test]
fn dst_100_seeds_fast() {
    let start = Instant::now();
    let mut total_events = 0usize;
    let mut total_swaps = 0u64;
    let mut total_withdrawals = 0u64;
    let mut total_typed_kept = 0u64;
    let mut total_prompts_queued = 0u64;
    let mut total_prompts_delivered = 0u64;
    let mut total_vt_limits = 0u64;
    let mut total_network_drops = 0u64;
    let mut total_lease_expirations = 0u64;

    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let reports: Vec<_> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        for worker in 0..workers {
            handles.push(s.spawn(move || {
                let mut local = Vec::new();
                let mut seed = worker as u64;
                while seed < 100 {
                    local.push(run_seed(seed, 200, FaultConfig::aggressive()));
                    seed += workers as u64;
                }
                local
            }));
        }
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("DST seed worker panicked"))
            .collect()
    });
    for report in reports {
        total_events += report.total_events;
        total_swaps += report.total_swaps_committed;
        total_withdrawals += report.total_withdrawals;
        total_typed_kept += report.total_typed_replacements_kept;
        total_prompts_queued += report.total_prompts_queued;
        total_prompts_delivered += report.total_prompts_delivered;
        total_vt_limits += report.total_vt_limits_detected;
        total_network_drops += report.total_network_drops;
        total_lease_expirations += report.total_lease_expirations;
    }

    let elapsed = start.elapsed();
    let max_secs = if cfg!(debug_assertions) { 5.0 } else { 2.0 };
    assert!(
        elapsed.as_secs_f64() < max_secs,
        "100 seeds x 200 ticks took {:.3}s (must be < {max_secs:.1}s)",
        elapsed.as_secs_f64()
    );

    // Ensure aggressive fault injection actually exercised every major mechanism.
    assert!(
        total_events > 1_000,
        "expected >1000 trace events, got {total_events}"
    );
    assert!(total_swaps > 0, "expected committed swaps");
    assert!(total_withdrawals > 0, "expected withdrawals");
    assert!(
        total_typed_kept > 0,
        "expected KeepTypedReplacement triggers"
    );
    assert!(total_prompts_queued > 0, "expected queued prompts");
    assert!(total_prompts_delivered > 0, "expected delivered prompts");
    assert!(total_vt_limits > 0, "expected VT limit classifications");
    assert!(total_network_drops > 0, "expected network drop faults");
    assert!(total_lease_expirations > 0, "expected lease expirations");
}

#[test]
fn dst_determinism_same_seed_identical_trace() {
    let seed = 0xDEAD_BEEF_CAFE_BABEu64;
    let report_a = run_seed(seed, 200, FaultConfig::aggressive());
    let report_b = run_seed(seed, 200, FaultConfig::aggressive());

    assert_eq!(report_a.final_now_secs, report_b.final_now_secs);
    assert_eq!(report_a.total_events, report_b.total_events);
    assert_eq!(
        report_a.total_swaps_committed,
        report_b.total_swaps_committed
    );
    assert_eq!(report_a.total_withdrawals, report_b.total_withdrawals);
    assert_eq!(
        report_a.total_typed_replacements_kept,
        report_b.total_typed_replacements_kept
    );
    assert_eq!(report_a.session_traces, report_b.session_traces);

    // Also prove byte-identical JSONL serialization on disk.
    let tmp = std::env::temp_dir();
    let path_a = tmp.join("vapor_dst_det_a.jsonl");
    let path_b = tmp.join("vapor_dst_det_b.jsonl");
    write_trace_jsonl(&path_a, report_a.primary_trace()).expect("write trace A");
    write_trace_jsonl(&path_b, report_b.primary_trace()).expect("write trace B");

    let bytes_a = std::fs::read(&path_a).expect("read trace A");
    let bytes_b = std::fs::read(&path_b).expect("read trace B");
    assert!(!bytes_a.is_empty());
    assert_eq!(
        bytes_a, bytes_b,
        "JSONL traces for identical seed must be byte-identical"
    );

    let _ = std::fs::remove_file(&path_a);
    let _ = std::fs::remove_file(&path_b);
}

#[test]
fn dst_traces_pass_tla_validator() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let validator_path = manifest_dir.join("../../specs/validate_trace.py");
    assert!(
        validator_path.exists(),
        "TLA+ trace validator not found at {}",
        validator_path.display()
    );

    let scenarios = [
        ("aggressive", 42u64, 250usize, FaultConfig::aggressive()),
        ("default", 1337u64, 200usize, FaultConfig::default()),
        ("clean", 7u64, 150usize, FaultConfig::none()),
    ];

    let tmp = std::env::temp_dir();
    let mut validated_files = 0usize;
    let mut validated_events = 0usize;

    let mut trace_files = Vec::new();
    let mut counts = Vec::new();
    for (label, seed, ticks, config) in scenarios {
        for (sess_id, (count, trace)) in vapor_sim::world::record_seed(seed, ticks, config) {
            counts.extend(["--expected-steps".to_owned(), count.to_string()]);
            assert!(
                !trace.is_empty(),
                "expected non-empty trace for {label}/{}",
                sess_id.0
            );
            let trace_file = tmp.join(format!(
                "vapor_dst_tla_{label}_{seed}_{}_{}.jsonl",
                sess_id.0,
                std::process::id()
            ));
            write_trace_jsonl(&trace_file, &trace).expect("write JSONL trace");
            validated_files += 1;
            validated_events += trace.len();
            trace_files.push(trace_file);
        }
    }
    // A broken trace goes last, so the run also shows that one bad file fails the
    // validator and is named while every good file before it is still checked.
    let broken = tmp.join(format!("vapor_dst_tla_broken_{}.jsonl", std::process::id()));
    std::fs::write(&broken, "not json\n").expect("write broken trace");

    // One interpreter validates every trace: a Python start per file cost more than
    // the validation itself on a four-CPU runner.
    let output = Command::new("python3")
        .arg(&validator_path)
        .args(counts)
        .args(["--expected-steps", "1"])
        .args(&trace_files)
        .arg(&broken)
        .output()
        .expect("failed to invoke python3 validate_trace.py");
    for file in trace_files.iter().chain([&broken]) {
        let _ = std::fs::remove_file(file);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "only the broken trace may fail:\nstdout: {stdout}\nstderr: {stderr}"
    );
    for file in &trace_files {
        let ok = format!("OK: {} (", file.display());
        assert!(
            stdout.lines().any(|line| line.starts_with(&ok)),
            "validate_trace.py did not pass {}:\nstdout: {stdout}\nstderr: {stderr}",
            file.display()
        );
    }
    assert_eq!(
        stderr.trim(),
        format!(
            "TRACE VALIDATION FAILED: {}: step line 1: invariant TypeOK violated: invalid JSON: Expecting value: line 1 column 1 (char 0)",
            broken.display()
        ),
        "stdout: {stdout}"
    );

    assert_eq!(
        validated_files, 9,
        "expected 3 scenarios x 3 sessions = 9 validated traces"
    );
    assert!(validated_events > 100, "expected >100 validated events");
}

/// Landings under every fault: each run checks the reducer's invariants on every
/// step, with the state stored and reloaded between steps and a daemon that
/// crashes after carrying out a step's effects. The totals prove the runs reached
/// the paths the invariants guard.
#[test]
fn dst_landing_seeds_keep_invariants_under_faults() {
    let mut merged = 0;
    let mut abandoned = 0;
    let mut advisory = 0;
    let mut queued = 0;
    let mut after_request = 0;
    let mut refused = 0;
    let mut recalled = 0;
    let mut recall_merged = 0;
    let mut recall_refused = 0;
    let mut crashes = 0;
    let mut forge_errors = 0;
    let mut pushes = 0;
    // Lines the sessions typed, and lines they were sent and never typed.
    let mut typed = 0;
    let mut untyped = 0;
    let mut prerequisites_typed = 0;
    let mut kinds = std::collections::BTreeMap::new();
    // The seeds are independent, so they run on several threads, as in
    // dst_100_seeds_fast; one thread was the longest test in this binary.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4) as u64;
    let reports: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|worker| {
                s.spawn(move || {
                    (worker..400)
                        .step_by(workers as usize)
                        .map(|seed| {
                            let faults = if seed % 4 == 0 {
                                LandingFaults::none()
                            } else {
                                LandingFaults::aggressive()
                            };
                            (seed, run_landing_seed(seed, faults))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("landing seed worker panicked"))
            .collect()
    });
    assert_eq!(reports.len(), 400);
    for (seed, report) in reports {
        match report.final_phase {
            LandingPhase::Merged => {
                merged += 1;
                assert!(report.forge_merged, "seed {seed}");
            }
            LandingPhase::Abandoned => abandoned += 1,
            other => panic!("seed {seed} ended in {other:?}"),
        }
        advisory += usize::from(report.was_advisory);
        queued += report.merges_queued;
        after_request += report.merges_after_request;
        refused += report.merges_refused;
        recalled += report.merges_recalled;
        recall_merged += report.recalls_merged;
        recall_refused += report.recalls_refused;
        crashes += report.crashes;
        forge_errors += report.forge_errors;
        pushes += report.pushes;
        for kind in report.inbox.values() {
            *kinds.entry(*kind).or_insert(0usize) += 1;
        }
        typed += report.typed.len();
        prerequisites_typed += report
            .typed
            .iter()
            .filter(|key| report.inbox[*key] == NotifyKind::Prerequisite)
            .count();
        untyped += report.inbox.len() - report.typed.len();
    }
    // [land.commit] Some sessions read the notice while blocked. Others return after the blocker ends.
    let prerequisites = kinds.get(&NotifyKind::Prerequisite).copied().unwrap_or(0);
    assert!(
        prerequisites_typed > 0 && prerequisites_typed < prerequisites,
        "{prerequisites_typed} of {prerequisites} prerequisite notices typed"
    );
    assert!(
        typed > 100 && untyped > 20,
        "{typed} lines typed, {untyped} settled untyped"
    );
    assert!(
        merged > 50 && abandoned > 20,
        "{merged} merged, {abandoned} abandoned"
    );
    assert!(
        advisory > 0 && queued > 50 && refused > 0,
        "{advisory} {queued} {refused}"
    );
    assert!(crashes > 0 && forge_errors > 0 && pushes > 0);
    assert!(
        after_request > 0,
        "no merge followed a request for action in any run"
    );
    assert!(recalled > 0, "no cancel recalled a queued merge in any run");
    assert!(
        recall_merged > 0 && recall_refused > 0,
        "{recall_merged} recalls found a merged pull request, {recall_refused} were refused"
    );
    for kind in [
        NotifyKind::ChecksPassed,
        NotifyKind::Failed,
        NotifyKind::Merged,
        NotifyKind::AdvisoryFailed,
        NotifyKind::NoChecks,
        NotifyKind::MergeFailed,
        NotifyKind::CheckAction,
    ] {
        assert!(
            kinds.get(&kind).copied().unwrap_or(0) > 0,
            "no {kind:?} message in any run"
        );
    }
}

#[test]
fn dst_landing_same_seed_identical_trace() {
    let a = run_landing_seed(0x1A2D, LandingFaults::aggressive());
    let b = run_landing_seed(0x1A2D, LandingFaults::aggressive());
    assert!(a.steps > 1);
    assert_eq!(a, b);
}

// [shepherd.disk]
#[test]
fn scratch_already_written_never_counts_twice_on_a_shared_volume() {
    use rand::{Rng, SeedableRng};
    use rand_chacha::ChaCha8Rng;
    use vapor_core::capacity::{Decision, Request};

    // Two runners can read the same free space before either writes a byte.
    // The second runner supplies the outstanding part of the first job.
    let ask = |free, pending| {
        Request::new(Some(16), 60, pending)
            .unwrap()
            .check(Some(free))
    };
    assert!(matches!(ask(80, 0), Decision::Fits { .. }));
    assert!(matches!(
        ask(80, 16),
        Decision::Short {
            short_by_bytes: 12,
            ..
        }
    ));
    for seed in 0..32 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let mut pending = 16;
        let mut free = 80;
        let mut other = 0;
        while pending > 0 {
            let written = rng.random_range(1..=pending);
            pending -= written;
            free -= written;
            // An unrelated job can free or consume some of the same volume.
            free += other;
            other = rng.random_range(0..20);
            free -= other;
            assert_eq!(ask(free, pending), ask(64 - other, 0), "seed {seed}");
        }
    }
}
