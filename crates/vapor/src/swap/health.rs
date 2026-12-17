// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Observe an ordinary wrapper at its existing state transitions. Never keep
//! a screen, command, prompt, path, or decision text in a measurement.

use super::{PromptDelivery, RunnerConfig, WalkOutcome};
use crate::approvals::{ApprovalMode, Approver};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vapor_proto::{ApprovalState, LiveActivity, PoolEvent, SessionActivity};
use vapor_store::local_health::{
    LimitSignal, Observer, OriginalChange, Recovery, RecoveryEvidence, RecoveryKind,
    RecoveryOutcome, ReviewCause, ReviewDetails, ReviewMode, ReviewOutcome, ReviewSource,
    ReviewTiming, Sample, SavedContext, Scope, SwitchDetails, SwitchOutcome, UnreadableReason,
    WithdrawalEvent,
};

fn ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Clone, Default)]
pub(super) struct Health(Option<Arc<Mutex<Session>>>);

impl Health {
    pub(super) fn start(config: &RunnerConfig, task: Option<&str>) -> Self {
        if config.private_mailbox {
            return Self::default();
        }
        let id = config.session_id.0.clone();
        let Some(observer) = Observer::for_session(id.clone()) else {
            return Self::default();
        };
        Self(Some(Arc::new(Mutex::new(Session {
            observer,
            launch: task
                .filter(|_| {
                    config.resume.is_none()
                        && config.extra_args.is_empty()
                        && config
                            .initial_prompt
                            .as_ref()
                            .is_some_and(|s| !s.is_empty())
                })
                .map(str::to_owned),
            // A restored wrapper can reuse the session ID and start its
            // sequence at one. Give each process its own operation namespace.
            instance: vapor_providers::trail::random_conversation_id(),
            model: None,
            harness: None,
            work: Work::default(),
            review: None,
            next_review: None,
            sequence: 0,
            pending: None,
        }))))
    }

    fn with(&self, f: impl FnOnce(&mut Session)) {
        if let Some(inner) = &self.0
            && let Ok(mut state) = inner.lock()
        {
            f(&mut state);
        }
    }

    pub(super) fn native(
        &self,
        initial: vapor_proto::LeaseToken,
    ) -> Option<crate::health::NativeTiming> {
        let mut state = self.0.as_ref()?.lock().ok()?;
        Some(crate::health::NativeTiming::new(
            state.observer.permit(),
            state.launch.take().map(|id| (initial, id)),
        ))
    }

    pub(super) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn model(&self, model: Option<&str>) {
        self.with(|state| state.model = model.map(String::from));
    }

    // spec[impl health.review.outcomes]
    pub(super) fn approval_context(
        &self,
        record: &vapor_proto::ApprovalRecord,
        approver: &Approver,
    ) {
        // A worker may have recorded the opening before the event arrives.
        // Repeated observations keep the mode and time of the first one.
        let id = &record.approval_id;
        match record.state {
            ApprovalState::Reviewing => {
                self.review_started(id, approver.effective_mode(), Instant::now());
            }
            ApprovalState::Escalated => {
                if let Some(cause) = approver.review_cause(id) {
                    self.intervention(
                        id,
                        cause,
                        approver.answer_expired(id),
                        approver.unreadable_reason(id),
                    );
                }
            }
            _ => {}
        }
    }

    /// One screen update can close the previous request and dispatch a new
    /// judge before either record reaches the event callback.
    pub(super) fn review_started(&self, id: &str, mode: ApprovalMode, now: Instant) {
        self.with(|state| {
            if state.review_for(id).is_none() {
                state.next_review = Some((
                    id.to_owned(),
                    Review {
                        started: Some(now),
                        mode: Some(review_mode(mode)),
                        ..Review::default()
                    },
                ));
            }
        });
    }

    pub(super) fn review_stage(&self, id: &str, stage: ReviewStage, now: Instant) {
        self.with(|state| {
            if let Some(review) = state.review_for(id)
                && review.escalated.is_none()
            {
                review.mark(stage, now);
            }
        });
    }

    /// Only observed sessions allocate a clock. A late worker can update only
    /// the clock belonging to its own request.
    pub(super) fn reviewer_clock(&self, id: &str) -> Option<vapor_providers::judge::ReviewClock> {
        let mut state = self.0.as_ref()?.lock().ok()?;
        let review = state.review_for(id)?;
        if review.escalated.is_some() {
            return None;
        }
        Some(review.clock.get_or_insert_default().clone())
    }

    fn intervention(
        &self,
        request: &str,
        reason: ReviewCause,
        expired: bool,
        unreadable_reason: Option<UnreadableReason>,
    ) {
        self.with(|state| {
            if let Some(review) = state.review_for(request) {
                review.cause = Some(reason);
                review.unreadable_reason = unreadable_reason;
                review.answer_expired |= expired && review.written.is_none();
            }
        });
    }

    pub(super) fn event(&self, event: &PoolEvent) {
        self.with(|state| state.observe(event, Instant::now()));
    }

    pub(super) fn refresh_activity(&self, tracker: &crate::autopilot::StatusTracker) {
        self.with(|session| session.refresh_activity(tracker, Instant::now()));
    }

    pub(super) fn before_status(&self, input: u64) {
        // The next status may already belong to text typed after the handoff.
        self.with(|session| {
            if session.pending.as_ref().is_some_and(|p| p.input != input) {
                session.pending = None;
            }
        });
    }

    pub(super) fn watch(&self) -> RecoveryWatch {
        RecoveryWatch {
            health: self.clone(),
            active: None,
        }
    }

    pub(super) fn switching(&self, input: u64, startup_retry: bool) -> Switch<'_> {
        let mut origin = None;
        self.with(|state| {
            state.activity(None, Instant::now());
            state.pending = None;
            origin = Some(state.origin());
        });
        Switch {
            origin,
            health: self,
            input,
            time: SwitchTime {
                details: SwitchDetails {
                    startup_retry,
                    original: None,
                },
                ..SwitchTime::new(Instant::now())
            },
            complete: false,
        }
    }
}

// spec[impl health.sample.evidence]
/// Independently track the question, transient retry, handoff and follow-up.
/// Lifetime and outcome are observations. They never authorize input.
#[derive(Default)]
pub(crate) struct RecoveryWatch {
    health: Health,
    active: Option<Attempt>,
}

struct Attempt {
    origin: SwitchOrigin,
    kind: RecoveryKind,
    evidence: Option<RecoveryEvidence>,
    since: Instant,
    last: RecoveryOutcome,
    retried: Arc<AtomicBool>,
}

impl std::fmt::Debug for RecoveryWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryWatch")
            .field("last", &self.last())
            .finish()
    }
}

impl RecoveryWatch {
    pub(crate) fn begin(&mut self, kind: RecoveryKind, now: Instant) {
        self.begin_observed(kind, now, None);
    }

