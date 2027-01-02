// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! When the person's logins run out, worked out from their own meters.
//!
//! The line above the logins claims this much: at the recent speed, counting only the
//! resets that are scheduled and those Vapor claims by itself, sessions will have to wait
//! for half an hour or more. A manager can still use its reserve. The readings and
//! the time come in as arguments, so the same history always gives the same line.

use crate::ranking::RESERVE_ENDS_SECS;
use std::collections::{BTreeMap, BTreeSet};
use vapor_proto::home::{Client, Curve, Outlook, Secs};
use vapor_proto::{BasisPoints, QuotaWindow, UsageReading};

pub mod curves;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const FIVE_HOURS: u64 = 5 * HOUR;

/// The speed is the average over this long. Try other lengths again once the readings hold
/// about twenty separate run-outs to compare them on.
pub const USUAL: u64 = 48 * HOUR;
/// The next five hours use the last three. A change in the number of agents
/// can give the newest hour more weight.
pub const RECENT: u64 = 3 * HOUR;
/// A shorter history than this gives no forecast.
pub const ENOUGH: u64 = 3 * HOUR;
/// Vapor reads each login every few minutes, so a reading this old is late.
pub const LATE: u64 = 10 * 60;
/// Four sessions on one login can use a tenth of its week in an hour. A reading older than
/// this says too little about it.
const OLD: u64 = HOUR;
/// Old readings may cover this share of what is left before the line says so.
const OLD_SHARE: f64 = 0.20;
/// A shorter gap without room isn't worth a warning.
const OUTAGE: u64 = 30 * 60;
/// If less than this share of the remaining allowance expires, the login is on pace.
const SPARE: f64 = 0.10;
/// Points that only the managers of missions may use, on the last login with room.
const RESERVE: f64 = crate::ranking::RESERVE.0 as f64 / 100.0;
/// A meter that falls by less than this before its reset has only wavered.
const RESET_FALL: f64 = 5.0;
/// Points of the five-hour limit that go with one point of the week, for a login that
/// hasn't shown its own rate. A full five-hour limit took 24% to 27% of a measured week.
const FIVE_PER_WEEK: f64 = 3.9;
const STEP: u64 = 15 * 60;
/// Less than this is a rounding error.
const NOTHING: f64 = 1e-9;

/// Minutes of work over the three hours of readings. Four agents at work
/// for one minute contribute four minutes. A missing minute invalidates the sample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentMinutes {
    pub last_hour: u64,
    pub previous_two: u64,
}

/// What the forecast knows about one login.
#[derive(Debug, Clone, PartialEq)]
pub struct Meter {
    pub id: String,
    pub client: Client,
    /// Signed in, and not on hold.
    pub usable: bool,
    /// Oldest first.
    pub readings: Vec<UsageReading>,
    /// Activity on this login when all three hours have been observed.
    pub agents: Option<AgentMinutes>,
    /// How much a full week holds compared with the other logins.
    pub size: f64,
    /// An unused week starts at its first use, as Codex's does.
    pub slides: bool,
    /// Nothing can use it until Vapor switches to it, so an old reading is right.
    pub parked: bool,
    /// All logins of its client are separate. No work leaves them, and none comes to them.
    pub stays: bool,
    /// When routing can retry a limit reported by a session.
    pub limited_until: u64,
    /// Earliest automatic claim allowed by the reset journal.
    pub claim_after: u64,
    /// Minimum time between automatic claims.
    pub claim_cooldown: u64,
    /// When the resets that Vapor claims by itself expire.
    pub credits: Vec<u64>,
    /// Resets that a person can claim.
    pub to_claim: u32,
}

/// What to say about all logins and about those of each client, and the curve of all of them.
#[derive(Debug, Clone, PartialEq)]
pub struct Forecast {
    pub expiring: BTreeMap<String, vapor_proto::home::Expiring>,
    pub all: Outlook,
    pub clients: BTreeMap<Client, Outlook>,
    pub curve: Option<Curve>,
}

/// `reserve` is on while a mission is active. With `crosses`, the work of a client goes on in
/// another one once its own logins are empty.
pub fn forecast(meters: &[Meter], now: u64, reserve: bool, crosses: bool) -> Forecast {
    let read = pool(meters, now);
    let meters: Vec<_> = meters.iter().map(|m| gone_on(m, now)).collect();
    let work = demands(&meters, now, crosses);
    let walk = work.map(|work| Walk::new(pool(&meters, now), now, &work, reserve));
    // An independent client with too little history has an unknown pace.
    // Keep estimates for measured clients, but wait to draw the total
    // until the walk covers every client with a balance. [usage.forecast]
    let measured = |of| {
        walk.as_ref().filter(|w| {
            read.iter()
                .filter(|t| is(of, t.client))
                .all(|t| w.end.contains_key(&Some(t.client)))
        })
    };
    let say = |of| say(of, &read, &meters, measured(of), now, reserve);
    let clients: BTreeSet<_> = meters.iter().map(|m| m.client).collect();
    let clients = clients.into_iter();
    let all = say(None);
    Forecast {
        all,
        clients: clients.map(|of| (of, say(Some(of)))).collect(),
        curve: match (all, measured(None)) {
            (Outlook::TooSoon { .. }, None) => None,
            (_, walk) => curves::all(&meters, now, walk),
        },
        expiring: walk.map(|w| w.expiring).unwrap_or_default(),
    }
}

/// Whether a login is one of these: those of one client, or all of them.
fn is(of: Option<Client>, client: Client) -> bool {
    of.is_none_or(|of| of == client)
}

