// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What was left over the last days, and what the forecast leaves of it.
//!
//! A login's own curve goes on at its own speed until its next reset. The curve of all logins
//! follows the same walk as the line above them, so it is empty when that line says so. There
//! is none while the history is too short for a forecast, because it would be one dot.

use super::{
    Consumption, DAY, ENOUGH, FIVE_HOURS, HOUR, Meter, Point, RECENT, USUAL, WEEK, Walk,
    five_per_week, points, pool, speed,
};
use vapor_proto::home::{Curve, Refill, Secs};

/// How far a curve of the week reaches from now.
pub const WEEK_BACK: u64 = 5 * DAY;
pub const WEEK_AHEAD: u64 = 104 * HOUR;
/// How far the combined balance can show a refill after a pause.
pub const ALL_AHEAD: u64 = WEEK;
/// Five hours are gone too soon for a week, so their curve covers a day.
pub const DAY_BACK: u64 = DAY;
pub const DAY_AHEAD: u64 = 6 * HOUR;

const QUARTER: u64 = HOUR / 4;

fn measured(points: &[Point], now: u64) -> bool {
    let since = now.saturating_sub(RECENT);
    let mut limit = Consumption::default();
    points
        .windows(2)
        .any(|pair| limit.step(pair[0], pair[1]).is_some() && pair[1].at > since)
}

/// The limit that covers every model, over the last days.
pub fn week(meter: &Meter, now: u64) -> Option<Curve> {
    let points = points(meter, now, |r| Some(&r.weekly));
    if !measured(&points, now) {
        return None;
    }
    let last = *points.last()?;
    let speed = |look| speed(meter, last.at, look);
    let (recent, usual) = (speed(RECENT)?, speed(USUAL)?);
    let since = now.saturating_sub(WEEK_BACK);
    Some(Curve {
        refills: Vec::new(),
        read: last.at,
        step: HOUR,
        past: past(last.at, HOUR, since, |t| left_at(&points, t)),
        ahead: ahead(meter, last, HOUR, now + WEEK_AHEAD, |t| {
            let soon = t <= last.at + FIVE_HOURS;
            if soon { recent } else { usual }
        }),
    })
}

/// The five-hour limit over the last day.
pub fn day(meter: &Meter, now: u64) -> Option<Curve> {
    // A login can lose this limit with its plan.
    meter.readings.last()?.five_hour.as_ref()?;
    let points = points(meter, now, |r| r.five_hour.as_ref());
    if !measured(&points, now) {
        return None;
    }
    let last = *points.last()?;
    let speed = speed(meter, last.at, RECENT)? * five_per_week(&meter.readings);
    let since = now.saturating_sub(DAY_BACK);
    Some(Curve {
        refills: Vec::new(),
        read: last.at,
        step: QUARTER,
        past: past(last.at, QUARTER, since, |t| left_at(&points, t)),
        ahead: ahead(meter, last, QUARTER, now + DAY_AHEAD, |_| speed),
    })
}

/// What is left over all logins that can take work, as a share of what they hold when full.
pub(super) fn all(meters: &[Meter], now: u64, walk: Option<&Walk>) -> Option<Curve> {
    let usable = meters.iter().filter(|m| m.usable);
    let usable: Vec<_> = usable
        .map(|m| (m.size, points(m, now, |r| Some(&r.weekly))))
        .collect();
    // A login counts from its first reading on.
    let left = |t| {
        let (mut all, mut full) = (0.0, 0.0);
        for (size, points) in &usable {
            if let Some(left) = left_at(points, t) {
                all += left * size;
                full += size;
            }
        }
        (full > 0.0).then_some(all / full)
    };
    let first = usable.iter().filter_map(|(_, points)| points.first());
    if first.map(|first| first.at).min()? + ENOUGH > now
        || !usable.iter().any(|(_, points)| measured(points, now))
    {
        return None;
    }
    let full: f64 = pool(meters, now).iter().map(|t| t.full).sum();
    let mut refills = Vec::new();
    let ahead = walk.map_or_else(Vec::new, |walk| {
        let end = walk.end[&None].min(now + ALL_AHEAD);
        let share = |left| tenths(left / full * 100.0);
        for pair in walk.path.windows(2) {
            let [(at, before), (next, after)] = [pair[0], pair[1]];
            if at == next && at <= end {
                let (before, after) = (share(before), share(after));
                if after > before {
                    refills.push(Refill { at, before, after });
                }
            }
        }
        // Include the final refill even when it falls between samples.
        let hours = 1..=(end - now).div_ceil(HOUR);
        let left = |t: u64| {
            let next = walk.path.partition_point(|(at, _)| *at <= t);
            walk.path[..next].last().map_or(0.0, |(_, left)| *left)
        };
        hours
            .map(|hour| share(left((now + hour * HOUR).min(end))))
            .collect()
    });
    Some(Curve {
        read: now,
        step: HOUR,
        past: past(now, HOUR, now.saturating_sub(WEEK_BACK), left),
        ahead,
        refills,
    })
}