    fn begin_observed(
        &mut self,
        kind: RecoveryKind,
        now: Instant,
        evidence: Option<RecoveryEvidence>,
    ) {
        self.note(RecoveryOutcome::Withdrawn, now);
        self.health.with(|s| {
            self.active = Some(Attempt {
                origin: s.origin(),
                kind,
                evidence,
                since: now,
                last: RecoveryOutcome::Waiting,
                retried: Arc::default(),
            });
        });
        self.note(RecoveryOutcome::Waiting, now);
    }

    pub(crate) fn note(&mut self, outcome: RecoveryOutcome, now: Instant) {
        // A provisional miss can only improve on positive evidence.
        // Drop, cancellation or another limit must not erase the miss.
        if self.last() != Some(RecoveryOutcome::Unconfirmed) || outcome == RecoveryOutcome::Started
        {
            self.record(outcome, now);
        }
        if !matches!(
            outcome,
            RecoveryOutcome::Waiting | RecoveryOutcome::Retrying | RecoveryOutcome::Submitted
        ) {
            self.active = None;
        }
    }

    /// Publish the miss now. The read-only delivery check can still
    /// replace it with a late receipt under this same key.
    pub(crate) fn overdue(&mut self, now: Instant) {
        self.record(RecoveryOutcome::Unconfirmed, now);
    }

    fn record(&mut self, outcome: RecoveryOutcome, now: Instant) {
        let Some(attempt) = &mut self.active else {
            return;
        };
        if outcome == RecoveryOutcome::Retrying {
            attempt.retried.store(true, Ordering::Relaxed);
        }
        let confirmed_late =
            attempt.last == RecoveryOutcome::Unconfirmed && outcome == RecoveryOutcome::Started;
        attempt.last = outcome;
        self.health.with(|s| {
            let from = &attempt.origin;
            s.send(
                Sample::Recovery(Recovery {
                    kind: attempt.kind,
                    evidence: attempt.evidence,
                    outcome,
                    retried: attempt.retried.load(Ordering::Relaxed),
                    confirmed_late,
                    elapsed_ms: ms(now.saturating_duration_since(attempt.since)),
                }),
                Some(&from.key),
                from.harness.as_deref(),
                from.model.as_deref(),
            );
        });
    }

