// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local snapshot. Reading it never attaches a daemon, changes a route,
//! runs a client, or authorizes a paid task.

mod native;
pub(crate) use native::NativeTiming;

use serde::Serialize;
use std::fmt::Write;
use vapor_os::host_health::HostHealth;
use vapor_store::local_health::{
    Comparison, Development, Distribution, Fraction, Interval, LimitSignal, Metric, RecoveryKind,
    RecoveryOutcome, Report, ReviewCause, SavedContext, Scope, Signal, UnreadableReason,
    WithdrawalEvent, WithdrawalStage, Work,
};

const USAGE: &str = "usage: vapor health [--json] [--session ID] [--mission ID] [--harness ID] [--model ID] [--client VERSION] | development on|off";

/// Start at the local client's submission boundary. No timing field
/// enters the HTTP request. The host and client share one private store.
pub(crate) struct Submission {
    permit: vapor_store::local_health::Permit,
    start: std::time::Instant,
    submitted_ms: u64,
}

fn wall_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

impl Submission {
    pub(crate) async fn begin() -> Option<Self> {
        let start = std::time::Instant::now();
        let submitted_ms = wall_ms()?;
        let permit = tokio::task::spawn_blocking(|| Development::local()?.permit())
            .await
            .ok()??;
        Some(Self {
            permit,
            start,
            submitted_ms,
        })
    }

    pub(crate) async fn confirmed(self, task: &str) {
        // Reject crossed clocks instead of attributing their skew to the
        // network. The resulting observation never changes the launch.
        if let Some(wall) = wall_ms().and_then(|now| now.checked_sub(self.submitted_ms))
            && u128::from(wall).abs_diff(self.start.elapsed().as_millis()) <= 25
        {
            let id = task.to_owned();
            let _ = tokio::task::spawn_blocking(move || {
                self.permit.record_submission(&id, self.submitted_ms);
            })
            .await;
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Filters {
    json: bool,
    session: Option<String>,
    mission: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    client: Option<String>,
}

impl Filters {
    fn scope(&self) -> Scope<'_> {
        Scope {
            session: self.session.as_deref(),
            mission: self.mission.as_deref(),
            harness: self.harness.as_deref(),
            model: self.model.as_deref(),
            client: self.client.as_deref(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Development(bool),
    Show(Filters),
}

impl Request {
    pub(crate) fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut filters = Filters::default();
        while let Some(flag) = args.next() {
            let slot = match flag.as_str() {
                "development" if filters == Filters::default() => {
                    return match (args.next().as_deref(), args.next()) {
                        (Some("on"), None) => Ok(Self::Development(true)),
                        (Some("off"), None) => Ok(Self::Development(false)),
                        _ => Err(USAGE.into()),
                    };
                }
                "--json" if !filters.json => {
                    filters.json = true;
                    continue;
                }
                "--session" => &mut filters.session,
                "--mission" => &mut filters.mission,
                "--harness" => &mut filters.harness,
                "--model" => &mut filters.model,
                "--client" => &mut filters.client,
                _ => return Err(USAGE.into()),
            };
            if slot.is_some() {
                return Err(USAGE.into());
            }
            let value = args
                .next()
                .filter(|s| !s.trim().is_empty() && !s.starts_with('-') && s.len() <= 512)
                .ok_or(USAGE)?;
            *slot = Some(value);
        }
        Ok(Self::Show(filters))
    }

    pub(crate) fn run(self) -> Result<i32, String> {
        let health = Development::local().ok_or("Cannot find the local Vapor state folder")?;
        match self {
            Self::Development(enabled) => {
                // spec[impl health.development.local]
                crate::client::require_person_context("Changing Health capture").map_err(|reason| {
                    format!("{reason}. In Vapor for Mac, look for local measurements under Settings > General. You can also use a terminal outside a Vapor session.")
                })?;
                health.configure(enabled)?;
                if enabled {
                    println!(
                        "Development measurements are on. Vapor measures approvals in new sessions and keeps up to 8,192 observations on this machine for seven days."
                    );
                } else {
                    println!(
                        "Development measurements are off. Vapor cleared the local observation history."
                    );
                }
            }
            Self::Show(filters) => {
                let snapshot = Snapshot {
                    version: 1,
                    host: vapor_os::host_health::sample(),
                    development: health.report(filters.scope())?,
                };
                if filters.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&snapshot)
                            .map_err(|_| "Cannot encode local Health")?
                    );
                } else {
                    print!("{}", snapshot.text());
                }
            }
        }
        Ok(0)
    }
}

#[derive(Serialize)]
struct Snapshot {
    version: u8,
    host: Option<HostHealth>,
    #[serde(serialize_with = "serialize_development")]
    development: Report,
}

// spec[impl health.sample.evidence] spec[impl health.session.work]
#[derive(Serialize)]
struct ScreenLabelCoverage {
    classified_share: Fraction,
    tool_label_range_ms: Option<Interval>,
    thinking_label_range_ms: Option<Interval>,
}

fn label_coverage(work: &Work) -> Option<ScreenLabelCoverage> {
    let classified = work.tool_ms.checked_add(work.model_ms)?;
    let observed = classified.checked_add(work.unknown_ms)?;
    // Each upper bound assigns the same unclassified time to one label.
    // Keep the ranges separate from the native call and message clocks.
    let range = |ms: u64| {
        (observed > 0).then_some(Interval {
            lower: ms,
            upper: ms + work.unknown_ms,
        })
    };
    Some(ScreenLabelCoverage {
        classified_share: Fraction {
            numerator: classified,
            denominator: observed,
            percent: (observed > 0).then(|| 100.0 * classified as f64 / observed as f64),
        },
        tool_label_range_ms: range(work.tool_ms),
        thinking_label_range_ms: range(work.model_ms),
    })
}

// Keep the version 1 report intact for consumers of the stored measures.
fn serialize_development<S: serde::Serializer>(
    report: &Report,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if !report.enabled {
        return report.serialize(serializer);
    }
    #[derive(Serialize)]
    struct Windows {
        current: Option<ScreenLabelCoverage>,
        previous: Option<ScreenLabelCoverage>,
    }
    #[derive(Serialize)]
    struct View<'a> {
        #[serde(flatten)]
        report: &'a Report,
        screen_label_coverage: Windows,
    }
    View {
        report,
        screen_label_coverage: Windows {
            current: label_coverage(&report.current.work),
            previous: report
                .previous
                .as_ref()
                .and_then(|w| label_coverage(&w.work)),
        },
    }
    .serialize(serializer)
}

fn percent(value: &Fraction) -> String {
    value.percent.map_or_else(
        || "unavailable".to_owned(),
        |p| format!("{p:.1}% ({} of {})", value.numerator, value.denominator),
    )
}

