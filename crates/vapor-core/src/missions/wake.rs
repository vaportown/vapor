// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Wake conditions are durable. Only the daemon can supply observations.
use super::*;
use crate::monitors::{GithubRunObservation, parse_github_run_target};
use vapor_proto::monitors::MonitorTarget;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wake {
    pub judging: bool,
    pub reason: String,
    pub poll_at: Secs,
    pub errors: u32,
    pub observed_at: Option<Secs>,
    pub reported_at: Option<Secs>,
}

/// Keep private query strings and arbitrary hosts out of stored wake rules.
pub fn target(raw: &str) -> Result<String, String> {
    let MonitorTarget::GithubRun {
        host, repo, run_id, ..
    } = parse_github_run_target(raw)?
    else {
        return Err(
            "Use --wait build=github_run:owner/repo#42@2 for a numbered GitHub attempt.".into(),
        );
    };
    if !host.is_empty() && host != "github.com" {
        return Err("Choose a workflow on github.com.".into());
    }
    Ok(format!("{repo}#{run_id}"))
}

/// One snapshot drives the whole planning pass. Only the host can commit
/// a step, compare an observed revision or charge an approved turn.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Decision {
    pub(super) expired: bool,
    pub(super) blocked: bool,
    due: bool,
    pub(super) chat: bool,
}

#[derive(Debug, Clone, Copy)]
struct Conditions {
    report: Option<Secs>,
    waiting: bool,
    notify: bool,
    active: bool,
    quiet: bool,
    has_chat: bool,
    poll: Secs,
}

impl Conditions {
    #[cfg(feature = "blood")]
    fn linked(self, now: Secs) -> Option<Decision> {
        let flags = u8::from(self.report.is_some())
            | (u8::from(self.waiting) << 1)
            | (u8::from(self.notify) << 2)
            | (u8::from(self.active) << 3)
            | (u8::from(self.quiet) << 4)
            | (u8::from(self.has_chat) << 5);
        let mask = crate::blood::mission(flags, now, self.report.unwrap_or_default(), self.poll)?;
        Some(Decision {
            expired: mask & 1 != 0,
            blocked: mask & 2 != 0,
            due: mask & 4 != 0,
            chat: mask & 8 != 0,
        })
    }

    fn portable(self, now: Secs) -> Decision {
        let expired = self.report.is_some_and(|at| now >= at);
        Decision {
            expired,
            blocked: expired || self.waiting || self.notify,
            due: self.active && self.waiting && !expired && now >= self.poll,
            chat: !self.quiet || self.has_chat,
        }
    }
}

impl Manager {
    pub fn turn_model(&self, client: Client, repairs: u32) -> Option<Family> {
        if !self.wake.judging {
            return manager_model(client, repairs);
        }
        if let Some(model) = self.plan.judge_model {
            return (model.client() == client).then_some(model);
        }
        match client {
            Client::Claude => Some(Family::Sonnet),
            Client::Codex => Some(Family::Sol),
            _ => None,
        }
    }

    fn awaiting_run(&self) -> bool {
        self.plan.github_run.is_some() && self.wake.observed_at.is_none()
    }

    pub(super) fn decision(&self, now: Secs, active: bool, has_chat: bool) -> Decision {
        let conditions = Conditions {
            report: self.plan.report_at,
            waiting: self.awaiting_run(),
            notify: self.plan.notify_only,
            active,
            quiet: self.plan.quiet_start(),
            has_chat,
            poll: self.wake.poll_at,
        };
        #[cfg(feature = "blood")]
        if let Some(step) = conditions.linked(now) {
            return step;
        }
        conditions.portable(now)
    }

    pub fn blocks_assignments(&self, now: Secs) -> bool {
        self.decision(now, false, false).blocked
    }

    pub fn expired(&self, now: Secs) -> bool {
        self.decision(now, false, false).expired
    }
}