    /// A single review can try multiple harnesses. The worker only has
    /// access to this attempt's flag, even after a switch or cancellation.
    pub(crate) fn judge_attempts(&self) -> impl FnMut() + use<> {
        let flag = self.active.as_ref().map(|a| Arc::clone(&a.retried));
        let mut first = true;
        move || {
            if !std::mem::take(&mut first)
                && let Some(flag) = &flag
            {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Keep one sample across quiet periods and partial writes. A retry
    /// means we checked again, even if there is another delay ahead.
    pub(super) fn checking_limit(&mut self, now: Instant, signal: LimitSignal) {
        match self.last() {
            None => self.begin_observed(
                RecoveryKind::LimitCheck,
                now,
                Some(RecoveryEvidence::Limit(signal)),
            ),
            Some(RecoveryOutcome::Waiting) => self.note(RecoveryOutcome::Retrying, now),
            _ => {}
        }
    }

    pub(super) fn handoff(
        &mut self,
        kind: RecoveryKind,
        now: Instant,
        request: bool,
        answer: bool,
    ) {
        let saved = match (request, answer) {
            (true, true) => SavedContext::RequestAndAnswer,
            (true, false) => SavedContext::RequestOnly,
            (false, true) => SavedContext::AnswerOnly,
            (false, false) => SavedContext::Neither,
        };
        self.begin_observed(kind, now, Some(RecoveryEvidence::Handoff(saved)));
    }

    pub(crate) fn last(&self) -> Option<RecoveryOutcome> {
        self.active.as_ref().map(|a| a.last)
    }
}

impl Drop for RecoveryWatch {
    fn drop(&mut self) {
        if let Some(attempt) = &self.active {
            let outcome = if attempt.kind == RecoveryKind::Question {
                RecoveryOutcome::Withdrawn
            } else {
                RecoveryOutcome::Unconfirmed
            };
            self.note(outcome, Instant::now());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    Tool,
    Model,
    Other,
}

impl Activity {
    fn observed(detail: Option<&str>) -> Self {
        match detail.and_then(LiveActivity::from_label) {
            Some(LiveActivity::Thinking) => Self::Model,
            Some(
                LiveActivity::ReadingFiles
                | LiveActivity::EditingFiles
                | LiveActivity::RunningCommands
                | LiveActivity::Searching
                | LiveActivity::CallingTools,
            ) => Self::Tool,
            None | Some(LiveActivity::Working) => Self::Other,
        }
    }
}

#[derive(Default)]
struct Work(Option<(Activity, Instant)>);

impl Work {
    fn transition(&mut self, next: Option<Activity>, at: Instant) -> Option<Sample> {
        if self.0.map(|(kind, _)| kind) == next {
            return None;
        }
        let (before, start) = std::mem::replace(&mut self.0, next.map(|k| (k, at)))?;
        let elapsed = ms(at.saturating_duration_since(start));
        if elapsed == 0 {
            return None;
        }
        Some(Sample::Work {
            tool_ms: if before == Activity::Tool { elapsed } else { 0 },
            model_ms: if before == Activity::Model {
                elapsed
            } else {
                0
            },
            unknown_ms: if before == Activity::Other {
                elapsed
            } else {
                0
            },
        })
    }
}

fn review_mode(mode: ApprovalMode) -> ReviewMode {
    match mode {
        ApprovalMode::Auto => ReviewMode::Auto,
        ApprovalMode::Review => ReviewMode::Review,
        ApprovalMode::Off => ReviewMode::Off,
    }
}

#[derive(Clone, Copy)]
pub(super) enum ReviewStage {
    LookupStarted,
    LookupFinished,
    VerdictReady,
    VerdictReceived,
    AnswerWritten,
}

#[derive(Default)]
struct Review {
    mode: Option<ReviewMode>,
    clock: Option<vapor_providers::judge::ReviewClock>,
    startup: Option<vapor_proto::session_approval::ReviewerStartup>,
    lookup_started: Option<Instant>,
    lookup_finished: Option<Instant>,
    verdict_ready: Option<Instant>,
    verdict_received: Option<Instant>,
    written: Option<Instant>,
    answer_expired: bool,
    cause: Option<ReviewCause>,
    unreadable_reason: Option<UnreadableReason>,
    started: Option<Instant>,
    escalated: Option<Instant>,
}

impl Review {
    fn mark(&mut self, stage: ReviewStage, now: Instant) {
        let at = match stage {
            ReviewStage::LookupStarted => &mut self.lookup_started,
            ReviewStage::LookupFinished => &mut self.lookup_finished,
            ReviewStage::VerdictReady => &mut self.verdict_ready,
            ReviewStage::VerdictReceived => &mut self.verdict_received,
            ReviewStage::AnswerWritten => &mut self.written,
        };
        at.get_or_insert(now);
    }

    fn timing(
        &self,
        state: ApprovalState,
        withdrawn_on: Option<WithdrawalEvent>,
        now: Instant,
    ) -> Option<ReviewTiming> {
        fn between(from: Option<Instant>, to: Option<Instant>) -> Option<u64> {
            to?.checked_duration_since(from?).map(ms)
        }
        let timing = ReviewTiming {
            details: ReviewDetails {
                source: if self.started.is_some() {
                    ReviewSource::Terminal
                } else {
                    ReviewSource::Unmeasured
                },
                startup: self.startup,
            },
            queue_ms: between(self.started, self.lookup_started),
            lookup_ms: between(self.lookup_started, self.lookup_finished),
            judge_ms: between(self.lookup_finished, self.verdict_ready),
            verdict_delivery_ms: between(self.verdict_ready, self.verdict_received),
            verdict_to_write_ms: between(self.verdict_received, self.written),
            request_to_write_ms: between(self.started, self.written),
            acceptance_ms: between(
                self.written,
                (state == ApprovalState::Approved).then_some(now),
            ),
            withdrawn_ms: between(
                self.started,
                (state == ApprovalState::Withdrawn).then_some(now),
            ),
            answer_expired: self.answer_expired,
            unreadable_reason: self.unreadable_reason,
            withdrawn_on: if state == ApprovalState::Withdrawn {
                withdrawn_on
            } else {
                None
            },
        };
        (timing != ReviewTiming::default()).then_some(timing)
    }

    // spec[impl health.review.outcomes]
    fn sample(
        &mut self,
        state: ApprovalState,
        withdrawn_on: Option<WithdrawalEvent>,
        now: Instant,
    ) -> Sample {
        // Freeze the evidence at handoff. A delayed process cannot turn a
        // timeout into a successful start while the person is responding.
        if state != ApprovalState::Reviewing
            && let Some(clock) = self.clock.take()
        {
            self.startup = clock.snapshot();
        }
        let outcome = match state {
            ApprovalState::Reviewing => {
                self.started.get_or_insert(now);
                ReviewOutcome::Reviewing
            }
            ApprovalState::Approved => ReviewOutcome::Approved,
            ApprovalState::Escalated => {
                self.escalated.get_or_insert(now);
                ReviewOutcome::Escalated
            }
            ApprovalState::Answered => ReviewOutcome::Answered,
            ApprovalState::Withdrawn => ReviewOutcome::Withdrawn,
        };
        let reached_person = self.escalated.is_some() || state == ApprovalState::Answered;
        let review_ms = self.started.and_then(|start| {
            let decision = self
                .escalated
                .or_else(|| (state == ApprovalState::Approved).then_some(now))?;
            decision.checked_duration_since(start).map(ms)
        });
        let person_ms = self
            .escalated
            .filter(|_| state == ApprovalState::Answered)
            .and_then(|time| now.checked_duration_since(time))
            .map(ms);
        Sample::Approval {
            outcome,
            mode: self.mode.unwrap_or(ReviewMode::Off),
            timing: self.timing(state, withdrawn_on, now),
            reached_person,
            cause: self.cause.or_else(|| {
                (state == ApprovalState::Answered && self.escalated.is_none())
                    .then_some(ReviewCause::PersonTookOver)
            }),
            review_ms,
            person_ms,
        }
    }
}

struct Session {
    observer: Observer,
    launch: Option<String>,
    instance: String,
    model: Option<String>,
    harness: Option<String>,
    work: Work,
    review: Option<(String, Review)>,
    next_review: Option<(String, Review)>,
    sequence: u64,
    pending: Option<Continuation>,
}

#[derive(Clone)]
struct SwitchOrigin {
    key: String,
    harness: Option<String>,
    model: Option<String>,
}

/// A single submitted handoff has an independent observer. It may see the
/// transcript after the first idle status. Only that observer can confirm it.
pub(super) struct SwitchReceipt {
    health: Health,
    origin: SwitchOrigin,
    timing: SwitchTime,
}

impl SwitchReceipt {
    pub(super) fn confirm(self, now: Instant) {
        self.health.with(|session| {
            self.origin
                .send(session, self.timing.sample(SwitchOutcome::Continued, now));
        });
    }
}

impl SwitchOrigin {
    fn send(&self, session: &Session, sample: Sample) {
        session.send(
            sample,
            Some(&self.key),
            self.harness.as_deref(),
            self.model.as_deref(),
        );
    }
}

struct Continuation {
    timing: SwitchTime,
    input: u64,
    origin: SwitchOrigin,
}

impl Session {
    /// Attribute every step to the same client, including across a swap.
    fn origin(&mut self) -> SwitchOrigin {
        self.sequence = self.sequence.saturating_add(1);
        SwitchOrigin {
            key: format!("{}/{}", self.instance, self.sequence),
            harness: self.harness.clone(),
            model: self.model.clone(),
        }
    }

    fn review_for(&mut self, request: &str) -> Option<&mut Review> {
        [&mut self.review, &mut self.next_review]
            .into_iter()
            .flatten()
            .find(|(id, _)| id == request)
            .map(|(_, review)| review)
    }

    fn send(&self, sample: Sample, id: Option<&str>, harness: Option<&str>, model: Option<&str>) {
        self.observer.record(
            Scope {
                harness,
                model,
                ..Scope::default()
            },
            sample,
            id,
        );
    }

    fn activity(&mut self, next: Option<Activity>, now: Instant) {
        if let Some(sample) = self.work.transition(next, now) {
            self.send(sample, None, self.harness.as_deref(), self.model.as_deref());
        }
    }

    // spec[impl health.session.work]
    fn refresh_activity(&mut self, tracker: &crate::autopilot::StatusTracker, now: Instant) {
        // A blank screen interrupts the interval. A redraw or a closed review
        // can resume the same activity without a status event. Neither proves
        // that a handoff succeeded.
        if self.review.is_none() {
            let activity = tracker
                .working_detail()
                .map(|a| Activity::observed(Some(a.label())));
            self.activity(activity, now);
        }
    }

    fn observe(&mut self, event: &PoolEvent, now: Instant) {
        match event {
            PoolEvent::SessionStarted { account_id, .. } => {
                self.harness = Some(account_id.0.clone())
            }
            PoolEvent::HandoffCommitted(receipt) => {
                self.activity(None, now);
                self.harness = Some(receipt.to_account.0.clone());
                self.model = None;
            }
            PoolEvent::SessionStatus {
                activity, detail, ..
            } => {
                let working = *activity == SessionActivity::Working
                    && self.review.is_none()
                    && detail.as_deref() != Some(crate::autopilot::AWAITING_CLIENT);
                // A wait or an idle editor ends the confirmation window. A later
                // turn must never convert that unresolved switch into a success.
                if let Some(Continuation { timing, origin, .. }) = self.pending.take()
                    && working
                {
                    origin.send(self, timing.sample(SwitchOutcome::Continued, now));
                }
                self.activity(working.then(|| Activity::observed(detail.as_deref())), now);
            }
            PoolEvent::ApprovalUpdated(record) => {
                if self
                    .review
                    .as_ref()
                    .is_some_and(|(id, _)| id != &record.approval_id)
                    && self
                        .next_review
                        .as_ref()
                        .is_none_or(|(id, _)| id != &record.approval_id)
                {
                    return;
                }
                self.activity(None, now);
                if self
                    .review
                    .as_ref()
                    .is_none_or(|(id, _)| id != &record.approval_id)
                {
                    self.review = Some(
                        self.next_review
                            .take_if(|(id, _)| id == &record.approval_id)
                            .unwrap_or_else(|| (record.approval_id.clone(), Review::default())),
                    );
                }
                if let Some((_, review)) = &mut self.review {
                    let sample = review.sample(record.state, record.withdrawn_on, now);
                    self.send(
                        sample,
                        Some(&record.approval_id),
                        Some(&record.account_id.0),
                        self.model.as_deref(),
                    );
                }
                if record.state.is_final() {
                    self.review = None;
                }
            }
            PoolEvent::SessionEnded { .. } | PoolEvent::LimitHit { .. } => {
                self.pending = None;
                self.activity(None, now);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Selection,
    Preparation,
    Admission,
    Other,
}

#[derive(Clone, Copy)]
struct SwitchTime {
    started: Instant,
    since: Instant,
    stage: Stage,
    selection: Option<Duration>,
    preparation: Option<Duration>,
    admission: Option<Duration>,
    attempts: u64,
    details: SwitchDetails,
    failed: bool,
    delivered: bool,
    result: Option<SwitchOutcome>,
}

impl SwitchTime {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            since: now,
            stage: Stage::Other,
            selection: None,
            preparation: None,
            admission: None,
            attempts: 0,
            details: SwitchDetails::default(),
            failed: false,
            delivered: false,
            result: None,
        }
    }

    fn change(&mut self, next: Stage, now: Instant) {
        let elapsed = now.saturating_duration_since(self.since);
        let stage = std::mem::replace(&mut self.stage, next);
        self.since = now;
        let bucket = match stage {
            Stage::Selection => &mut self.selection,
            Stage::Preparation => &mut self.preparation,
            Stage::Admission => &mut self.admission,
            Stage::Other => return,
        };
        *bucket = Some(bucket.unwrap_or_default().saturating_add(elapsed));
    }

    fn delivery(&mut self, delivery: PromptDelivery) {
        self.result = match delivery {
            PromptDelivery::Sent { .. } => {
                self.delivered = true;
                None
            }
            PromptDelivery::PersonTook { .. } | PromptDelivery::EditorChanged { .. } => {
                Some(SwitchOutcome::Withdrawn)
            }
            PromptDelivery::LeftInEditor => Some(SwitchOutcome::Failed),
            PromptDelivery::Unconfirmed
            | PromptDelivery::PaidAfterEnter
            | PromptDelivery::Withheld { .. }
            | PromptDelivery::Limited { .. }
            | PromptDelivery::Refused(_) => Some(SwitchOutcome::Unconfirmed),
        };
    }

    fn outcome(self, result: &WalkOutcome) -> (SwitchOutcome, bool) {
        match result {
            WalkOutcome::Exhausted if self.failed => (SwitchOutcome::Failed, false),
            WalkOutcome::Exhausted => (SwitchOutcome::Exhausted, false),
            WalkOutcome::Withdrawn => (SwitchOutcome::Withdrawn, false),
            WalkOutcome::Committed => (
                self.result.unwrap_or(SwitchOutcome::Unconfirmed),
                self.delivered && self.result.is_none(),
            ),
        }
    }

    fn sample(self, outcome: SwitchOutcome, now: Instant) -> Sample {
        Sample::Switch {
            outcome,
            elapsed_ms: ms(now.saturating_duration_since(self.started)),
            selection_ms: self.selection.map(ms),
            preparation_ms: self.preparation.map(ms),
            admission_ms: self.admission.map(ms),
            attempts: self.attempts,
            details: self.details,
        }
    }
}

pub(super) struct Switch<'a> {
    origin: Option<SwitchOrigin>,
    health: &'a Health,
    input: u64,
    time: SwitchTime,
    complete: bool,
}

impl Switch<'_> {
    pub(super) fn selecting(&mut self) {
        self.time.change(Stage::Selection, Instant::now());
    }
    pub(super) fn preparing(&mut self) {
        self.time.attempts += 1;
        self.time.change(Stage::Preparation, Instant::now());
    }
    pub(super) fn admitting(&mut self) {
        self.time.change(Stage::Admission, Instant::now());
    }
    pub(super) fn original_failed(&mut self) {
        self.time.details.original = Some(OriginalChange::FailedAtLimit);
    }
    pub(super) fn rewritten(&mut self) {
        self.time.details.original = Some(OriginalChange::Rewritten);
    }
    pub(super) fn admitted_or_declined(&mut self) {
        self.time.change(Stage::Other, Instant::now());
    }
    pub(super) fn delivery(&mut self, delivery: PromptDelivery) {
        self.time.delivery(delivery);
    }
    pub(super) fn observed(&mut self, outcome: RecoveryOutcome) {
        self.time.result = Some(if outcome == RecoveryOutcome::Started {
            SwitchOutcome::Continued
        } else {
            SwitchOutcome::Unconfirmed
        });
    }

    pub(super) fn await_receipt(&mut self) -> Option<SwitchReceipt> {
        // Never let a later, unrelated Working status settle this switch.
        self.time.result = Some(SwitchOutcome::Unconfirmed);
        Some(SwitchReceipt {
            health: self.health.clone(),
            origin: self.origin.clone()?,
            timing: self.time,
        })
    }

    pub(super) fn failed(&mut self) {
        self.time.failed = true;
    }
    pub(super) fn finish(mut self, result: &WalkOutcome) {
        self.complete = true;
        let (outcome, pending) = self.time.outcome(result);
        self.save(outcome, pending);
    }

    fn save(&mut self, outcome: SwitchOutcome, pending: bool) {
        let now = Instant::now();
        self.time.change(Stage::Other, now);
        let Some(origin) = self.origin.take() else {
            return;
        };
        self.health.with(|session| {
            origin.send(session, self.time.sample(outcome, now));
            if pending {
                session.pending = Some(Continuation {
                    input: self.input,
                    timing: self.time,
                    origin,
                });
            }
        });
    }
}

impl Drop for Switch<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.save(SwitchOutcome::Failed, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(store: &vapor_store::local_health::Development, instance: &str) -> Health {
        let health = Health(Some(Arc::new(Mutex::new(Session {
            observer: store.observe("synthetic".into()).unwrap(),
            launch: None,
            instance: instance.into(),
            model: None,
            harness: None,
            work: Work::default(),
            review: None,
            next_review: None,
            sequence: 0,
            pending: None,
        }))));
        health.with(|session| {
            session.harness = Some("from".into());
            session.model = Some("original".into());
        });
        health
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn a_check_keeps_its_origin_and_retries_until_verified_or_interrupted() {
        use vapor_store::local_health::Development;
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let now = Instant::now();
        for instance in ["first", "restored"] {
            let health = client(&store, instance);
            let mut limit = health.watch();
            let mut question = health.watch();
            limit.checking_limit(now, LimitSignal::Transcript);
            for offset in 1..=8 {
                limit.checking_limit(
                    now + Duration::from_millis(offset * 100),
                    LimitSignal::Screen,
                );
            }
            health.with(|s| s.harness = Some("next".into()));
            question.begin(RecoveryKind::Question, now);
            if instance == "first" {
                limit.note(RecoveryOutcome::Verified, now + Duration::from_secs(2));
                question.note(RecoveryOutcome::Cleared, now + Duration::from_secs(4));
            }
            // Closing a wrapper leaves an unfinished check unconfirmed.
            // A disappearing panel is neither a failure nor an answer.
        }
        let report = |harness| {
            store
                .report(Scope {
                    harness: Some(harness),
                    ..Scope::default()
                })
                .unwrap()
                .current
                .recovery
        };
        let checks = report("from");
        assert_eq!(checks.len(), 1);
        let row = &checks[&RecoveryKind::LimitCheck];
        assert_eq!(row.detected_by.len(), 1);
        assert_eq!(row.detected_by[&LimitSignal::Transcript], 2);
        assert_eq!(
            (row.attempts, row.retried, row.recovered_after_retry),
            (2, 2, 1)
        );
        assert_eq!(row.count(RecoveryOutcome::Verified), 1);
        assert_eq!(row.count(RecoveryOutcome::Unconfirmed), 1);
        assert_eq!((row.problem.numerator, row.problem.denominator), (1, 2));
        assert_eq!(row.confirmed_ms.count, 1);
        let panels = report("next");
        assert_eq!(panels.len(), 1);
        let row = &panels[&RecoveryKind::Question];
        assert_eq!(row.count(RecoveryOutcome::Cleared), 1);
        assert_eq!(row.count(RecoveryOutcome::Withdrawn), 1);
        assert_eq!(row.problem.denominator, 0);
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn a_start_is_separate_from_the_context_in_the_saved_handoff() {
        use vapor_store::local_health::Development;
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let now = Instant::now();
        {
            let health = client(&store, "saved");
            let mut watch = health.watch();
            for (request, answer) in [(true, true), (true, false), (false, true), (false, false)] {
                watch.handoff(RecoveryKind::Resume, now, request, answer);
                watch.note(RecoveryOutcome::Retrying, now);
                watch.note(RecoveryOutcome::Started, now + Duration::from_secs(1));
            }
        }
        let window = store.report(Scope::default()).unwrap().current;
        let row = &window.recovery[&RecoveryKind::Resume];
        assert_eq!(row.count(RecoveryOutcome::Started), 4);
        assert_eq!(row.attempts, 4);
        assert_eq!(row.saved.len(), 4);
        assert!(row.saved.values().all(|count| *count == 1));
        assert!(row.detected_by.is_empty());
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn a_second_judge_counts_as_a_retry_only_for_its_own_review() {
        use vapor_store::local_health::Development;
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        {
            let health = client(&store, "one");
            let mut watch = health.watch();
            let start = Instant::now();
            watch.begin(RecoveryKind::Followup, start);
            let mut retired = watch.judge_attempts();
            retired();
            watch.note(RecoveryOutcome::Withdrawn, start);

            watch.begin(RecoveryKind::Followup, start);
            let mut single = watch.judge_attempts();
            single();
            retired();
            watch.note(RecoveryOutcome::Done, start);

            watch.begin(RecoveryKind::Followup, start);
            let mut fallback = watch.judge_attempts();
            fallback();
            fallback();
            fallback();
            watch.note(RecoveryOutcome::NeedsPerson, start);
        }
        let report = store.report(Scope::default()).unwrap();
        let row = &report.current.recovery[&RecoveryKind::Followup];
        assert_eq!(
            (row.attempts, row.retried, row.recovered_after_retry),
            (3, 1, 1)
        );
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn only_a_matching_receipt_can_correct_both_overdue_samples() {
        use vapor_store::local_health::Development;
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        for (case, delivery) in [
            ("sent", PromptDelivery::Sent { enters: 1 }),
            ("cleared", PromptDelivery::Unconfirmed),
            ("withdrawn", PromptDelivery::Sent { enters: 1 }),
            ("closed", PromptDelivery::Unconfirmed),
        ] {
            let health = client(&store, case);
            let now = Instant::now();
            let mut watch = health.watch();
            watch.handoff(RecoveryKind::Recap, now, true, true);
            let mut switch = health.switching(7, matches!(case, "cleared" | "withdrawn"));
            if case == "cleared" {
                switch.original_failed();
            }
            switch.delivery(delivery);
            let receipt = switch.await_receipt().unwrap();
            switch.finish(&WalkOutcome::Committed);
            health.with(|s| s.harness = Some("replacement".into()));
            watch.note(RecoveryOutcome::Submitted, now);
            watch.overdue(now + Duration::from_secs(86));
            for activity in [SessionActivity::NeedsYou, SessionActivity::Working] {
                health.event(&PoolEvent::SessionStatus {
                    session_id: vapor_proto::SessionId("synthetic".into()),
                    activity,
                    attention: None,
                    detail: None,
                });
            }
            let later = now + Duration::from_secs(96);
            match case {
                "withdrawn" => watch.note(RecoveryOutcome::Withdrawn, later),
                "closed" => {}
                _ => {
                    receipt.confirm(later);
                    watch.note(RecoveryOutcome::Started, later);
                }
            }
        }
        let window = store
            .report(Scope {
                harness: Some("from"),
                model: Some("original"),
                ..Scope::default()
            })
            .unwrap()
            .current;
        let row = &window.recovery[&RecoveryKind::Recap];
        assert_eq!(row.attempts, 4);
        assert_eq!(row.count(RecoveryOutcome::Started), 2);
        assert_eq!((row.confirmed_late, row.retried), (2, 0));
        assert_eq!((row.problem.numerator, row.problem.denominator), (2, 4));
        assert_eq!(row.count(RecoveryOutcome::Unconfirmed), 2);
        assert_eq!(
            (window.switches.continued, window.switches.unconfirmed),
            (2, 2)
        );
        // The later receipt changes the same retry; it cannot add another.
        assert_eq!(window.switches.startup_retries, 2);
        assert_eq!(window.switches.continued_after_startup_retry, 1);
        assert_eq!(window.switches.original_exits, 1);
        assert_eq!(window.switches.continued_after_original_exit, 1);
    }

    fn observe_delivery(
        input: u64,
        events: &[SessionActivity],
        first_detail: Option<&str>,
    ) -> vapor_store::local_health::Switches {
        use vapor_store::local_health::Development;
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let health = client(&store, "synthetic");
        let mut switching = health.switching(7, false);
        // The committed lease is visible by the time delivery returns.
        health.with(|session| {
            session.harness = Some("to".into());
            session.model = Some("next".into());
        });
        switching.delivery(PromptDelivery::Sent { enters: 1 });
        switching.finish(&WalkOutcome::Committed);
        health.before_status(input);
        for (i, &activity) in events.iter().enumerate() {
            health.event(&PoolEvent::SessionStatus {
                session_id: vapor_proto::SessionId("synthetic".into()),
                activity,
                attention: None,
                detail: first_detail.filter(|_| i == 0).map(str::to_owned),
            });
        }
        drop(health);
        let switches = |harness, model| {
            store
                .report(Scope {
                    harness: Some(harness),
                    model: Some(model),
                    ..Scope::default()
                })
                .unwrap()
                .current
                .switches
        };
        let target = switches("to", "next");
        assert_eq!((target.continued, target.unconfirmed), (0, 0));
        switches("from", "original")
    }

    #[test]
    fn a_later_turn_cannot_confirm_an_interrupted_switch() {
        use SessionActivity::*;
        let changed = observe_delivery(8, &[Working], None);
        assert_eq!((changed.continued, changed.unconfirmed), (0, 1));
        let direct = observe_delivery(7, &[Working, Idle, Working], None);
        assert_eq!((direct.continued, direct.unconfirmed), (1, 0));
        for ended in [Idle, NeedsYou] {
            let interrupted = observe_delivery(7, &[ended, Working], None);
            assert_eq!((interrupted.continued, interrupted.unconfirmed), (0, 1));
        }
    }

    #[test]
    fn a_started_client_is_unconfirmed_until_a_subsequent_work_signal() {
        let start = Instant::now();
        let mut timing = SwitchTime::new(start);
        timing.change(Stage::Selection, start);
        timing.change(Stage::Preparation, start + Duration::from_millis(30));
        timing.change(Stage::Admission, start + Duration::from_millis(85));
        timing.change(Stage::Other, start + Duration::from_millis(104));
        assert_eq!(
            timing.outcome(&WalkOutcome::Committed),
            (SwitchOutcome::Unconfirmed, false)
        );
        timing.delivery(PromptDelivery::Sent { enters: 1 });
        assert_eq!(
            timing.outcome(&WalkOutcome::Committed),
            (SwitchOutcome::Unconfirmed, true)
        );
        assert!(matches!(
            timing.sample(SwitchOutcome::Continued, start + Duration::from_millis(170)),
            Sample::Switch {
                elapsed_ms: 170,
                selection_ms: Some(30),
                preparation_ms: Some(55),
                admission_ms: Some(19),
                ..
            }
        ));
        timing.delivery(PromptDelivery::LeftInEditor);
        assert_eq!(
            timing.outcome(&WalkOutcome::Committed),
            (SwitchOutcome::Failed, false)
        );
        timing.delivery(PromptDelivery::PersonTook { typed: false });
        assert_eq!(
            timing.outcome(&WalkOutcome::Committed),
            (SwitchOutcome::Withdrawn, false)
        );
    }

    #[test]
    fn model_tool_and_unknown_work_exclude_idle_intervals() {
        let start = Instant::now();
        let mut work = Work::default();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(
            work.transition(Some(Activity::observed(Some("Thinking"))), start)
                .is_none()
        );
        assert!(work.transition(Some(Activity::Model), at(10)).is_none());
        assert!(matches!(
            work.transition(Some(Activity::observed(Some("Searching"))), at(40)),
            Some(Sample::Work { model_ms: 40, .. })
        ));
        assert!(matches!(
            work.transition(None, at(140)),
            Some(Sample::Work { tool_ms: 100, .. })
        ));
        assert!(
            work.transition(
                Some(Activity::observed(Some("not a known marker"))),
                at(500)
            )
            .is_none()
        );
        assert!(matches!(
            work.transition(None, at(510)),
            Some(Sample::Work { unknown_ms: 10, .. })
        ));
    }

    impl Health {
        pub(in crate::swap) fn fixture(store: &vapor_store::local_health::Development) -> Self {
            Self(Some(Arc::new(Mutex::new(observed_session(store)))))
        }
    }

    fn observed_session(store: &vapor_store::local_health::Development) -> Session {
        Session {
            observer: store.observe("s".into()).unwrap(),
            launch: None,
            instance: "s".into(),
            model: None,
            harness: None,
            work: Work::default(),
            review: None,
            next_review: None,
            sequence: 0,
            pending: None,
        }
    }

    // spec[verify health.session.work]
    #[test]
    fn approval_notice_closing_without_activity_cannot_confirm_a_switch_or_count_work() {
        use vapor_store::local_health::Development;
        let label = crate::autopilot::AWAITING_CLIENT;
        let result = observe_delivery(
            7,
            &[SessionActivity::Working, SessionActivity::Working],
            Some(label),
        );
        assert_eq!((result.continued, result.unconfirmed), (0, 1));
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let mut session = observed_session(&store);
        let start = Instant::now();
        for (seconds, activity, detail) in [
            (0, SessionActivity::Working, Some(label.into())),
            (5, SessionActivity::Idle, None),
        ] {
            session.observe(
                &PoolEvent::SessionStatus {
                    session_id: vapor_proto::SessionId("s".into()),
                    activity,
                    attention: None,
                    detail,
                },
                start + Duration::from_secs(seconds),
            );
        }
        drop(session);
        let work = store.report(Scope::default()).unwrap().current.work;
        assert_eq!((work.tool_ms, work.model_ms, work.unknown_ms), (0, 0, 0));
    }

    // spec[verify health.session.work]
    #[test]
    fn codex_activity_counts_observed_work_around_a_queue_and_a_reset() {
        use crate::autopilot::{Pace, Status, StatusTracker};
        use vapor_proto::{ProviderKind, SessionId};
        use vapor_store::local_health::Development;

        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let mut session = observed_session(&store);
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        for (seconds, rows) in [
            (0, "• Running example (0s • esc to interrupt)"),
            (
                1,
                "◦ Running example (1s • esc to interrupt) · 1 background terminal running",
            ),
            (
                3,
                "• Thinking (3s • esc to interrupt)\n• Queued follow-up inputs\n  ? 1 question",
            ),
            (5, ""),
            (
                9,
                "◦ Working (9s • esc to interrupt)\n• Queued follow-up inputs",
            ),
            (10, "› Ready"),
        ] {
            let now = start + Duration::from_secs(seconds);
            match rows {
                "" => tracker.forget_base(),
                "› Ready" => tracker.set_base(Status::idle()),
                _ => {
                    let mut screen = vapor_vt::VtScreen::new(12, 80, 0);
                    let frame = format!("{rows}\n› Ask Codex to do anything\n\n  GPT-6.2-Astra high · ~\n  ← for agents · ? for shortcuts").replace('\n', "\r\n");
                    for bytes in frame.as_bytes().chunks(3) {
                        screen.feed(bytes);
                    }
                    assert!(screen.frame_complete());
                    assert_eq!(
                        vapor_vt::classify_codex(&screen),
                        vapor_vt::CodexState::Working
                    );
                    tracker.set_base(
                        Status::working().with_working_frame(ProviderKind::Codex, screen.grid()),
                    );
                }
            }
            if let Some(event) = tracker.poll(now, seconds, false) {
                session.observe(&event, now);
            }
            session.refresh_activity(&tracker, now);
        }
        drop(session);
        let work = store.report(Scope::default()).unwrap().current.work;
        assert_eq!(
            (work.tool_ms, work.model_ms, work.unknown_ms),
            (3000, 2000, 1000)
        );
    }

    // spec[verify health.session.work]
    #[test]
    fn a_reset_gap_is_not_work_even_if_the_next_frame_repeats_the_last_one() {
        use crate::autopilot::{Pace, Status, StatusTracker};
        use vapor_proto::{ProviderKind, SessionId};
        use vapor_store::local_health::Development;

        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        let mut session = observed_session(&store);
        let command = Status::working().with_working_frame(
            ProviderKind::Codex,
            &["• Running cargo test".chars().collect()],
        );
        tracker.set_base(command.clone());
        session.observe(&tracker.poll(start, 0, false).unwrap(), start);
        tracker.forget_base();
        assert!(tracker.poll(at(1), 1, false).is_none());
        session.refresh_activity(&tracker, at(1));
        tracker.set_base(command);
        assert!(tracker.poll(at(8), 8, false).is_none());
        session.refresh_activity(&tracker, at(8));
        tracker.set_base(Status::idle());
        session.observe(&tracker.poll(at(10), 10, false).unwrap(), at(10));
        drop(session);
        let work = store.report(Scope::default()).unwrap().current.work;
        assert_eq!((work.tool_ms, work.model_ms, work.unknown_ms), (3000, 0, 0));
    }

    fn approval(id: &str, state: ApprovalState) -> vapor_proto::ApprovalRecord {
        use vapor_proto::{AccountId, ApprovalActionKind, ApprovalRecord, ProviderKind, SessionId};
        ApprovalRecord {
            approval_id: id.into(),
            session_id: SessionId("s".into()),
            provider: ProviderKind::Codex,
            account_id: AccountId("c".into()),
            kind: ApprovalActionKind::Command,
            summary: String::new(),
            client_reason: None,
            cwd: String::new(),
            state,
            judge: None,
            rationale: None,
            withdrawn_on: None,
            requested_at_secs: 1,
            decided_at_secs: None,
        }
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn clipped_request_keeps_its_display_reason_after_handoff() {
        use crate::approvals::SessionFacts;
        use crate::autopilot::{Pace, TermModes};
        use vapor_proto::{AccountId, ProviderKind, SessionId};
        use vapor_store::local_health::Development;

        let rows = [
            "  Would you like to run the following command?",
            "",
            "  $ cargo test -- private-input",
            "  [… 21 lines] ⌃g view all",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ]
        .map(str::to_owned);
        let menu = vapor_vt::read_approval_request_lines(vapor_vt::ProviderKind::Codex, &rows, 96)
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let health = Health(Some(Arc::new(Mutex::new(observed_session(&store)))));
        let mut approver =
            Approver::new(ApprovalMode::Auto, SessionId("s".into()), Pace::default());
        let start = Instant::now();
        for (elapsed, reading) in [(0, Some(&menu)), (1, None)] {
            let step = approver.observe(
                start + Duration::from_secs(elapsed),
                elapsed + 1,
                reading,
                reading.is_none(),
                Duration::from_secs(1),
                None,
                ProviderKind::Codex,
                &AccountId("c".into()),
                &SessionFacts::default(),
                String::new,
                &TermModes::default(),
            );
            assert!(step.judge.is_none() && step.keys.is_none());
            for record in step.records {
                health.approval_context(&record, &approver);
                health.event(&PoolEvent::ApprovalUpdated(record));
            }
        }
        drop(health);
        let a = store.report(Scope::default()).unwrap().current.approvals;
        assert_eq!((a.withdrawn, a.waiting, a.failed), (1, 0, 0));
        assert_eq!(a.causes[&ReviewCause::Unreadable], 1);
        assert_eq!(a.unreadable_by_reason[&UnreadableReason::HiddenLines], 1);
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn auto_excludes_requests_opened_with_session_approval_off() {
        use crate::autopilot::Pace;
        use vapor_proto::SessionId;
        use vapor_store::local_health::Development;

        let directory = tempfile::tempdir().unwrap();
        let store = Development::in_state(directory.path());
        store.configure(true).unwrap();
        let health = Health(Some(Arc::new(Mutex::new(observed_session(&store)))));
        let report = |id, state, approver: &Approver| {
            let record = approval(id, state);
            health.approval_context(&record, approver);
            health.event(&PoolEvent::ApprovalUpdated(record));
        };
        let mut approver =
            Approver::new(ApprovalMode::Auto, SessionId("s".into()), Pace::default());
        report("a", ApprovalState::Reviewing, &approver);
        report("a", ApprovalState::Approved, &approver);
        approver.apply_session_policy(false, true, 2);
        report("b", ApprovalState::Reviewing, &approver);
        report("b", ApprovalState::Escalated, &approver);
        approver.apply_session_policy(true, false, 3);
        report("b", ApprovalState::Answered, &approver);
        report("c", ApprovalState::Reviewing, &approver);
        report("c", ApprovalState::Approved, &approver);
        drop(health);

        let counts = store.report(Scope::default()).unwrap().current.approvals;
        assert_eq!((counts.auto, counts.off, counts.answered), (2, 1, 1));
        assert_eq!(
            (counts.autonomy.numerator, counts.autonomy.denominator),
            (2, 2)
        );
    }

    // spec[verify health.session.work]
    #[test]
    fn review_pauses_work_until_the_tracker_confirms_its_effective_status() {
        use crate::autopilot::{Pace, Status, StatusTracker};
        use vapor_proto::{ProviderKind, SessionId};
        use vapor_store::local_health::Development;
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let command = || {
            Status::working().with_working_frame(
                ProviderKind::Codex,
                &["• Running cargo test".chars().collect()],
            )
        };
        for (status_during_review, resume, expected_tool_ms) in [
            (None, command(), 9000),
            (Some(command()), command(), 8000),
            (None, Status::idle(), 1000),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let store = Development::in_state(directory.path());
            store.configure(true).unwrap();
            let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
            let mut session = observed_session(&store);
            if status_during_review.is_none() {
                tracker.set_base(command());
                session.observe(&tracker.poll(start, 0, false).unwrap(), start);
            }
            session.observe(
                &PoolEvent::ApprovalUpdated(approval("a", ApprovalState::Reviewing)),
                at(1),
            );
            if let Some(status) = status_during_review {
                tracker.set_base(status);
                session.observe(&tracker.poll(at(1), 1, true).unwrap(), at(1));
            }
            session.observe(
                &PoolEvent::ApprovalUpdated(approval("a", ApprovalState::Approved)),
                at(2),
            );
            tracker.set_base(resume);
            if let Some(change) = tracker.poll(at(2), 2, false) {
                session.observe(&change, at(2));
            } else {
                session.refresh_activity(&tracker, at(2));
            }
            assert!(tracker.poll(at(3), 3, false).is_none());
            tracker.set_base(Status::idle());
            if let Some(change) = tracker.poll(at(10), 10, false) {
                session.observe(&change, at(10));
            }
            drop(session);
            let work = store.report(Scope::default()).unwrap().current.work;
            assert_eq!(work.tool_ms, expected_tool_ms);
            assert_eq!((work.model_ms, work.unknown_ms), (0, 0));
        }
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn approval_stages_follow_the_request_across_handoffs_and_late_workers() {
        use ApprovalState::*;
        use ReviewStage::*;
        let dir = tempfile::tempdir().unwrap();
        let store = vapor_store::local_health::Development::in_state(dir.path());
        store.configure(true).unwrap();
        let health = Health(Some(Arc::new(Mutex::new(observed_session(&store)))));
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let event = |id, state, time| {
            health.with(|session| {
                session.observe(&PoolEvent::ApprovalUpdated(approval(id, state)), at(time));
            })
        };
        health.review_started("a", ApprovalMode::Auto, at(0));
        event("a", Reviewing, 1);
        health.review_started("b", ApprovalMode::Off, at(5));
        event("a", Withdrawn, 6);
        // The next policy is Auto when the delayed event arrives. It
        // cannot claim the request opened with session approval off.
        let enabled = Approver::new(
            ApprovalMode::Auto,
            vapor_proto::SessionId("s".into()),
            crate::autopilot::Pace::default(),
        );
        health.approval_context(&approval("b", Reviewing), &enabled);
        event("b", Reviewing, 7);
        health.intervention("b", ReviewCause::Disabled, false, None);
        event("b", Escalated, 9);
        event("b", Answered, 11);

        // A worker can start before Reviewing is emitted. The stage and
        // the effective mode must stay with this request alone.
        health.review_started("c", ApprovalMode::Auto, at(12));
        health.review_stage("c", LookupStarted, at(15));
        event("c", Reviewing, 16);
        health.review_stage("a", VerdictReady, at(17));
        event("a", Reviewing, 17);
        event("a", Withdrawn, 18);
        for (stage, millis) in [
            (LookupFinished, 20),
            (VerdictReady, 37),
            (VerdictReceived, 39),
            (AnswerWritten, 46),
            (AnswerWritten, 47),
        ] {
            health.review_stage("c", stage, at(millis));
        }
        event("c", Approved, 57);
        health.review_started("d", ApprovalMode::Auto, at(60));
        event("d", Reviewing, 60);
        health.intervention("d", ReviewCause::DeliveryFailed, true, None);
        event("d", Escalated, 70);
        health.review_stage("d", AnswerWritten, at(80));
        event("d", Withdrawn, 84);
        drop(health);

        let a = store.report(Scope::default()).unwrap().current.approvals;
        assert_eq!((a.auto, a.off, a.answered, a.approved), (3, 1, 1, 1));
        let result = serde_json::to_value(&a).unwrap();
        assert_eq!(result["sources"]["terminal"], 4);
        assert_eq!(result["terminal_answers"]["accepted"], 1);
        assert_eq!(
            (a.withdrawn, a.untimed, a.failed, a.answer_expired),
            (2, 1, 1, 1)
        );
        assert_eq!(a.causes[&ReviewCause::Disabled], 1);
        assert_eq!(a.intervention.percent, Some(50.0));
        assert_eq!(a.person_ms.p50, Some(2));
        assert_eq!(a.auto_review_ms.p50, Some(45));
        assert_eq!((a.review_ms.p50, a.review_ms.p95), (Some(10), Some(45)));
        assert_eq!(
            (a.withdrawn_ms.p50, a.withdrawn_ms.p95),
            (Some(6), Some(24))
        );
        for (duration, expected) in [
            (a.queue_ms, 3),
            (a.lookup_ms, 5),
            (a.judge_ms, 17),
            (a.verdict_delivery_ms, 2),
            (a.verdict_to_write_ms, 7),
            (a.request_to_write_ms, 34),
            (a.acceptance_ms, 11),
        ] {
            assert_eq!((duration.count, duration.p95), (1, Some(expected)));
        }
    }

    #[test]
    fn missing_or_reversed_stages_do_not_turn_into_instant_answers() {
        let start = Instant::now();
        let mut r = Review::default();
        r.mark(
            ReviewStage::LookupFinished,
            start + Duration::from_millis(3),
        );
        r.mark(ReviewStage::VerdictReady, start + Duration::from_millis(1));
        assert_eq!(r.timing(ApprovalState::Withdrawn, None, start), None);
        let disabled = Health::default();
        disabled.review_started("a", ApprovalMode::Auto, start);
        disabled.review_stage("a", ReviewStage::LookupStarted, start);
        assert!(!disabled.enabled());
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn a_closing_event_only_describes_a_withdrawal() {
        let now = Instant::now();
        let review = Review::default();
        let event = Some(WithdrawalEvent::OtherDialog);
        let close = review.timing(ApprovalState::Withdrawn, event, now).unwrap();
        assert_eq!(close.withdrawn_on, event);
        assert_eq!(close.withdrawn_ms, None);
        for state in [
            ApprovalState::Reviewing,
            ApprovalState::Escalated,
            ApprovalState::Approved,
            ApprovalState::Answered,
        ] {
            assert_eq!(review.timing(state, event, now), None);
        }
    }

    #[test]
    fn a_persons_wait_is_separate_from_automatic_review_latency() {
        let start = Instant::now();
        let mut review = Review {
            mode: Some(ReviewMode::Auto),
            ..Review::default()
        };
        review.sample(ApprovalState::Reviewing, None, start);
        review.cause = Some(ReviewCause::JudgeUnavailable);
        review.sample(
            ApprovalState::Escalated,
            None,
            start + Duration::from_millis(20),
        );
        let done = review.sample(
            ApprovalState::Answered,
            None,
            start + Duration::from_millis(820),
        );
        assert!(matches!(
            done,
            Sample::Approval {
                outcome: ReviewOutcome::Answered,
                cause: Some(ReviewCause::JudgeUnavailable),
                reached_person: true,
                review_ms: Some(20),
                person_ms: Some(800),
                ..
            }
        ));
    }
}
