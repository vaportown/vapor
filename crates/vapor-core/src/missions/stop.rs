// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Auto-stopping missions: shut a mission off once its brief is met, pause and ask the person
//! when a check or time bound is reached (defaulting to ending as failed if unanswered), and
//! keep the final report with the mission when no answer is needed.

use super::*;
pub use vapor_proto::missions::LIFECYCLE;
use vapor_proto::missions::{AutoStop, StopPolicy};

/// The key of the timed question Vapor asks when an auto-stopping mission reaches a bound.
pub(super) const STOP_LIMIT: &str = "auto-stop-limit";
/// Choice on a lifecycle notice that archives the mission immediately.
pub const ARCHIVE: &str = "Archive";
/// Choice on a lifecycle notice that dismisses the notice and leaves the mission paused.
pub const KEEP_PAUSED: &str = "Keep paused";
pub const KEEP_RESULT: &str = "Keep in Missions";
/// The manager reports on the brief. The chat can take another question.
pub const COMPLETION_TITLE: &str =
    "The manager marked the brief complete. Scheduled checks stopped.";
/// Choice on a bound question that ends the mission as failed.
pub const END_FAILED: &str = "End as failed";
/// How long Vapor waits for an answer to a bound question before ending the mission as failed.
pub const ASK_EXPIRY: Secs = 24 * HOUR;

// [missions.stop] Store why the mission paused. Only the open question
// can tell the reader whether the person can answer it.
const PAUSED_CHECKS: &str = "Paused at the check limit.";
const PAUSED_DEADLINE: &str = "Paused at the deadline.";
const FAILED_EXPIRED: &str = "Ended as failed after no answer before the deadline.";
const FAILED_LIMIT: &str = "Ended as failed after reaching the auto-stop limit.";

fn is_stop_status(line: &str) -> bool {
    matches!(
        line,
        PAUSED_CHECKS | PAUSED_DEADLINE | FAILED_EXPIRED | FAILED_LIMIT
        // Clear the pause on resume across an upgrade too.
        | "Paused at check limit; waiting for your answer."
        | "Paused at deadline; waiting for your answer."
    )
}

/// How an auto-stopping mission ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    Finished,
    Failed,
}

/// Which bound paused the mission and what extending it adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum LimitHit {
    Checks { limit: u32, add: u32 },
    Deadline { until: Secs, add_secs: u64 },
}

impl LimitHit {
    pub fn extend_label(self) -> String {
        match self {
            Self::Checks { add, .. } => {
                let word = if add == 1 { "check" } else { "checks" };
                format!("Allow {add} more {word}")
            }
            Self::Deadline { add_secs, .. } => format!("Extend {}", span(add_secs)),
        }
    }

    fn extend(self, policy: StopPolicy, now: Secs, checks: u32) -> StopPolicy {
        let mut next = policy;
        match self {
            Self::Checks { limit, add } => {
                next.max_checks = Some(limit.max(checks).saturating_add(add.max(1)));
                if let Some(until) = next.until
                    && until <= now
                {
                    next.until = Some(now.saturating_add(HOUR));
                }
            }
            Self::Deadline { until, add_secs } => {
                next.until = Some(now.max(until).saturating_add(add_secs.max(HOUR)));
                if let Some(max) = next.max_checks
                    && checks >= max
                {
                    next.max_checks = Some(checks.saturating_add(max.max(1)));
                }
            }
        }
        next
    }
}

/// What the rules remember about an auto-stopping mission.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Held {
    /// Manager turns completed without `done: true` since creation, brief change, or edit.
    pub checks: u32,
    /// Open bound-reached question waiting on the person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<LimitHit>,
    /// Final outcome recorded when Vapor stopped this mission automatically.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<StopOutcome>,
    /// Newest log entry acted on by auto-stop rules.
    pub heard: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundReply {
    Extend,
    EndFailed,
    Expired,
}

