// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Property tests for the landing reducer: any sequence of observations, at any
//! times, with the state stored and reloaded between steps, keeps the invariants
//! and never panics.

use std::collections::BTreeSet;

use proptest::prelude::*;
use vapor_core::landing::{
    Bucket, CHECK_NAME_MAX, Check, DRAFT, Effect, HELD, LandingNow, LandingState, Line, LineFate,
    MERGE_ATTEMPTS, NotifyKind, Observation, PrState, PrView, ReviewBlock, job_ref, judge_lines,
    landing_repository_url, next_poll_secs, required_set, sanitize_check_name, step,
    valid_base_ref, verify_step,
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
        1 => Just(Bucket::ActionRequired),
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
        prop::bool::weighted(0.1),
        prop_oneof![8 => Just(Some(false)), 1 => Just(Some(true)), 1 => Just(None)],
        prop_oneof![8 => Just(Some(false)), 1 => Just(Some(true)), 1 => Just(None)],
        prop_oneof![8 => Just(None), 1 => Just(Some(ReviewBlock::ChangesRequested)), 1 => Just(Some(ReviewBlock::Required))],
    )
        .prop_map(
            |(state, draft, sha, label, auto_merge, in_merge_queue, conflicting, action_required, review)| PrView {
                base_ref: "main".into(),
                state,
                draft,
                merge_commit: (state == PrState::Merged).then(|| "d".repeat(40)),
                head_sha: SHAS[sha].to_owned(),
                labels: label.into_iter().map(str::to_owned).collect(),
                auto_merge,
                in_merge_queue,
                conflicting,
                action_required,
                review,
            },
        )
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
        // [land.commit] Merge confirmed while the check read is unavailable.
        1 => (0..SHAS.len()).prop_map(|i| Observation::MergeConfirmed { head_sha: SHAS[i].to_owned() }),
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

fn asking(seen: &Observation) -> bool {
    matches!(seen, Observation::Poll { checks, .. }
        if checks.iter().any(|c| c.bucket == Bucket::ActionRequired))
}

/// Whether the landing still watches an open pull request without a failed check.
fn watched(state: &LandingState) -> bool {
    matches!(state.phase, LandingPhase::Checking | LandingPhase::Merging)
}

// [land.commit] A checks-only draft can report a pass. A hold blocks either watch.
fn prerequisite(state: &LandingState, sha: &str) -> bool {
    state.head_sha == sha
        && state.phase == LandingPhase::Checking
        && (state.detail == HELD || (state.detail == DRAFT && state.merge))
}

fn can_wait(state: &LandingState, known: &Answers, key: &str) -> bool {
    !state.phase.is_final()
        && (!state.notified(key)
            || match Line::parse(key) {
                Some(Line::ChecksPassed { sha }) => {
                    sha == state.head_sha && state.phase == LandingPhase::Checking && !state.merge
                }
                Some(Line::Prerequisite { sha }) => {
                    (prerequisite(state, sha) && (known.read_failed || !state.required_ready))
                        || (state.head_sha == sha
                            && state.phase == LandingPhase::Checking
                            && (state.asks_for_action()
                                || state.detail == vapor_core::landing::WORKFLOW_ACTION
                                || state.detail == ReviewBlock::Required.detail()
                                || state.detail == ReviewBlock::ChangesRequested.detail()))
                }
                // A lost queue entry can wait through another run of
                // checks, a hold, or a failed read on the same commit.
                Some(Line::MergeFailed { sha, .. }) => {
                    sha == state.head_sha
                        && state.phase == LandingPhase::Checking
                        && state.merge
                        && state.merge_missing()
                }
                Some(Line::Rerun { sha }) => {
                    sha == state.head_sha
                        && state.phase == LandingPhase::Failed
                        && (state.asks_for_action()
                            || matches!(
                                state.detail.as_str(),
                                vapor_core::landing::RERUN_INCOMPLETE
                                    | vapor_core::landing::RERUN_PENDING
                            )
                            || (state.detail == vapor_core::landing::RERUN_CONFLICT
                                && !known.settled))
                }
                Some(Line::Conflicting { sha }) => {
                    sha == state.head_sha && watched(state) && known.conflict && !known.settled
                }
                Some(Line::CheckAction { sha }) => {
                    sha == state.head_sha
                        && state.phase != LandingPhase::Advisory
                        && state.asks.is_empty()
                }
                _ => false,
            })
}

/// GitHub's last answers about the stored head commit.
#[derive(Clone, Default)]
struct Answers {
    head: String,
    /// The latest read failed to confirm the previous poll.
    read_failed: bool,
    /// It held a workflow of the commit.
    held: bool,
    /// The branch had merge conflicts.
    conflict: bool,
    /// The latest poll had an answer about conflicts.
    settled: bool,
}

