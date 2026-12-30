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

    pub fn blocks_assignments(&self, now: Secs) -> bool {
        self.expired(now) || self.awaiting_run() || self.plan.notify_only
    }

    pub fn expired(&self, now: Secs) -> bool {
        self.plan.report_at.is_some_and(|at| now >= at)
    }
}

impl<'a> View<'a> {
    pub fn poll_due(&self) -> Option<&'a str> {
        let m = self.manager;
        if self.mission.status != Status::Active
            || !m.awaiting_run()
            || m.expired(self.now)
            || self.now < m.wake.poll_at
        {
            return None;
        }
        m.plan.github_run.as_deref()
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
