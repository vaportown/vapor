// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [shepherd.disk] Join an optional account reading to local ownership.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use vapor_proto::TrackedPrAction;
use vapor_proto::shepherd_sweep::{GithubSweep, PrOwner, PrReview};

use super::{SweepInput, is_closed_phase, is_live_state, is_merged_phase};
use crate::shepherd::DEFAULT_STALE_AFTER_SECS;

/// Metadata from GitHub.com. Never use a local poll time as the PR's age.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoredPr {
    pub repo: String,
    pub pr: u64,
    pub head_sha: String,
    pub draft: bool,
    pub auto_merge: bool,
    pub held: bool,
    pub archived: bool,
    pub updated_at_secs: u64,
}

pub(super) struct Coverage {
    pub(super) tracked: Vec<bool>,
    pub(super) reminders: Vec<bool>,
    pub(super) held: Vec<bool>,
    pub(super) github: Option<GithubSweep>,
}

#[derive(Default)]
struct Local<'a> {
    tracked: Option<usize>,
    reminder: Option<usize>,
    linked: bool,
    ended_heads: BTreeSet<&'a str>,
    watch: bool,
    held: bool,
    covered_by_inventory: bool,
}

impl<'a> Local<'a> {
    fn remember(&mut self, owners: &BTreeMap<&str, bool>, id: &str, head: Option<&'a str>) {
        match owners.get(id) {
            Some(true) => self.linked = true,
            Some(false) => self.ended_heads.extend(head),
            None => {}
        }
    }

    // A recent update rules out inactivity. A failure or pending review on
    // that commit can already need attention, even after a quiet poll.
    fn current_signal(&self, input: &SweepInput, head: &str) -> Option<TrackedPrAction> {
        let signal = |action| match action {
            TrackedPrAction::None | TrackedPrAction::Stale | TrackedPrAction::MergedFollowup => {
                None
            }
            _ => Some(action),
        };
        if let Some(index) = self.tracked {
            let pr = &input.prs[index];
            if !pr.state.eq_ignore_ascii_case("open") {
                return None;
            }
            if pr.has_signal() {
                if pr.head_sha != head {
                    return None;
                }
                return if pr.conflicting {
                    Some(TrackedPrAction::Conflict)
                } else if pr.checks_failed {
                    Some(TrackedPrAction::ChecksFailed)
                } else {
                    signal(pr.last_action)
                };
            }
        }
        let rv = &input.revivals[self.reminder?];
        signal(rv.action).filter(|_| rv.head_sha == head)
    }
}

// The collector qualifies repositories on other hosts with the host name.
fn key(repo: &str, number: u64) -> (String, u64) {
    (repo.to_ascii_lowercase(), number)
}