impl Answers {
    fn see(&mut self, seen: &Observation) {
        if matches!(seen, Observation::ForgeError)
            || matches!(seen, Observation::MergeConfirmed { head_sha } if head_sha.is_empty())
        {
            self.read_failed = true;
        }
        let Observation::Poll { pr, .. } = seen else {
            return;
        };
        self.read_failed = pr.head_sha.is_empty();
        if pr.head_sha.is_empty() {
            return;
        }
        if pr.head_sha != self.head {
            let head = pr.head_sha.clone();
            *self = Self {
                head,
                ..Self::default()
            };
        }
        self.held = pr.action_required.unwrap_or(self.held);
        self.conflict = pr.conflicting.unwrap_or(self.conflict);
        self.settled = pr.conflicting.is_some();
    }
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
                        prop_assert!(!asking(&seen), "queued while a check asked for action");
                        prop_assert!(before.merge, "queued for a landing that only watches");
                        prop_assert_eq!(sha, &pr.head_sha, "queued for a stale head");
                        prop_assert!(pr.state == PrState::Open && !pr.draft);
                        prop_assert!(pr.review.is_none(), "queued despite a blocking review");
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
                        if *kind == NotifyKind::Prerequisite {
                            let Observation::Poll { pr, .. } = &seen else {
                                return Err(TestCaseError::fail("a prerequisite without a poll"));
                            };
                            prop_assert_eq!(queued, 0);
                            prop_assert_eq!(Line::parse(key), Some(Line::Prerequisite { sha: &pr.head_sha }));
                            prop_assert!(state.required_ready && prerequisite(&state, &pr.head_sha));
                            prop_assert!(pr.review.is_none() && !pr.auto_merge && !pr.in_merge_queue);
                            prop_assert!(pr.labels.iter().any(|l| l == "hold") || (pr.draft && before.merge));
                        }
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
                    prop_assert_eq!(effects.as_slice(), &[Effect::RecallMerge]);
                }
            }
            prop_assert!(answered <= 1 && (answered == 0 || recalls > 0));
            // Failed is left only by a new head commit, or by the landing ending.
            if before.phase == LandingPhase::Failed && state.head_sha == before.head_sha {
                if state.phase == LandingPhase::Failed {
                    prop_assert_eq!(&state.failed_check, &before.failed_check);
                    prop_assert!(!state.required_ready);
                    // An ignored poll during recall cannot supply evidence for
                    // the previous poll's result. Its state is compared above.
                    if !before.recalling()
                        && matches!(state.detail.as_str(), vapor_core::landing::RERUN_PASSED | vapor_core::landing::RERUN_CONFLICT)
                        && let Observation::Poll { pr, checks, .. } = &seen
                        && !pr.head_sha.is_empty()
                    {
                        let original = state.failed_check.as_ref().unwrap();
                        let passed = checks.iter().any(|c| c.bucket == Bucket::Pass
                            && c.name == original.name && c.workflow == original.workflow);
                        prop_assert!(passed);
                        prop_assert!(checks.iter().all(|c| matches!(c.bucket, Bucket::Pass | Bucket::Skipping)));
                        prop_assert_eq!(state.checks_passed, state.checks_total);
                    }
                }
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
            if let Observation::MergeConfirmed { head_sha } = &seen
                && !head_sha.is_empty()
                && !before.phase.is_final()
                && !before.recalling()
                && before.phase != LandingPhase::Advisory
            {
                prop_assert_eq!(state.phase, LandingPhase::Advisory);
                prop_assert_eq!(state.merged_head.as_ref(), Some(head_sha));
                prop_assert!(!state.in_merge_queue && !state.required_ready);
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

    /// [land.commit] A merge and a prerequisite notice both require every member
    /// of that poll's required set to have passed or been skipped.
    #[test]
    fn a_merge_or_prerequisite_has_every_required_check_passed(run in arb_run()) {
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
            if effects.iter().any(|e| matches!(e,
                Effect::QueueMerge { .. } | Effect::Notify { kind: NotifyKind::Prerequisite, .. }
            )) {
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

    /// A session's wrapper asks for a line between any two steps, and the daemon
    /// may stop after it queued a step's lines and before it stored the step. Every
    /// line typed is true of the landing when it is typed, a landing that merged
    /// tells the session so, and a failure that stays true on the final head is
    /// typed in the end. A check that asks for action once more is no news, so the line
    /// about it is dropped only when its commit, its base, or the watch is over. The line
    /// about a held workflow is also dropped when the hold ends or a check fails. The line
    /// about a conflict is typed only when the latest poll confirms the conflict, and it is
    /// also dropped when GitHub answers that the branch merges.
    #[test]
    fn a_line_is_typed_only_while_it_is_true_and_a_merge_always_reaches_the_session(
        run in prop::collection::vec(
            (arb_observation(), prop::bool::weighted(0.15), prop::bool::weighted(0.4)),
            0..60,
        ),
    ) {
        let mut now = 10_000u64;
        let mut state = LandingState::new("o/r", 84, "u", true, now);
        // The inbox keeps the first line under a key, whatever became of it.
        let mut queued: Vec<String> = Vec::new();
        let mut settled: BTreeSet<String> = BTreeSet::new();
        let mut typed: Vec<String> = Vec::new();
        // The head commits in the order the stored state took them.
        let mut heads: Vec<String> = Vec::new();
        let mut known = Answers::default();
        let ask = |state: &LandingState,
                       known: &Answers,
                       queued: &mut Vec<String>,
                       typed: &mut Vec<String>|
         -> Result<(), TestCaseError> {
            let waiting: Vec<&str> = queued.iter().map(String::as_str).collect();
            let fates = judge_lines(&waiting, LandingNow::Stored(state));
            // One line, or a failure on the merged commit and the merge. One request for
            // action and one held workflow can come beside it.
            let (mut requests, mut holds, mut picked) = (Vec::new(), Vec::new(), Vec::new());
            for (key, _) in waiting.iter().zip(&fates).filter(|(_, f)| **f == LineFate::Type) {
                match Line::parse(key) {
                    Some(Line::CheckAction { .. }) => requests.push(*key),
                    Some(Line::WorkflowAction { .. }) => holds.push(*key),
                    _ => picked.push(*key),
                }
            }
            prop_assert!(requests.len() <= 1 && holds.len() <= 1, "{:?} {:?}", requests, holds);
            prop_assert!(
                picked.len() <= 1
                    || (picked.len() == 2
                        && picked.contains(&format!("failed/{}", state.head_sha).as_str())
                        && picked.iter().any(|k| matches!(*k, "merged" | "advisory_failed"))),
                "{:?}", picked
            );
            let mut done = Vec::new();
            for (key, fate) in waiting.iter().zip(&fates) {
                match fate {
                    LineFate::Wait => {
                        prop_assert!(can_wait(state, known, key), "{} in {:?}", key, state);
                    }
                    LineFate::Type => {
                        match Line::parse(key) {
                            Some(Line::ChecksPassed { sha }) => {
                                prop_assert_eq!(&state.head_sha, sha);
                                prop_assert_eq!(state.phase, LandingPhase::Checking);
                                prop_assert!(state.required_ready && !state.merge && !known.held);
                                prop_assert!(!known.conflict);
                                prop_assert!(matches!(state.detail.as_str(), "checks passed" | "draft"));
                            }
                            Some(Line::Prerequisite { sha }) => {
                                prop_assert!(prerequisite(state, sha) && state.required_ready);
                                prop_assert!(!known.read_failed && !known.held && !known.conflict);
                            }
                            Some(Line::Failed { sha }) => {
                                prop_assert!(
                                    state.phase == LandingPhase::Failed
                                        || (matches!(
                                            state.phase,
                                            LandingPhase::Merged | LandingPhase::Advisory
                                        ) && state.merged_with_failure())
                                        || state.timed_out()
                                );
                                prop_assert_eq!(&state.head_sha, sha);
                            }
                            Some(Line::Rerun { sha }) => {
                                prop_assert_eq!(state.phase, LandingPhase::Failed);
                                prop_assert_eq!(&state.head_sha, sha);
                                prop_assert!(!state.required_ready);
                            }
                            Some(Line::WorkflowAction { sha }) => {
                                prop_assert_eq!(&state.head_sha, sha);
                                prop_assert!(known.held && !state.required_ready);
                            }
                            Some(Line::CheckAction { sha }) => {
                                prop_assert_eq!(&state.head_sha, sha);
                                prop_assert!(!state.required_ready && !state.asks.is_empty());
                                prop_assert!(matches!(
                                    state.phase,
                                    LandingPhase::Checking
                                        | LandingPhase::Merging
                                        | LandingPhase::Failed
                                ));
                            }
                            Some(Line::MergeFailed { sha, .. }) => {
                                prop_assert!(state.phase == LandingPhase::Checking || state.timed_out());
                                prop_assert_eq!(&state.head_sha, sha);
                                if state.merge_missing() && !state.timed_out() {
                                    prop_assert!(state.merge && state.required_ready && !known.held);
                                    prop_assert!(!known.conflict);
                                    prop_assert_eq!(&state.detail, vapor_core::landing::MERGE_MISSING);
                                }
                            }
                            Some(Line::Conflicting { sha }) => {
                                prop_assert_eq!(&state.head_sha, sha);
                                prop_assert!(known.conflict);
                                prop_assert!(
                                    (watched(state) && known.settled) || state.timed_out()
                                );
                            }
                            Some(Line::Merged | Line::AdvisoryFailed) => prop_assert!(matches!(
                                state.phase,
                                LandingPhase::Merged | LandingPhase::Advisory
                            )),
                            Some(Line::NoChecks) => {
                                prop_assert_eq!(state.phase, LandingPhase::Abandoned);
                            }
                            None => prop_assert!(false, "a key no landing sends: {}", key),
                        }
                        typed.push((*key).to_owned());
                        done.push((*key).to_owned());
                    }
                    LineFate::Superseded => {
                        // A line gives way only to one that is typed in its place.
                        let typed = match Line::parse(key) {
                            Some(Line::CheckAction { .. }) => &requests,
                            Some(Line::WorkflowAction { .. }) => &holds,
                            _ => &picked,
                        };
                        prop_assert!(!typed.is_empty(), "{} gave way to nothing", key);
                        done.push((*key).to_owned());
                    }
                    LineFate::Stale => {
                        let on_head = |sha: &str| sha == state.head_sha;
                        let open = watched(state);
                        let lost = match Line::parse(key) {
                            Some(Line::CheckAction { sha }) => {
                                on_head(sha) && (open || state.phase == LandingPhase::Failed)
                            }
                            Some(Line::WorkflowAction { sha }) => on_head(sha) && open && known.held,
                            Some(Line::Conflicting { sha }) => {
                                on_head(sha) && open && known.conflict
                            }
                            _ => false,
                        };
                        prop_assert!(!lost, "{} dropped in {:?}", key, state);
                        done.push((*key).to_owned());
                    }
                }
            }
            queued.retain(|key| !done.contains(key));
            Ok(())
        };
        for (seen, crash, asks) in run {
            now += 20;
            let before = (state.clone(), known.clone());
            known.see(&seen);
            for effect in step(&mut state, seen, now) {
                if let Effect::Notify { key, .. } = effect
                    && settled.insert(key.clone())
                {
                    queued.push(key);
                }
            }
            if asks {
                // The lines are queued and the step is not stored yet.
                ask(&before.0, &before.1, &mut queued, &mut typed)?;
            }
            if crash {
                // The step is lost: the daemon starts again from the stored state.
                (state, known) = before;
            }
            if heads.last() != Some(&state.head_sha) {
                heads.push(state.head_sha.clone());
            }
            if asks {
                ask(&state, &known, &mut queued, &mut typed)?;
            }
        }
        // The wrapper keeps asking once the landing is quiet.
        ask(&state, &known, &mut queued, &mut typed)?;
        let waits = queued.iter().all(|key| can_wait(&state, &known, key));
        prop_assert!(waits, "left queued: {:?} in {:?}", queued, state.phase);
        if matches!(state.phase, LandingPhase::Merged | LandingPhase::Advisory) {
            prop_assert!(
                typed.iter().any(|t| t == "merged" || t == "advisory_failed"),
                "merged, and the session never heard: {:?}", typed
            );
        }
        // A failure or its superseding rerun on the final head reaches the session. A head
        // that was left and taken again had its failure judged on the way.
        let head_failure = format!("failed/{}", state.head_sha);
        let true_at_end = state.phase == LandingPhase::Failed
            || (matches!(state.phase, LandingPhase::Merged | LandingPhase::Advisory)
                && state.merged_with_failure())
            || state.timed_out();
        let returned = heads.iter().filter(|h| **h == state.head_sha).count() > 1;
        if state.notified(&head_failure) && true_at_end && !returned {
            prop_assert!(typed.contains(&head_failure) || typed.iter().any(|key|
                matches!(Line::parse(key), Some(Line::Rerun {sha}) if sha == state.head_sha)),
                "{} never typed: {:?}", head_failure, typed);
        }
        if state.asks_for_action() && !returned {
            prop_assert!(
                typed.iter().any(|key|
                    matches!(Line::parse(key), Some(Line::CheckAction { sha }) if sha == state.head_sha)),
                "{:?} ask for action, and no line said so: {:?}", state.asks, typed
            );
        }
        if let Some(last) = typed.last() {
            prop_assert_eq!(typed.iter().filter(|t| *t == last).count(), 1);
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
        if valid_base_ref(&text) {
            prop_assert!(!text.chars().any(|c| c.is_control() || c.is_whitespace()));
            let pattern = format!("{text}/*");
            prop_assert!(!valid_base_ref(&pattern));
        }
        if let Some(url) = landing_repository_url(&format!("https://git.example/{text}")) {
            prop_assert_eq!(landing_repository_url(&url), Some(url.clone()));
            prop_assert_eq!(url.matches('/').count(), 4);
        }
    }
}