/// What to say about the logins of one client, or about all of them. `read` is what the last
/// readings say, and the use of a late one has gone on in `meters`.
fn say(
    of: Option<Client>,
    read: &[Tank],
    meters: &[Meter],
    walk: Option<&Walk>,
    now: u64,
    reserve: bool,
) -> Outlook {
    let own = || meters.iter().filter(|m| is(of, m.client));
    if own().next().is_none() {
        return Outlook::NotSetUp;
    }
    let usable = || own().filter(|m| m.usable);
    if usable().next().is_none() {
        return Outlook::NoneUsable;
    }
    let last: Vec<_> = read.iter().filter(|tank| is(of, tank.client)).collect();
    if last.is_empty() {
        return Outlook::NotRead;
    }
    let to_claim = usable().map(|m| m.to_claim).sum();
    let its = |tank: &Tank| is(of, tank.client);
    if next(read, now, reserve, its).is_none() && claimable(read, now, its).is_none() {
        let resets = back_for_sessions(read, now, reserve, of);
        if last.iter().any(|tank| tank.has_room(now)) {
            return Outlook::Depleted {
                at: now,
                resets,
                to_claim,
            };
        }
        return Outlook::Empty { resets, to_claim };
    }
    let old = || last.iter().filter(|t| t.age > OLD);
    let all: f64 = last.iter().map(|t| t.left).sum();
    if old().map(|t| t.left).sum::<f64>() > OLD_SHARE * all {
        let age = old().map(|t| t.age).min().unwrap_or(0);
        return Outlook::Stale { read: now - age };
    }
    let pool = pool(own(), now);
    let left: f64 = pool.iter().map(|t| t.left).sum();
    let full: f64 = pool.iter().map(|t| t.full).sum();
    let too_soon = Outlook::TooSoon {
        left: remaining(left, full),
    };
    let Some(walk) = walk else {
        return too_soon;
    };
    if let Some(&(at, resets)) = walk.dry.get(&of) {
        return Outlook::Depleted {
            at,
            resets,
            to_claim,
        };
    }
    let Some((_, usual)) = speeds(usable(), now) else {
        return too_soon;
    };
    if usual <= 0.0 && pool.iter().all(|t| t.reset.is_none()) {
        // Nothing is used and nothing expires, so there is no time to name.
        return too_soon;
    }
    let end = walk.end[&of];
    let lost = walk.lost.iter().filter(|l| is(of, l.0) && l.2 <= end);
    let unused: f64 = lost.clone().map(|l| l.1).sum();
    let percent = whole(unused / full * 100.0);
    if percent == 0 || unused < SPARE * left {
        return Outlook::OnPace { resets: end };
    }
    // A login that loses next to nothing doesn't set the time, unless they all do.
    let telling = |least: f64| {
        let lost = lost.clone().filter(move |l| l.1 >= least);
        lost.clone().map(|l| l.2).min().zip(lost.map(|l| l.2).max())
    };
    let (first, last) = telling(0.02 * left)
        .or_else(|| telling(NOTHING))
        .unwrap_or((end, end));
    Outlook::Spare {
        percent,
        expires: first,
        several: last - first > HOUR,
    }
}

/// Percent left over the logins that can take work, each with its size: 100 is a full week on
/// every one of them. Like the rows of the logins, it says what the last readings said, and a
/// rest below one percent is 1.
pub fn left<'a>(meters: impl IntoIterator<Item = &'a Meter>, now: u64) -> Option<u8> {
    let pool = pool(meters, now);
    let left: f64 = pool.iter().map(|tank| tank.left).sum();
    let full: f64 = pool.iter().map(|tank| tank.full).sum();
    (full > 0.0).then(|| remaining(left, full))
}

fn remaining(left: f64, full: f64) -> u8 {
    whole(left / full * 100.0).max(u8::from(left > NOTHING))
}

/// Include the managers' reserve in the total. Only sessions have to leave it alone.
fn pool<'a>(meters: impl IntoIterator<Item = &'a Meter>, now: u64) -> Vec<Tank<'a>> {
    meters
        .into_iter()
        .filter(|m| m.usable)
        .filter_map(|m| Tank::new(m, now))
        .collect()
}

fn keep_forecast(shown: u64, at: u64, now: u64, resets: Option<u64>) -> bool {
    #[cfg(feature = "blood")]
    if let Some(keep) = crate::blood::forecast(shown, at, now, resets) {
        return keep;
    }
    let moved = shown.abs_diff(at);
    shown.min(at).saturating_sub(now) > HOUR
        && (moved < HOUR || moved <= (at - now) / 5)
        && resets.is_none_or(|back| shown < back)
}

/// Keeps the run-out that the line shows until the estimate has moved by an hour and by a
/// fifth of the time left. Without this it changes 16 times a day instead of 4 or 5.
pub fn steady(shown: Option<Outlook>, new: Outlook, now: u64) -> Outlook {
    match (shown, new) {
        (
            Some(Outlook::Depleted { at: shown, .. }),
            Outlook::Depleted {
                at,
                resets,
                to_claim,
            },
        ) => {
            let keep = keep_forecast(shown, at, now, resets);
            Outlook::Depleted {
                at: if keep { shown } else { at },
                resets,
                to_claim,
            }
        }
        (_, new) => new,
    }
}

/// Keep the two weighted contributions separate until each client gets
/// its share of the work measured over each interval.
struct Recent {
    three_hours: f64,
    last_hour: f64,
}

impl Recent {
    fn measured(rate: f64) -> Self {
        Self {
            three_hours: rate,
            last_hour: 0.0,
        }
    }

    fn total(&self) -> f64 {
        self.three_hours + self.last_hour
    }
}

/// Points a second over the last hours and over the last days, or nothing while the history is
/// too short.
fn speeds<'a>(
    meters: impl IntoIterator<Item = &'a Meter> + Clone,
    now: u64,
) -> Option<(Recent, f64)> {
    let (used, open) = used_and_open(meters.clone(), now, USUAL);
    if open < ENOUGH {
        return None;
    }
    let usual = used / open as f64;
    let (used, open) = used_and_open(meters.clone(), now, RECENT);
    if open == 0 {
        return None;
    }
    let recent = if open >= HOUR {
        recent_rate(meters, now, used, open)
    } else {
        Recent::measured(usual)
    };
    Some((recent, usual))
}

