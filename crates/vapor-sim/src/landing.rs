// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Seeded simulation of one landing: a model forge with pushes, slow and flaky
//! checks, checks that ask for an approval, refused merges, unreadable polls, and a
//! daemon that restarts or crashes between carrying out a step's effects and storing
//! its state.
//!
//! The run drives `vapor_core::landing::step` on virtual time and checks every
//! decision twice: with `verify_step`, and against what the model forge knows to
//! be true, which the reducer never sees.

use std::collections::{BTreeMap, BTreeSet};

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use vapor_core::landing::{
    ADVISORY_SECS, Bucket, Check, CommitChecks, DRAFT, Effect, HELD, LandingNow, LandingState,
    Line, LineFate, MAX_AGE_SECS, NotifyKind, Observation, PrState, PrView, RECALL_LIMIT,
    RETRY_SECS, ReviewBlock, judge_lines, next_poll_secs, step, verify_step,
};
use vapor_proto::{LandingPhase, MergeRecall};

/// How often each fault strikes, per step unless said otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct LandingFaults {
    /// A poll cannot read the forge.
    pub forge_error: f64,
    /// A new head commit is pushed.
    pub push: f64,
    /// The forge refuses a queued merge.
    pub refuse_merge: f64,
    /// The daemon dies after carrying out the effects and before storing the state.
    pub crash: f64,
    /// The daemon is down for up to two hours.
    pub stall: f64,
    /// A person closes or merges the pull request by hand.
    pub person: f64,
    /// The landing is cancelled.
    pub cancel: f64,
    /// A cancel arrives while the forge is answering the merge request.
    pub cancel_during_merge: f64,
    /// The forge refuses to withdraw a queued merge.
    pub refuse_recall: f64,
    /// A check of a new head fails or is cancelled, per check.
    pub check_fails: f64,
}

impl LandingFaults {
    /// Every fault, often.
    #[must_use]
    pub fn aggressive() -> Self {
        Self {
            forge_error: 0.10,
            push: 0.03,
            refuse_merge: 0.30,
            crash: 0.08,
            stall: 0.01,
            person: 0.004,
            cancel: 0.002,
            cancel_during_merge: 0.35,
            refuse_recall: 0.25,
            check_fails: 0.12,
        }
    }

    /// A forge that answers and a daemon that stays up. Checks still fail.
    #[must_use]
    pub fn none() -> Self {
        Self {
            forge_error: 0.0,
            push: 0.0,
            refuse_merge: 0.0,
            crash: 0.0,
            stall: 0.0,
            person: 0.0,
            cancel: 0.0,
            cancel_during_merge: 0.0,
            refuse_recall: 0.0,
            check_fails: 0.05,
        }
    }
}

/// What one seeded landing did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingReport {
    pub steps: usize,
    pub final_phase: LandingPhase,
    pub detail: String,
    /// Merges the forge accepted.
    pub merges_queued: u32,
    /// Those of a commit where a check had asked for action.
    pub merges_after_request: u32,
    pub merges_refused: u32,
    /// Queued merges a cancel recalled.
    pub merges_recalled: u32,
    /// Recalls that found the pull request merged, and withdrawals refused by Vapor or the forge.
    pub recalls_merged: u32,
    pub recalls_refused: u32,
    pub forge_merged: bool,
    pub was_advisory: bool,
    pub pushes: u32,
    pub forge_errors: u32,
    pub crashes: u32,
    /// The messages the session received, by key.
    pub inbox: BTreeMap<String, NotifyKind>,
    /// The keys of the lines the session's wrapper typed, in order. The wrapper
    /// asks at random moments, a step's lines can wait in the inbox through any
    /// number of later steps, and each is judged when it is asked for.
    pub typed: Vec<String>,
    /// One line per step, for comparing two runs of a seed.
    pub trace: Vec<String>,
}

/// One check of a head as the model forge will play it out.
struct Planned {
    check: Check,
    appears: u64,
    finishes: u64,
    /// What a finished check reads until it settles: a failure that flickers, or a
    /// request for an approval.
    early: Bucket,
    settles: u64,
}

