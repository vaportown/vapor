// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] One status for the whole Needs you list.
//! Rex decides which visits count as read. Nothing about the source or its words leaves Home.

use crate::queue;
use std::collections::{HashMap, HashSet};
use vapor_proto::home::{Need, NeedKind, Reply};
use vapor_vt::{ProgramStatus, StatusReport, encode_status_report};

/// Clearing the root would also erase statuses from other programs in this pane.
const ID: &str = "vapor-needs";

/// [queue.first] The replay in alert_tradeoff selects this interval.
/// Changes to the tap guard must not change which alerts reach Rex.
const BURST_MS: u64 = 400;

type Version = (String, String);

#[derive(Default)]
struct Queue {
    active: HashSet<Version>,
    only_results: bool,
}

impl Queue {
    // [missions.stop] A completed result only has a status when nothing else needs attention.
    fn snapshot(needs: &[Need], baseline: bool) -> Self {
        let visible = needs.iter().filter(|n| baseline || !n.waiting_for_info());
        let only_results = visible.clone().all(queue::completed);
        let active = visible
            .filter(|n| only_results || !queue::completed(n))
            .map(|n| {
                if baseline {
                    queue::version(n)
                } else {
                    queue::review_version(n)
                }
            })
            .collect();
        Self {
            active,
            only_results,
        }
    }