/// [usage.forecast] The meter already includes subagents. When the number
/// working and the measured rate change together, give the last hour weight
/// in proportion to the shift in workload. Doubling the average gives the
/// two rates equal weight. Never project outside the two measured rates.
fn recent_rate<'a>(
    meters: impl IntoIterator<Item = &'a Meter> + Clone,
    now: Secs,
    used: f64,
    open: Secs,
) -> Recent {
    let rate = used / open.max(HOUR) as f64;
    if open < RECENT {
        return Recent::measured(rate);
    }
    let (mut hour, mut earlier) = (0.0, 0.0);
    for meter in meters.clone() {
        let Some(minutes) = meter.agents else {
            return Recent::measured(rate);
        };
        hour += minutes.last_hour as f64;
        earlier += minutes.previous_two as f64;
    }
    let mean = (hour + earlier) / 3.0;
    if hour == mean {
        return Recent::measured(rate);
    }
    let (latest, elapsed) = used_and_open(meters, now, HOUR);
    let latest = latest / HOUR as f64;
    if elapsed < HOUR || (latest - rate) * (hour - mean) <= 0.0 {
        return Recent::measured(rate);
    }
    let weight = (hour - mean).abs() / hour.max(mean);
    Recent {
        three_hours: rate * (1.0 - weight),
        last_hour: latest * weight,
    }
}

/// The work of the sessions that one client has now, in points a second.
struct Demand {
    client: Client,
    stays: bool,
    recent: f64,
    usual: f64,
}

/// Share a pace only among clients that can hand work to one another. Work that
/// moved shows in both, so their own speeds can add up to more. [usage.forecast]
fn demands(meters: &[Meter], now: u64, crosses: bool) -> Option<Vec<Demand>> {
    // Measure the same logins that supply the balance. A held copy can report every
    // reading of an active login, and even its idle time would change the average.
    let usable = || meters.iter().filter(|m| m.usable);
    let separate: BTreeSet<_> = usable()
        .filter(|m| !crosses || m.stays)
        .map(|m| m.client)
        .collect();
    let shared = || usable().filter(|m| !separate.contains(&m.client));
    let clients: BTreeSet<_> = shared().map(|m| m.client).collect();
    let shares = |look| {
        let own = clients.iter().map(|client| {
            let own = shared().filter(|m| m.client == *client);
            let (used, open) = used_and_open(own, now, look);
            used / open.max(HOUR) as f64
        });
        let own: Vec<f64> = own.collect();
        let all: f64 = own.iter().sum();
        (all > 0.0).then(|| own.into_iter().map(|own| own / all).collect::<Vec<_>>())
    };
    let mut work = Vec::new();
    if let Some((recent, usual)) = speeds(shared(), now) {
        let of_days = shares(USUAL).unwrap_or_else(|| vec![0.0; clients.len()]);
        let of_three_hours = shares(RECENT).unwrap_or_else(|| of_days.clone());
        // Only the group can change the weight of the last hour.
        // Each client keeps its measured share of each interval.
        let of_last_hour = if recent.last_hour > 0.0 {
            shares(HOUR)
        } else {
            None
        };
        let of_last_hour = of_last_hour.as_deref().unwrap_or(&of_three_hours);
        work.extend(clients.iter().enumerate().map(|(i, client)| Demand {
            client: *client,
            stays: false,
            recent: recent.three_hours * of_three_hours[i] + recent.last_hour * of_last_hour[i],
            usual: usual * of_days[i],
        }));
    }
    for client in separate {
        let Some((recent, usual)) = speeds(usable().filter(|m| m.client == client), now) else {
            continue;
        };
        work.push(Demand {
            client,
            stays: true,
            recent: recent.total(),
            usual,
        });
    }
    (!work.is_empty()).then_some(work)
}

/// Percent of this login's week that went in an hour, while it had room, over the last
/// `look` seconds or what is known of them. `None` while that is too little to measure.
pub fn speed(meter: &Meter, now: u64, look: u64) -> Option<f64> {
    hourly(meter, now, look, false)
}

fn hourly(meter: &Meter, now: Secs, look: Secs, projected: bool) -> Option<f64> {
    let first = meter.readings.first()?;
    if first.from_secs + ENOUGH > now {
        return None;
    }
    let meters = std::slice::from_ref(meter);
    let (used, open) = used_and_open(meters, now, look);
    if open == 0 {
        return None;
    }
    // One point in the first minutes after a reset is not a speed of 20% an hour.
    if projected && look == RECENT {
        return Some(recent_rate(meters, now, used, open).total() * HOUR as f64 / meter.size);
    }
    Some(used * HOUR as f64 / (meter.size * open.max(HOUR) as f64))
}

/// `A`, `A and B`, or `A, B, and C`.
pub fn series(names: &[String]) -> String {
    match names {
        [first @ .., last] if first.len() > 1 => format!("{}, and {last}", first.join(", ")),
        names => names.join(" and "),
    }
}

/// The name in both the login row and its queue item. Keep the domain only when
/// another login of this client would otherwise have the same name.
pub fn login_name<'a>(
    client: Client,
    name: &str,
    mut others: impl Iterator<Item = &'a str>,
) -> String {
    fn names(client: Client, name: &str) -> (&str, &str) {
        // A login without an address may have its ID as a name, such as `codex:work`.
        let own = name
            .split_once(':')
            .filter(|(kind, _)| kind.eq_ignore_ascii_case(client.name()))
            .map_or(name, |(_, own)| own);
        let short = own
            .split_once('@')
            .filter(|(who, _)| !who.is_empty())
            .map_or(own, |(who, _)| who);
        (own, short)
    }
    let (own, short) = names(client, name);
    let twin = others.any(|other| names(client, other).1 == short);
    let show = if twin { own } else { short };
    let client = client.name();
    if show
        .get(..client.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(client))
    {
        show.to_owned()
    } else {
        format!("{client} {show}")
    }
}