fn reply(entry: &Entry, hit: LimitHit) -> Option<BoundReply> {
    let key = entry.key.as_deref()?;
    if entry.kind == EntryKind::Problem {
        let obj: serde_json::Value = serde_json::from_str(key).ok()?;
        return (obj.get("expired").and_then(|v| v.as_str()) == Some(STOP_LIMIT))
            .then_some(BoundReply::Expired);
    }
    if entry.author != Author::Person || entry.kind != EntryKind::Answer {
        return None;
    }
    if let Ok(obj) = serde_json::from_str::<serde_json::Value>(key)
        && obj.get("dismissed").and_then(|v| v.as_str()) == Some(STOP_LIMIT)
    {
        return Some(BoundReply::EndFailed);
    }
    let said: Vec<Option<String>> = serde_json::from_str(key).ok()?;
    let extend = hit.extend_label();
    match &said[..] {
        [Some(k), Some(choice)] if k == STOP_LIMIT => match choice.as_str() {
            c if c == extend => Some(BoundReply::Extend),
            END_FAILED => Some(BoundReply::EndFailed),
            _ => None,
        },
        _ => None,
    }
}

/// Only the person's own brief rewrite or auto-stop edit may reset check counts and withdraw an
/// open bound question. The mission chat cannot bypass bounds by editing the brief or tightening.
fn resets_bounds(entry: &Entry) -> bool {
    entry.author == Author::Person
        && (entry.kind == EntryKind::Brief
            || (entry.kind == EntryKind::Decision && AutoStop::is_logged(&entry.text)))
}

fn span(secs: u64) -> String {
    if secs >= DAY && secs.is_multiple_of(DAY) {
        let n = secs / DAY;
        format!("{n} {}", if n == 1 { "day" } else { "days" })
    } else if secs >= HOUR {
        let n = secs.div_ceil(HOUR);
        format!("{n} {}", if n == 1 { "hour" } else { "hours" })
    } else {
        let n = secs.div_ceil(MINUTE).max(1);
        format!("{n} {}", if n == 1 { "minute" } else { "minutes" })
    }
}

fn deadline_add(mission: &MissionRecord, until: Secs) -> u64 {
    let span = until.saturating_sub(mission.created);
    if span == 0 {
        6 * HOUR
    } else {
        span.clamp(HOUR, 7 * DAY)
    }
}

fn session_busy(seen: Option<&SeenSession>) -> bool {
    seen.is_some_and(|s| {
        matches!(
            s.doing,
            Doing::Opening | Doing::Working | Doing::Asking | Doing::WaitingForUsage
        )
    })
}

pub(super) fn worker_busy(worker: &Worker, seen: Option<&SeenSession>) -> bool {
    match worker.stage {
        Stage::Queued | Stage::Opening { .. } => true,
        Stage::Open => worker.owes || worker.tell.is_some() || session_busy(seen),
        Stage::Ended {
            why: Why::Again, ..
        } => true,
        Stage::Ended { .. } => false,
    }
}

impl Manager {
    /// [missions.stop] Saved assignments that rule out a finished mission,
    /// even before the daemon gets fresh session reports.
    pub fn has_pending_work(&self) -> bool {
        self.expected_findings.is_some()
            || self.workers.iter().any(|w| worker_busy(w, None))
            || self.supervision().is_some()
    }

    /// [missions.stop] Older daemons logged assignments without a separate ID.
    /// Match the generated line to its worker, wait, or unfinished objective.
    pub fn has_pending_assignment(&self, line: &str) -> bool {
        let worker = line
            .strip_prefix("Told ")
            .and_then(|text| text.split_once(": "))
            .or_else(|| line.split_once(" starts with "));
        worker.is_some_and(|(name, _)| {
            self.workers
                .iter()
                .any(|w| w.name == name && worker_busy(w, None))
        }) || self.watches.rules.iter().any(|(key, watch)| {
            watch.once && line == format!("Set wait {key}. {}", watch.rule.reason).trim()
        }) || self.watches.objectives.iter().any(|(key, objective)| {
            objective.open() && line == format!("Objective {key} is {}.", objective.state)
        }) || self.findings.iter().any(|(key, item)| {
            item.state == vapor_proto::missions::Disposition::Open
                && line.starts_with(&format!("{:?} {key} · ", item.priority))
        })
    }
}