struct Forge {
    rng: ChaCha8Rng,
    faults: LandingFaults,
    head: u32,
    plan: Vec<Planned>,
    /// The names the repository requires, empty when it requires none.
    required: Vec<String>,
    state: PrState,
    draft: bool,
    hold: bool,
    review: Option<ReviewBlock>,
    auto_merge: Option<&'static str>,
    pushes: u32,
}

const NAMES: [&str; 5] = ["build", "test", "lint", "docs", "deploy"];

impl Forge {
    fn hit(&mut self, prob: f64) -> bool {
        prob > 0.0 && self.rng.random_bool(prob.min(1.0))
    }

    fn sha(&self) -> String {
        format!("{:07x}", 0xabc_0000u32 + self.head)
    }

    fn push(&mut self, now: u64) {
        self.head += 1;
        let count = if self.hit(0.06) {
            0
        } else {
            self.rng.random_range(1..=NAMES.len())
        };
        self.plan = (0..count)
            .map(|index| {
                let workflow = !self.hit(0.25);
                let roll: f64 = self.rng.random();
                let bucket = if roll < self.faults.check_fails {
                    if self.hit(0.25) {
                        Bucket::Cancel
                    } else {
                        Bucket::Fail
                    }
                } else if roll < self.faults.check_fails + 0.07 {
                    Bucket::Skipping
                } else {
                    Bucket::Pass
                };
                let appears = now + self.rng.random_range(0..90);
                let finishes = appears + self.rng.random_range(0..1_500);
                // Only a status with no log flickers: the reducer waits a poll for those.
                let flaky = !workflow && bucket == Bucket::Pass && self.hit(0.3);
                // Another one can ask for an approval, which some never get.
                let (early, settles) = if flaky {
                    (Bucket::Fail, finishes + 15)
                } else if !workflow && bucket != Bucket::Skipping && appears.is_multiple_of(3) {
                    let approved = !finishes.is_multiple_of(4);
                    let settles = if approved { finishes + 900 } else { u64::MAX };
                    (Bucket::ActionRequired, settles)
                } else {
                    (bucket, finishes)
                };
                Planned {
                    check: Check {
                        name: NAMES[index].to_owned(),
                        bucket,
                        workflow: if workflow { "CI".into() } else { String::new() },
                        link: if workflow {
                            format!(
                                "https://github.com/o/r/actions/runs/{}/job/{index}",
                                self.head
                            )
                        } else {
                            "https://ci.example/status".into()
                        },
                    },
                    appears,
                    finishes,
                    early,
                    settles,
                }
            })
            .collect();
    }

    fn checks(&self, now: u64) -> Vec<Check> {
        self.plan
            .iter()
            .filter(|p| p.appears <= now)
            .map(|p| Check {
                bucket: if now < p.finishes {
                    Bucket::Pending
                } else if now < p.settles {
                    p.early
                } else {
                    p.check.bucket
                },
                ..p.check.clone()
            })
            .collect()
    }

    /// The forge's own merge gate: its required checks, or nothing at all.
    fn mergeable(&self, now: u64) -> bool {
        let checks = self.checks(now);
        self.required.iter().all(|name| {
            checks
                .iter()
                .any(|c| c.name == *name && matches!(c.bucket, Bucket::Pass | Bucket::Skipping))
        })
    }

    /// Moves the world on to `now`.
    fn advance(&mut self, now: u64) {
        if self.state != PrState::Open {
            return;
        }
        if self.auto_merge.is_some() && !self.draft && self.review.is_none() && self.mergeable(now)
        {
            self.state = PrState::Merged;
        } else if self.hit(self.faults.person) {
            self.state = if self.hit(0.5) {
                PrState::Closed
            } else {
                PrState::Merged
            };
        } else if self.pushes < 6 && self.hit(self.faults.push) {
            self.pushes += 1;
            self.push(now);
            if self.auto_merge.is_some() && self.hit(0.5) {
                self.auto_merge = None;
            }
        }
        self.draft = self.draft && !self.hit(0.02);
        self.hold = self.hold && !self.hit(0.02);
        if self.review.is_some() && self.hit(0.02) {
            self.review = None;
        }
    }