fn percent(used: BasisPoints) -> f64 {
    f64::from(used.0.min(BasisPoints::FULL.0)) / 100.0
}

fn whole(percent: f64) -> u8 {
    percent.round().clamp(0.0, 100.0) as u8
}

// ---- What the history says ----

/// A limit at one moment.
#[derive(Clone, Copy)]
struct Point {
    at: u64,
    used: f64,
    resets: Option<u64>,
}

impl Point {
    fn new(at: u64, window: &QuotaWindow) -> Self {
        Self {
            at,
            used: percent(window.used),
            resets: window.resets_at_secs,
        }
    }
}

/// The limit that `window` picks, at the start and at the end of each run of equal readings.
fn points<'a>(
    meter: &'a Meter,
    now: u64,
    window: impl Fn(&'a UsageReading) -> Option<&'a QuotaWindow>,
) -> Vec<Point> {
    let runs = meter.readings.iter().filter_map(|r| Some((r, window(r)?)));
    let points = runs.flat_map(|(r, w)| [r.from_secs, r.to_secs].map(|at| Point::new(at, w)));
    points.filter(|p| p.at <= now).collect()
}

/// Only two distinct observations of the same window measure use. The reset
/// can move while the window is unused, before the first use starts its clock.
fn same_window(before: Point, after: Point) -> bool {
    if before.at >= after.at || before.resets.is_some_and(|at| at <= after.at) {
        return false;
    }
    let moved = before.used > 0.0
        && before
            .resets
            .zip(after.resets)
            .is_some_and(|(a, b)| a.abs_diff(b) > HOUR);
    !moved && before.used - after.used < RESET_FALL
}

/// Rounded and precise readings can alternate. Count each increase once, even
/// when a lower reading and its correction straddle the start of the average.
/// Keep the readings themselves for the balance and the curve. [usage.forecast]
#[derive(Default)]
struct Consumption {
    high: f64,
    /// A poll can omit the reset while the previous limit is still in force.
    reset: Option<u64>,
    /// The reset and high before a zero that might belong to a new limit.
    interrupted: Option<(u64, f64)>,
}

impl Consumption {
    fn step(
        &mut self,
        mut before: Point,
        mut after: Point,
        later: impl Iterator<Item = Point>,
    ) -> Option<f64> {
        if before.at >= after.at {
            return None;
        }
        before.resets = before.resets.or(self.reset);
        self.high = self.high.max(before.used);
        let same = same_window(before, after);
        if before.used > 0.0
            && after.used == 0.0
            && let Some(old) = before.resets.filter(|&at| at > after.at)
            && (same || after.resets.is_some_and(|new| old.abs_diff(new) > HOUR))
        {
            self.interrupted = Some((old, self.high));
            self.high = 0.0;
            self.reset = after.resets.or(Some(old));
            return same.then_some(0.0);
        }
        if !same {
            self.reset = after.resets;
            self.interrupted = None;
            self.high = after.used;
            return None;
        }
        // A zero can move the reset before a poll tells us which limit came
        // back. Attribute a rise to its original time, even if only a later
        // reading dates it. Look through this run of positive readings once.
        if after.used > 0.0
            && let Some((old, high)) = self.interrupted.take()
            && old > after.at
        {
            let reset = after.resets.get_or_insert_with(|| {
                later
                    .take_while(|p| p.used > 0.0 && p.at < old)
                    .find_map(|p| p.resets)
                    .unwrap_or(old)
            });
            if old.abs_diff(*reset) <= HOUR {
                self.high = self.high.max(high);
            }
        }
        self.reset = after.resets.or(before.resets);
        let rise = (after.used - self.high).max(0.0);
        self.high = self.high.max(after.used);
        Some(rise)
    }
}

fn rises(points: &[Point]) -> impl Iterator<Item = (Point, Point, f64)> {
    let mut limit = Consumption::default();
    points.windows(2).enumerate().filter_map(move |(i, pair)| {
        let rise = limit.step(pair[0], pair[1], points[i + 2..].iter().copied())?;
        Some((pair[0], pair[1], rise))
    })
}

/// Points used in the last `look` seconds, and the seconds in which some login had room.
fn used_and_open<'a>(
    meters: impl IntoIterator<Item = &'a Meter> + Clone,
    now: u64,
    look: u64,
) -> (f64, u64) {
    let first = meters.clone().into_iter();
    let first = first.filter_map(|m| m.readings.first());
    let since = first
        .map(|r| r.from_secs)
        .min()
        .unwrap_or(now)
        .max(now.saturating_sub(look));
    let mut used = 0.0;
    let mut open = Vec::new();
    for meter in meters {
        let points = points(meter, now, |r| Some(&r.weekly));
        let mut measured = false;
        for (before, after, rise) in rises(&points) {
            if after.at <= since {
                continue;
            }
            let from = before.at.max(since);
            let share = (after.at - from) as f64 / (after.at - before.at) as f64;
            used += rise * share * meter.size;
            if before.used < 100.0 {
                measured = true;
                open.push((from, after.at));
            }
        }
        // A recent poll can round out a measured interval, never start one by itself.
        if measured
            && let Some(last) = points
                .last()
                .filter(|p| p.used < 100.0 && now - p.at <= LATE)
        {
            open.push((last.at.max(since), now));
        }
    }
    open.sort_unstable();
    let mut end = since;
    let mut total = 0;
    for (from, to) in open {
        total += to.saturating_sub(from.max(end));
        end = end.max(to);
    }
    (used, total)
}

