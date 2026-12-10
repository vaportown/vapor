// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Property tests for the landing reducer: any sequence of observations, at any
//! times, with the state stored and reloaded between steps, keeps the invariants
//! and never panics.

use std::collections::BTreeSet;

use proptest::prelude::*;
use vapor_core::landing::{
    Bucket, CHECK_NAME_MAX, Check, Effect, LandingState, MERGE_ATTEMPTS, NotifyKind, Observation,
    PrState, PrView, job_ref, next_poll_secs, required_set, sanitize_check_name, step, verify_step,
};
use vapor_proto::{LandingPhase, MergeRecall};

const NAMES: [&str; 4] = ["build", "test", "docs", "deploy"];
const SHAS: [&str; 4] = ["aaa1", "bbb2", "ccc3", ""];
const LINKS: [&str; 3] = [
    "https://github.com/o/r/actions/runs/7/job/9",
    "https://ci.example/build/7",
    "",
];

fn arb_bucket() -> impl Strategy<Value = Bucket> {
    prop_oneof![
        5 => Just(Bucket::Pass),
        3 => Just(Bucket::Pending),
        1 => Just(Bucket::Fail),
        1 => Just(Bucket::Skipping),
        1 => Just(Bucket::Cancel),
    ]
}

fn arb_check() -> impl Strategy<Value = Check> {
    (0..NAMES.len(), arb_bucket(), any::<bool>(), 0..LINKS.len()).prop_map(
        |(name, bucket, workflow, link)| Check {
            name: NAMES[name].to_owned(),
            bucket,
            workflow: if workflow { "CI".into() } else { String::new() },
            link: LINKS[link].to_owned(),
        },
    )
}

fn arb_pr() -> impl Strategy<Value = PrView> {
    (
        prop_oneof![
            12 => Just(PrState::Open),
            1 => Just(PrState::Closed),
            2 => Just(PrState::Merged),
        ],
        prop::bool::weighted(0.1),
        prop_oneof![8 => Just(0usize), 2 => Just(1usize), 1 => Just(2usize), 1 => Just(3usize)],
        prop_oneof![8 => Just(None), 1 => Just(Some("hold")), 1 => Just(Some("bug"))],
        prop::bool::weighted(0.15),
    )
        .prop_map(|(state, draft, sha, label, auto_merge)| PrView {
            state,
            draft,
            head_sha: SHAS[sha].to_owned(),
            labels: label.into_iter().map(str::to_owned).collect(),
            auto_merge,
        })
}

fn arb_observation() -> impl Strategy<Value = Observation> {
    prop_oneof![
        16 => (
            arb_pr(),
            prop::collection::vec(arb_check(), 0..5),
            prop::collection::vec(0..NAMES.len(), 0..3),
        )
            .prop_map(|(pr, checks, required)| Observation::Poll {
                pr,
                checks,
                required: required.into_iter().map(|i| NAMES[i].to_owned()).collect(),
            }),
        2 => Just(Observation::ForgeError),
        2 => (0..SHAS.len()).prop_map(|i| Observation::MergeFailed { sha: SHAS[i].to_owned() }),
        1 => Just(Observation::Cancelled),
        2 => prop_oneof![
            Just(MergeRecall::Recalled),
            Just(MergeRecall::Merged),
            Just(MergeRecall::Failed),
        ]
        .prop_map(Observation::Recall),
    ]
}

/// One step of a run: what was seen, how far the clock moved (it may step back),
/// whether the daemon flipped the merge setting first, and whether the forge
/// takes a merge the step queues.
fn arb_run() -> impl Strategy<Value = Vec<(Observation, i64, bool, bool)>> {
    let gap = prop_oneof![
        6 => Just(20i64),
        2 => Just(0i64),
        2 => Just(120i64),
        1 => Just(400i64),
        1 => Just(4_000i64),
        1 => Just(50_000i64),
        1 => Just(-30i64),
    ];
    let step = (
        arb_observation(),
        gap,
        prop::bool::weighted(0.03),
        prop::bool::weighted(0.8),
    );
    prop::collection::vec(step, 0..60)
}