pub(super) fn coverage(input: &SweepInput, live: &BTreeSet<&str>) -> Coverage {
    let mut records = BTreeMap::new();
    let mut owners = BTreeMap::new();
    for session in &input.sessions {
        let linked = is_live_state(session.state)
            || live.contains(session.id.as_str())
            || (session.mission_id.is_some()
                && session.mission_status.as_deref() != Some("archived"));
        for id in std::iter::once(&session.id).chain(&session.wrapper_session_id) {
            owners
                .entry(id.as_str())
                .and_modify(|owner| *owner |= linked)
                .or_insert(linked);
        }
    }
    for (i, pr) in input.prs.iter().enumerate() {
        let record = records
            .entry(key(&pr.repo, pr.pr))
            .or_insert_with(Local::default);
        // Older stores can hold two watches for one URL, for example
        // github.com and github.com:443. Use one observation, but keep
        // ownership evidence from every open watch.
        let order = |index: usize| {
            let row = &input.prs[index];
            (
                row.state.eq_ignore_ascii_case("open"),
                row.updated_at_secs,
                &row.id,
            )
        };
        if record.tracked.is_none_or(|old| order(i) > order(old)) {
            record.tracked = Some(i);
        }
        if pr.state.eq_ignore_ascii_case("open")
            && let Some(owner) = pr.origin_session.as_deref()
        {
            record.remember(&owners, owner, Some(&pr.head_sha));
        }
    }
    for watch in &input.landings {
        if is_merged_phase(&watch.phase) || is_closed_phase(&watch.phase) {
            continue;
        }
        let record = records.entry(key(&watch.repo, watch.pr)).or_default();
        record.held |= watch.detail == crate::landing::HELD;
        record.watch |= watch.next_poll_secs.is_some();
        for id in &watch.sessions {
            record.remember(&owners, id, watch.head_sha.as_deref());
        }
    }
    let mut reminders = vec![true; input.revivals.len()];
    for (i, rv) in input.revivals.iter().enumerate() {
        // A follow-up is a separate obligation after merge. Keep it visible.
        if rv.action == TrackedPrAction::MergedFollowup {
            reminders[i] = false;
            continue;
        }
        let record = records.entry(key(&rv.repo, rv.pr)).or_default();
        if let Some(id) = rv.origin_session.as_deref() {
            record.remember(&owners, id, Some(&rv.head_sha));
        }
        let order = |index: usize| {
            let row = &input.revivals[index];
            (row.created_at_secs, &row.event_key)
        };
        if record.reminder.is_none_or(|old| order(i) > order(old)) {
            record.reminder = Some(i);
        }
    }
    let github = input.github.as_ref().map(|items| {
        let mut report = GithubSweep {
            open: items.len(),
            ..Default::default()
        };
        for item in items {
            let id = key(&item.repo, item.pr);
            let assigned = input.work_prs.contains(&id);
            let record = records.entry(id).or_default();
            record.covered_by_inventory = true;
            record.held = item.held || item.archived;
            let age_secs = input.now_secs.saturating_sub(item.updated_at_secs);
            if item.archived {
                report.archived += 1;
            } else if item.held {
                report.held += 1;
            } else if assigned || record.linked || record.watch {
                report.linked += 1;
            } else if age_secs < DEFAULT_STALE_AFTER_SECS {
                report.recent += 1;
                record.covered_by_inventory =
                    record.current_signal(input, &item.head_sha).is_none();
            } else {
                report.review.push(PrReview {
                    repo: item.repo.clone(),
                    pr: item.pr,
                    head_sha: item.head_sha.clone(),
                    draft: item.draft,
                    auto_merge: item.auto_merge,
                    age_secs,
                    last_signal: record.current_signal(input, &item.head_sha),
                    owner: if record.ended_heads.contains(item.head_sha.as_str()) {
                        PrOwner::SessionEnded
                    } else {
                        PrOwner::Unknown
                    },
                });
            }
        }
        report.review.sort_unstable_by(|a, b| {
            (a.owner, !a.auto_merge, Reverse(a.age_secs), &a.repo, a.pr).cmp(&(
                b.owner,
                !b.auto_merge,
                Reverse(b.age_secs),
                &b.repo,
                b.pr,
            ))
        });
        report
    });
    let mut tracked = vec![true; input.prs.len()];
    for (id, record) in &records {
        let skip = |origin: Option<&str>| {
            record.covered_by_inventory
                || record.held
                || input.work_prs.contains(id)
                || (record.linked && !origin.is_some_and(|o| owners.get(o) == Some(&true)))
        };
        if let Some(index) = record.tracked {
            let pr = &input.prs[index];
            tracked[index] = skip(pr.origin_session.as_deref());
            if !pr.state.eq_ignore_ascii_case("open")
                || pr.has_signal()
                || record.reminder.is_none()
            {
                continue;
            }
            // Preserve a pending review even after a later quiet poll.
            tracked[index] = true;
        }
        if let Some(index) = record.reminder {
            reminders[index] = skip(input.revivals[index].origin_session.as_deref());
        }
    }
    let held = input
        .landings
        .iter()
        .map(|watch| {
            records
                .get(&key(&watch.repo, watch.pr))
                .is_some_and(|r| r.held)
        })
        .collect();
    Coverage {
        tracked,
        reminders,
        held,
        github,
    }
}