fn elapsed(text: &mut String, title: &str, parts: &[(&str, u64)]) {
    let total = parts.iter().fold(0_u64, |n, &(_, t)| n.saturating_add(t));
    if total == 0 {
        return;
    }
    let _ = writeln!(text, "{title}  {total} ms");
    for &(name, ms) in parts {
        let share = 100.0 * ms as f64 / total as f64;
        let _ = writeln!(text, "  {name}  {ms} ms ({share:.1}%)");
    }
}

fn latency(value: &Distribution) -> String {
    match (value.p50, value.p95) {
        (Some(p50), Some(p95)) => {
            let unit = if value.count == 1 {
                "sample"
            } else {
                "samples"
            };
            format!("{p50} ms median, {p95} ms p95 ({} {unit})", value.count)
        }
        _ => "unavailable".to_owned(),
    }
}

fn bounded_latency(lower: &Distribution, upper: &Distribution) -> String {
    match (lower.p50, upper.p50, lower.p95, upper.p95) {
        (Some(a), Some(b), Some(c), Some(d))
            if lower.count > 0 && lower.count == upper.count && a <= b && c <= d =>
        {
            let unit = if lower.count == 1 {
                "sample"
            } else {
                "samples"
            };
            format!(
                "{a} to {b} ms median, {c} to {d} ms p95 ({} {unit})",
                lower.count
            )
        }
        _ => "unavailable".to_owned(),
    }
}

// spec[impl health.development.revisions]
fn approval_change(change: &Comparison) -> Option<String> {
    let (name, suffix) = match change.metric {
        Metric::AutoReviewIntervention => ("Handoffs in Auto", "%"),
        Metric::AutoReviewWithdrawal => ("Withdrawals in Auto", "%"),
        Metric::AutoReviewFailure => ("Review errors in Auto", "%"),
        Metric::AutoReviewLatency => ("Median approval time in Auto", " ms"),
        _ => return None,
    };
    Some(comparison_line(change, name, suffix))
}

fn recovery_change(change: &Comparison) -> Option<String> {
    let name = match change.metric {
        Metric::LimitCheckProblem => "Limit check problems",
        Metric::ResumeProblem => "Resume problems",
        Metric::RecapProblem => "Recap problems",
        Metric::TransientProblem => "Retry problems",
        Metric::FollowupProblem => "Follow-up problems",
        Metric::RecapReviewProblem => "Review problems after recap",
        _ => return None,
    };
    Some(comparison_line(change, name, "%"))
}

fn comparison_line(change: &Comparison, name: &str, suffix: &str) -> String {
    let n = change.per_build;
    let signal = match change.signal {
        Signal::TooFew => return format!("{name}  Too few matched samples ({n} per build)"),
        Signal::Overlap => "ranges overlap",
        Signal::Review => "review",
        Signal::Improved => "improved",
    };
    format!(
        "{name}  {:.1}{suffix} to {:.1}{suffix} ({n} matched per build, {signal})",
        change.previous, change.current
    )
}

// spec[impl health.sample.evidence]
fn recovery_text(text: &mut String, report: &Report) {
    if report.current.recovery.is_empty() {
        return;
    }
    let _ = writeln!(text, "Automatic recovery");
    for (kind, row) in &report.current.recovery {
        let label = match kind {
            RecoveryKind::LimitCheck => "Limit check",
            RecoveryKind::Resume => "Resume after switch",
            RecoveryKind::Recap => "Recap after switch",
            RecoveryKind::Transient => "Interrupted turn",
            RecoveryKind::Followup => "Follow-up",
            RecoveryKind::RecapReview => "Review after recap",
            RecoveryKind::Question => "Client questions",
        };
        let _ = write!(text, "  {label}  ");
        for (i, (outcome, count)) in row.outcomes.iter().enumerate() {
            let name = match outcome {
                RecoveryOutcome::Waiting => "waiting",
                RecoveryOutcome::Retrying => "retry in progress",
                RecoveryOutcome::Submitted => "submitted, awaiting confirmation",
                RecoveryOutcome::Verified => "verified",
                RecoveryOutcome::Started => "started",
                RecoveryOutcome::Done => "finished",
                RecoveryOutcome::NeedsPerson => "need you",
                RecoveryOutcome::Cleared => "cleared",
                RecoveryOutcome::Withdrawn => "withdrawn",
                RecoveryOutcome::Withheld => "withheld",
                RecoveryOutcome::AnswersTooLong => "held for long answers",
                RecoveryOutcome::Limited => "limited again",
                RecoveryOutcome::Capped => "at cap",
                RecoveryOutcome::Unconfirmed => "unconfirmed",
                RecoveryOutcome::Unavailable => "review unavailable",
                RecoveryOutcome::TimedOut => "timed out",
                RecoveryOutcome::Failed => "failed",
            };
            let sep = if i == 0 { "" } else { ", " };
            let _ = write!(text, "{sep}{count} {name}");
        }
        text.push('\n');
        if !row.detected_by.is_empty() {
            text.push_str("    First detected by  ");
            for (i, (signal, count)) in row.detected_by.iter().enumerate() {
                let name = match signal {
                    LimitSignal::Picker => "picker",
                    LimitSignal::Screen => "screen",
                    LimitSignal::Transcript => "transcript",
                };
                let sep = if i == 0 { "" } else { ", " };
                let _ = write!(text, "{sep}{name} {count}");
            }
            text.push('\n');
        }
        if !row.saved.is_empty() {
            text.push_str("    Saved in handoff  ");
            for (i, (saved, count)) in row.saved.iter().enumerate() {
                let name = match saved {
                    SavedContext::RequestAndAnswer => "request and answer",
                    SavedContext::RequestOnly => "request only",
                    SavedContext::AnswerOnly => "answer only",
                    SavedContext::Neither => "neither",
                };
                let sep = if i == 0 { "" } else { ", " };
                let _ = write!(text, "{sep}{name} {count}");
            }
            text.push('\n');
        }
        if row.confirmed_late > 0 {
            let _ = writeln!(text, "    Late confirmations  {}", row.confirmed_late);
        }
        if row.retried > 0 {
            let _ = writeln!(
                text,
                "    Confirmed after retry  {} of {}",
                row.recovered_after_retry, row.retried
            );
        }
        if row.problem.denominator > 0 {
            let _ = writeln!(
                text,
                "    Problems including unconfirmed attempts  {}",
                percent(&row.problem)
            );
        }
        if row.confirmed_ms.count > 0 {
            let _ = writeln!(
                text,
                "    Time to confirmation  {}",
                latency(&row.confirmed_ms)
            );
        }
    }
    for line in report.comparisons.iter().filter_map(recovery_change) {
        let _ = writeln!(text, "  {line}");
    }
}