/// A login whose reading is late, as it is now if its use went on at the last speed. Taken
/// as new, the reading would promise too much and count the time since as rest.
fn gone_on(meter: &Meter, now: u64) -> Meter {
    let mut meter = meter.clone();
    let late = |r: &&UsageReading| {
        let reset = r.weekly.resets_at_secs.is_some_and(|at| at <= now);
        meter.usable
            && !meter.parked
            && meter.limited_until <= now
            && !reset
            && now.saturating_sub(r.to_secs) > LATE
    };
    let last = meter.readings.iter().rfind(|r| r.from_secs <= now);
    let Some(mut next) = last.filter(late).cloned() else {
        return meter;
    };
    let since = next.to_secs;
    let hours = (now - since) as f64 / HOUR as f64;
    let Some(rate) = speed(&meter, since, RECENT).filter(|_| now - since < RECENT) else {
        return meter;
    };
    let more = rate * hours;
    let add = |window: &mut QuotaWindow, points: f64| {
        let used = (percent(window.used) + points).min(100.0);
        window.used = BasisPoints((used * 100.0).round() as u16);
    };
    add(&mut next.weekly, more);
    if let Some(five) = &mut next.five_hour {
        add(five, more * five_per_week(&meter.readings));
    }
    (next.from_secs, next.to_secs) = (now, now);
    meter.readings.push(next);
    meter
}

/// Points of the five-hour limit that go with one point of the week, from the login's own
/// readings once they show enough of it.
fn five_per_week(readings: &[UsageReading]) -> f64 {
    let (mut five, mut week) = (0.0, 0.0);
    let mut short = Consumption::default();
    let mut long = Consumption::default();
    for (i, pair) in readings.windows(2).enumerate() {
        let (before, after) = (&pair[0], &pair[1]);
        let later = &readings[i + 2..];
        let w = long.step(
            Point::new(before.to_secs, &before.weekly),
            Point::new(after.from_secs, &after.weekly),
            later.iter().map(|r| Point::new(r.from_secs, &r.weekly)),
        );
        let (Some(a), Some(b)) = (&before.five_hour, &after.five_hour) else {
            short = Consumption::default();
            continue;
        };
        let f = short.step(
            Point::new(before.to_secs, a),
            Point::new(after.from_secs, b),
            later
                .iter()
                .map_while(|r| Some(Point::new(r.from_secs, r.five_hour.as_ref()?))),
        );
        if let (Some(f), Some(w)) = (f, w)
            && after.from_secs.saturating_sub(before.to_secs) <= HOUR
        {
            five += f;
            week += w;
        }
    }
    if week < 5.0 {
        return FIVE_PER_WEEK;
    }
    (five / week).clamp(1.0, 100.0)
}

// ---- The walk through the days ahead ----

/// What one login has left as the walk goes on, in points times its size.
struct Tank<'a> {
    id: &'a str,
    client: Client,
    stays: bool,
    left: f64,
    full: f64,
    size: f64,
    reset: Option<u64>,
    period: u64,
    slides: bool,
    limited_until: u64,
    claim_after: u64,
    claim_cooldown: u64,
    /// Soonest first.
    credits: Vec<u64>,
    five: Option<Five>,
    /// How old the reading is, if that matters.
    age: u64,
}

/// The five-hour limit, in percent.
struct Five {
    left: f64,
    reset: Option<u64>,
    per_week: f64,
}

impl<'a> Tank<'a> {
    fn new(meter: &'a Meter, now: u64) -> Option<Self> {
        let last = meter.readings.iter().rfind(|r| r.from_secs <= now)?;
        let period = match last.weekly.window_secs {
            0 => WEEK,
            secs => secs,
        };
        let mut left = 100.0 - percent(last.weekly.used);
        let mut reset = last.weekly.resets_at_secs;
        if let Some(at) = reset.filter(|at| *at <= now) {
            // It has started over since the last reading.
            left = 100.0;
            // A provider can return a duration whose next reset won't fit on the clock.
            let elapsed = (now - at) % period;
            reset = now.checked_add(period - elapsed);
        }
        if meter.slides && left >= 100.0 {
            reset = None;
        }
        let five = last.five_hour.as_ref().map(|w| {
            let unused =
                w.used == BasisPoints::ZERO || w.resets_at_secs.is_some_and(|at| at <= now);
            Five {
                left: if unused {
                    100.0
                } else {
                    100.0 - percent(w.used)
                },
                reset: w.resets_at_secs.filter(|_| !unused),
                per_week: five_per_week(&meter.readings),
            }
        });
        let mut credits = meter.credits.clone();
        credits.sort_unstable();
        Some(Self {
            id: &meter.id,
            client: meter.client,
            stays: meter.stays,
            left: left * meter.size,
            full: 100.0 * meter.size,
            size: meter.size,
            reset,
            period,
            slides: meter.slides,
            limited_until: meter.limited_until,
            claim_after: meter.claim_after,
            claim_cooldown: meter.claim_cooldown,
            credits,
            five,
            age: if meter.parked {
                0
            } else {
                now.saturating_sub(last.to_secs)
            },
        })
    }

    fn has_room(&self, t: u64) -> bool {
        t >= self.limited_until
            && self.left > NOTHING
            && self.five.as_ref().is_none_or(|f| f.left > NOTHING)
    }

    /// Both shared windows and any limit reported by a session must allow the work.
    fn ready_at(&self, t: u64, opens: impl Fn(f64, Option<u64>) -> Option<u64>) -> Option<u64> {
        let week = opens(self.left / self.size, self.reset)?;
        let five = match &self.five {
            Some(five) => opens(five.left, five.reset)?,
            None => t,
        };
        Some(week.max(five).max(self.limited_until))
    }

    fn holds_at(&self, t: u64) -> Option<u64> {
        self.ready_at(t, |left, reset| {
            if left + NOTHING >= RESERVE {
                Some(t)
            } else {
                reset
            }
        })
    }

