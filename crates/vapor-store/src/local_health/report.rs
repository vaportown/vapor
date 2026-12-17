// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::observations::*;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Default, Serialize)]
pub struct Fraction {
    pub numerator: u64,
    pub denominator: u64,
    pub percent: Option<f64>,
}

impl Fraction {
    fn of(numerator: u64, denominator: u64) -> Self {
        Self {
            numerator,
            denominator,
            percent: (denominator > 0).then(|| 100.0 * numerator as f64 / denominator as f64),
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Distribution {
    pub count: usize,
    pub min: Option<u64>,
    pub mean: Option<f64>,
    pub p50: Option<u64>,
    pub p95: Option<u64>,
    pub max: Option<u64>,
}

impl Distribution {
    fn summarize(mut values: Vec<u64>) -> Self {
        let count = values.len();
        if count == 0 {
            return Self::default();
        }
        values.sort_unstable();
        let rank = |percent: usize| values[(count * percent).div_ceil(100) - 1];
        let sum: u128 = values.iter().map(|&x| u128::from(x)).sum();
        Self {
            count,
            min: values.first().copied(),
            mean: Some(sum as f64 / count as f64),
            p50: Some(rank(50)),
            p95: Some(rank(95)),
            max: values.last().copied(),
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Accounts {
    pub verified: u64,
    pub refused: u64,
    pub unconfirmed: u64,
    pub failed: u64,
    pub wrong_account: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_stage_on_failure: Option<AccountFailureStages>,
    pub failure: Fraction,
    pub verified_ms: Distribution,
    pub failed_ms: Distribution,
    pub check_ms: Distribution,
    pub authentication_ms: Distribution,
    pub verification_ms: Distribution,
}

/// Last measured stage for each failed or incorrect sign-in. Saving the
/// change can fail after verification, so a stage cannot establish cause.
#[derive(Debug, Default, Serialize)]
pub struct AccountFailureStages {
    pub check: u64,
    pub authentication: u64,
    pub verification: u64,
    pub unmeasured: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct Switches {
    pub continued: u64,
    pub failed: u64,
    pub exhausted: u64,
    pub withdrawn: u64,
    pub unconfirmed: u64,
    pub failure: Fraction,
    pub continued_ms: Distribution,
    pub failed_ms: Distribution,
    pub selection_ms: Distribution,
    pub preparation_ms: Distribution,
    pub admission_ms: Distribution,
    pub attempts: Distribution,
    pub startup_retries: u64,
    pub continued_after_startup_retry: u64,
    pub original_exits: u64,
    pub continued_after_original_exit: u64,
    pub stopped_on_rewrite: u64,
}

/// The last stage observed for a withdrawal. A missing measurement
/// cannot say why a request left the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawalStage {
    BeforeLookup,
    InReview,
    AfterVerdict,
    AfterWrite,
    AfterHandoff,
    Unmeasured,
}

impl WithdrawalStage {
    // spec[impl health.review.outcomes]
    fn observed(timing: Option<ReviewTiming>, reached_person: bool) -> Self {
        if reached_person {
            return Self::AfterHandoff;
        }
        let Some(t) = timing else {
            return Self::Unmeasured;
        };
        if t.request_to_write_ms.is_some() || t.verdict_to_write_ms.is_some() {
            Self::AfterWrite
        } else if t.judge_ms.is_some() || t.verdict_delivery_ms.is_some() {
            Self::AfterVerdict
        } else if t.lookup_ms.is_some() || t.queue_ms.is_some() {
            Self::InReview
        } else if t.withdrawn_ms.is_some() {
            Self::BeforeLookup
        } else {
            Self::Unmeasured
        }
    }
}

/// Only an Auto decision with a known outcome can establish eligibility.
/// Ambiguous screens, fixed rules and voluntary takeovers are separate counts.
// spec[impl health.review.outcomes] spec[impl health.sample.evidence]
#[derive(Debug, Default, Serialize)]
pub struct TechnicalHandoffs {
    pub numerator: u64,
    pub denominator: u64,
    pub per_thousand: Option<f64>,
}

impl TechnicalHandoffs {
    fn observe(
        &mut self,
        outcome: ReviewOutcome,
        reached_person: bool,
        cause: Option<ReviewCause>,
    ) {
        match (outcome, reached_person, cause) {
            (ReviewOutcome::Reviewing, ..) => return,
            (_, true, Some(reason)) if reason.technical() => self.numerator += 1,
            (_, true, Some(ReviewCause::JudgeAsked)) | (ReviewOutcome::Approved, false, None) => {}
            _ => return,
        }
        self.denominator += 1;
        self.per_thousand = Some(1_000.0 * self.numerator as f64 / self.denominator as f64);
    }
}

#[derive(Debug, Default, Serialize)]
pub struct TerminalAnswers {
    pub accepted: u64,
    pub left_standing: u64,
    pub unconfirmed: u64,
}

/// Only the first process on a request contributes. A fallback cannot erase
/// a slow start. These spans overlap the overall time spent with the judge.
#[derive(Debug, Default, Serialize)]
pub struct ReviewerStarts {
    pub standby: u64,
    pub starting: u64,
    pub failed: u64,
    pub started: u64,
    pub spawn_ms: Distribution,
    pub first_output_ms: Distribution,
}

#[derive(Debug, Default, Serialize)]
pub struct Approvals {
    pub sources: std::collections::BTreeMap<ReviewSource, u64>,
    /// Count turns with positive evidence only. Absent events cannot prove
    /// there was no native review, or that Codex approved a request.
    pub codex_review_turns: Option<u64>,
    pub terminal_answers: TerminalAnswers,
    pub reviewer_starts: ReviewerStarts,
    pub auto: u64,
    pub review: u64,
    pub off: u64,
    pub reviewing: u64,
    pub approved: u64,
    pub waiting: u64,
    pub answered: u64,
    pub declined: u64,
    pub withdrawn: u64,
    pub withdrawn_at: std::collections::BTreeMap<WithdrawalStage, u64>,
    pub withdrawn_on: std::collections::BTreeMap<WithdrawalEvent, u64>,
    pub failed: u64,
    pub reached_person: u64,
    pub causes: std::collections::BTreeMap<ReviewCause, u64>,
    pub unreadable_by_reason: std::collections::BTreeMap<UnreadableReason, u64>,
    pub autonomy: Fraction,
    pub intervention: Fraction,
    pub technical_handoffs: TechnicalHandoffs,
    pub withdrawal: Fraction,
    pub oldest_review_age_secs: Option<u64>,
    pub oldest_wait_age_secs: Option<u64>,
    pub untimed: u64,
    pub answer_expired: u64,
    pub queue_ms: Distribution,
    pub lookup_ms: Distribution,
    pub judge_ms: Distribution,
    pub verdict_delivery_ms: Distribution,
    pub verdict_to_write_ms: Distribution,
    pub request_to_write_ms: Distribution,
    pub acceptance_ms: Distribution,
    pub withdrawn_ms: Distribution,
    pub technical_failure: Fraction,
    pub review_ms: Distribution,
    pub auto_review_ms: Distribution,
    pub person_ms: Distribution,
}

#[derive(Debug, Default, Serialize)]
pub struct Dispatches {
    pub attached: u64,
    pub output: u64,
    pub rejected: u64,
    pub failed: u64,
    pub unconfirmed: u64,
    pub failure: Fraction,
    pub admission_ms: Distribution,
    pub pane_ms: Distribution,
    pub wrapper_ms: Distribution,
    pub client_to_host_ms: Distribution,
    pub submit_to_output_lower_ms: Distribution,
    pub submit_to_output_upper_ms: Distribution,
    pub first_model_output_lower_ms: Distribution,
    pub first_model_output_upper_ms: Distribution,
}

#[derive(Debug, Default, Serialize)]
pub struct Work {
    pub tool_ms: u64,
    pub model_ms: u64,
    pub unknown_ms: u64,
    pub tool_share: Fraction,
    pub model_share: Fraction,
}

#[derive(Debug, Default, Serialize)]
pub struct Output {
    pub first_token_ms: Distribution,
    pub effective_api_tokens_per_second: Distribution,
    pub tokens_per_second: Distribution,
    pub output_tokens: u64,
    pub generation_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_turns: Option<CodexTurns>,
    pub unusable: u64,
}

/// Only completed Codex turns with both timed messages and paired tools.
/// The four durations partition those turns, including gaps and waits.
#[derive(Debug, Default, Serialize)]
pub struct CodexTurns {
    pub count: usize,
    pub tool_only_ms: u64,
    pub message_only_ms: u64,
    pub overlap_ms: u64,
    pub other_ms: u64,
}

impl Output {
    fn account_turn(&mut self, clock: TurnClock, message_ms: u64) {
        let TurnClock {
            tool_ms,
            overlap_ms,
            turn_ms,
        } = clock;
        if tool_ms == 0 || overlap_ms > tool_ms.min(message_ms) {
            return;
        }
        let tool_only = tool_ms - overlap_ms;
        let Some(other) = turn_ms
            .checked_sub(message_ms)
            .and_then(|rest| rest.checked_sub(tool_only))
        else {
            return;
        };
        let turns = self.codex_turns.get_or_insert_default();
        turns.count += 1;
        turns.tool_only_ms = turns.tool_only_ms.saturating_add(tool_only);
        turns.message_only_ms = turns
            .message_only_ms
            .saturating_add(message_ms - overlap_ms);
        turns.overlap_ms = turns.overlap_ms.saturating_add(overlap_ms);
        turns.other_ms = turns.other_ms.saturating_add(other);
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Fuel {
    pub user_microfuel: u64,
    pub system_microfuel: u64,
    pub unknown_microfuel: u64,
    pub system_share_of_classified: Fraction,
    pub coverage: Fraction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratios_unavailable: Option<FuelGap>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FuelGap {
    DifferentSessionIds,
    MissionWorkUntagged,
}

// spec[impl health.sample.evidence]
/// One row per recovery attempt, including retries. A closed question
/// means the panel disappeared. It does not imply an answer or approval.
#[derive(Debug, Default, Serialize)]
pub struct RecoverySummary {
    pub attempts: u64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub detected_by: BTreeMap<LimitSignal, u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub saved: BTreeMap<SavedContext, u64>,
    pub retried: u64,
    pub recovered_after_retry: u64,
    pub confirmed_late: u64,
    pub outcomes: BTreeMap<RecoveryOutcome, u64>,
    pub problem: Fraction,
    pub confirmed_ms: Distribution,
}

impl RecoverySummary {
    pub fn count(&self, outcome: RecoveryOutcome) -> u64 {
        self.outcomes.get(&outcome).copied().unwrap_or(0)
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Window {
    pub build: String,
    pub observations: usize,
    pub oldest_at_secs: Option<u64>,
    pub newest_at_secs: Option<u64>,
    pub switches: Switches,
    pub recovery: BTreeMap<RecoveryKind, RecoverySummary>,
    pub account_changes: Accounts,
    pub approvals: Approvals,
    pub dispatches: Dispatches,
    pub work: Work,
    pub output: Output,
    pub fuel: Fuel,
}

#[derive(Default)]
struct Series {
    recovery: BTreeMap<RecoveryKind, Vec<u64>>,
    verified: Vec<u64>,
    account_failed: Vec<u64>,
    check: Vec<u64>,
    authentication: Vec<u64>,
    verification: Vec<u64>,
    first_token: Vec<u64>,
    api: Vec<u64>,
    continued: Vec<u64>,
    failed: Vec<u64>,
    selection: Vec<u64>,
    preparation: Vec<u64>,
    admission: Vec<u64>,
    attempts: Vec<u64>,
    review: Vec<u64>,
    automatic_review: Vec<u64>,
    queue_ms: Vec<u64>,
    lookup_ms: Vec<u64>,
    judge_ms: Vec<u64>,
    spawn_ms: Vec<u64>,
    first_output_ms: Vec<u64>,
    verdict_delivery_ms: Vec<u64>,
    verdict_to_write_ms: Vec<u64>,
    request_to_write_ms: Vec<u64>,
    acceptance_ms: Vec<u64>,
    withdrawn_ms: Vec<u64>,
    person: Vec<u64>,
    admission_dispatch: Vec<u64>,
    pane: Vec<u64>,
    wrapper: Vec<u64>,
    client_to_host: Vec<u64>,
    submit_to_output_lower: Vec<u64>,
    submit_to_output_upper: Vec<u64>,
    first_output_lower: Vec<u64>,
    first_output_upper: Vec<u64>,
    tokens: Vec<u64>,
    automatic: u64,
    interrupted: u64,
    closed_auto: u64,
    withdrawn_auto: u64,
    attempted: u64,
}

fn rate(tokens: u64, time_ms: u64) -> Option<u64> {
    if tokens == 0 || time_ms == 0 {
        return None;
    }
    let value = (u128::from(tokens) * 1000 + u128::from(time_ms / 2)) / u128::from(time_ms);
    u64::try_from(value).ok()
}

impl Window {
    pub(super) fn from_rows(build: &str, rows: impl Iterator<Item = (u64, Sample)>) -> Self {
        Self::at(build, rows, 0, Scope::default())
    }

    pub(super) fn at(
        build: &str,
        rows: impl Iterator<Item = (u64, Sample)>,
        at_secs: u64,
        scope: Scope<'_>,
    ) -> Self {
        let mut window = Self {
            build: build.into(),
            ..Self::default()
        };
        let mut series = Series::default();
        for (time, sample) in rows {
            window.oldest_at_secs = Some(window.oldest_at_secs.unwrap_or(time).min(time));
            window.newest_at_secs = Some(window.newest_at_secs.unwrap_or(time).max(time));
            window.observations += 1;
            window.observe(sample, &mut series, at_secs.saturating_sub(time));
        }
        window.finish(series, scope);
        window
    }

    fn observe(&mut self, sample: Sample, series: &mut Series, age_secs: u64) {
        match sample {
            Sample::AccountChange {
                outcome,
                elapsed_ms,
                check_ms,
                authentication_ms,
                verification_ms,
            } => {
                let account = &mut self.account_changes;
                match outcome {
                    AccountOutcome::Verified => {
                        account.verified += 1;
                        series.verified.push(elapsed_ms);
                    }
                    // spec[impl health.lifecycle.stages]
                    AccountOutcome::Failed | AccountOutcome::WrongAccount => {
                        if outcome == AccountOutcome::WrongAccount {
                            account.wrong_account += 1;
                        } else {
                            account.failed += 1;
                        }
                        series.account_failed.push(elapsed_ms);
                        let stages = account.last_stage_on_failure.get_or_insert_default();
                        match (check_ms, authentication_ms, verification_ms) {
                            (_, _, Some(_)) => stages.verification += 1,
                            (_, Some(_), _) => stages.authentication += 1,
                            (Some(_), _, _) => stages.check += 1,
                            _ => stages.unmeasured += 1,
                        }
                    }
                    AccountOutcome::Refused => account.refused += 1,
                    AccountOutcome::Unconfirmed => account.unconfirmed += 1,
                }
                series.check.extend(check_ms);
                series.authentication.extend(authentication_ms);
                series.verification.extend(verification_ms);
            }
            Sample::ClientTurn {
                codex_review,
                first_token_ms,
                api_ms,
                output_tokens,
                ..
            } => {
                if codex_review {
                    *self.approvals.codex_review_turns.get_or_insert(0) += 1;
                }
                series.first_token.extend(first_token_ms);
                if let Some(rate) = output_tokens
                    .zip(api_ms)
                    .and_then(|(tokens, time)| rate(tokens, time))
                {
                    series.api.push(rate);
                }
            }
            Sample::Switch {
                outcome,
                elapsed_ms,
                selection_ms,
                preparation_ms,
                admission_ms,
                attempts,
                details,
            } => {
                let switches = &mut self.switches;
                match details.original {
                    Some(OriginalChange::FailedAtLimit) => {
                        switches.original_exits += 1;
                        switches.continued_after_original_exit +=
                            u64::from(outcome == SwitchOutcome::Continued);
                    }
                    Some(OriginalChange::Rewritten) => switches.stopped_on_rewrite += 1,
                    None => {}
                }
                if details.startup_retry {
                    switches.startup_retries += 1;
                    if outcome == SwitchOutcome::Continued {
                        switches.continued_after_startup_retry += 1;
                    }
                }
                match outcome {
                    SwitchOutcome::Continued => {
                        switches.continued += 1;
                        series.continued.push(elapsed_ms);
                    }
                    SwitchOutcome::Failed => {
                        switches.failed += 1;
                        series.failed.push(elapsed_ms);
                    }
                    SwitchOutcome::Withdrawn => switches.withdrawn += 1,
                    SwitchOutcome::Exhausted => switches.exhausted += 1,
                    SwitchOutcome::Unconfirmed => switches.unconfirmed += 1,
                }
                series.selection.extend(selection_ms);
                series.preparation.extend(preparation_ms);
                series.admission.extend(admission_ms);
                series.attempts.push(attempts);
            }
            Sample::Approval {
                outcome,
                mode,
                reached_person,
                cause,
                review_ms,
                person_ms,
                timing,
            } => {
                let approvals = &mut self.approvals;
                let details = timing.map(|t| t.details).unwrap_or_default();
                *approvals.sources.entry(details.source).or_default() += 1;
                if let Some(startup) = details.startup {
                    use vapor_proto::session_approval::ReviewerStartup;
                    let starts = &mut approvals.reviewer_starts;
                    match startup {
                        ReviewerStartup::Standby => starts.standby += 1,
                        ReviewerStartup::Starting => starts.starting += 1,
                        ReviewerStartup::Failed { spawn_ms } => {
                            starts.failed += 1;
                            series.spawn_ms.push(spawn_ms);
                        }
                        ReviewerStartup::Started {
                            spawn_ms,
                            first_output_ms,
                        } => {
                            starts.started += 1;
                            series.spawn_ms.push(spawn_ms);
                            series.first_output_ms.extend(first_output_ms);
                        }
                    }
                }
                match mode {
                    ReviewMode::Auto => {
                        approvals.auto += 1;
                        approvals
                            .technical_handoffs
                            .observe(outcome, reached_person, cause);
                        if let Some(withdrawn) = outcome.withdrawal() {
                            series.closed_auto += 1;
                            series.withdrawn_auto += u64::from(withdrawn);
                        }
                        match outcome.intervention(reached_person) {
                            Some(true) => series.interrupted += 1,
                            Some(false) => {
                                series.automatic += 1;
                                series.automatic_review.extend(review_ms);
                            }
                            None => {}
                        }
                    }
                    ReviewMode::Review => approvals.review += 1,
                    ReviewMode::Off => approvals.off += 1,
                }
                approvals.reached_person += u64::from(reached_person);
                if reached_person && let Some(why) = cause {
                    *approvals.causes.entry(why).or_default() += 1;
                    if why == ReviewCause::Unreadable {
                        let reason = timing
                            .and_then(|t| t.unreadable_reason)
                            .unwrap_or(UnreadableReason::Unmeasured);
                        *approvals.unreadable_by_reason.entry(reason).or_default() += 1;
                    }
                }
                if let Some(failure) = outcome.technical_failure(mode, cause) {
                    series.attempted += 1;
                    approvals.failed += u64::from(failure);
                }
                match outcome {
                    ReviewOutcome::Reviewing => approvals.reviewing += 1,
                    ReviewOutcome::Approved => approvals.approved += 1,
                    ReviewOutcome::Escalated => approvals.waiting += 1,
                    ReviewOutcome::Answered => approvals.answered += 1,
                    ReviewOutcome::Declined => approvals.declined += 1,
                    ReviewOutcome::Withdrawn => {
                        approvals.withdrawn += 1;
                        let stage = WithdrawalStage::observed(timing, reached_person);
                        *approvals.withdrawn_at.entry(stage).or_default() += 1;
                        let event = timing
                            .and_then(|t| t.withdrawn_on)
                            .unwrap_or(WithdrawalEvent::Unmeasured);
                        *approvals.withdrawn_on.entry(event).or_default() += 1;
                    }
                    ReviewOutcome::Failed => {}
                }
                // The row time advances on escalation, so each open clock
                // measures the age of the last observed state.
                let oldest = match outcome {
                    ReviewOutcome::Reviewing => Some(&mut approvals.oldest_review_age_secs),
                    ReviewOutcome::Escalated => Some(&mut approvals.oldest_wait_age_secs),
                    _ => None,
                };
                if let Some(age) = oldest {
                    *age = Some(age.unwrap_or_default().max(age_secs));
                }
                approvals.untimed += u64::from(review_ms.is_none());
                if let Some(timing) = timing {
                    // spec[impl health.review.outcomes]
                    if timing.request_to_write_ms.is_some() || timing.verdict_to_write_ms.is_some()
                    {
                        match (outcome, cause) {
                            (ReviewOutcome::Approved, _)
                                if timing.acceptance_ms.is_some() && !reached_person =>
                            {
                                approvals.terminal_answers.accepted += 1
                            }
                            (_, Some(ReviewCause::ClientIgnored)) => {
                                approvals.terminal_answers.left_standing += 1
                            }
                            _ => approvals.terminal_answers.unconfirmed += 1,
                        }
                    }
                    approvals.answer_expired += u64::from(timing.answer_expired);
                    series.queue_ms.extend(timing.queue_ms);
                    series.lookup_ms.extend(timing.lookup_ms);
                    series.judge_ms.extend(timing.judge_ms);
                    series
                        .verdict_delivery_ms
                        .extend(timing.verdict_delivery_ms);
                    series
                        .verdict_to_write_ms
                        .extend(timing.verdict_to_write_ms);
                    series
                        .request_to_write_ms
                        .extend(timing.request_to_write_ms);
                    series.acceptance_ms.extend(timing.acceptance_ms);
                    series.withdrawn_ms.extend(timing.withdrawn_ms);
                }
                series.review.extend(review_ms);
                series.person.extend(person_ms);
            }
            Sample::Dispatch {
                outcome,
                admission_ms,
                pane_ms,
                wrapper_ms,
                first_model_output_ms,
                client_to_host_ms,
                ..
            } => {
                let dispatches = &mut self.dispatches;
                match outcome {
                    DispatchOutcome::Rejected => dispatches.rejected += 1,
                    DispatchOutcome::Failed => dispatches.failed += 1,
                    DispatchOutcome::Unconfirmed => dispatches.unconfirmed += 1,
                    DispatchOutcome::Attached => dispatches.attached += 1,
                    DispatchOutcome::Output => dispatches.output += 1,
                }
                series.admission_dispatch.extend(admission_ms);
                series.pane.extend(pane_ms);
                series.wrapper.extend(wrapper_ms);
                series.client_to_host.extend(client_to_host_ms);
                if let Some(bounds) = first_model_output_ms {
                    if let Some(delta) = client_to_host_ms
                        && let Some(upper) = delta.checked_add(bounds.upper)
                        && let Some(lower) = delta.checked_add(bounds.lower)
                    {
                        series.submit_to_output_lower.push(lower);
                        series.submit_to_output_upper.push(upper);
                    }
                    series.first_output_lower.push(bounds.lower);
                    series.first_output_upper.push(bounds.upper);
                }
            }
            Sample::Recovery(row) => {
                let record = self.recovery.entry(row.kind).or_default();
                record.attempts += 1;
                match row.evidence {
                    Some(RecoveryEvidence::Limit(signal)) => {
                        *record.detected_by.entry(signal).or_default() += 1
                    }
                    Some(RecoveryEvidence::Handoff(context)) => {
                        *record.saved.entry(context).or_default() += 1
                    }
                    None => {}
                }
                record.retried += u64::from(row.retried);
                *record.outcomes.entry(row.outcome).or_default() += 1;
                if let Some(problem) = row.outcome.problem() {
                    record.problem.denominator += 1;
                    record.problem.numerator += u64::from(problem);
                    if !problem {
                        record.confirmed_late += u64::from(row.confirmed_late);
                        record.recovered_after_retry += u64::from(row.retried);
                        series
                            .recovery
                            .entry(row.kind)
                            .or_default()
                            .push(row.elapsed_ms);
                    }
                }
            }
            Sample::Work {
                tool_ms,
                model_ms,
                unknown_ms,
            } => {
                let work = &mut self.work;
                work.tool_ms = work.tool_ms.saturating_add(tool_ms);
                work.model_ms = work.model_ms.saturating_add(model_ms);
                work.unknown_ms = work.unknown_ms.saturating_add(unknown_ms);
            }
            Sample::Generation {
                output_tokens,
                generation_ms,
                clock,
            } => {
                let output = &mut self.output;
                let Some(per_second) = rate(output_tokens, generation_ms) else {
                    output.unusable += 1;
                    return;
                };
                series.tokens.push(per_second);
                output.output_tokens = output.output_tokens.saturating_add(output_tokens);
                output.generation_ms = output.generation_ms.saturating_add(generation_ms);
                if let Some(measured) = clock {
                    output.account_turn(measured, generation_ms);
                }
            }
            Sample::Fuel { purpose, microfuel } => {
                let total = match purpose {
                    Purpose::User => &mut self.fuel.user_microfuel,
                    Purpose::System => &mut self.fuel.system_microfuel,
                    Purpose::Unknown => &mut self.fuel.unknown_microfuel,
                };
                *total = total.saturating_add(microfuel);
            }
        }
    }

    fn finish(&mut self, mut series: Series, scope: Scope<'_>) {
        for (kind, record) in &mut self.recovery {
            record.problem = Fraction::of(record.problem.numerator, record.problem.denominator);
            record.confirmed_ms =
                Distribution::summarize(series.recovery.remove(kind).unwrap_or_default());
        }
        let acc = &mut self.account_changes;
        let failure = acc.failed + acc.wrong_account;
        acc.failure = Fraction::of(failure, acc.verified + failure);
        acc.verified_ms = Distribution::summarize(series.verified);
        acc.failed_ms = Distribution::summarize(series.account_failed);
        acc.check_ms = Distribution::summarize(series.check);
        acc.authentication_ms = Distribution::summarize(series.authentication);
        acc.verification_ms = Distribution::summarize(series.verification);
        self.output.first_token_ms = Distribution::summarize(series.first_token);
        self.output.effective_api_tokens_per_second = Distribution::summarize(series.api);
        let s = &mut self.switches;
        s.failure = Fraction::of(s.failed, s.failed + s.continued);
        s.continued_ms = Distribution::summarize(series.continued);
        s.failed_ms = Distribution::summarize(series.failed);
        s.selection_ms = Distribution::summarize(series.selection);
        s.preparation_ms = Distribution::summarize(series.preparation);
        s.admission_ms = Distribution::summarize(series.admission);
        s.attempts = Distribution::summarize(series.attempts);
        let a = &mut self.approvals;
        let decided = series.automatic + series.interrupted;
        a.autonomy = Fraction::of(series.automatic, decided);
        a.intervention = Fraction::of(series.interrupted, decided);
        a.withdrawal = Fraction::of(series.withdrawn_auto, series.closed_auto);
        a.queue_ms = Distribution::summarize(series.queue_ms);
        a.lookup_ms = Distribution::summarize(series.lookup_ms);
        a.judge_ms = Distribution::summarize(series.judge_ms);
        a.reviewer_starts.spawn_ms = Distribution::summarize(series.spawn_ms);
        a.reviewer_starts.first_output_ms = Distribution::summarize(series.first_output_ms);
        a.verdict_delivery_ms = Distribution::summarize(series.verdict_delivery_ms);
        a.verdict_to_write_ms = Distribution::summarize(series.verdict_to_write_ms);
        a.request_to_write_ms = Distribution::summarize(series.request_to_write_ms);
        a.acceptance_ms = Distribution::summarize(series.acceptance_ms);
        a.withdrawn_ms = Distribution::summarize(series.withdrawn_ms);
        a.technical_failure = Fraction::of(a.failed, series.attempted);
        a.review_ms = Distribution::summarize(series.review);
        a.auto_review_ms = Distribution::summarize(series.automatic_review);
        a.person_ms = Distribution::summarize(series.person);
        let d = &mut self.dispatches;
        if scope.covers_dispatch_failures() {
            d.failure = Fraction::of(d.failed, d.attached + d.output + d.failed);
        }
        d.admission_ms = Distribution::summarize(series.admission_dispatch);
        d.pane_ms = Distribution::summarize(series.pane);
        d.wrapper_ms = Distribution::summarize(series.wrapper);
        d.client_to_host_ms = Distribution::summarize(series.client_to_host);
        d.submit_to_output_lower_ms = Distribution::summarize(series.submit_to_output_lower);
        d.submit_to_output_upper_ms = Distribution::summarize(series.submit_to_output_upper);
        d.first_model_output_lower_ms = Distribution::summarize(series.first_output_lower);
        d.first_model_output_upper_ms = Distribution::summarize(series.first_output_upper);
        let w = &mut self.work;
        let work = w
            .tool_ms
            .saturating_add(w.model_ms)
            .saturating_add(w.unknown_ms);
        w.tool_share = Fraction::of(w.tool_ms, work);
        w.model_share = Fraction::of(w.model_ms, work);
        self.output.tokens_per_second = Distribution::summarize(series.tokens);
        let f = &mut self.fuel;
        let classified = f.user_microfuel.saturating_add(f.system_microfuel);
        let total = classified.saturating_add(f.unknown_microfuel);
        // spec[impl health.fuel.purpose]
        // Only the Mission ID can select both settlement and summary charges.
        if total > 0 && scope.session.is_some() {
            f.ratios_unavailable = Some(FuelGap::DifferentSessionIds);
        } else if total > 0
            && (scope.harness.is_some() || scope.model.is_some() || scope.client.is_some())
        {
            f.ratios_unavailable = Some(FuelGap::MissionWorkUntagged);
        } else {
            f.system_share_of_classified = Fraction::of(f.system_microfuel, classified);
            f.coverage = Fraction::of(classified, total);
        }
    }
}
