// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.turn] Stored facts, the local clock, and the event cursor.
use super::*;
use vapor_proto::{TaskState, missions::Status, verification::CheckOutcome};
use vapor_store::EventFilter;

const UNAVAILABLE: &str = "This record is unavailable in the mission's project.";

pub(super) fn observe(
    state: &DaemonState,
    db: &VaporStore,
    mission: &MissionRecord,
    s: &Source,
    now: u64,
) -> Reading {
    let target = s.target.as_str();
    if s.kind == Kind::Landing {
        let (repo, id) = target.split_once('#').ok_or(INVALID)?;
        let pr = id.parse().map_err(|_| INVALID)?;
        let row = db
            .landing_for_pr(&state.host_id().0, repo, pr)
            .ok()
            .flatten()
            .filter(|r| {
                r.url
                    .eq_ignore_ascii_case(&format!("https://github.com/{repo}/pull/{pr}"))
            })
            .ok_or("No tracked GitHub landing for this pull request.")?;
        let mut result = reading(s, &row.phase, row.phase == "merged")?;
        result.stamp = digest(
            format!(
                "{}:{}",
                row.phase,
                row.head_sha.as_deref().unwrap_or_default()
            )
            .as_bytes(),
        );
        return Ok(result);
    }
    let project = vapor_field::project(&mission.folder).ok_or(UNAVAILABLE)?;
    let same = |folder: &str| vapor_field::project(folder).as_ref() == Some(&project);
    match s.kind {
        Kind::Field => field(db, &project, s),
        Kind::Work => {
            let row = db
                .work_get(target.parse().map_err(|_| INVALID)?)
                .ok()
                .filter(|r| r.project == project)
                .ok_or(UNAVAILABLE)?;
            let value = if row.cancelled {
                "cancelled"
            } else if row.result.is_some() {
                "finished"
            } else if row.hold.is_some() {
                "held"
            } else if row.wait.is_some() {
                "waiting"
            } else {
                "open"
            };
            let mut result = reading(s, value, value == "finished")?;
            result.stamp = row.revision.to_string();
            Ok(result)
        }
        Kind::Mission if target != mission.id => {
            // [missions.wait] Read the gate before the snapshot. A retry can retire
            // a stale success between the read and the one-shot wait's commit.
            let recovering = state.notifications().recovering_results();
            let mut peer = db
                .observed_mission(
                    target,
                    if recovering {
                        Some(&crate::notifications_v2::pending_after_stop)
                    } else {
                        None
                    },
                )
                .map_err(|_| UNAVAILABLE)?
                .filter(|p| same(&p.mission.folder))
                .ok_or(UNAVAILABLE)?;
            // [missions.stop] A worker may have reopened, a question may
            // be waiting, or a new replay may have displaced the saved pass.
            let done = if peer.mission.auto_stop.is_some() {
                peer.mission.status == Status::Paused
                    && state.mission_finished(&peer).map_err(|_| UNAVAILABLE)?
                    && {
                        let fence = state.mission_memory().refresh_checks(
                            state,
                            db,
                            &mut peer.mission,
                            now,
                        );
                        db.mission_reviewable(&peer.mission.id, fence.as_ref())
                            .map_err(|_| UNAVAILABLE)?
                    }
            } else {
                peer.mission.done
            };
            let row = &peer.mission;
            let value = match row.status {
                Status::Active if done => "done",
                Status::Paused if done && row.auto_stop.is_some() => "done",
                Status::Active => "active",
                Status::Paused => "paused",
                Status::Archived => "archived",
            };
            reading(s, value, done)
        }
        Kind::Session | Kind::Idle => {
            let row = state
                .get_task(target)
                .filter(|r| !r.uses_connection() && same(&r.cwd))
                .ok_or(UNAVAILABLE)?;
            if s.kind == Kind::Idle {
                let idle = row.state == TaskState::Idle;
                let seconds = if idle {
                    now.saturating_sub(row.updated_at_secs)
                } else {
                    0
                };
                let mut result = reading(s, &seconds.to_string(), idle)?;
                result.stamp = if idle { "idle" } else { "busy" }.into();
                return Ok(result);
            }
            let value = match row.state {
                TaskState::Launching => "launching",
                TaskState::Working => "working",
                TaskState::Waiting => "waiting",
                TaskState::Idle => "idle",
                TaskState::Exited => "exited",
                TaskState::Failed => "failed",
            };
            reading(
                s,
                value,
                matches!(row.state, TaskState::Exited | TaskState::Failed),
            )
        }
        _ => Err(INVALID),
    }
}