impl<'a> View<'a> {
    pub fn poll_due(&self) -> Option<&'a str> {
        let run = self.manager.plan.github_run.as_deref()?;
        let active = self.mission.status == Status::Active;
        self.manager
            .decision(self.now, active, self.mission.chat.is_some())
            .due
            .then_some(run)
    }

    /// Ignore stale responses, including a completion delivered after pause and resume.
    pub fn observed(
        self,
        revision: u64,
        run: &str,
        observation: &GithubRunObservation,
    ) -> Option<Step> {
        if self.mission.revision != revision || self.poll_due()? != run {
            return None;
        }
        let mut work = Work::new(self);
        let manager = &mut work.step.manager;
        let wake = &mut manager.wake;
        match observation {
            GithubRunObservation::Poll { status, conclusion } if status == "completed" => {
                let outcome = conclusion
                    .as_deref()
                    .filter(|s| {
                        matches!(
                            *s,
                            "success"
                                | "failure"
                                | "cancelled"
                                | "skipped"
                                | "neutral"
                                | "timed_out"
                                | "action_required"
                                | "stale"
                                | "startup_failure"
                        )
                    })
                    .unwrap_or("unknown outcome");
                wake.observed_at = Some(self.now);
                wake.errors = 0;
                let text = format!("GitHub run {run} finished with {outcome}.");
                wake.reason = text.clone();
                manager.look_at = Some(self.now);
                if manager.plan.notify_only {
                    work.step.status_line.clear();
                    work.pause_and_report(&text);
                } else {
                    work.step.status_line = text.clone();
                    work.line(Author::Vapor, EntryKind::Message, text, None);
                }
            }
            result => {
                if let GithubRunObservation::Error(why) = result {
                    wake.errors = wake.errors.saturating_add(1);
                    // Never persist stderr from gh. Give the manager a local
                    // diagnostic without echoing private run or account data.
                    wake.reason = if why.starts_with("the gh command is not installed") {
                        "Vapor cannot find gh. Install it on the computer running Vapor. Vapor will retry."
                    } else if why.starts_with("gh did not answer within ") {
                        "The GitHub check timed out. Vapor will retry."
                    } else {
                        "GitHub check failed. Check the run ID and gh access to the repository. Vapor will retry."
                    }.into();
                } else {
                    wake.errors = 0;
                    wake.reason = "Waiting for the GitHub run to finish.".into();
                }
                wake.poll_at = self.now + (MINUTE << wake.errors.min(5)).min(30 * MINUTE);
                manager.look_at = Some(wake.poll_at);
                work.step.status_line = wake.reason.clone();
            }
        }
        work.finish()
    }
}

impl Work<'_> {
    pub(super) fn report_deadline(&mut self) {
        // A temporary rate limit says nothing about the work that remains.
        if self.step.status_line == HOURLY_WAIT {
            self.step.status_line = self
                .step
                .manager
                .before_hourly_wait
                .take()
                .unwrap_or_default();
        }
        self.pause_and_report("Vapor paused automatically at the report time.");
    }

    pub(super) fn pause_and_report(&mut self, reason: &str) {
        self.step.status = Status::Paused;
        self.step.done = false;
        let manager = &mut self.step.manager;
        manager.done = 0;
        manager.wake.reason = reason.into();
        if manager.wake.reported_at.is_some() {
            return;
        }
        manager.wake.reported_at = Some(self.view.now);
        let active = manager.workers.iter().filter(|w| !w.ended()).count();
        let summary = if manager.awaiting_run() {
            "The workflow outcome is unknown."
        } else {
            &self.step.status_line
        };
        let status = redact_secrets(summary)
            .chars()
            .take(700)
            .collect::<String>();
        let checks = self
            .view
            .mission
            .checks
            .as_ref()
            .map_or(String::new(), |c| format!(" {}", c.summary()));
        let turns = manager.turns;
        let turn = if turns == 1 { "turn" } else { "turns" };
        let workers = if active == 1 {
            "worker remains"
        } else {
            "workers remain"
        };
        let body = format!("{reason} {turns} manager {turn}. {active} {workers}. {status}{checks}");
        self.step.status_line = body.trim().to_owned();
        self.step.notices.push(Notice {
            key: vapor_proto::missions::PROGRESS_REPORT.into(),
            title: "Mission report".into(),
            body: self.step.status_line.clone(),
            failed: false,
            choices: Vec::new(),
        });
        self.line(
            Author::Vapor,
            EntryKind::Result,
            self.step.status_line.clone(),
            None,
        );
    }
}

#[cfg(all(test, feature = "blood"))]
#[test]
fn linked_decision_matches_every_planner_state_at_both_boundaries() {
    for bits in 0_u8..64 {
        for (report, poll) in [(0, 0), (5, 7), (7, 5), (5, 5), (u64::MAX, u64::MAX)] {
            let conditions = Conditions {
                report: (bits & 1 != 0).then_some(report),
                waiting: bits & 2 != 0,
                notify: bits & 4 != 0,
                active: bits & 8 != 0,
                quiet: bits & 16 != 0,
                has_chat: bits & 32 != 0,
                poll,
            };
            for now in [0, 1, 4, 5, 6, 7, 8, u64::MAX - 1, u64::MAX] {
                assert_eq!(
                    conditions.linked(now),
                    Some(conditions.portable(now)),
                    "{conditions:?} at {now}"
                );
            }
        }
    }
}
