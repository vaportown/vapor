// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] One project's local counts. The dimensions have fixed
//! vocabularies. No field accepts query text, paths, or writer names.

use serde::{Deserialize, Serialize};

pub const MAX_DAYS: u32 = 30;
/// The last bucket holds calls above the largest bound.
pub const LATENCY_US: [u64; 14] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000,
    1_000_000, 5_000_000,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Caller {
    Session,
    Standalone,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Board,
    File,
    Topic,
    Search,
    Ask,
    History,
    Status,
    Changes,
    Next,
    Note,
    Decide,
    Work,
    Reserve,
    Renew,
    Done,
    Finish,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Stats {
    pub days: u32,
    /// Start of the latest UTC day, in Unix seconds.
    pub through_day: u64,
    pub recording: bool,
    /// Included calls awaiting a write on this store handle.
    pub pending: u64,
    pub latency_bounds_us: [u64; LATENCY_US.len()],
    pub total: Counts,
    pub rows: Vec<Row>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<Storage>,
}

/// [field.project] A point-in-time count across this board's history.
/// Body sizes exclude indexes, metadata, and the rest of the shared database.
#[derive(Debug, Serialize, Deserialize)]
pub struct Storage {
    pub notes: u64,
    pub decisions: u64,
    pub replaced: u64,
    pub active: u64,
    pub finished: u64,
    pub expired: u64,
    pub renewals: u64,
    pub body_bytes: u64,
    pub past_work_body_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Row {
    pub day: u64,
    pub operation: Operation,
    pub caller: Caller,
    #[serde(flatten)]
    pub counts: Counts,
}

fn zero(n: &u64) -> bool {
    *n == 0
}

// Keep the persisted counters and their rollup in step. Omit zeroes so an
// empty metric costs no space on disk or in an agent's context.
macro_rules! counters {
    ($($counter:ident),* $(,)?) => {
        #[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct Counts {
            $(#[serde(skip_serializing_if = "zero")]
            pub $counter: u64,)*
            pub latency: [u64; LATENCY_US.len() + 1],
            pub max_us: u64,
            /// Upper bound of the bucket holding the 95th percentile.
            #[serde(skip_serializing_if = "Option::is_none")]
            pub p95_us: Option<u64>,
        }

        impl Counts {
            pub fn add(&mut self, other: &Self) {
                $(self.$counter = self.$counter.saturating_add(other.$counter);)*
                for (sum, delta) in self.latency.iter_mut().zip(other.latency) {
                    *sum = sum.saturating_add(delta);
                }
                self.max_us = self.max_us.max(other.max_us);
                self.p95_us = self.percentile_bound();
            }
        }
    };
}

counters!(
    calls,
    // [field.project] Sum of disjoint intervals from successful daemon
    // reads. Older clients and standalone commands have no timed_reads.
    timed_reads,
    caller_us,
    project_us,
    store_us,
    reader_us,
    records_us,
    chapters_us,
    activity_samples,
    active_sessions_sum_60s,
    calls_with_four_sessions_60s,
    dropped,
    errors,
    hits,
    misses,
    peer_hits,
    peer_records,
    own_records,
    unattributed_records,
    peer_notes,
    repeat_peer_notes_30m,
    peer_notes_over_day,
    peer_notes_over_week,
    peer_decisions,
    peer_active_work,
    chapters,
    chapter_lookups,
    chapter_hits,
    related_lookups,
    related_hits,
    linked_requests,
    stale_requests,
    checked_requests,
    removed,
    truncated,
    files_attempted,
    files_acquired,
    files_after_peer_conflict_1h,
    observed_handoffs,
    handoff_seconds,
    files_after_peer_note_30m,
    files_after_own_finish_60s,
    files_renewed,
    repeat_renewals,
    files_finished,
    conflicts,
    peer_conflicts,
    own_conflicts,
    stale,
    ended,
    missing,
    replays,
    response_bytes,
);

impl Counts {
    fn percentile_bound(&self) -> Option<u64> {
        if self.calls == 0 {
            return None;
        }
        let mut rank = self.calls - self.calls / 20;
        for (i, count) in self.latency.iter().enumerate() {
            if rank <= *count {
                return Some(LATENCY_US.get(i).copied().unwrap_or(self.max_us));
            }
            rank -= count;
        }
        None
    }
}