    fn view(&self) -> PrView {
        PrView {
            base_ref: "main".into(),
            state: self.state,
            draft: self.draft,
            merge_commit: None,
            head_sha: self.sha(),
            labels: if self.hold {
                vec!["hold".into()]
            } else {
                Vec::new()
            },
            auto_merge: self.auto_merge.is_some(),
            in_merge_queue: false,
            conflicting: Some(false),
            action_required: Some(false),
            review: self.review,
        }
    }

    fn observe(&self, now: u64) -> Observation {
        let checks = self.checks(now);
        let required = self
            .required
            .iter()
            .filter(|name| checks.iter().any(|c| c.name == **name))
            .cloned()
            .collect();
        let pr = self.view();
        CommitChecks {
            sha: self.sha(),
            checks,
            required,
        }
        .into_poll(pr)
    }
}

/// The set a repository with no required checks gates on, when all of it passed.
/// Written apart from the reducer's own rule, to check it.
fn complete_set(checks: &[Check]) -> Option<BTreeSet<String>> {
    let live: Vec<&Check> = checks
        .iter()
        .filter(|c| c.bucket != Bucket::Skipping)
        .collect();
    let of_workflows: Vec<&Check> = live
        .iter()
        .copied()
        .filter(|c| !c.workflow.is_empty())
        .collect();
    let gate = if of_workflows.is_empty() {
        live
    } else {
        of_workflows
    };
    (!gate.is_empty() && gate.iter().all(|c| c.bucket == Bucket::Pass))
        .then(|| gate.iter().map(|c| c.name.clone()).collect())
}