    /// As in ranking::leaves_reserve, each shared window lets go in its own last hour.
    fn available(&self, t: u64, keep: bool) -> f64 {
        if t < self.limited_until {
            return 0.0;
        }
        let held = |reset: Option<u64>| {
            if keep && reset.is_none_or(|at| at > t + RESERVE_ENDS_SECS) {
                RESERVE
            } else {
                0.0
            }
        };
        let week = self.left - held(self.reset) * self.size;
        self.five.as_ref().map_or(week, |five| {
            week.min((five.left - held(five.reset)) * self.size / five.per_week)
        })
    }

    /// As in ranking::rank_key, a nearly full five-hour window comes last.
    fn order(&self) -> (bool, u64, &'a str) {
        let threshold = 100.0 - percent(BasisPoints::NINETY_PERCENT);
        let demoted = self
            .five
            .as_ref()
            .is_some_and(|five| five.left <= threshold + NOTHING);
        (demoted, self.reset.unwrap_or(u64::MAX), self.id)
    }

    /// Return the gain in weekly points at a reset. What the login loses
    /// at its first one goes into `lost`.
    fn refill(&mut self, t: u64, lost: &mut Option<(f64, u64)>) -> Option<(u64, f64)> {
        let gain = self.reset.filter(|at| *at <= t).map(|at| {
            lost.get_or_insert((self.left, at));
            let gain = self.full - self.left;
            self.left = self.full;
            self.reset = if self.slides {
                None
            } else {
                at.checked_add(self.period)
            };
            (at, gain)
        });
        if let Some(five) = self
            .five
            .as_mut()
            .filter(|f| f.reset.is_some_and(|at| at <= t))
        {
            five.left = 100.0;
            five.reset = None;
        }
        gain.filter(|&(_, points)| points > NOTHING)
    }

    /// Spend points that both limits allow.
    fn take(&mut self, taken: f64, t: u64) {
        if self.slides && self.reset.is_none() {
            self.reset = t.checked_add(self.period);
        }
        if let Some(five) = &mut self.five {
            five.reset.get_or_insert(t + FIVE_HOURS);
            let rate = five.per_week / self.size;
            five.left -= taken * rate;
        }
        self.left -= taken;
    }

    /// The login must have used up its week. Five full hours, a reserve, or a session's refusal
    /// alone never qualify it.
    fn credit(&self, t: u64) -> Option<u64> {
        let wait = if self.slides { HOUR } else { DAY };
        let lasts = self.reset.is_some_and(|at| at > t.saturating_add(wait));
        if t < self.claim_after || self.left > NOTHING || !lasts {
            return None;
        }
        self.credits.iter().copied().find(|by| *by > t)
    }

    fn claim(&mut self, t: u64) {
        self.credits.retain(|by| *by > t);
        self.credits.remove(0);
        self.claim_after = t.saturating_add(self.claim_cooldown);
        self.limited_until = 0;
        // Claude's week keeps the reset that it had.
        if self.slides {
            self.reset = t.checked_add(self.period);
            self.claim_after = self.claim_after.max(self.reset.unwrap_or(u64::MAX));
        }
        self.left = self.full;
        if let Some(five) = &mut self.five {
            five.left = 100.0;
            five.reset = None;
        }
    }
}

/// Which of these logins gets work, and how much of it. Recheck who holds the reserve as
/// logins drain and refill. One login anywhere is enough for that.
fn next(pool: &[Tank], t: u64, reserve: bool, of: impl Fn(&Tank) -> bool) -> Option<(usize, f64)> {
    let holders = if reserve {
        pool.iter()
            .filter(|tank| tank.holds_at(t) == Some(t))
            .count()
    } else {
        0
    };
    pool.iter()
        .enumerate()
        .filter(|(_, tank)| of(tank))
        .filter_map(|(i, tank)| {
            let keep = reserve && holders <= usize::from(tank.holds_at(t) == Some(t));
            let room = tank.available(t, keep);
            (room > NOTHING).then_some((i, room))
        })
        .min_by_key(|(i, _)| {
            let tank = &pool[*i];
            // As in `order::List::place`, that client comes last.
            (tank.client == Client::Antigravity, tank.order())
        })
}

/// Both limits must let work through. A reserve ends before a reset, an empty limit at it.
fn back_for_sessions(pool: &[Tank], t: u64, reserve: bool, of: Option<Client>) -> Option<u64> {
    let opens = |left: f64, reset: Option<u64>, keep: bool| {
        if left <= NOTHING {
            reset
        } else if keep && left <= RESERVE + NOTHING {
            reset.map(|at| at.saturating_sub(RESERVE_ENDS_SECS).max(t))
        } else {
            Some(t)
        }
    };
    // As soon as one login can keep a tenth, every other login can spend its rest.
    let holder = if reserve {
        pool.iter()
            .filter_map(|tank| Some((tank.holds_at(t)?, tank.id)))
            .min()
    } else {
        None
    };
    let own = pool.iter().filter(|tank| is(of, tank.client));
    let natural = own.clone().filter_map(|tank| {
        let ready = |keep| tank.ready_at(t, |left, reset| opens(left, reset, keep));
        let other = holder.filter(|(_, id)| *id != tank.id);
        let shared = other.and_then(|(at, _)| ready(false).map(|back| at.max(back)));
        ready(reserve).into_iter().chain(shared).min()
    });
    let claims = own.filter_map(|tank| {
        let at = tank.claim_after;
        (at > t && tank.credit(at).is_some()).then_some(at)
    });
    natural.chain(claims).min()
}

/// Use the credit that will expire first.
fn claimable(pool: &[Tank], t: u64, of: impl Fn(&Tank) -> bool) -> Option<usize> {
    pool.iter()
        .enumerate()
        .filter(|(_, tank)| of(tank))
        .filter_map(|(i, tank)| Some((tank.credit(t)?, i)))
        .min()
        .map(|(_, i)| i)
}