/// Observe the latest *recorded* replay. A wake never establishes that the
/// project passes at its current HEAD. The mission's completion fence does that.
fn field(db: &VaporStore, project: &str, s: &Source) -> Reading {
    let Some(id) = s.target.strip_prefix("check:") else {
        let number = db
            .work_decision(project, &s.target)
            .map_err(|_| UNAVAILABLE)?;
        return reading(s, &number.unwrap_or_default().to_string(), number.is_some());
    };
    let (decision, attempts) = db
        .check_history(project, id, false)
        .map_err(|_| UNAVAILABLE)?;
    let value = match attempts.first() {
        None => "missing",
        Some(a) if a.decision != decision => "stale",
        Some(a) if a.finished.is_none() || a.outcome == CheckOutcome::Incomplete => "incomplete",
        Some(a) if !a.clean => "stale",
        Some(a) if a.outcome == CheckOutcome::Failed => "failed",
        Some(a) if a.author.is_some() => "advisory",
        Some(_) => "passed",
    };
    let mut result = reading(s, value, value == "passed")?;
    if let Some(a) = attempts.first() {
        result.stamp = format!("{}:{value}", a.number);
    }
    Ok(result)
}

/// Read the filtered page and its head in one SQLite snapshot. Establish a
/// baseline without replaying old events. On retention loss, report the gap
/// first and resume immediately before the first retained event on the next poll.
pub(super) fn event(db: &VaporStore, host: &str, s: &Source, cursor: Option<&str>) -> Reading {
    let target = s.target.as_str();
    let (kind, subject) = target
        .split_once('@')
        .map_or((target, None), |(kind, subject)| (kind, Some(subject)));
    vapor_events::EventType::parse(kind).map_err(|_| INVALID)?;
    if let Some(subject) = subject {
        vapor_events::Subject::parse(subject).map_err(|_| INVALID)?;
    }
    let filter = EventFilter {
        event_type: Some(kind.into()),
        subject: subject.map(str::to_owned),
    };
    let previous = cursor
        .and_then(|c| c.rsplit_once(':'))
        .and_then(|(log, n)| Some((log, n.parse::<u64>().ok()?)));
    let after = previous.map_or(u64::MAX, |(_, n)| n);
    let page = db
        .events_after(host, after, 32, &filter)
        .map_err(|_| "Cannot read the local event log.")?;
    let position = |seq: u64| format!("{}:{seq}", page.log);
    let (result, next) = if cursor.is_none() {
        (pulse(false, "Waiting for a new event."), page.head)
    } else if previous.is_none_or(|(log, n)| log != page.log || n > page.head) {
        (
            unknown("The local event log changed. Watching from its current position."),
            page.head,
        )
    } else if let Some(gap) = page.gap {
        (
            unknown("Event history expired. The next poll starts at the first retained event."),
            gap.to,
        )
    } else if let Some(last) = page.events.last() {
        let mut yes = pulse(true, "A matching event arrived.");
        yes.stamp = position(last.seq);
        (yes, page.next)
    } else {
        (pulse(false, "Waiting for a new event."), page.next)
    };
    Ok(Sample {
        cursor: Some(position(next)),
        ..result
    })
}

fn pulse(matched: bool, summary: &'static str) -> Sample {
    Sample {
        matched: Some(matched),
        stamp: String::new(),
        summary: summary.into(),
        cursor: None,
    }
}

/// Last wall-clock minute observed, never wound back. An autumn clock
/// change cannot deliver the same hour twice. A skipped hour or delayed
/// poll delivers the most recent due minute once, even across a weekend.
pub(super) fn calendar(s: &Source, local: u64, cursor: Option<&str>) -> Reading {
    let (days, time) = s.target.split_once('@').ok_or(INVALID)?;
    let (h, m) = time.split_once(':').ok_or(INVALID)?;
    let minutes = h.parse::<u8>().map_err(|_| INVALID)? as u64 * 60
        + m.parse::<u8>().map_err(|_| INVALID)? as u64;
    let now = local / 60;
    let last = cursor
        .map(|c| c.parse::<u64>())
        .transpose()
        .map_err(|_| "Invalid calendar cursor.")?;
    let tick = (0..=3).find_map(|ago| {
        let day = (now / 1440).checked_sub(ago)?;
        let weekday = (day + 3) % 7 < 5; // January 1, 1970 was Thursday.
        let at = day * 1440 + minutes;
        (at <= now && (days == "daily" || weekday) && last.map_or(at == now, |last| at > last))
            .then_some(at)
    });
    let mut out = match tick {
        Some(at) => Sample {
            stamp: at.to_string(),
            ..pulse(true, "The scheduled time arrived.")
        },
        None => pulse(false, "Waiting for the next scheduled time."),
    };
    out.cursor = Some(now.max(last.unwrap_or_default()).to_string());
    Ok(out)
}