/// Runs one landing to its end under `faults` and panics on any broken invariant.
#[must_use]
pub fn run_landing_seed(seed: u64, faults: LandingFaults) -> LandingReport {
    let start = 1_700_000_000u64;
    let mut now = start;
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let merge = rng.random_bool(0.85);
    let required = match rng.random_range(0..3) {
        0 => Vec::new(),
        1 => vec!["build".to_owned()],
        _ => vec!["build".to_owned(), "test".to_owned()],
    };
    let mut forge = Forge {
        draft: rng.random_bool(0.1),
        hold: rng.random_bool(0.1),
        review: match seed % 10 {
            0 => Some(ReviewBlock::ChangesRequested),
            1 => Some(ReviewBlock::Required),
            _ => None,
        },
        rng,
        faults: faults.clone(),
        head: 0,
        plan: Vec::new(),
        required,
        state: PrState::Open,
        auto_merge: None,
        pushes: 0,
    };
    forge.push(now);

    let mut state = LandingState::new("o/r", 84, "https://github.com/o/r/pull/84", merge, now);
    let mut report = LandingReport {
        steps: 0,
        final_phase: state.phase,
        detail: String::new(),
        merges_queued: 0,
        merges_after_request: 0,
        merges_refused: 0,
        merges_recalled: 0,
        recalls_merged: 0,
        recalls_refused: 0,
        forge_merged: false,
        was_advisory: false,
        pushes: 0,
        forge_errors: 0,
        crashes: 0,
        inbox: BTreeMap::new(),
        typed: Vec::new(),
        trace: Vec::new(),
    };
    // The session's wrapper asks on its own clock, apart from the forge's dice, and
    // seldom: a busy session leaves its lines waiting through many steps.
    let mut asks = ChaCha8Rng::seed_from_u64(seed ^ 0x5E55_1011);
    // The lines that wait in the inbox, oldest first.
    let mut queued: Vec<String> = Vec::new();
    // A refusal the forge gave, handed to the reducer on the next step.
    let mut refused: Option<String> = None;
    // The head and complete set of the poll before this one, when it had one.
    let mut last_complete: Option<(String, BTreeSet<String>)> = None;
    let mut stopped = false;
    // The answer to a recall, handed to the reducer on the next step.
    let mut recall: Option<Observation> = None;
    // The store keeps an accepted cancel and the merge the forge took, so a
    // daemon that crashed has both.
    let mut cancel_stored = false;
    let mut queued_stored = None;
    let mut recall_failures = 0;

    while !stopped {
        report.steps += 1;
        assert!(
            report.steps < 50_000,
            "seed {seed}: the landing never ended"
        );
        // A cancel in flight can beat the forge, lose to a merge, or
        // find a new request from the person before the next poll.
        if cancel_stored
            && recall.is_none()
            && forge.state == PrState::Open
            && forge.auto_merge == Some("ours")
        {
            match forge.rng.random_range(0..5) {
                0 => forge.advance(now),
                1 => forge.auto_merge = Some("theirs"),
                push @ (2 | 3) => {
                    forge.pushes += 1;
                    forge.push(now);
                    if push == 2 {
                        forge.auto_merge = Some("theirs");
                    }
                }
                _ => {}
            }
        } else {
            forge.advance(now);
        }
        let seen = if let Some(outcome) = recall.take() {
            outcome
        } else if let Some(sha) = refused.take() {
            Observation::MergeFailed { sha }
        } else if cancel_stored || forge.hit(faults.cancel) {
            cancel_stored = true;
            Observation::Cancelled
        } else if forge.hit(faults.forge_error) {
            report.forge_errors += 1;
            Observation::ForgeError
        } else {
            forge.observe(now)
        };

        if let Observation::Poll { pr, .. } = &seen
            && (!(pr.auto_merge || pr.in_merge_queue) || pr.state == PrState::Merged)
        {
            queued_stored = None;
            state.merge_queued = false;
        }
        // The stored state is all a restarted daemon has.
        let stored = serde_json::to_string(&state).expect("state serializes");
        let before: LandingState = serde_json::from_str(&stored).expect("state reloads");
        assert_eq!(before, state, "seed {seed}: the state changed in storage");

        let effects = step(&mut state, seen.clone(), now);
        if let Err(broken) = verify_step(&before, &seen, &state, &effects) {
            panic!(
                "seed {seed} step {}: {broken}\n{seen:?}\n{before:?}",
                report.steps
            );
        }
        if let Observation::Poll { pr, checks, .. } = &seen
            && pr.state == PrState::Open
            && state.phase == LandingPhase::Checking
            && checks.iter().any(|check| check.bucket.failed())
        {
            assert!(
                !state.required_ready,
                "seed {seed}: failing checks are ready"
            );
            assert!(state.detail.is_empty(), "seed {seed}: stale check result");
        }
        report.trace.push(format!(
            "{} {:?} {} {effects:?}",
            now - start,
            state.phase,
            state.head_sha
        ));

        let truth = forge.checks(now);
        let truth_fails = truth.iter().any(|c| c.bucket.failed());
        let truth_asks = truth.iter().any(|c| c.bucket == Bucket::ActionRequired);
        for effect in &effects {
            match effect {
                Effect::QueueMerge { sha } => {
                    assert_eq!(*sha, forge.sha(), "seed {seed}: merge of a stale head");
                    assert!(merge, "seed {seed}: merge for a landing that only watches");
                    assert!(!truth_fails, "seed {seed}: merge with a failed check");
                    assert!(!truth_asks, "seed {seed}: merge past a request for action");
                    assert!(
                        forge.review.is_none(),
                        "seed {seed}: merge despite a blocking review"
                    );
                    assert!(
                        forge.state == PrState::Open && !forge.draft && !forge.hold,
                        "seed {seed}: merge of a draft, held, or closed pull request"
                    );
                    if forge.required.is_empty() {
                        let complete = complete_set(&truth).map(|set| (forge.sha(), set));
                        assert!(
                            complete.is_some(),
                            "seed {seed}: merge before checks passed"
                        );
                        assert_eq!(
                            complete, last_complete,
                            "seed {seed}: merge without two identical complete polls"
                        );
                    } else {
                        // A required check the forge has not listed yet is the
                        // forge's to wait for: it holds the queued merge until then.
                        let mut listed = truth.iter().filter(|c| forge.required.contains(&c.name));
                        assert!(
                            listed.all(|c| matches!(c.bucket, Bucket::Pass | Bucket::Skipping)),
                            "seed {seed}: required check not passed"
                        );
                    }
                    if forge.hit(faults.refuse_merge) {
                        report.merges_refused += 1;
                        refused = Some(sha.clone());
                    } else {
                        report.merges_queued += 1;
                        report.merges_after_request += u32::from(report.inbox.keys().any(
                            |key| matches!(Line::parse(key), Some(Line::CheckAction { sha: s }) if s == sha),
                        ));
                        forge.auto_merge = Some("ours");
                        cancel_stored = forge.hit(faults.cancel_during_merge);
                        // The daemon records the merge before it asks the forge.
                        queued_stored = Some("ours");
                    }
                }
                Effect::RecallMerge => {
                    assert!(
                        cancel_stored && before.merge_queued && report.merges_queued > 0,
                        "seed {seed}: recall without a cancel of a queued merge"
                    );
                    // A push can leave the same enable event on a new head.
                    assert_eq!(queued_stored, Some("ours"));
                    let current = forge.view();
                    recall = Some(if forge.state == PrState::Merged {
                        report.recalls_merged += 1;
                        Observation::RecallMerged {
                            head_sha: forge.sha(),
                        }
                    } else if !current.auto_merge {
                        Observation::Recall(MergeRecall::Recalled)
                    } else if !current.can_recall(queued_stored, forge.auto_merge) {
                        report.recalls_refused += 1;
                        Observation::Recall(MergeRecall::Failed)
                    } else if forge.hit(faults.refuse_recall) {
                        report.recalls_refused += 1;
                        recall_failures += 1;
                        if recall_failures < RECALL_LIMIT {
                            // No answer yet. Read the event again on the next attempt.
                            continue;
                        }
                        Observation::Recall(MergeRecall::Failed)
                    } else {
                        report.merges_recalled += 1;
                        assert_eq!(forge.auto_merge, Some("ours"));
                        forge.auto_merge = None;
                        Observation::Recall(MergeRecall::Recalled)
                    });
                }
                Effect::Notify { key, kind } => {
                    match kind {
                        NotifyKind::ChecksPassed | NotifyKind::Prerequisite => {
                            assert_eq!(forge.state, PrState::Open, "seed {seed}");
                            assert!(
                                state.required_ready && forge.review.is_none(),
                                "seed {seed}"
                            );
                            assert!(!truth_fails && !truth_asks, "seed {seed}");
                            // [land.commit] A hold takes priority over the draft flag.
                            if *kind == NotifyKind::Prerequisite {
                                assert!(forge.hold || (forge.draft && merge), "seed {seed}");
                                assert_eq!(
                                    state.detail,
                                    if forge.hold { HELD } else { DRAFT },
                                    "seed {seed}"
                                );
                                assert_eq!(
                                    key,
                                    &format!("prerequisite/{}", forge.sha()),
                                    "seed {seed}"
                                );
                            } else {
                                assert!(!state.merge && !forge.hold, "seed {seed}");
                            }
                        }
                        NotifyKind::Merged => {
                            assert_eq!(forge.state, PrState::Merged, "seed {seed}")
                        }
                        NotifyKind::Failed | NotifyKind::AdvisoryFailed => {
                            assert!(truth_fails, "seed {seed}")
                        }
                        NotifyKind::Rerun => {
                            assert_eq!(state.phase, LandingPhase::Failed, "seed {seed}");
                            assert!(!state.required_ready, "seed {seed}");
                        }
                        NotifyKind::NoChecks => assert!(truth.is_empty(), "seed {seed}"),
                        NotifyKind::WorkflowAction => {
                            assert_eq!(forge.state, PrState::Open, "seed {seed}");
                            assert!(!state.required_ready, "seed {seed}");
                        }
                        NotifyKind::CheckAction => {
                            assert_eq!(forge.state, PrState::Open, "seed {seed}");
                            assert!(truth_asks && !truth_fails, "seed {seed}");
                            assert!(!state.required_ready, "seed {seed}");
                        }
                        NotifyKind::MergeFailed | NotifyKind::Conflicting => {}
                    }
                    // The inbox keeps the first message under a key, as the store does.
                    if !report.inbox.contains_key(key) {
                        queued.push(key.clone());
                    }
                    let kept = *report.inbox.entry(key.clone()).or_insert(*kind);
                    assert_eq!(kept, *kind, "seed {seed}: {key} changed its kind");
                }
                Effect::FetchLog { check } => assert!(truth.contains(check), "seed {seed}"),
                Effect::Stop => stopped = true,
            }
        }
        if let Observation::Poll { pr, checks, .. } = &seen {
            last_complete = complete_set(checks).map(|set| (pr.head_sha.clone(), set));
        }
        report.was_advisory |= state.phase == LandingPhase::Advisory;

        // The wrapper asks between carrying the effects out and storing the step.
        if asks.random_bool(0.04) {
            ask_for_line(seed, &before, forge.state, &mut queued, &mut report.typed);
        }
        // The daemon died before it stored the step: it starts again from `before`,
        // and what it already carried out happens a second time.
        if !stopped && forge.hit(faults.crash) {
            report.crashes += 1;
            state = before;
            // It never heard the answer to a recall it had asked for.
            recall = None;
        }
        state.merge_queued = queued_stored.is_some();
        if asks.random_bool(0.06) {
            ask_for_line(seed, &state, forge.state, &mut queued, &mut report.typed);
        }
        let Some(wait) = next_poll_secs(&state, now) else {
            assert!(stopped, "seed {seed}: no next poll for a running landing");
            break;
        };
        assert!(!stopped, "seed {seed}: a stopped landing asked for a poll");
        let wait = if recall_failures > 0 && recall.is_none() {
            RETRY_SECS
        } else {
            wait
        };
        now += wait + forge.rng.random_range(0..5);
        if forge.hit(faults.stall) {
            now += forge.rng.random_range(0..7_200);
        }
    }

    let limit = start
        + MAX_AGE_SECS
        + ADVISORY_SECS
        + recall_failures * (RETRY_SECS + 5 + 7_200)
        + 2 * (600 + 5 + 7_200);
    assert!(now <= limit, "seed {seed}: the landing outlived its limits");
    let merged_messages = report
        .inbox
        .values()
        .filter(|kind| **kind == NotifyKind::Merged)
        .count();
    match state.phase {
        LandingPhase::Merged => {
            assert_eq!(
                state.head_sha,
                forge.sha(),
                "seed {seed}: stale merged head"
            );
            assert_eq!(
                state.merged_head.as_ref(),
                Some(&state.head_sha),
                "seed {seed}"
            );
            assert_eq!(
                forge.state,
                PrState::Merged,
                "seed {seed}: merged in name only"
            );
            assert_eq!(merged_messages, 1, "seed {seed}: one merged message");
        }
        LandingPhase::Abandoned => {
            // A daemon that died after sending the merged message and before
            // storing the step can still be cancelled or time out from the state
            // it had. The message was true when it went out.
            assert!(
                merged_messages == 0 || (report.crashes > 0 && forge.state == PrState::Merged),
                "seed {seed}: abandoned yet reported merged"
            );
            if state.detail == "closed without merging" {
                assert_eq!(forge.state, PrState::Closed, "seed {seed}");
            }
            // A cancelled landing leaves no merge of its own queued on the forge
            // unless it says the recall failed.
            match state.recall {
                Some(MergeRecall::Recalled) => {
                    assert!(
                        forge.auto_merge.is_none(),
                        "seed {seed}: the merge stayed queued"
                    );
                }
                Some(MergeRecall::Failed) => {
                    assert!(report.recalls_refused > 0, "seed {seed}");
                }
                Some(MergeRecall::Merged) => panic!("seed {seed}: merged yet abandoned"),
                None => assert!(
                    state.detail != "cancelled" || !state.merge_queued,
                    "seed {seed}: cancelled with its merge left queued"
                ),
            }
        }
        other => panic!("seed {seed}: ended in {other:?}"),
    }
    // The session is idle at last: it asks until nothing is left.
    while !queued.is_empty() {
        let left = queued.len();
        ask_for_line(seed, &state, forge.state, &mut queued, &mut report.typed);
        assert!(
            queued.len() < left,
            "seed {seed}: {queued:?} wait on an ended landing"
        );
    }
    // A failure on the final head that stayed true is typed in the end.
    let head_failure = format!("failed/{}", state.head_sha);
    let true_at_end = state.phase == LandingPhase::Failed
        || (matches!(state.phase, LandingPhase::Merged | LandingPhase::Advisory)
            && state.merged_with_failure())
        || state.timed_out();
    if state.notified(&head_failure) && true_at_end {
        assert!(
            report.typed.contains(&head_failure) || report.typed.iter().any(|key|
                matches!(Line::parse(key), Some(Line::Rerun {sha}) if sha == state.head_sha)),
            "seed {seed}: {head_failure} never typed: {:?}",
            report.typed
        );
    }
    // A pull request that merged tells the session, whatever was lost on the way.
    if state.phase == LandingPhase::Merged {
        assert!(
            report
                .typed
                .iter()
                .any(|k| k == "merged" || k == "advisory_failed"),
            "seed {seed}: merged, and the session never heard: {:?}",
            report.typed
        );
    }
    report.final_phase = state.phase;
    report.detail = state.detail.clone();
    report.forge_merged = forge.state == PrState::Merged;
    report.pushes = forge.pushes;
    report
}