/// One walk for all clients, so that what it says about each of them fits what it says about
/// all. That is under `None`.
struct Walk {
    /// When sessions have to wait, and when the first login can take work again.
    dry: BTreeMap<Option<Client>, (u64, Option<u64>)>,
    /// The last reset that is known now.
    end: BTreeMap<Option<Client>, u64>,
    /// What expires unused at each login's next reset, and when.
    lost: Vec<(Client, f64, u64)>,
    expiring: BTreeMap<String, vapor_proto::home::Expiring>,
    /// Points left at each step, including the reserve. Both ends of a
    /// refill have the same time, even when the new balance lasts one step.
    path: Vec<(u64, f64)>,
}

impl Walk {
    fn new(mut pool: Vec<Tank>, now: u64, work: &[Demand], reserve: bool) -> Self {
        let each = work.iter().map(|demand| Some(demand.client));
        let ends = each.chain([None]).map(|of| {
            let own = pool.iter().filter(|tank| is(of, tank.client));
            let end = own.filter_map(|tank| tank.reset).max();
            // No plan has a limit longer than a month.
            (of, end.unwrap_or(now + WEEK).min(now + 5 * WEEK))
        });
        let mut walk = Self {
            dry: BTreeMap::new(),
            end: ends.collect(),
            lost: Vec::new(),
            expiring: BTreeMap::new(),
            path: Vec::new(),
        };
        let end = walk.end.values().copied().max().unwrap_or(now);
        let mut lost = vec![None; pool.len()];
        // [missions.reserve] Include ordinary work routed here from other
        // logins. A weekly surplus can coincide with a tight first five hours.
        let mut short: Vec<_> = pool
            .iter()
            .map(|tank| {
                let end = tank
                    .five
                    .as_ref()
                    .and_then(|f| f.reset)
                    .unwrap_or_else(|| now.saturating_add(FIVE_HOURS));
                (end, 0.0)
            })
            .collect();
        let total = |pool: &[Tank]| pool.iter().map(|t| t.left).sum::<f64>();
        // A login with room, or one that Vapor claims a reset for.
        let find = |pool: &[Tank], t, of: &dyn Fn(&Tank) -> bool| match next(pool, t, reserve, of) {
            Some((i, room)) => Some((i, Some(room))),
            None => claimable(pool, t, of).map(|i| (i, None)),
        };
        let mut t = now;
        while t < end {
            walk.refill(&mut pool, &mut lost, t);
            let mut waits = false;
            let mut separate_runs = false;
            let mut shared_runs = false;
            let mut shared_waits = false;
            for demand in work {
                let own = Some(demand.client);
                let its = |tank: &Tank| tank.client == demand.client;
                // Others can have emptied it.
                if find(&pool, t, &its).is_none() {
                    walk.note(&pool, t, reserve, own);
                }
                let soon = t < now + FIVE_HOURS;
                let speed = if soon { demand.recent } else { demand.usual };
                let mut need = speed * STEP as f64;
                while need > NOTHING {
                    let mut found = find(&pool, t, &its);
                    if found.is_none() {
                        walk.note(&pool, t, reserve, own);
                        found = find(&pool, t, &|tank| !demand.stays && !tank.stays);
                    }
                    match found {
                        Some((i, Some(room))) => {
                            let taken = need.min(room);
                            if t < short[i].0
                                && let Some(five) = &pool[i].five
                            {
                                short[i].1 += taken * five.per_week / pool[i].size;
                            }
                            pool[i].take(taken, t);
                            need -= taken;
                        }
                        Some((i, None)) => {
                            // Only the balance before the first reset belongs to this week.
                            lost[i].get_or_insert((pool[i].left, t));
                            walk.path.push((t, total(&pool)));
                            pool[i].claim(t);
                            walk.path.push((t, total(&pool)));
                        }
                        None => break,
                    }
                }
                let short = need > NOTHING;
                waits |= short;
                if demand.stays {
                    separate_runs |= speed > 0.0 && !short;
                } else {
                    shared_runs |= speed > 0.0;
                    shared_waits |= short;
                }
            }
            // A group that spent its last points on a full step runs until
            // the end of it, even if another group is waiting. [usage.forecast]
            if !waits
                || separate_runs
                || (shared_runs && !shared_waits)
                || find(&pool, t, &|_| true).is_some()
            {
                t += STEP;
                continue;
            }
            walk.path.push((t, total(&pool)));
            for of in walk.end.keys().copied().collect::<Vec<_>>() {
                walk.note(&pool, t, reserve, of);
            }
            let Some(at) = back_for_sessions(&pool, t, reserve, None) else {
                break;
            };
            t = at.max(t + 1);
        }
        walk.refill(&mut pool, &mut lost, end);
        let lost = pool.iter().zip(lost).zip(short);
        // [missions.reserve] Offer only the balance that this login loses at
        // its own first reset. Two logins of one client can reset days apart.
        let lost = lost.filter_map(|((tank, lost), (_, spend))| {
            let (left, at) = lost?;
            if left > NOTHING && tank.size.is_finite() && tank.size > 0.0 {
                walk.expiring.insert(
                    tank.id.to_owned(),
                    vapor_proto::home::Expiring {
                        reset: at,
                        weekly_bps: (left * 100.0 / tank.size).floor() as u16,
                        short_spend: (spend * 100.0).ceil() as u16,
                        short_ratio: tank
                            .five
                            .as_ref()
                            .map(|f| (f.per_week * 100.0).ceil() as u16),
                    },
                );
            }
            Some((tank.client, left, at))
        });
        walk.lost = lost.collect();
        walk
    }