    fn signals(&self, previous: &Self) -> bool {
        !self.active.is_empty()
            && (self.only_results != previous.only_results
                || !self.active.is_subset(&previous.active))
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Counts {
    pub baseline: u64,
    pub sent: u64,
    pub grouped: u64,
}

/// How many ordinary questions reached one minute in the queue. Keep only
/// versions whose result is unknown. Never keep question text or start a timer.
#[derive(Default)]
pub(crate) struct Waits {
    pending: HashMap<Version, (u64, bool)>,
    // (Reached a minute, observed) for grouped and other ordinary questions.
    known: [(u64, u64); 2],
    // The feed broke before we could observe an outcome.
    pub(crate) lost: [u64; 2],
}

const MINUTE: u64 = 60_000;

impl Waits {
    fn observe(&mut self, ms: u64, live: Option<&Queue>) {
        self.pending.retain(|version, entry| {
            let (start, grouped) = *entry;
            let late = ms.saturating_sub(start) >= MINUTE;
            if !late {
                let Some(queue) = live else {
                    self.lost[usize::from(!grouped)] += 1;
                    return false;
                };
                if queue.active.contains(version) {
                    return true;
                }
            }
            let (long, total) = &mut self.known[usize::from(!grouped)];
            *long += u64::from(late);
            *total += 1;
            false
        });
    }

    /// Include unanswered questions even when nothing else has changed.
    pub(crate) fn summary(&self, ms: u64) -> Option<[(u64, u64); 2]> {
        let mut counts = self.known;
        for &(start, grouped) in self.pending.values() {
            if ms.saturating_sub(start) >= MINUTE {
                let (long, total) = &mut counts[usize::from(!grouped)];
                *long += 1;
                *total += 1;
            }
        }
        counts
            .iter()
            .all(|&(_, total)| total != 0)
            .then_some(counts)
    }
}

/// One anchor per session. A second question never extends the window.
struct Burst {
    first: Version,
    changed: u64,
    at: u64,
}

fn within(first: u64, next: u64, window: u64) -> bool {
    next.checked_sub(first).is_some_and(|age| age < window)
}

#[derive(Default)]
pub(crate) struct RexNeeds {
    baseline: Queue,
    live: Queue,
    bursts: HashMap<String, Burst>,
    pub counts: Counts,
    pub away: Counts,
    pub waits: Waits,
}

fn ordinary(n: &Need) -> Option<(&str, u64)> {
    // [queue.first] Only mailbox versions are millisecond timestamps.
    // Client forms have their own versions. A later revision can have a
    // timestamp from a different second than the one the row opened in.
    let changed = n.seen.parse::<u64>().ok()?;
    if n.kind != NeedKind::Question
        || changed / 1_000 != n.since
        || n.reply == Reply::Pane
        || n.decision.is_some()
        || n.mission.is_some()
        || n.held.is_some()
        || n.until.is_some()
        || n.care
        || n.unchecked
        || n.failed
    {
        return None;
    }
    let session = n.session.as_deref().filter(|id| !id.is_empty())?;
    Some((session, changed))
}

impl RexNeeds {
    pub(crate) fn publish(&mut self, needs: &[Need], ms: u64, away: bool) -> Option<String> {
        let before = self.counts;
        let report = self.update(needs, ms);
        if away {
            self.away.baseline += self.counts.baseline - before.baseline;
            self.away.sent += self.counts.sent - before.sent;
            self.away.grouped += self.counts.grouped - before.grouped;
        }
        report
    }

    pub(crate) fn update(&mut self, needs: &[Need], ms: u64) -> Option<String> {
        self.with_window(needs, ms, BURST_MS)
    }

    /// A reconnect can't link an old burst to an unseen change. Keep the previously
    /// reported versions so receiving the identical snapshot doesn't alert again.
    pub(crate) fn interrupted(&mut self, ms: u64) {
        self.bursts.clear();
        self.waits.observe(ms, None);
    }

    fn with_window(&mut self, needs: &[Need], ms: u64, window: u64) -> Option<String> {
        let baseline = Queue::snapshot(needs, true);
        if !baseline.only_results && baseline.signals(&self.baseline) {
            self.counts.baseline += 1;
        }
        self.baseline = baseline;

        let current = Queue::snapshot(needs, false);
        self.waits.observe(ms, Some(&current));
        let previous = std::mem::replace(&mut self.live, current);
        // A revised question can replace its old ID in this frame or the
        // next. Never infer one continuing batch from a disappearing row.
        if !previous.active.is_subset(&self.live.active) {
            self.bursts.clear();
        }
        self.bursts
            .retain(|_, b| self.live.active.contains(&b.first) && within(b.at, ms, window));
        if self.live.active.is_empty() {
            return (!previous.active.is_empty())
                .then(|| format!("\x1b]7501;state=clear:id={ID}\x1b\\"));
        }
        if !self.live.signals(&previous) {
            return None;
        }
        if !self.live.only_results {
            // Measure both intervals independently. A delayed feed can
            // deliver unrelated questions close together. Neither clock
            // has to agree with the other about the time of day.
            let new = needs.iter().filter(|n| {
                !queue::completed(n)
                    && !n.waiting_for_info()
                    && !previous.active.contains(&queue::review_version(n))
            });
            // One update can contain several changes in display order.
            // Pick the earliest uncovered question per session. An alert
            // for a permission or another session cannot restart a burst.
            let mut starts = HashMap::new();
            let mut grouped = !previous.only_results;
            for n in new.clone() {
                let Some((session, changed)) = ordinary(n) else {
                    grouped = false;
                    continue;
                };
                if self
                    .bursts
                    .get(session)
                    .is_some_and(|b| within(b.changed, changed, window))
                {
                    continue;
                }
                grouped = false;
                let first = starts.entry(session).or_insert((changed, n));
                if (changed, &n.id) < (first.0, &first.1.id) {
                    *first = (changed, n);
                }
            }
            for (session, (changed, n)) in starts {
                self.bursts.insert(
                    session.into(),
                    Burst {
                        first: queue::version(n),
                        changed,
                        at: ms,
                    },
                );
            }
            for n in new {
                if ordinary(n).is_some() {
                    self.waits.pending.insert(queue::version(n), (ms, grouped));
                }
            }
            if grouped {
                self.counts.grouped += 1;
                return None;
            }
            self.counts.sent += 1;
        }
        let mut report = if self.live.only_results {
            StatusReport::from_vapor(ProgramStatus::Done, queue::RESULTS)
        } else {
            StatusReport::from_vapor(ProgramStatus::Blocked, "Needs you")
        };
        report.id = Some(ID.into());
        Some(encode_status_report(&report))
    }
}

#[cfg(test)]
mod tests;