impl Work<'_> {
    // A new question in an already stopped mission doesn't restart its workers.
    pub(super) fn chat_holds_result(&self) -> bool {
        self.step.done
            && self.view.mission.auto_stop.is_some()
            && session_busy(self.seen(self.view.mission.chat.as_ref()))
    }

    fn workers_busy(&self) -> bool {
        self.step.manager.workers.iter().any(|w| {
            let seen = w
                .session
                .as_deref()
                .and_then(|id| self.view.seen.sessions.get(id));
            worker_busy(w, seen)
        })
    }

    fn unread_for_stop(&self) -> impl Iterator<Item = &Entry> {
        self.view.unread.iter().filter(|entry| {
            entry.seq > self.step.read_to && !self.step.manager.read_ahead.contains(&entry.seq)
        })
    }

    fn clear_stop_status(&mut self) {
        if is_stop_status(&self.step.status_line) {
            self.step.status_line.clear();
        }
    }

    pub(super) fn retire_completion(&mut self) {
        self.step.manager.done = 0;
        if self.step.done {
            self.step.done = false;
            self.step.status_line.clear();
        }
        if self.step.status == Status::Paused && self.step.manager.stop.outcome.is_some() {
            // A failed stop keeps its history and the right to extend a reached bound on resume.
            if self.step.manager.stop.outcome == Some(StopOutcome::Finished) {
                self.step.manager.stop.outcome = None;
            }
            self.step.clear_notices.push(LIFECYCLE.into());
        }
    }

    /// Applies auto-stop rules: settles bound answers and expirations, stops automatically when
    /// done, and pauses to ask the person when a check or time bound is reached.
    pub(super) fn stop(&mut self) {
        if self.step.status == Status::Archived {
            if self.step.manager.stop.asked.take().is_some() {
                self.step.withdraw.push(STOP_LIMIT.into());
            }
            if self.step.manager.stop.outcome.take().is_some() {
                self.step.clear_notices.push(LIFECYCLE.into());
            }
            return;
        }

        // [missions.turn] A worker may have held a successful decision open
        // across a new commit, a later failed replay, or a daemon restart.
        if self.block_unverified_completion() && self.view.mission.auto_stop.is_some() {
            let checks = &mut self.step.manager.stop.checks;
            *checks = checks.saturating_add(1);
        }
        // Older daemons could save new work over a finished pause. On resume
        // keep the outcome until the rule below extends any reached bounds.
        if self.step.status == Status::Paused
            && self.step.manager.stop.outcome == Some(StopOutcome::Finished)
            && (!self.step.done || self.view.manager.has_pending_work() || self.workers_busy())
        {
            self.retire_completion();
        }

        let Some(policy) = self.view.mission.auto_stop else {
            let held = &mut self.step.manager.stop;
            let had_ask = held.asked.take().is_some();
            let had_outcome = held.outcome.take().is_some();
            if had_ask {
                self.step.withdraw.push(STOP_LIMIT.into());
            }
            if had_outcome {
                self.step.clear_notices.push(LIFECYCLE.into());
            }
            if had_ask || had_outcome {
                self.clear_stop_status();
            }
            return;
        };

        // Brief edits or explicit auto-stop edits by the person reset check counters and clear
        // prior bound prompts and stop outcomes.
        let reset_seq = self
            .view
            .unread
            .iter()
            .filter(|e| e.seq > self.step.manager.stop.heard && resets_bounds(e))
            .map(|e| e.seq)
            .max();
        if let Some(seq) = reset_seq {
            let held = &mut self.step.manager.stop;
            held.heard = seq;
            held.checks = 0;
            let had_ask = held.asked.take().is_some();
            let had_outcome = held.outcome.take().is_some();
            if had_ask {
                self.step.withdraw.push(STOP_LIMIT.into());
            }
            if had_outcome {
                self.step.clear_notices.push(LIFECYCLE.into());
            }
            if had_ask || had_outcome {
                self.clear_stop_status();
            }
        }

        // Handle an answer or expiry on an open bound question.
        let mut policy = policy;
        if let Some(hit) = self.step.manager.stop.asked {
            let mut resolved = None;
            for entry in self.view.unread {
                if entry.seq <= self.step.manager.stop.heard {
                    continue;
                }
                if let Some(ans) = reply(entry, hit) {
                    resolved = Some((entry.seq, ans));
                }
            }
            if let Some((seq, ans)) = resolved {
                self.step.manager.stop.heard = seq;
                self.step.manager.stop.asked = None;
                match ans {
                    BoundReply::Extend => {
                        let extended =
                            hit.extend(policy, self.view.now, self.step.manager.stop.checks);
                        policy = extended;
                        self.step.auto_stop = Some(AutoStop::when_done(extended));
                        if self.step.manager.stop.outcome.take().is_some() {
                            self.step.clear_notices.push(LIFECYCLE.into());
                        }
                        self.clear_stop_status();
                        if self.step.status == Status::Paused {
                            self.step.status = Status::Active;
                            self.step.manager.look_at = Some(self.view.now);
                        }
                        self.line(
                            Author::Person,
                            EntryKind::Decision,
                            "Extended the auto-stop bound and resumed.".into(),
                            None,
                        );
                    }
                    BoundReply::EndFailed | BoundReply::Expired => {
                        let why = if ans == BoundReply::Expired {
                            FAILED_EXPIRED
                        } else {
                            FAILED_LIMIT
                        };
                        self.step.status = Status::Paused;
                        self.step.done = false;
                        self.step.manager.stop.outcome = Some(StopOutcome::Failed);
                        self.step.status_line = why.into();
                        self.line(Author::Vapor, EntryKind::Problem, why.into(), None);
                        self.step.notices.push(Notice {
                            key: LIFECYCLE.into(),
                            title: "Mission failed".into(),
                            body: why.into(),
                            failed: true,
                            choices: vec![ARCHIVE.into(), KEEP_PAUSED.into()],
                        });
                        return;
                    }
                }
            }
        }

        // If the person manually resumed a paused mission that had stopped or asked at a bound,
        // clear the previous outcome and relax any reached bound so work can proceed.
        if self.step.status == Status::Active {
            if let Some(outcome) = self.step.manager.stop.outcome.take() {
                self.step.clear_notices.push(LIFECYCLE.into());
                self.clear_stop_status();
                if outcome == StopOutcome::Finished {
                    self.retire_completion();
                }
                if policy
                    .max_checks
                    .is_some_and(|limit| self.step.manager.stop.checks >= limit)
                {
                    self.step.manager.stop.checks = 0;
                }
                if let Some(until) = policy.until
                    && until <= self.view.now
                {
                    let add_secs = deadline_add(self.view.mission, until);
                    let mut extended = policy;
                    extended.until = Some(self.view.now.saturating_add(add_secs));
                    policy = extended;
                    self.step.auto_stop = Some(AutoStop::when_done(extended));
                }
            }
            if let Some(hit) = self.step.manager.stop.asked.take() {
                self.step.withdraw.push(STOP_LIMIT.into());
                self.clear_stop_status();
                let extended = hit.extend(policy, self.view.now, self.step.manager.stop.checks);
                policy = extended;
                self.step.auto_stop = Some(AutoStop::when_done(extended));
            }
        }

        // [missions.stop] A late report can invalidate both a provisional
        // answer and a finished pause, including in the step that logs it.
        if self.step.done {
            // A page can include a worker's latest result beyond a gap.
            // Wait for every page before stopping. After a stop a backlog of
            // notes alone changes nothing. Startup checks the full log.
            let pending = self
                .step
                .manager
                .pending_entries(self.step.read_to, self.view.mission.last_line);
            if self.step.manager.stop.outcome.is_none()
                && pending > self.unread_for_stop().count() as u64
            {
                self.retire_completion();
                self.step.manager.look_at = Some(self.view.now);
            } else if self.step.lines.iter().any(|line| {
                line.author != Author::Manager
                    && matches!(line.kind, EntryKind::Result | EntryKind::Problem)
            }) || self.unread_for_stop().any(|entry| {
                (entry.author == Author::Person && entry.kind == EntryKind::Message)
                    || (entry.author != Author::Manager
                        && matches!(entry.kind, EntryKind::Result | EntryKind::Problem)
                        && !self.step.manager.watches.obsolete(entry))
            }) {
                self.retire_completion();
            }
        }

        if self.step.status != Status::Active || self.step.manager.turn.is_some() {
            return;
        }

        // Waiting on the chat neither extends a deadline nor buys another
        // review. A fresh message or report can wake the manager as usual.
        if self.chat_holds_result() {
            if policy.until.is_some_and(|until| self.view.now >= until) {
                self.retire_completion();
            } else if self
                .step
                .manager
                .look_at
                .is_some_and(|at| at <= self.view.now)
            {
                self.step.manager.look_at = Some(self.view.now.saturating_add(DAY));
            }
        }

        // Let the chat finish applying any new directions before publishing the result.
        if self.step.done
            && !self.chat_holds_result()
            && !self.workers_busy()
            && !self.unread_for_stop().any(|e| self.wakes(e))
        {
            self.step.status = Status::Paused;
            self.step.manager.stop.outcome = Some(StopOutcome::Finished);
            if self.step.manager.stop.asked.take().is_some() {
                self.step.withdraw.push(STOP_LIMIT.into());
            }
            let mut summary = self.step.status_line.clone();
            let counts = findings::summary(&self.step.manager.findings);
            if !counts.is_empty() {
                summary = format!("Findings at completion · {counts}\n{summary}");
            }
            self.line(
                Author::Vapor,
                EntryKind::Decision,
                "Stopped automatically because the brief is met.".into(),
                None,
            );
            self.step.notices.push(Notice {
                key: LIFECYCLE.into(),
                title: COMPLETION_TITLE.into(),
                body: summary,
                failed: false,
                choices: Vec::new(),
            });
            return;
        }

        // Check hard bounds before any further check starts.
        if !self.step.done && self.step.manager.stop.asked.is_none() {
            let hit = if let Some(limit) = policy.max_checks
                && self.step.manager.stop.checks >= limit
            {
                Some((
                    LimitHit::Checks { limit, add: limit },
                    format!(
                        "Reached {limit} {} without finishing. Extend or end as failed? \
                         Defaults to ending as failed if unanswered.",
                        if limit == 1 { "check" } else { "checks" }
                    ),
                    PAUSED_CHECKS,
                ))
            } else if let Some(until) = policy.until
                && self.view.now >= until
            {
                let add_secs = deadline_add(self.view.mission, until);
                Some((
                    LimitHit::Deadline { until, add_secs },
                    "Reached the deadline without finishing. Extend or end as failed? \
                     Defaults to ending as failed if unanswered."
                        .into(),
                    PAUSED_DEADLINE,
                ))
            } else {
                None
            };
            if let Some((hit, question, status_line)) = hit {
                self.step.status = Status::Paused;
                self.step.status_line = status_line.into();
                self.step.manager.stop.asked = Some(hit);
                let choices = vec![hit.extend_label(), END_FAILED.into()];
                self.line(
                    Author::Vapor,
                    EntryKind::Question,
                    format!(
                        "Asked the person ({STOP_LIMIT}): {question} [{}]",
                        choices.join(" / ")
                    ),
                    None,
                );
                self.step.asks.push(Question {
                    key: STOP_LIMIT.into(),
                    question,
                    choices,
                    expires: Some(self.view.now.saturating_add(ASK_EXPIRY)),
                });
            }
        }
    }

    /// Clamps the next wake to an active auto-stop deadline so Vapor pauses promptly on time.
    pub(super) fn stop_deadline(&self) -> Option<Secs> {
        let policy = self
            .step
            .auto_stop
            .map_or(self.view.mission.auto_stop, |a| {
                a.apply(self.view.mission.auto_stop)
            });
        policy.and_then(|p| p.until)
    }
}

// [missions.turn]
#[test]
fn an_open_worker_can_hold_the_mission_for_three_independent_reasons() {
    use vapor_proto::home::Family;
    let mut worker: Worker = serde_json::from_value(serde_json::json!({
        "name": "w1", "brief": "Run checks", "model": Family::Opus, "stage": "open"
    }))
    .unwrap();
    assert!(!worker_busy(&worker, None));
    worker.owes = true;
    assert!(worker_busy(&worker, None));
    worker.owes = false;
    worker.tell = Some(serde_json::from_str(r#"{"text":"Retry"}"#).unwrap());
    assert!(worker_busy(&worker, None));
    worker.tell = None;
    let mut seen = SeenSession {
        doing: Doing::Working,
        turn: None,
        silent: 0,
        landing: None,
        elsewhere: None,
    };
    assert!(worker_busy(&worker, Some(&seen)));
    seen.doing = Doing::Idle { since: 42 };
    assert!(!worker_busy(&worker, Some(&seen)));
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