    /// Several weeks can reset during a wait for another limit. Put each
    /// increase at the time of the reset, before work can spend it.
    fn refill(&mut self, pool: &mut [Tank], lost: &mut [Option<(f64, u64)>], t: u64) {
        let mut gains = Vec::new();
        let mut left = 0.0;
        for (tank, lost) in pool.iter_mut().zip(lost) {
            left += tank.left;
            if let Some((at, gain)) = tank.refill(t, lost) {
                let from = self.path.last().map_or(at, |&(time, _)| time);
                gains.push((at.max(from), gain));
            }
        }
        gains.sort_unstable_by_key(|&(at, _)| at);
        for (at, gain) in gains {
            self.path.push((at, left));
            left += gain;
            self.path.push((at, left));
        }
        self.path.push((t, left));
    }

    /// These logins are empty. Sessions have to wait, unless one of them is back soon.
    fn note(&mut self, pool: &[Tank], t: u64, reserve: bool, of: Option<Client>) {
        if t >= self.end[&of] || self.dry.contains_key(&of) {
            return;
        }
        let back = back_for_sessions(pool, t, reserve, of);
        if back.is_none_or(|at| at >= t + OUTAGE) {
            self.dry.insert(of, (t, back));
        }
    }
}

// ---- Times in words ----

/// A minute on the reader's clock.
#[derive(Clone, Copy)]
struct Wall {
    day: i64,
    minute: i64,
}

impl Wall {
    /// The nearest `round` seconds.
    fn new(at: Secs, utc_offset: i32, round: i64) -> Self {
        let at = i64::try_from(at).unwrap_or(i64::MAX).min(i64::MAX / 2);
        let local = (at + i64::from(utc_offset) + round / 2).div_euclid(round) * round;
        Self {
            day: local.div_euclid(DAY as i64),
            minute: local.rem_euclid(DAY as i64) / 60,
        }
    }

    /// `7pm` or `Sat 7:30pm`. A day other than today gets its name.
    fn words(self, now: Secs, utc_offset: i32) -> String {
        const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
        let (hour, minute) = (self.minute / 60, self.minute % 60);
        let half = if hour < 12 { "am" } else { "pm" };
        let hour = (hour + 11) % 12 + 1;
        let time = match minute {
            0 => format!("{hour}{half}"),
            _ => format!("{hour}:{minute:02}{half}"),
        };
        if self.day == Self::new(now, utc_offset, 60).day {
            return time;
        }
        format!("{} {time}", DAYS[self.day.rem_euclid(7) as usize])
    }
}

/// A reset time that can stay in a queue item. Keep the minutes even if the
/// reset is less than an hour away, since a countdown would go stale.
pub fn clock(at: Secs, now: Secs, utc_offset: i32) -> String {
    if at.saturating_sub(now) >= WEEK {
        day(at, utc_offset)
    } else {
        Wall::new(at, utc_offset, 60).words(now, utc_offset)
    }
}

/// A time that is known: `in 44m`, `7:30pm`, `Sat 1:15am`, `Mon 1pm`, or `3 Jan`. Minutes
/// show within a day.
pub fn when(at: Secs, now: Secs, utc_offset: i32) -> String {
    match at.saturating_sub(now) {
        0 => "now".into(),
        DAY..WEEK => about(at, now, utc_offset),
        _ => countdown(at, now).unwrap_or_else(|| clock(at, now, utc_offset)),
    }
}

/// `in 44m`. Nothing from the moment when the minutes round up to an hour.
fn countdown(at: Secs, now: Secs) -> Option<String> {
    let minutes = at.saturating_sub(now).saturating_add(30) / 60;
    (minutes < 60).then(|| format!("in {}m", minutes.max(1)))
}

/// The same where a row has only a few cells for it: `2:10p` today, `Thu 9a` or `Sat 6:42p`
/// within a week, and `3 Jan` after that.
pub fn short(at: Secs, now: Secs, utc_offset: i32) -> String {
    let mut words = clock(at, now, utc_offset);
    // No month ends with this letter.
    if words.ends_with('m') {
        words.pop();
    }
    words
}

/// The same for something that lasts until then: `for 44m`, or `until 7:30pm`.
pub fn until(at: Secs, now: Secs, utc_offset: i32) -> String {
    let when = when(at, now, utc_offset);
    let long = when.strip_prefix("in ").map(|long| format!("for {long}"));
    long.unwrap_or_else(|| format!("until {when}"))
}

/// The same for what returns then, in words that stay right while they stand on the screen:
/// `back at 7:30pm`, `back Sat 1:15am`, or `back 3 Jan`.
pub fn back(at: Secs, now: Secs, utc_offset: i32) -> String {
    let wall = Wall::new(at, utc_offset, 60);
    match at.saturating_sub(now) {
        0 => "back now".into(),
        WEEK.. => format!("back {}", day(at, utc_offset)),
        _ => {
            let today = wall.day == Wall::new(now, utc_offset, 60).day;
            let at = if today { "at " } else { "" };
            format!("back {at}{}", wall.words(now, utc_offset))
        }
    }
}

/// A time that is estimated: `in 44m`, `7pm`, or `Sat 10pm`.
pub fn about(at: Secs, now: Secs, utc_offset: i32) -> String {
    let hour = || Wall::new(at, utc_offset, HOUR as i64).words(now, utc_offset);
    countdown(at, now).unwrap_or_else(hour)
}

/// The same time with its day, also today: `Fri 3:59am`.
pub fn day_and_time(at: Secs, utc_offset: i32) -> String {
    Wall::new(at, utc_offset, 60).words(at.saturating_sub(2 * DAY), utc_offset)
}

/// The date, such as `3 Jan`.
pub fn day(at: Secs, utc_offset: i32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // Years that start in March put the leap day last, so every month has a fixed start.
    let days = (Wall::new(at, utc_offset, 60).day + 719_468).rem_euclid(146_097);
    let year = (days - days / 1_460 + days / 36_524 - days / 146_096) / 365;
    let of_year = days - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let date = of_year - (153 * month + 2) / 5 + 1;
    format!("{date} {}", MONTHS[((month + 2) % 12) as usize])
}

#[cfg(test)]
mod tests;