/// The wrapper asks for a line: the queued lines are judged against `stored`, the
/// state the daemon has stored, as the daemon does. Each line typed must be true
/// of the landing, and of the forge where the forge settles it.
fn ask_for_line(
    seed: u64,
    stored: &LandingState,
    forge: PrState,
    queued: &mut Vec<String>,
    typed: &mut Vec<String>,
) {
    let keys: Vec<&str> = queued.iter().map(String::as_str).collect();
    let fates = judge_lines(&keys, LandingNow::Stored(stored));
    let mut done = Vec::new();
    let mut picked = Vec::new();
    let mut requests = 0;
    for (key, fate) in keys.iter().zip(fates) {
        match fate {
            LineFate::Wait => {}
            LineFate::Superseded | LineFate::Stale => done.push((*key).to_owned()),
            LineFate::Type => {
                match Line::parse(key) {
                    Some(Line::ChecksPassed { sha }) => {
                        assert_eq!(stored.head_sha, sha, "seed {seed}");
                        assert_eq!(stored.phase, LandingPhase::Checking, "seed {seed}");
                        assert!(stored.required_ready && !stored.merge, "seed {seed}");
                    }
                    Some(Line::Prerequisite { sha }) => {
                        assert_eq!(stored.head_sha, sha, "seed {seed}");
                        assert_eq!(stored.phase, LandingPhase::Checking, "seed {seed}");
                        assert!(stored.required_ready, "seed {seed}");
                        assert!(
                            stored.detail == HELD || (stored.detail == DRAFT && stored.merge),
                            "seed {seed}"
                        );
                        assert!(
                            !typed.iter().any(|line| line == *key),
                            "seed {seed}: duplicate {key}"
                        );
                    }
                    Some(Line::Failed { sha }) => assert!(
                        stored.head_sha == sha
                            && (stored.phase == LandingPhase::Failed
                                || (matches!(
                                    stored.phase,
                                    LandingPhase::Merged | LandingPhase::Advisory
                                ) && stored.merged_with_failure())
                                || stored.timed_out()),
                        "seed {seed}: {key} typed in {:?} at {}",
                        stored.phase,
                        stored.head_sha
                    ),
                    Some(Line::Rerun { sha }) => {
                        assert_eq!(stored.phase, LandingPhase::Failed, "seed {seed}");
                        assert_eq!(stored.head_sha, sha, "seed {seed}");
                    }
                    Some(Line::CheckAction { sha }) => {
                        assert_eq!(stored.head_sha, sha, "seed {seed}");
                        assert!(
                            !stored.asks.is_empty() && !stored.phase.is_final(),
                            "seed {seed}: {key} typed in {:?}",
                            stored.phase
                        );
                    }
                    Some(Line::Merged | Line::AdvisoryFailed) => {
                        assert_eq!(forge, PrState::Merged, "seed {seed}: {key} typed unmerged");
                    }
                    _ => {}
                }
                if matches!(Line::parse(key), Some(Line::CheckAction { .. })) {
                    requests += 1;
                } else {
                    picked.push((*key).to_owned());
                }
                typed.push((*key).to_owned());
                done.push((*key).to_owned());
            }
        }
    }
    // One line, or a failure on the merged commit beside the merge. A request for
    // action can come beside another line.
    assert!(
        requests <= 1,
        "seed {seed}: {requests} requests typed at once"
    );
    assert!(
        picked.len() <= 1 || (picked.len() == 2 && picked.iter().any(|k| k.starts_with("failed/"))),
        "seed {seed}: {picked:?} typed at once"
    );
    queued.retain(|key| !done.contains(key));
}