impl Snapshot {
    fn text(&self) -> String {
        let mut text = String::new();
        let current = &self.development.current;
        let approvals = &current.approvals;
        let switches = &current.switches;
        let dispatches = &current.dispatches;
        let _ = writeln!(text, "Health  {}", current.build);
        for (label, count, age) in [
            (
                "Last seen in review",
                approvals.reviewing,
                approvals.oldest_review_age_secs,
            ),
            (
                "Last seen waiting for a person",
                approvals.waiting,
                approvals.oldest_wait_age_secs,
            ),
        ] {
            if let Some(age) = age {
                let unit = if count == 1 { "request" } else { "requests" };
                let _ = writeln!(
                    text,
                    "{label}  {count} {unit}, oldest observation {age} s ago"
                );
            }
        }
        let failed = switches.failed + dispatches.failed + approvals.failed;
        if failed > 0 {
            let _ = writeln!(
                text,
                "Failures  {} switches, {} dispatches, {} approvals",
                switches.failed, dispatches.failed, approvals.failed
            );
        }
        if let Some(host) = &self.host {
            let mut readings = Vec::new();
            if let Some(cpu) = host.cpu_busy_basis_points {
                readings.push(format!("{:.1}% CPU", f64::from(cpu) / 100.0));
            }
            if let Some(bytes) = host.memory_available_bytes.or(host.memory_free_bytes) {
                let kind = if host.memory_available_bytes.is_some() {
                    "available"
                } else {
                    "free"
                };
                readings.push(format!(
                    "{:.1} GiB memory {kind}",
                    bytes as f64 / 1073741824.0
                ));
            }
            if let Some(disk) = &host.vapor_data_filesystem {
                readings.push(format!(
                    "{:.1} GiB disk free for Vapor",
                    disk.space.available_bytes as f64 / 1073741824.0
                ));
            }
            if !readings.is_empty() {
                let _ = writeln!(text, "Host  {}", readings.join(", "));
            }
        } else {
            let _ = writeln!(text, "Host measurements unavailable");
        }
        if !self.development.enabled {
            let _ = writeln!(
                text,
                "Local development measurements are off. In Vapor for Mac, look for local measurements under Settings > General. You can also run `vapor health development on` in a terminal outside a Vapor session."
            );
            return text;
        }
        if let Some(older) = &self.development.previous {
            let _ = writeln!(
                text,
                "Other build  {} ({} observations, reported separately with --json)",
                older.build, older.observations
            );
        }
        // spec[impl health.review.outcomes]
        const NO_APPROVALS: &str = "No matching approval measurements. Vapor measures approvals in sessions you start after turning on measurements.";
        if current.observations == 0 {
            let _ = writeln!(
                text,
                "No matching observations for this build in the last seven days.\n{NO_APPROVALS}"
            );
            return text;
        }
        let _ = writeln!(
            text,
            "Last seven days  {} matching observations",
            current.observations
        );
        // The failure denominator excludes refusals and changes the client could not confirm.
        // spec[impl health.delivery.outcomes]
        let changes = &current.account_changes;
        if changes.failure.denominator > 0 || changes.refused > 0 || changes.unconfirmed > 0 {
            let _ = writeln!(text, "Sign-in failure rate  {}", percent(&changes.failure));
            let unit = if changes.wrong_account == 1 {
                "sign-in"
            } else {
                "sign-ins"
            };
            let _ = writeln!(
                text,
                "  {} failed, {} wrong {unit}, {} refused, {} unconfirmed",
                changes.failed, changes.wrong_account, changes.refused, changes.unconfirmed
            );
            // spec[impl health.lifecycle.stages]
            if let Some(stages) = &changes.last_stage_on_failure {
                let _ = writeln!(
                    text,
                    "  Failures by last measured stage  check {}, authentication {}, verification {}, unmeasured {}",
                    stages.check, stages.authentication, stages.verification, stages.unmeasured
                );
            }
            for (name, stage) in [
                ("Verified sign-in change", &changes.verified_ms),
                ("Failed or incorrect sign-in", &changes.failed_ms),
                ("Initial sign-in check", &changes.check_ms),
                ("Authentication", &changes.authentication_ms),
                ("Sign-in verification", &changes.verification_ms),
            ] {
                if stage.count > 0 {
                    let _ = writeln!(text, "  {name}  {}", latency(stage));
                }
            }
        }
        let _ = writeln!(text, "Autonomy  {}", percent(&approvals.autonomy));
        if let Some(turns) = approvals.codex_review_turns {
            let unit = if turns == 1 { "turn" } else { "turns" };
            let _ = writeln!(
                text,
                "Codex reviewer activity  {turns} {unit} with a reviewer response. The outcome is unknown."
            );
        }
        if approvals.auto == 0 && approvals.review == 0 && approvals.off == 0 {
            let _ = writeln!(text, "{NO_APPROVALS}");
        } else {
            let _ = writeln!(
                text,
                "Approvals  {} approved automatically, {} reached a person, {} answered, {} withdrawn",
                approvals.approved,
                approvals.reached_person,
                approvals.answered,
                approvals.withdrawn
            );
        }
        for (source, count) in &approvals.sources {
            use vapor_store::local_health::ReviewSource;
            let name = match source {
                ReviewSource::NativeHook => "Native hook",
                ReviewSource::Terminal => "Terminal",
                ReviewSource::Unmeasured => "Unknown source",
            };
            let _ = writeln!(text, "  {name}  {count}");
        }
        let technical = &approvals.technical_handoffs;
        if let Some(rate) = technical.per_thousand {
            let _ = writeln!(
                text,
                "Technical handoffs in Auto  {rate:.1} per 1,000 ({}/{})",
                technical.numerator, technical.denominator
            );
        }
        let answers = &approvals.terminal_answers;
        if answers.accepted + answers.left_standing + answers.unconfirmed > 0 {
            let _ = writeln!(
                text,
                "Terminal answers  {} accepted, {} left on screen, {} unconfirmed",
                answers.accepted, answers.left_standing, answers.unconfirmed
            );
            if answers.unconfirmed > 0 {
                let _ = writeln!(text, "  Check the session before repeating a command.");
            }
        }
        let starts = &approvals.reviewer_starts;
        if starts.standby + starts.started + starts.starting + starts.failed > 0 {
            let _ = writeln!(
                text,
                "First reviewer process  {} on standby, {} launched, {} starting at last observation, {} failed to launch",
                starts.standby, starts.started, starts.starting, starts.failed
            );
        }
        let _ = writeln!(
            text,
            "Intervention in Auto  {}",
            percent(&approvals.intervention)
        );
        let _ = writeln!(
            text,
            "Withdrawn among closed requests in Auto  {}",
            percent(&approvals.withdrawal)
        );
        for row in self
            .development
            .comparisons
            .iter()
            .filter_map(approval_change)
        {
            let _ = writeln!(text, "  {row}");
        }
        let _ = writeln!(
            text,
            "Review failures  {}",
            percent(&approvals.technical_failure)
        );
        for (cause, count) in &approvals.causes {
            let reason = match cause {
                ReviewCause::Disabled => "Approval off",
                ReviewCause::ReviewOnly => "Review mode",
                ReviewCause::FixedRule => "Fixed rule",
                ReviewCause::Unreadable => "Unreadable choice",
                ReviewCause::JudgeAsked => "Judge asked you",
                ReviewCause::JudgeUnavailable => "Judge unavailable",
                ReviewCause::JudgeTimeout => "Review deadline reached",
                ReviewCause::DeliveryFailed => "Answer delivery failed",
                ReviewCause::ClientIgnored => "Client did not accept the answer",
                ReviewCause::RepeatedRequest => "Repeated request",
                ReviewCause::PersonTookOver => "You took over",
            };
            let _ = writeln!(text, "  {reason}  {count}");
            if *cause == ReviewCause::Unreadable {
                for (limit, requests) in &approvals.unreadable_by_reason {
                    let detail = match limit {
                        UnreadableReason::WrapLimit => "Ambiguous line breaks",
                        UnreadableReason::HiddenLines => "Hidden lines",
                        UnreadableReason::Other => "Other reasons",
                        UnreadableReason::Unmeasured => "No detail recorded",
                    };
                    let _ = writeln!(text, "    {detail}  {requests}");
                }
            }
        }
        for (stage, count) in &approvals.withdrawn_at {
            let when = match stage {
                WithdrawalStage::BeforeLookup => "before a recorded lookup",
                WithdrawalStage::InReview => "during review",
                WithdrawalStage::AfterVerdict => "after a review result",
                WithdrawalStage::AfterWrite => "after an unconfirmed answer",
                WithdrawalStage::AfterHandoff => "after handoff",
                WithdrawalStage::Unmeasured => "with no stage recorded",
            };
            let _ = writeln!(text, "  Withdrawn {when}  {count}");
        }
        if !approvals.withdrawn_on.is_empty() {
            let _ = writeln!(text, "What Vapor saw at withdrawal");
            for (event, count) in &approvals.withdrawn_on {
                let observed = match event {
                    WithdrawalEvent::ClientMovedOn => "Client moved on",
                    WithdrawalEvent::DifferentRequest => "Another request appeared",
                    WithdrawalEvent::MenuDisappeared => "Menu disappeared",
                    WithdrawalEvent::OtherDialog => "Another dialog appeared",
                    WithdrawalEvent::ClientExited => "Client exited",
                    WithdrawalEvent::ClientSwitched => "Session switched clients",
                    WithdrawalEvent::Interrupted => "Session ended without a complete screen",
                    WithdrawalEvent::SessionEnded => "Session ended before a final report",
                    WithdrawalEvent::Unmeasured => "No closing event recorded",
                };
                let _ = writeln!(text, "  {observed}  {count}");
            }
        }
        if approvals.answer_expired > 0 {
            let _ = writeln!(
                text,
                "Answer deadline reached before writing  {}",
                approvals.answer_expired
            );
        }
        if approvals.untimed > 0 {
            let _ = writeln!(
                text,
                "Requests without a review time  {}",
                approvals.untimed
            );
        }
        let _ = writeln!(text, "Review time  {}", latency(&approvals.review_ms));
        for (name, stage) in [
            ("Time to automatic approval", &approvals.auto_review_ms),
            ("Wait for lookup", &approvals.queue_ms),
            ("Harness lookup", &approvals.lookup_ms),
            ("Judge", &approvals.judge_ms),
            ("Reviewer process launch", &starts.spawn_ms),
            ("Launch to first output", &starts.first_output_ms),
            ("Verdict delivery", &approvals.verdict_delivery_ms),
            ("Verdict to answer", &approvals.verdict_to_write_ms),
            ("Request to answer", &approvals.request_to_write_ms),
            ("Answer to acceptance", &approvals.acceptance_ms),
            ("Time before withdrawal", &approvals.withdrawn_ms),
            ("Wait for an answer", &approvals.person_ms),
        ] {
            if stage.count > 0 {
                let _ = writeln!(text, "  {name}  {}", latency(stage));
            }
        }
        let work = &current.work;
        if let Some(coverage) = label_coverage(work)
            && let Some(share) = coverage.classified_share.percent
        {
            let _ = writeln!(
                text,
                "Screen label coverage  {share:.1}% ({} of {} ms)",
                coverage.classified_share.numerator, coverage.classified_share.denominator
            );
            elapsed(
                &mut text,
                "Working time from screen labels",
                &[
                    ("Tools", work.tool_ms),
                    ("Thinking", work.model_ms),
                    ("Unclassified", work.unknown_ms),
                ],
            );
            if work.unknown_ms > 0
                && let (Some(tool), Some(thinking)) = (
                    coverage.tool_label_range_ms,
                    coverage.thinking_label_range_ms,
                )
            {
                let _ = writeln!(
                    text,
                    "  Tool label range  {} to {} ms\n  Thinking label range  {} to {} ms\n  Each upper bound includes the same unclassified time.",
                    tool.lower, tool.upper, thinking.lower, thinking.upper
                );
            }
        } else {
            let _ = writeln!(text, "Screen label coverage  unavailable");
        }
        if let Some(turns) = &current.output.codex_turns {
            let _ = writeln!(
                text,
                "Timed tool calls  {} of {} Codex turns with measured output",
                turns.count, current.output.tokens_per_second.count
            );
            elapsed(
                &mut text,
                "Matched turn time",
                &[
                    ("Calls pending only", turns.tool_only_ms),
                    ("Message output only", turns.message_only_ms),
                    ("Both", turns.overlap_ms),
                    ("Other turn time", turns.other_ms),
                ],
            );
        }
        let _ = writeln!(
            text,
            "Switch failure rate  {}, {} unconfirmed, {} out of options",
            percent(&switches.failure),
            switches.unconfirmed,
            switches.exhausted
        );
        if switches.startup_retries > 0 {
            let _ = writeln!(
                text,
                "  Continued after a startup retry  {} of {}",
                switches.continued_after_startup_retry, switches.startup_retries
            );
        }
        if switches.original_exits > 0 {
            let _ = writeln!(
                text,
                "  Continued after the original client exited  {} of {}",
                switches.continued_after_original_exit, switches.original_exits
            );
        }
        if switches.stopped_on_rewrite > 0 {
            let _ = writeln!(
                text,
                "  Stopped after a transcript rewrite  {}",
                switches.stopped_on_rewrite
            );
        }
        if switches.withdrawn > 0 {
            let unit = if switches.withdrawn == 1 {
                "switch"
            } else {
                "switches"
            };
            let _ = writeln!(text, "  {} withdrawn {unit}", switches.withdrawn);
        }
        let _ = writeln!(
            text,
            "Time to continue  {}",
            latency(&switches.continued_ms)
        );
        recovery_text(&mut text, &self.development);
        let _ = writeln!(
            text,
            "Dispatch failure rate  {}, {} unconfirmed, {} rejected",
            percent(&dispatches.failure),
            dispatches.unconfirmed,
            dispatches.rejected
        );
        // spec[impl health.delivery.outcomes] spec[impl health.sample.evidence]
        if dispatches.output > 0 || dispatches.attached > 0 {
            let _ = writeln!(
                text,
                "Attached sessions  {} with first token timing, {} without",
                dispatches.output, dispatches.attached
            );
        }
        for (label, stage) in [
            ("CLI submission to host", &dispatches.client_to_host_ms),
            ("Dispatch admission", &dispatches.admission_ms),
            ("Pane startup", &dispatches.pane_ms),
            ("Host receipt to wrapper", &dispatches.wrapper_ms),
        ] {
            if stage.count > 0 {
                let _ = writeln!(text, "{label}  {}", latency(stage));
            }
        }
        let _ = writeln!(
            text,
            "Host receipt to first token  {}",
            bounded_latency(
                &dispatches.first_model_output_lower_ms,
                &dispatches.first_model_output_upper_ms
            )
        );
        if dispatches.submit_to_output_lower_ms.count > 0 {
            let _ = writeln!(
                text,
                "CLI submission to first token  {}",
                bounded_latency(
                    &dispatches.submit_to_output_lower_ms,
                    &dispatches.submit_to_output_upper_ms
                )
            );
        }
        // A later turn can carry a native clock without timing the launch.
        if current.output.first_token_ms.count > 0 {
            let _ = writeln!(
                text,
                "Client turn to first token  {}",
                latency(&current.output.first_token_ms)
            );
        }
        for (name, rate) in [
            ("Message output", &current.output.tokens_per_second),
            (
                "API request output",
                &current.output.effective_api_tokens_per_second,
            ),
        ] {
            if let (Some(min), Some(mean), Some(max)) = (rate.min, rate.mean, rate.max) {
                let _ = writeln!(
                    text,
                    "{name}  {mean:.1} tokens/s average, {min} to {max} ({} samples)",
                    rate.count
                );
            }
        }
        // spec[impl health.fuel.purpose]
        let fuel = &current.fuel;
        match fuel.ratios_unavailable {
            Some(ref gap) => {
                use vapor_store::local_health::FuelGap;
                let reason = match gap {
                    FuelGap::DifferentSessionIds => {
                        "Mission work uses the run ID. Summaries use the conversation ID."
                    }
                    FuelGap::MissionWorkUntagged => {
                        "Mission fuel has no breakdown by harness, model, or client version."
                    }
                };
                let _ = writeln!(text, "System share unavailable. {reason}");
                let _ = writeln!(
                    text,
                    "  Matching microfuel  Mission work {}, summaries {}, unclassified {}",
                    fuel.user_microfuel, fuel.system_microfuel, fuel.unknown_microfuel
                );
            }
            None => {
                let _ = writeln!(
                    text,
                    "System share of classified fuel  {}, {} microfuel unclassified",
                    percent(&fuel.system_share_of_classified),
                    fuel.unknown_microfuel
                );
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            version: 1,
            host: None,
            development: Report {
                enabled: true,
                at_secs: 0,
                retention_secs: 604_800,
                max_observations: 8_192,
                current: Default::default(),
                previous: None,
                comparisons: Vec::new(),
                other_build_observations: 0,
            },
        }
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn codex_comparison_reports_only_turns_with_both_clocks() {
        let mut report = snapshot();
        report.development.current.observations = 4;
        report.development.current.output.tokens_per_second.count = 3;
        assert!(!report.text().contains("Calls pending"));
        report.development.current.output.codex_turns =
            Some(vapor_store::local_health::CodexTurns {
                count: 2,
                tool_only_ms: 1200,
                message_only_ms: 400,
                overlap_ms: 100,
                other_ms: 600,
            });
        let text = report.text();
        for evidence in [
            "Timed tool calls  2 of 3 Codex turns with measured output",
            "Matched turn time  2300 ms",
            "Calls pending only  1200 ms (52.2%)",
            "Message output only  400 ms",
            "Both  100 ms",
            "Other turn time  600 ms",
        ] {
            assert!(text.contains(evidence), "{text}");
        }
    }

    // spec[verify health.fuel.purpose]
    #[test]
    fn show_filtered_fuel_without_claiming_a_share_of_mission_work() {
        let mut report = snapshot();
        let current = &mut report.development.current;
        current.observations = 1;
        current.fuel.system_microfuel = 100;
        current.fuel.ratios_unavailable =
            Some(vapor_store::local_health::FuelGap::MissionWorkUntagged);
        let text = report.text();
        assert!(text.contains("summaries 100"), "{text}");
        assert!(text.contains("Mission fuel has no breakdown"));
        assert!(!text.contains("100.0%"));
        report.development.current.fuel.ratios_unavailable =
            Some(vapor_store::local_health::FuelGap::DifferentSessionIds);
        let text = report.text();
        assert!(text.contains("run ID. Summaries use the conversation ID."));
        assert!(!text.contains("100.0%"));
    }

    // spec[verify health.sample.evidence] spec[verify health.session.work]
    #[test]
    fn screen_label_coverage_distinguishes_absence_ambiguity_and_observed_zero() {
        use serde_json::{json, to_value};
        use vapor_store::local_health::Sample;
        let root = tempfile::tempdir().unwrap();
        let health = Development::in_state(root.path());
        let mut report = snapshot();
        let read = |snapshot: &Snapshot| {
            let wire = to_value(snapshot).unwrap();
            assert_eq!(wire["version"], 1);
            let mut development = wire["development"].clone();
            let coverage = development
                .as_object_mut()
                .unwrap()
                .remove("screen_label_coverage");
            assert_eq!(development, to_value(&snapshot.development).unwrap());
            coverage
        };
        report.development = health.report(Scope::default()).unwrap();
        assert!(read(&report).is_none());
        health.configure(true).unwrap();
        let scope = Scope {
            session: Some("fixture-only"),
            ..Scope::default()
        };
        let permit = health.permit().unwrap();
        let sample = |tool_ms, model_ms, unknown_ms| Sample::Work {
            tool_ms,
            model_ms,
            unknown_ms,
        };
        // A native timing sample and another session's work cannot fill this gap.
        permit.record_native(scope, "synthetic-turn", 15, None);
        permit.record(Scope::default(), sample(5, 7, 0), None);
        report.development = health.report(scope).unwrap();
        assert_eq!(report.development.current.output.first_token_ms.count, 1);
        let missing = read(&report).unwrap();
        assert_eq!(
            missing["current"]["classified_share"],
            json!({"numerator":0,"denominator":0,"percent":null})
        );
        assert!(missing["current"]["tool_label_range_ms"].is_null());
        assert!(missing["previous"].is_null());
        assert!(report.text().contains("Screen label coverage  unavailable"));
        permit.record(scope, sample(0, 0, 979), None);
        report.development = health.report(scope).unwrap();
        let unknown = read(&report).unwrap();
        assert_eq!(
            unknown["current"]["classified_share"],
            json!({"numerator":0,"denominator":979,"percent":0.0})
        );
        assert_eq!(
            unknown["current"]["tool_label_range_ms"],
            json!({"lower":0, "upper":979})
        );
        permit.record(scope, sample(21, 0, 0), None);
        report.development = health.report(scope).unwrap();
        report.development.previous = Some(vapor_store::local_health::Window {
            work: Work {
                model_ms: 916,
                ..Work::default()
            },
            ..Default::default()
        });
        let partial = read(&report).unwrap();
        assert_eq!(
            partial["current"]["classified_share"],
            json!({"numerator":21,"denominator":1000,"percent":2.1})
        );
        assert_eq!(
            partial["current"]["tool_label_range_ms"],
            json!({"lower":21, "upper":1000})
        );
        assert_eq!(
            partial["current"]["thinking_label_range_ms"],
            json!({"lower":0, "upper":979})
        );
        assert_eq!(
            partial["previous"]["tool_label_range_ms"],
            json!({"lower":0,"upper":0})
        );
        assert_eq!(partial["previous"]["classified_share"]["percent"], 100.0);
        assert!(
            report
                .text()
                .contains("Screen label coverage  2.1% (21 of 1000 ms)")
        );
        assert!(report.text().contains("Thinking label range  0 to 979 ms"));
        assert!(!partial.to_string().contains("fixture-only"));
        // A late interval from a revoked permit cannot enter a fresh capture.
        health.configure(false).unwrap();
        health.configure(true).unwrap();
        permit.record(scope, sample(500, 200, 0), None);
        report.development = health.report(scope).unwrap();
        assert_eq!(read(&report).unwrap()["current"], missing["current"]);
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn screen_label_coverage_rejects_an_overflowing_total() {
        let mut report = snapshot();
        report.development.current.observations = 2;
        report.development.current.work.tool_ms = u64::MAX;
        report.development.current.work.unknown_ms = 1;
        let json = serde_json::to_value(&report).unwrap();
        assert!(json["development"]["screen_label_coverage"]["current"].is_null());
        let text = report.text();
        assert!(text.contains("Screen label coverage  unavailable"));
        assert!(!text.contains("Working time from screen labels"));
    }

    #[test]
    fn unknown_screen_time_does_not_turn_into_inference() {
        let mut report = snapshot();
        report.development.current.observations = 1;
        assert!(!report.text().contains("Working time from screen labels"));
        let work = &mut report.development.current.work;
        work.tool_ms = 21;
        work.unknown_ms = 979;
        let text = report.text();
        assert!(text.contains("Unclassified  979 ms (97.9%)"), "{text}");
        assert!(text.contains("Thinking  0 ms (0.0%)"));
        assert!(!text.contains("Calls pending"));
    }

    // spec[verify health.delivery.outcomes]
    #[test]
    fn health_reports_sign_in_outcomes_and_withdrawn_switches_separately() {
        let mut report = snapshot();
        let window = &mut report.development.current;
        window.observations = 18;
        window.switches.withdrawn = 2;
        window.switches.startup_retries = 3;
        window.switches.continued_after_startup_retry = 1;
        window.switches.original_exits = 2;
        window.switches.continued_after_original_exit = 1;
        window.switches.stopped_on_rewrite = 1;
        let changes = &mut window.account_changes;
        changes.verified = 6;
        changes.failed = 1;
        changes.wrong_account = 3;
        changes.refused = 4;
        changes.unconfirmed = 2;
        changes.last_stage_on_failure = Some(vapor_store::local_health::AccountFailureStages {
            authentication: 1,
            verification: 3,
            ..Default::default()
        });
        changes.authentication_ms = Distribution {
            count: 12,
            p50: Some(8),
            p95: Some(55),
            ..Default::default()
        };
        changes.failure = Fraction {
            numerator: 4,
            denominator: 10,
            percent: Some(40.0),
        };
        let text = report.text();
        assert!(text.contains("2 withdrawn switches"), "{text}");
        assert!(
            text.contains("Continued after a startup retry  1 of 3")
                && text.contains("Continued after the original client exited  1 of 2")
                && text.contains("Stopped after a transcript rewrite  1"),
            "{text}"
        );
        assert!(text.contains("40.0% (4 of 10)"));
        assert!(text.contains("1 failed") && text.contains("3 wrong sign-ins"));
        assert!(text.contains("4 refused") && text.contains("2 unconfirmed"));
        assert!(
            text.contains("Authentication  8 ms median, 55 ms p95 (12 samples)"),
            "{text}"
        );
        assert!(text.contains("check 0, authentication 1, verification 3, unmeasured 0"));
    }

    #[test]
    fn health_omits_prior_failures_and_keeps_unconfirmed_changes_out_of_the_rate() {
        let mut report = snapshot();
        let mut previous = vapor_store::local_health::Window::default();
        previous.account_changes.wrong_account = 1;
        previous.switches.withdrawn = 1;
        report.development.previous = Some(previous);
        report.development.current.observations = 1;
        let text = report.text();
        assert!(!text.contains("Sign-in failure rate"));
        assert!(!text.contains("withdrawn switch"));
        assert!(!text.contains("startup retry"));
        report.development.current.account_changes.unconfirmed = 1;
        let text = report.text();
        assert!(text.contains("Sign-in failure rate  unavailable"));
        assert!(text.contains("0 refused, 1 unconfirmed"));
        assert!(!text.contains("last measured stage"));
        assert!(!text.contains("Sign-in verification"));
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn health_distinguishes_free_pages_from_available_memory() {
        let mut report = snapshot();
        report.host = Some(HostHealth {
            memory_free_bytes: Some(1 << 30),
            ..Default::default()
        });
        assert!(report.text().contains("1.0 GiB memory free"));
        report.host.as_mut().unwrap().memory_available_bytes = Some(3 << 30);
        assert!(report.text().contains("3.0 GiB memory available"));
    }

    // spec[verify health.development.revisions]
    #[test]
    fn recovery_separates_silent_submissions_from_decisions_and_human_input() {
        let mut report = snapshot();
        let current = &mut report.development.current;
        current.observations = 11;
        let saved = current.recovery.entry(RecoveryKind::Resume).or_default();
        saved.attempts = 2;
        saved.outcomes.insert(RecoveryOutcome::Submitted, 2);
        saved.saved.extend([
            (SavedContext::RequestAndAnswer, 1),
            (SavedContext::Neither, 1),
        ]);
        let check = current
            .recovery
            .entry(RecoveryKind::LimitCheck)
            .or_default();
        check.attempts = 3;
        check.outcomes.insert(RecoveryOutcome::Waiting, 3);
        check
            .detected_by
            .extend([(LimitSignal::Picker, 1), (LimitSignal::Transcript, 2)]);
        let row = current
            .recovery
            .entry(RecoveryKind::RecapReview)
            .or_default();
        row.attempts = 6;
        row.outcomes.extend([
            (RecoveryOutcome::Done, 1),
            (RecoveryOutcome::AnswersTooLong, 1),
            (RecoveryOutcome::NeedsPerson, 1),
            (RecoveryOutcome::Submitted, 1),
            (RecoveryOutcome::Unconfirmed, 1),
            (RecoveryOutcome::Started, 1),
        ]);
        row.retried = 2;
        row.recovered_after_retry = 1;
        row.confirmed_late = 1;
        row.problem = Fraction {
            numerator: 1,
            denominator: 4,
            percent: Some(25.0),
        };
        row.confirmed_ms = measured(250);
        let question = current.recovery.entry(RecoveryKind::Question).or_default();
        question.attempts = 1;
        question.outcomes.insert(RecoveryOutcome::Cleared, 1);
        let output = report.text();
        assert!(output.contains("Review after recap  1 submitted, awaiting confirmation, 1 started, 1 finished, 1 need you, 1 unconfirmed"));
        assert!(output.contains("1 held for long answers"));
        assert!(output.contains("First detected by  picker 1, transcript 2"));
        assert!(output.contains("Saved in handoff  request and answer 1, neither 1"));
        assert!(output.contains("Confirmed after retry  1 of 2"));
        assert!(output.contains("Late confirmations  1"));
        assert!(output.contains("Time to confirmation  250 ms median"));
        assert!(output.contains("Problems including unconfirmed attempts  25.0% (1 of 4)"));
        assert!(output.contains("Client questions  1 cleared"));
        assert_eq!(output.matches("Problems including").count(), 1);
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(
            json["development"]["current"]["recovery"]["resume"]["saved"]["neither"],
            1
        );
        assert_eq!(
            json["development"]["current"]["recovery"]["recap_review"]["outcomes"]["submitted"],
            1
        );
    }

    // spec[verify health.development.revisions]
    #[test]
    fn auto_comparisons_keep_handoffs_separate_from_errors_and_omit_sparse_rates() {
        use vapor_store::local_health::Unit;
        let mut change = Comparison {
            metric: Metric::AutoReviewIntervention,
            unit: Unit::InterventionPercent,
            signal: Signal::TooFew,
            groups: 1,
            per_build: 19,
            previous: 50.0,
            current: 5.0,
        };
        assert_eq!(
            approval_change(&change).unwrap(),
            "Handoffs in Auto  Too few matched samples (19 per build)"
        );
        change.per_build = 20;
        change.signal = Signal::Improved;
        assert_eq!(
            approval_change(&change).unwrap(),
            "Handoffs in Auto  50.0% to 5.0% (20 matched per build, improved)"
        );
        change.metric = Metric::AutoReviewWithdrawal;
        change.unit = Unit::WithdrawalPercent;
        assert!(
            approval_change(&change)
                .unwrap()
                .starts_with("Withdrawals in Auto  50.0% to 5.0%")
        );
        change.metric = Metric::AutoReviewFailure;
        change.unit = Unit::FailurePercent;
        assert!(
            approval_change(&change)
                .unwrap()
                .starts_with("Review errors in Auto  50.0%")
        );
        change.metric = Metric::AutoReviewLatency;
        change.unit = Unit::MedianMs;
        assert!(
            approval_change(&change)
                .unwrap()
                .contains("50.0 ms to 5.0 ms")
        );
        change.metric = Metric::RecapReviewProblem;
        change.unit = Unit::FailurePercent;
        assert!(recovery_change(&change).unwrap().contains("50.0% to 5.0%"));
        change.signal = Signal::TooFew;
        assert!(!recovery_change(&change).unwrap().contains('%'));
        change.metric = Metric::SwitchLatency;
        assert_eq!(approval_change(&change), None);
        assert_eq!(recovery_change(&change), None);
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn unreadable_choices_show_the_reason_for_handoff() {
        let mut report = snapshot();
        let current = &mut report.development.current;
        current.observations = 5;
        let approvals = &mut current.approvals;
        approvals.auto = 5;
        approvals.answered = 5;
        approvals.reached_person = 5;
        approvals.causes.insert(ReviewCause::Unreadable, 5);
        approvals.unreadable_by_reason.extend([
            (UnreadableReason::WrapLimit, 2),
            (UnreadableReason::HiddenLines, 1),
            (UnreadableReason::Other, 1),
            (UnreadableReason::Unmeasured, 1),
        ]);
        let text = report.text();
        assert!(text.contains("  Unreadable choice  5\n    Ambiguous line breaks  2\n    Hidden lines  1\n    Other reasons  1\n    No detail recorded  1"));
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn withdrawals_show_the_last_stage_even_without_a_measured_answer() {
        let mut current = vapor_store::local_health::Window {
            observations: 4,
            ..Default::default()
        };
        current.approvals.auto = 4;
        current.approvals.withdrawn = 4;
        current.approvals.withdrawn_at.extend([
            (WithdrawalStage::AfterWrite, 2),
            (WithdrawalStage::Unmeasured, 2),
        ]);
        current.approvals.withdrawn_on.extend([
            (WithdrawalEvent::MenuDisappeared, 1),
            (WithdrawalEvent::ClientExited, 1),
            (WithdrawalEvent::SessionEnded, 1),
            (WithdrawalEvent::Unmeasured, 1),
        ]);
        let mut report = snapshot();
        report.development.current = current;
        let text = report.text();
        assert!(text.contains("4 withdrawn"));
        assert!(text.contains("Withdrawn after an unconfirmed answer  2"));
        assert!(text.contains("Withdrawn with no stage recorded  2"));
        assert!(text.contains("Session ended before a final report  1"));
        assert!(text.contains("Menu disappeared  1"));
        assert!(text.contains("Client exited  1"));
        assert!(text.contains("No closing event recorded  1"));
        assert!(!text.contains("Session switched clients"));
        assert!(!text.contains("Withdrawn during review"));
    }

    #[test]
    fn one_measured_review_can_take_less_than_a_millisecond() {
        let d = Distribution {
            count: 1,
            p50: Some(0),
            p95: Some(0),
            ..Distribution::default()
        };
        assert_eq!(latency(&d).matches("0 ms").count(), 2);
        assert!(latency(&d).ends_with("(1 sample)"));
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn empty_approval_history_explains_which_sessions_contribute() {
        let mut report = snapshot();
        for observations in [0, 1] {
            report.development.current.observations = observations;
            let text = report.text();
            assert!(text.contains("No matching approval measurements."));
            assert!(text.contains("sessions you start after turning on measurements"));
            assert!(!text.contains("0 reached a person"));
        }

        let window = &mut report.development.current;
        window.approvals.auto = 1;
        window.approvals.approved = 1;
        let text = report.text();
        assert!(!text.contains("No matching approval measurements."));
        assert!(text.contains("1 approved automatically"));
        assert!(text.contains("0 reached a person"));
        report.development.enabled = false;
        report.development.current = Default::default();
        assert!(!report.text().contains("No matching approval measurements."));
    }

    // spec[verify health.review.outcomes] spec[verify health.scope.denominated]
    #[test]
    fn distinguish_reviewer_activity_from_approval_and_show_the_technical_rate() {
        let mut snapshot = snapshot();
        snapshot.development.current.observations = 2;
        snapshot.development.current.approvals.codex_review_turns = Some(2);
        let output = snapshot.text();
        assert!(output.contains("Codex reviewer activity  2 turns"));
        assert!(output.contains("No matching approval measurements."));
        assert!(!output.contains("0 per 1,000"));
        let approvals = &mut snapshot.development.current.approvals;
        approvals.auto = 40;
        approvals.technical_handoffs = vapor_store::local_health::TechnicalHandoffs {
            numerator: 1,
            denominator: 40,
            per_thousand: Some(25.0),
        };
        approvals.terminal_answers.unconfirmed = 1;
        approvals.reviewer_starts.started = 3;
        approvals.reviewer_starts.spawn_ms = measured(7);
        approvals.reviewer_starts.first_output_ms = measured(41);
        let output = snapshot.text();
        assert!(output.contains("25.0 per 1,000 (1/40)"));
        // Antigravity can answer with Ctrl+K. A write alone cannot identify the key.
        assert!(output.contains("Terminal answers  0 accepted, 0 left on screen, 1 unconfirmed"));
        assert!(!output.contains("Enter"));
        let json = serde_json::to_value(&snapshot.development.current.approvals).unwrap();
        assert_eq!(json["terminal_answers"]["unconfirmed"], 1);
        assert!(output.contains("Reviewer process launch"));
        assert!(output.contains("Launch to first output"));
    }

    fn measured(ms: u64) -> Distribution {
        Distribution {
            count: 1,
            p50: Some(ms),
            p95: Some(ms),
            ..Distribution::default()
        }
    }

    // spec[verify health.delivery.outcomes] spec[verify health.sample.evidence]
    #[test]
    fn a_wrapper_and_an_unrelated_client_turn_do_not_supply_launch_timing() {
        let mut report = snapshot();
        let current = &mut report.development.current;
        current.observations = 3;
        current.dispatches.attached = 1;
        current.dispatches.unconfirmed = 1;
        current.dispatches.wrapper_ms = measured(280);
        current.output.first_token_ms = measured(480);
        let text = report.text();
        for row in [
            "Attached sessions  0 with first token timing, 1 without",
            "Host receipt to wrapper  280 ms median, 280 ms p95 (1 sample)",
            "Host receipt to first token  unavailable",
            "Client turn to first token  480 ms median, 480 ms p95 (1 sample)",
        ] {
            assert!(text.contains(row), "{text}");
        }
        assert!(!text.contains("CLI submission"));
        assert!(!text.contains("Pane startup"));
    }

    // spec[verify health.delivery.outcomes] spec[verify health.sample.evidence]
    #[test]
    fn launch_stages_preserve_each_origin_and_both_first_token_bounds() {
        use vapor_store::local_health::{DispatchOutcome, Interval, Sample};
        let root = tempfile::tempdir().unwrap();
        let health = Development::in_state(root.path());
        health.configure(true).unwrap();
        let permit = health.permit().unwrap();
        for session in ["first", "second", "third"] {
            permit.record(
                Scope {
                    session: Some(session),
                    harness: Some("profile"),
                    ..Scope::default()
                },
                Sample::Dispatch {
                    outcome: DispatchOutcome::Attached,
                    received_at_ms: Some(10_000),
                    client_to_host_ms: None,
                    admission_ms: Some(0),
                    pane_ms: Some(40),
                    wrapper_ms: Some(280),
                    first_model_output_ms: None,
                },
                Some(session),
            );
        }
        permit.record_submission("first", 9_990);
        permit.record_native(
            Scope {
                session: Some("first"),
                harness: Some("profile"),
                ..Scope::default()
            },
            "first-turn",
            480,
            Some((
                "first",
                Interval {
                    lower: 10_510,
                    upper: 10_680,
                },
            )),
        );
        let mut report = snapshot();
        report.development = health.report(Scope::default()).unwrap();
        let text = report.text();
        for row in [
            "Attached sessions  1 with first token timing, 2 without",
            "CLI submission to host  10 ms median",
            "Dispatch admission  0 ms median",
            "Pane startup  40 ms median",
            "Host receipt to wrapper  280 ms median, 280 ms p95 (3 samples)",
            "Client turn to first token  480 ms median",
            "Host receipt to first token  510 to 680 ms median, 510 to 680 ms p95 (1 sample)",
            "CLI submission to first token  520 to 690 ms median, 520 to 690 ms p95 (1 sample)",
        ] {
            assert!(text.contains(row), "{text}");
        }
        assert!(!text.contains("profile") && !text.contains("first-turn"));
    }

    #[test]
    fn missing_evidence_does_not_look_like_a_zero_rate() {
        assert_eq!(latency(&Distribution::default()), "unavailable");
        assert_eq!(percent(&Fraction::default()), "unavailable");
        let mut report = snapshot();
        let current = &mut report.development.current;
        current.observations = 2;
        current.dispatches.rejected = 1;
        current.switches.unconfirmed = 1;
        let text = report.text();
        for row in [
            "Autonomy  unavailable",
            "Switch failure rate  unavailable, 1 unconfirmed, 0 out of options",
            "Dispatch failure rate  unavailable, 0 unconfirmed, 1 rejected",
            "System share of classified fuel  unavailable, 0 microfuel unclassified",
        ] {
            assert!(text.lines().any(|line| line == row), "{text}");
        }
        report.development.current.dispatches.failure = Fraction {
            numerator: 0,
            denominator: 3,
            percent: Some(0.0),
        };
        assert!(
            report
                .text()
                .contains("Dispatch failure rate  0.0% (0 of 3)")
        );
    }
}
