// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Measure encoded replies and display aggregate Field activity.

use std::{collections::BTreeMap, fmt::Write, time::Instant};
use vapor_os::time::{now_secs, utc_day};
use vapor_proto::field::{
    Action, Board, ProjectSource,
    stats::{Counts, Stats},
};
use vapor_store::{
    VaporStore,
    field::{
        Author,
        stats::{Client, ReadTiming, record},
    },
};

/// A daemon always sends JSON. The standalone command writes its chosen
/// format directly to the terminal.
pub enum Output<'a> {
    Daemon {
        author: Author<'a>,
        skip_stats: bool,
        timing: Option<ReadTiming>,
    },
    Standalone {
        author: Author<'a>,
        json: bool,
    },
}

pub struct Reply {
    pub body: String,
    pub conflict: bool,
}

/// [field.project] Encode once, then count the bytes we hand to the transport.
/// A conflict includes the recovery message and can repeat paths and names.
/// Stop the timer at the board result so rendering and recording stay separate.
pub fn reply(
    db: &VaporStore,
    project: &str,
    output: Output<'_>,
    action: &Action,
    result: Result<Board, String>,
    start: Instant,
) -> Result<Reply, String> {
    let elapsed = start.elapsed();
    let at = now_secs();
    let (client, json, skip) = match output {
        Output::Daemon {
            author,
            skip_stats,
            timing,
        } => (
            timing.map_or(Client::Vapor(author), |t| Client::TimedRead(author, t)),
            true,
            skip_stats,
        ),
        Output::Standalone { author, json } => (Client::Standalone(author), json, false),
    };
    let encoded = result.and_then(|mut board| {
        if skip && let Some(stats) = &mut board.stats {
            stats.recording = false;
        }
        let source = match client {
            Client::Vapor(Author::Session(_)) | Client::TimedRead(Author::Session(_), _) => {
                ProjectSource::SessionStart
            }
            _ => ProjectSource::CurrentFolder,
        };
        board.project = Some(crate::board_project(project, source));
        let conflict = !board.conflicts.is_empty();
        let body = match (json, conflict) {
            (true, true) => crate::conflict_reply(&board).to_string(),
            (true, false) => serde_json::to_string(&board).map_err(|e| e.to_string())?,
            (false, true) => crate::conflict_message(&board),
            (false, false) => {
                let (page, suggest) = match action {
                    Action::Read(q) => (q.page, q.suggest),
                    _ => (0, false),
                };
                crate::render(&board, page, suggest, "vapor-field")
            }
        };
        Ok((board, Reply { body, conflict }))
    });
    if !skip {
        let sample = encoded
            .as_ref()
            .ok()
            .map(|(board, reply)| (board, reply.body.len()));
        record(db, project, client, action, sample, at, elapsed);
    }
    encoded.map(|(_, reply)| reply)
}

