// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! How far the pull request is that a session lands with `vapor land`.

use crate::landing::phase_of;
use crate::state::DaemonState;
use serde::Deserialize;
use serde_json::Value;
use vapor_proto::home::{Live, PullState, Secs};
use vapor_proto::{LANDING_FACET, LandingPhase};
use vapor_store::landings::LandingRow;

/// How long a result shows once the session has moved on.
const AFTER: Secs = 60 * 60;
/// The most of a session's landings that are looked at, the newest ones.
const MOST: usize = 20;

/// One session's watches. Read the store only after a landing took a step.
#[derive(Default)]
pub(in crate::home) struct Pulls {
    /// What the session's record carries. Without it, no landing ever named the session.
    facet: Option<Value>,
    step: u64,
    pulls: Vec<Pull>,
}

impl Pulls {
    pub(in crate::home) fn read(&mut self, state: &DaemonState, session: &str) -> Vec<Pull> {
        // Before the store, so that a step during the read brings it back here.
        let step = state.landing_notes().steps();
        let Some((facet, idle_since)) = state
            .with_tasks(|tasks| {
                let task = tasks.by_id(session)?;
                let facet = task.facets.get(LANDING_FACET)?.clone();
                let idle = (task.state == vapor_proto::TaskState::Idle)
                    .then(|| crate::tasks::state_since(task));
                Some((facet, idle))
            })
            .flatten()
        else {
            *self = Self::default();
            return Vec::new();
        };
        if step != self.step || self.facet.as_ref() != Some(&facet) {
            self.pulls = stored(state, session).unwrap_or_default();
            (self.step, self.facet) = (step, Some(facet));
        }
        // [sessions.live] A settled answer can be older than the result.
        // Reconsider on every read, even when the landing has stopped polling.
        if let Some(since) = idle_since {
            // Keep the current watch first for the live line. A different
            // pull request can finish while that watch waits for review.
            let active = self.pulls.first().filter(|p| p.ended.is_none());
            let results = self
                .pulls
                .iter()
                .filter(|p| p.ended.is_some_and(|at| at >= since));
            return active
                .into_iter()
                .cloned()
                .chain(results.cloned().map(|pull| Pull { keep: true, ..pull }))
                .collect();
        }
        self.pulls.first().cloned().into_iter().collect()
    }
}

/// Running watches first, then the most recent results. The session summary
/// lists all running watches while the live line follows the newest one.
fn stored(state: &DaemonState, session: &str) -> Option<Vec<Pull>> {
    let store = state.vapor_store().ok()?;
    let rows = store.landings_of(&state.host_id().0, session, MOST).ok()?;
    let mut pulls: Vec<_> = rows.iter().filter_map(Pull::of).collect();
    pulls.sort_by_key(|pull| pull.ended.map(std::cmp::Reverse));
    Some(pulls)
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::home) struct Pull {
    repo: Option<String>,
    number: u64,
    state: PullState,
    passed: u32,
    checks: u32,
    /// When it was merged or closed.
    ended: Option<Secs>,
    keep: bool,
}

/// The parts of a landing's stored state that a line needs.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Checks {
    checks_passed: u32,
    checks_total: u32,
    required_ready: bool,
    detail: String,
    merged_at: Option<Secs>,
}

/// [sessions.live] Render only known reasons, never forge-provided job text.
pub(in crate::home) fn landing_line(row: &vapor_store::landings::SessionLanding) -> Option<String> {
    if !vapor_core::landing::valid_repo(&row.repo) {
        return None;
    }
    let checks: Checks = serde_json::from_str(&row.state_json).unwrap_or_default();
    let detail = crate::landing::base_detail(&checks.detail);
    let needs_action = detail == vapor_core::landing::WORKFLOW_ACTION
        || detail.starts_with(vapor_core::landing::CHECK_ACTION);
    let label = match row.phase {
        LandingPhase::Merged | LandingPhase::Abandoned => return None,
        LandingPhase::Advisory => "merged, checking other jobs".into(),
        _ if row.cancelling && row.phase != LandingPhase::Failed => "cancelling".into(),
        // A narrow tile may cut off the repository name.
        _ if needs_action => {
            return Some(format!("CI needs action on {}#{}", row.repo, row.pr));
        }
        LandingPhase::Failed => match detail {
            vapor_core::landing::RERUN_CONFLICT => "checks passed, merge conflicts",
            vapor_core::landing::RERUN_INCOMPLETE => "rerun incomplete",
            vapor_core::landing::RERUN_PASSED => "rerun passed",
            vapor_core::landing::RERUN_PENDING => "rerunning checks",
            _ => "checks failed",
        }
        .into(),
        _ if detail == "held by the hold label" => "held".into(),
        _ if detail == "draft" => "draft".into(),
        _ if detail.starts_with("has merge conflicts") => "merge conflicts".into(),
        _ if detail.contains("review") => "waiting for review".into(),
        _ if detail == vapor_core::landing::MERGE_REFUSED => "merge refused".into(),
        _ if detail == vapor_core::landing::MERGE_MISSING => "merge request missing".into(),
        _ if detail == vapor_core::landing::MERGE_RECHECK => "rechecking merge".into(),
        _ if checks.checks_total > checks.checks_passed => format!(
            "{}/{} checks passed",
            checks.checks_passed, checks.checks_total
        ),
        LandingPhase::Merging if row.queued => "merge queued".into(),
        LandingPhase::Merging => "merging".into(),
        LandingPhase::Checking if checks.required_ready => "checks passed".into(),
        LandingPhase::Checking => "checking".into(),
    };
    Some(format!("{}#{} {label}", row.repo, row.pr))
}

impl Pull {
    fn of(row: &LandingRow) -> Option<Self> {
        let checks: Checks = serde_json::from_str(&row.state_json).unwrap_or_default();
        let (state, ended) = match phase_of(row) {
            LandingPhase::Failed => (PullState::Failed, None),
            // Somebody can ask for the merge before the checks have passed, so the phase
            // alone doesn't say it.
            LandingPhase::Checking | LandingPhase::Merging if checks.required_ready => {
                (PullState::Ready, None)
            }
            LandingPhase::Checking if checks.detail.starts_with("has merge conflicts") => {
                (PullState::Conflicting, None)
            }
            LandingPhase::Checking | LandingPhase::Merging => (PullState::Checking, None),
            LandingPhase::Merged | LandingPhase::Advisory => {
                let at = checks.merged_at.unwrap_or(row.updated);
                (PullState::Merged, Some(at))
            }
            LandingPhase::Abandoned if checks.detail.starts_with("closed without merging") => {
                (PullState::ClosedUnmerged, Some(row.updated))
            }
            // Nobody watches it any more, so nobody knows how it goes on.
            LandingPhase::Abandoned => return None,
        };
        Some(Self {
            repo: (ended.is_some() && vapor_core::landing::valid_repo(&row.repo))
                .then(|| row.repo.clone()),
            number: row.pr,
            state,
            passed: checks.checks_passed,
            checks: checks.checks_total,
            ended,
            keep: false,
        })
    }

    pub(super) fn live(&self, clock: Secs) -> Option<Live> {
        let shows = self.keep
            || self
                .ended
                .is_none_or(|ended| clock < ended.saturating_add(AFTER));
        shows.then(|| Live::Pull {
            repo: self.repo.clone(),
            number: self.number,
            state: self.state,
            passed: self.passed,
            checks: self.checks,
        })
    }
}

#[cfg(test)]
#[path = "pull_tests.rs"]
mod tests;