/// When the forecast has nothing left, for a login that has something. That is between two
/// points, so the last of it goes as fast as in the step before.
pub fn empty_at(curve: &Curve) -> Option<Secs> {
    let points = || curve.past.last().into_iter().chain(&curve.ahead);
    let steps = points().take_while(|left| **left > 0).count();
    if !(1..=curve.ahead.len()).contains(&steps) {
        return None;
    }
    let left = u64::from(*points().nth(steps - 1)?);
    let before = match steps {
        1 => curve.past.iter().nth_back(1),
        _ => points().nth(steps - 2),
    };
    let used = before.map_or(0, |before| u64::from(*before).saturating_sub(left));
    // Without a speed it takes the whole step.
    let last = (left * curve.step).checked_div(used).unwrap_or(curve.step);
    Some(curve.read + (steps as u64 - 1) * curve.step + last.min(curve.step))
}

fn tenths(left: f64) -> u16 {
    (left * 10.0).round().clamp(0.0, 1_000.0) as u16
}

/// Points from `since` or the first reading up to the last one, oldest first.
fn past(read: u64, step: u64, since: u64, left: impl Fn(u64) -> Option<f64>) -> Vec<u16> {
    let times = (0_u64..).map_while(|n| read.checked_sub(n * step).filter(|t| *t >= since));
    let mut points: Vec<_> = times.map_while(|t| left(t).map(tenths)).collect();
    // A reading that is older than the curve reaches still says how it is now.
    if points.is_empty() {
        points.extend(left(read).map(tenths));
    }
    points.reverse();
    points
}

/// Goes on from the last reading, at a speed in percent an hour, up to the next reset. What
/// comes after that depends on when it is used again.
fn ahead(meter: &Meter, last: Point, step: u64, end: u64, speed: impl Fn(u64) -> f64) -> Vec<u16> {
    let mut points = Vec::new();
    if !meter.usable || meter.parked {
        return points;
    }
    let mut left = 100.0 - last.used;
    for t in (last.at + step..=end).step_by(step as usize) {
        if last.resets.is_some_and(|at| at <= t) {
            points.push(1_000);
            break;
        }
        let open = t.saturating_sub(meter.limited_until).min(step);
        left = (left - speed(t) * open as f64 / HOUR as f64).max(0.0);
        points.push(tenths(left));
    }
    points
}

/// Percent left at `t`, if there was a reading before that. Use goes on evenly between two
/// readings, and a limit that has started over is full until then.
fn left_at(points: &[Point], t: u64) -> Option<f64> {
    let next = points.partition_point(|p| p.at <= t);
    let before = points[..next].last()?;
    let (from, used) = match before.resets.filter(|at| *at <= t) {
        Some(at) => (at.max(before.at), 0.0),
        None => (before.at, before.used),
    };
    let after = points.get(next).filter(|after| {
        let starts_over = before.resets.is_some_and(|at| at > t && at <= after.at);
        !starts_over && after.used > used
    });
    let more = after.map_or(0.0, |after| {
        (after.used - used) * (t - from) as f64 / (after.at - from) as f64
    });
    Some(100.0 - used - more)
}