pub fn render(s: &Stats) -> String {
    let start = s
        .through_day
        .saturating_sub(u64::from(s.days.saturating_sub(1)) * 86_400);
    let mut out = format!(
        "Local activity · {} to {} UTC",
        utc_day(start),
        utc_day(s.through_day)
    );
    if !s.recording {
        out.push_str("\nRecording is off for this request.");
    }
    if let Some(m) = &s.storage {
        let _ = write!(
            out,
            "\n\nSaved records in this project across all days\n\
            Notes {} · Decisions {} · Replaced {}\n\
            Active reservations {} · Finished {} · Expired {} · Renewals {}\n\
            Record text {} bytes · Past reservation text {} bytes",
            m.notes,
            m.decisions,
            m.replaced,
            m.active,
            m.finished,
            m.expired,
            m.renewals,
            m.body_bytes,
            m.past_work_body_bytes
        );
    }
    let c = &s.total;
    if c.calls == 0 && c.dropped == 0 {
        out.push_str("\nNo Field activity recorded for these days.");
        return out;
    }
    let _ = write!(
        out,
        "\nCalls {} · Errors {} · Pending {} · Dropped {} · Reply bytes {}\n\
         Read hits {} · Misses {} · Hits from other writers {} · Truncated {}\n\
         Files reserved {} · Renewed {} · Finished {} · Replays {}\n\
         Conflicts {} · Own {} · Other writers {} · Stale revisions {}",
        c.calls,
        c.errors,
        s.pending,
        c.dropped,
        c.response_bytes,
        c.hits,
        c.misses,
        c.peer_hits,
        c.truncated,
        c.files_acquired,
        c.files_renewed,
        c.files_finished,
        c.replays,
        c.conflicts,
        c.own_conflicts,
        c.peer_conflicts,
        c.stale,
    );
    if c.files_acquired > 0 {
        let _ = write!(
            out,
            "\n\nFiles reserved by a session after an earlier event on the same path\n\
             Conflict within 1 h {} · Peer note within 30 min {} · Finish within 60 s {}",
            c.files_after_peer_conflict_1h,
            c.files_after_peer_note_30m,
            c.files_after_own_finish_60s,
        );
    }
    if c.activity_samples > 0 {
        let _ = write!(
            out,
            "\n\nSessions seen in the last minute per request {:.1} · Four or more on {} of {} calls\n\
             Notes from other writers {} · Seen again within 30 min {}",
            c.active_sessions_sum_60s as f64 / c.activity_samples as f64,
            c.calls_with_four_sessions_60s,
            c.activity_samples,
            c.peer_notes,
            c.repeat_peer_notes_30m,
        );
    }
    if c.observed_handoffs > 0 {
        let _ = write!(
            out,
            "\nObserved handoffs {} · Mean time from release to acquisition {:.1} s",
            c.observed_handoffs,
            c.handoff_seconds as f64 / c.observed_handoffs as f64
        );
    }
    let mut operations = BTreeMap::<_, Counts>::new();
    for row in &s.rows {
        operations
            .entry(row.operation)
            .or_default()
            .add(&row.counts);
    }
    out.push_str("\n\nOperation      Calls    Errors    Read hits    p95 bound (µs)");
    for (op, tally) in operations {
        let p95 = tally.p95_us.map_or_else(|| "n/a".into(), |n| n.to_string());
        let _ = write!(
            out,
            "\n{:<11} {:>8} {:>9} {:>12} {:>17}",
            format!("{op:?}"),
            tally.calls,
            tally.errors,
            tally.hits,
            p95
        );
    }
    out.push_str("\n\nHits from other writers require a named reader and writer.\nCounts can miss calls during contention or shutdown.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::field::stats::{Caller, LATENCY_US, Operation, Row};

    #[test]
    fn empty_window_and_two_days_of_the_same_operation() {
        let mut s = Stats {
            days: 2,
            through_day: 86_400,
            recording: false,
            pending: 0,
            storage: None,
            latency_bounds_us: LATENCY_US,
            total: Counts::default(),
            rows: vec![],
        };
        let empty = render(&s);
        assert!(empty.contains("1970-01-01") && empty.contains("1970-01-02"));
        assert!(!empty.contains("p95"));
        for day in [0, 86_400] {
            let mut counts = Counts {
                calls: 2,
                activity_samples: 2,
                active_sessions_sum_60s: 7,
                calls_with_four_sessions_60s: 1,
                peer_notes: 4,
                repeat_peer_notes_30m: 2,
                observed_handoffs: 2,
                handoff_seconds: 5,
                hits: 1,
                max_us: 450,
                ..Counts::default()
            };
            counts.latency[2] = 2;
            s.total.add(&counts);
            s.rows.push(Row {
                day,
                operation: Operation::Search,
                caller: Caller::Session,
                counts,
            });
        }
        let text = render(&s);
        assert!(text.contains("per request 3.5 · Four or more on 2 of 4 calls"));
        assert!(text.contains("Seen again within 30 min 4"));
        assert!(text.contains("Mean time from release to acquisition 2.5 s"));
        let row = text
            .lines()
            .find(|line| line.starts_with("Search"))
            .unwrap();
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            ["Search", "4", "0", "2", "500"]
        );
    }
}