// [land.commit] Run the race twice so that even a repository with no
// required checks would accept the borrowed results without the ID check.
#[test]
fn pushing_b_then_restoring_a_cannot_merge_a_on_bs_checks() {
    let mut state = LandingState::new("o/r", 84, "https://github.com/o/r/pull/84", true, 0);
    let mut head = PrView {
        base_ref: "main".into(),
        state: PrState::Open,
        draft: false,
        merge_commit: None,
        head_sha: "a".repeat(40),
        labels: vec![],
        auto_merge: false,
        in_merge_queue: false,
        conflicting: Some(false),
        action_required: Some(false),
        review: None,
    };
    let passing = |pr: &PrView| CommitChecks {
        sha: pr.head_sha.clone(),
        checks: vec![Check {
            name: "build".into(),
            workflow: "CI".into(),
            bucket: Bucket::Pass,
            link: String::new(),
        }],
        required: vec![],
    };

    for now in [20, 40] {
        let first = head.clone();
        head.head_sha = "b".repeat(40);
        let reply = passing(&head);
        head = first;
        let seen = reply.into_poll(head.clone());
        assert!(step(&mut state, seen, now).is_empty());
        assert!(!state.required_ready);
    }
    let poll = passing(&head).into_poll(head.clone());
    assert!(step(&mut state, poll.clone(), 60).is_empty());
    assert_eq!(
        step(&mut state, poll, 80),
        [Effect::QueueMerge { sha: head.head_sha }]
    );
}