fn failing(seen: &Observation) -> bool {
    matches!(seen, Observation::Poll { checks, .. } if checks.iter().any(|c| c.bucket.failed()))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn any_run_keeps_the_landing_invariants(
        run in arb_run(),
        merge in any::<bool>(),
        merge_queued in any::<bool>(),
    ) {
        let mut now = 10_000u64;
        let mut state = LandingState::new("o/r", 84, "https://github.com/o/r/pull/84", merge, now);
        // A landing the daemon loads may have a merge of its own on the forge.
        state.merge_queued = merge_queued;
        let mut keys = BTreeSet::new();
        let mut merged_messages = 0;
        let mut stops = 0;
        // Merges queued for the head since it last became the head.
        let mut queued = 0u32;
        let mut recalls = 0u32;
        let mut answered = 0u32;

        for (seen, gap, flip, taken) in run {
            now = now.saturating_add_signed(gap);
            if flip {
                state.merge = !state.merge;
            }
            // The daemon stores the state after every step and may restart between any two.
            let stored = serde_json::to_string(&state).unwrap();
            let before: LandingState = serde_json::from_str(&stored).unwrap();
            prop_assert_eq!(&before, &state);

            let effects = step(&mut state, seen.clone(), now);
            if let Err(broken) = verify_step(&before, &seen, &state, &effects) {
                prop_assert!(false, "{broken}: {seen:?} from {before:?} to {state:?}");
            }
            // The same step from the reloaded copy decides the same.
            let mut replayed = before.clone();
            prop_assert_eq!(&step(&mut replayed, seen.clone(), now), &effects);
            prop_assert_eq!(&replayed, &state);

            if state.head_sha != before.head_sha {
                queued = 0;
            }
            for effect in &effects {
                match effect {
                    Effect::QueueMerge { sha } => {
                        let Observation::Poll { pr, .. } = &seen else {
                            return Err(TestCaseError::fail("a merge was queued without a poll"));
                        };
                        prop_assert!(!failing(&seen), "queued with a failed check");
                        prop_assert!(before.merge, "queued for a landing that only watches");
                        prop_assert_eq!(sha, &pr.head_sha, "queued for a stale head");
                        prop_assert!(pr.state == PrState::Open && !pr.draft);
                        prop_assert!(!pr.labels.iter().any(|l| l == "hold"));
                        prop_assert!(before.phase != LandingPhase::Failed || before.head_sha != *sha);
                        queued += 1;
                        prop_assert!(queued <= MERGE_ATTEMPTS, "queued too often for one head");
                        // The daemon records a merge the forge took.
                        state.merge_queued |= taken;
                    }
                    Effect::RecallMerge => {
                        prop_assert!(before.merge_queued, "recalled a merge it never queued");
                        prop_assert!(state.recalling() && !state.phase.is_final());
                        recalls += 1;
                    }
                    Effect::Notify { key, kind } => {
                        prop_assert!(keys.insert(key.clone()), "{} was sent twice", key);
                        merged_messages += usize::from(*kind == NotifyKind::Merged);
                    }
                    Effect::Stop => stops += 1,
                    Effect::FetchLog { check } => prop_assert!(job_ref(&check.link).is_some()),
                }
            }
            // A cancel recalls the landing's own queued merge unless the pull
            // request merged, and nothing else does.
            let answer = matches!(seen, Observation::Recall(_));
            let owed = if before.recalling() {
                !answer
            } else {
                matches!(seen, Observation::Cancelled)
                    && before.merge_queued
                    && !before.phase.is_final()
                    && before.phase != LandingPhase::Advisory
            };
            prop_assert_eq!(
                effects.iter().any(|e| matches!(e, Effect::RecallMerge)),
                owed
            );
            // The answer to a recall ends the landing, and nothing else is
            // acted on while it is awaited.
            if before.recalling() {
                if let Observation::Recall(outcome) = &seen {
                    prop_assert!(state.phase.is_final());
                    prop_assert_eq!(state.recall, Some(*outcome));
                    prop_assert_eq!(
                        state.phase == LandingPhase::Merged,
                        *outcome == MergeRecall::Merged
                    );
                    answered += 1;
                } else {
                    prop_assert_eq!(&state, &before);
                }
            }
            prop_assert!(answered <= 1 && (answered == 0 || recalls > 0));
            // Failed is left only by a new head commit, or by the landing ending.
            if before.phase == LandingPhase::Failed && state.head_sha == before.head_sha {
                prop_assert!(matches!(
                    state.phase,
                    LandingPhase::Failed
                        | LandingPhase::Merged
                        | LandingPhase::Advisory
                        | LandingPhase::Abandoned
                ));
            }
            // A final phase absorbs: nothing changes and nothing is returned.
            if before.phase.is_final() {
                prop_assert_eq!(&state, &before);
                prop_assert!(effects.is_empty());
            }
            // A forge error never fails a landing or moves its head.
            if matches!(seen, Observation::ForgeError) {
                prop_assert_eq!(&state.head_sha, &before.head_sha);
                prop_assert!(state.phase == before.phase || state.phase.is_final());
            }
            let merged = matches!(state.phase, LandingPhase::Merged | LandingPhase::Advisory);
            prop_assert!(merged_messages <= 1);
            prop_assert_eq!(merged, merged_messages == 1, "one merged message exactly when merged");
            prop_assert_eq!(stops, usize::from(state.phase.is_final()));
            match next_poll_secs(&state, now) {
                None => prop_assert!(state.phase.is_final()),
                Some(wait) => {
                    prop_assert!(!state.phase.is_final());
                    prop_assert!((20..=600).contains(&wait));
                }
            }
            prop_assert!(state.checks_passed <= state.checks_total);
        }
    }

    /// A merge is only ever queued on a poll where every member of that poll's
    /// required set passed or was skipped.
    #[test]
    fn a_queued_merge_has_every_required_check_passed(run in arb_run()) {
        let mut now = 10_000u64;
        let mut state = LandingState::new("o/r", 84, "u", true, now);
        // The names the forge called required since the head last changed.
        let mut head = String::new();
        let mut names: BTreeSet<String> = BTreeSet::new();
        for (seen, gap, _, _) in run {
            now = now.saturating_add_signed(gap);
            let effects = step(&mut state, seen.clone(), now);
            let Observation::Poll { pr, checks, required } = seen else { continue };
            if pr.head_sha.is_empty() {
                continue;
            }
            if pr.head_sha != head {
                head = pr.head_sha.clone();
                names.clear();
            }
            names.extend(required);
            if effects.iter().any(|e| matches!(e, Effect::QueueMerge { .. })) {
                let list: Vec<String> = names.iter().cloned().collect();
                let set = required_set(&checks, &list);
                prop_assert!(!set.names.is_empty());
                for name in &set.names {
                    let mut members = checks.iter().filter(|c| c.name == *name).peekable();
                    prop_assert!(members.peek().is_some(), "{} never reported", name);
                    prop_assert!(members.all(|c| matches!(c.bucket, Bucket::Pass | Bucket::Skipping)));
                }
            }
        }
    }

    #[test]
    fn links_and_names_from_the_forge_never_panic(text in ".{0,200}") {
        let name = sanitize_check_name(&text);
        prop_assert!(!name.is_empty() && name.len() <= CHECK_NAME_MAX);
        prop_assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')));
        prop_assert!(!name.starts_with(['-', '.']) && !name.ends_with(['-', '.']));
        let _ = job_ref(&text);
        if let Some((run, job)) = job_ref(&format!("{text}/actions/runs/12/job/34")) {
            prop_assert_eq!((run, job), (12, 34));
        }
        let _ = Bucket::parse(&text);
    }
}