#[test]
fn a_persons_replacement_auto_merge_survives_cancellation() {
    let mut state = LandingState::new("o/r", 84, "https://github.com/o/r/pull/84", true, 0);
    let mut pr = PrView {
        base_ref: "main".into(),
        state: PrState::Open,
        draft: false,
        merge_commit: None,
        head_sha: "a".repeat(40),
        labels: vec![],
        auto_merge: false,
        in_merge_queue: false,
        conflicting: Some(false),
        action_required: Some(false),
        review: None,
    };
    let checks = CommitChecks {
        sha: pr.head_sha.clone(),
        checks: vec![Check {
            name: "build".into(),
            workflow: "CI".into(),
            bucket: Bucket::Pass,
            link: String::new(),
        }],
        required: vec!["build".into()],
    };
    let mut in_queue = pr.clone();
    in_queue.in_merge_queue = true;
    let mut watching = state.clone();
    assert!(step(&mut watching, checks.clone().into_poll(in_queue), 10).is_empty());
    assert_eq!(watching.phase, LandingPhase::Merging);
    let queued = pr.head_sha.clone();
    assert_eq!(
        step(&mut state, checks.into_poll(pr.clone()), 10),
        [Effect::QueueMerge {
            sha: queued.clone()
        }]
    );
    state.merge_queued = true;
    pr.auto_merge = true;
    let ours = Some("first");
    assert!(pr.can_recall(ours, ours));
    pr.head_sha = "b".repeat(40);
    assert!(!pr.still_queued(&queued));
    assert_eq!(
        step(&mut state, Observation::Cancelled, 11),
        [Effect::RecallMerge]
    );
    assert!(pr.can_recall(ours, ours));
    pr.auto_merge = false;
    assert!(!pr.can_recall(ours, ours));
    pr.auto_merge = true;
    let replacement = Some("second");
    assert!(!pr.can_recall(ours, replacement));
    pr.head_sha.clone_from(&queued);
    assert!(!pr.can_recall(ours, replacement));
    assert!(!pr.can_recall(None, None));
    assert_eq!(
        step(&mut state, Observation::Recall(MergeRecall::Failed), 12),
        [Effect::Stop]
    );
    assert_eq!(state.phase, LandingPhase::Abandoned);
    assert!(pr.auto_merge);
}
