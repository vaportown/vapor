// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! When the person's logins run out, worked out from their own meters.
//!
//! The line above the logins claims this much: at the recent speed, counting only the
//! resets that are scheduled and those Vapor claims by itself, sessions will have to wait
//! for half an hour or more. A manager can still use its reserve. The readings and
//! the time come in as arguments, so the same history always gives the same line.

use crate::ranking::RESERVE_ENDS_SECS;
use vapor_proto::home::{Client, Login, LoginState, Outlook, Secs};
use vapor_proto::{BasisPoints, QuotaWindow, UsageReading};

pub mod curves;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const FIVE_HOURS: u64 = 5 * HOUR;

/// The speed is the average over this long. Try other lengths again once the readings hold
/// about twenty separate run-outs to compare them on.
pub const USUAL: u64 = 48 * HOUR;
/// The next five hours go at the speed of the last three. An average over two days can't
/// say when a five-hour limit fills.
pub const RECENT: u64 = 3 * HOUR;
/// A shorter history than this gives no forecast.
const ENOUGH: u64 = 3 * HOUR;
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

/// What the forecast knows about one login.
#[derive(Debug, Clone, PartialEq)]
pub struct Meter {
    pub id: String,
    /// Signed in, and not on hold.
    pub usable: bool,
    /// Oldest first.
    pub readings: Vec<UsageReading>,
    /// How much a full week holds compared with the other logins.
    pub size: f64,
    /// An unused week starts at its first use, as Codex's does.
    pub slides: bool,
    /// Nothing can use it until Vapor switches to it, so an old reading is right.
    pub parked: bool,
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

/// What to say above the logins. `reserve` is on while a mission is active.
pub fn outlook(meters: &[Meter], now: u64, reserve: bool) -> Outlook {
    if meters.is_empty() {
        return Outlook::NotSetUp;
    }
    let usable = || meters.iter().filter(|m| m.usable);
    if usable().next().is_none() {
        return Outlook::NoneUsable;
    }
    let read = pool(meters, now);
    if read.is_empty() {
        return Outlook::NotRead;
    }
    let to_claim = usable().map(|m| m.to_claim).sum();
    if next(&read, now, reserve).is_none() && claimable(&read, now).is_none() {
        let resets = back_for_sessions(&read, now, reserve);
        if read.iter().any(|tank| tank.has_room(now)) {
            return Outlook::Depleted {
                at: now,
                resets,
                to_claim,
            };
        }
        return Outlook::Empty { resets, to_claim };
    }
    let total = |pool: &[Tank]| pool.iter().map(|t| t.left).sum::<f64>();
    let old = || read.iter().filter(|t| t.age > OLD);
    if old().map(|t| t.left).sum::<f64>() > OLD_SHARE * total(&read) {
        let age = old().map(|t| t.age).min().unwrap_or(0);
        return Outlook::Stale { read: now - age };
    }
    let meters: &[Meter] = &meters.iter().map(|m| gone_on(m, now)).collect::<Vec<_>>();
    let pool = pool(meters, now);
    let left = total(&pool);
    let full: f64 = pool.iter().map(|t| t.full).sum();
    let too_soon = Outlook::TooSoon {
        left: whole(left / full * 100.0),
    };
    let Some((recent, usual)) = speeds(meters, now) else {
        return too_soon;
    };
    if usual <= 0.0 && pool.iter().all(|t| t.reset.is_none()) {
        // Nothing is used and nothing expires, so there is no time to name.
        return too_soon;
    }
    let walk = Walk::new(pool, now, recent, usual, reserve);
    if let Some((at, resets)) = walk.dry {
        return Outlook::Depleted {
            at,
            resets,
            to_claim,
        };
    }
    let unused: f64 = walk.lost.iter().map(|l| l.0).sum();
    let percent = whole(unused / full * 100.0);
    if percent == 0 || unused < SPARE * left {
        return Outlook::OnPace { resets: walk.end };
    }
    // A login that loses next to nothing doesn't set the time, unless they all do.
    let telling = |least: f64| {
        let lost = walk.lost.iter().filter(move |l| l.0 >= least);
        lost.clone().map(|l| l.1).min().zip(lost.map(|l| l.1).max())
    };
    let (first, last) = telling(0.02 * left)
        .or_else(|| telling(NOTHING))
        .unwrap_or((walk.end, walk.end));
    Outlook::Spare {
        percent,
        expires: first,
        several: last - first > HOUR,
    }
}

/// Percent left over all logins that can take work, each with its size: 100 is a full week on
/// every one of them. Like the rows of the logins, it says what the last readings said, and a
/// rest below one percent is 1.
pub fn left(meters: &[Meter], now: u64) -> Option<u8> {
    let pool = pool(meters, now);
    let left: f64 = pool.iter().map(|tank| tank.left).sum();
    let full: f64 = pool.iter().map(|tank| tank.full).sum();
    let least = u8::from(left > NOTHING);
    (full > 0.0).then(|| whole(left / full * 100.0).max(least))
}

/// Include the managers' reserve in the total. Only sessions have to leave it alone.
fn pool(meters: &[Meter], now: u64) -> Vec<Tank<'_>> {
    meters
        .iter()
        .filter(|m| m.usable)
        .filter_map(|m| Tank::new(m, now))
        .collect()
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
        ) if shown.min(at) > now + HOUR => {
            let moved = shown.abs_diff(at);
            let keep =
                (moved < HOUR || moved * 5 <= at - now) && resets.is_none_or(|back| shown < back);
            Outlook::Depleted {
                at: if keep { shown } else { at },
                resets,
                to_claim,
            }
        }
        (_, new) => new,
    }
}

/// Points a second over the last hours and over the last days, or nothing while the history is
/// too short.
fn speeds(meters: &[Meter], now: u64) -> Option<(f64, f64)> {
    let (used, open) = used_and_open(meters, now, USUAL);
    if open < ENOUGH {
        return None;
    }
    let usual = used / open as f64;
    let (used, open) = used_and_open(meters, now, RECENT);
    if open == 0 {
        return None;
    }
    let recent = if open >= HOUR {
        used / open as f64
    } else {
        usual
    };
    Some((recent, usual))
}

/// Percent of this login's week that went in an hour, while it had room, over the last
/// `look` seconds or what is known of them. `None` while that is too little to measure.
pub fn speed(meter: &Meter, now: u64, look: u64) -> Option<f64> {
    let first = meter.readings.first()?;
    if first.from_secs + ENOUGH > now {
        return None;
    }
    let (used, open) = used_and_open(std::slice::from_ref(meter), now, look);
    if open == 0 {
        return None;
    }
    // One point in the first minutes after a reset is not a speed of 20% an hour.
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

/// Percent left over all of a client's logins that are signed in and not on hold, each
/// counted by the tightest limit that every model shares.
pub fn client_left(logins: &[Login], client: Client) -> Option<u8> {
    let left: Vec<u32> = logins
        .iter()
        .filter(|l| l.client == client)
        .filter(|l| !matches!(l.state, LoginState::SignedOut | LoginState::OnHold { .. }))
        .filter_map(|l| {
            let shared = l.windows.iter().filter(|w| w.only.is_none());
            shared.map(|w| u32::from(w.left)).min()
        })
        .collect();
    let count = u32::try_from(left.len()).ok().filter(|n| *n > 0)?;
    u8::try_from(left.iter().sum::<u32>() / count).ok()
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
fn rise(before: Point, after: Point) -> Option<f64> {
    if before.at >= after.at || before.resets.is_some_and(|at| at <= after.at) {
        return None;
    }
    let moved = before.used > 0.0
        && before
            .resets
            .zip(after.resets)
            .is_some_and(|(a, b)| a.abs_diff(b) > HOUR);
    let fell = before.used - after.used;
    (!moved && fell < RESET_FALL).then_some((-fell).max(0.0))
}

/// Points used in the last `look` seconds, and the seconds in which some login had room.
/// Logins on hold count too: their work has moved to the others.
fn used_and_open(meters: &[Meter], now: u64, look: u64) -> (f64, u64) {
    let first = meters.iter().filter_map(|m| m.readings.first());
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
        for pair in points.windows(2) {
            let (before, after) = (pair[0], pair[1]);
            if after.at <= since {
                continue;
            }
            let Some(rise) = rise(before, after) else {
                continue;
            };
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
    for pair in readings.windows(2) {
        let (before, after) = (&pair[0], &pair[1]);
        let (Some(a), Some(b)) = (&before.five_hour, &after.five_hour) else {
            continue;
        };
        if after.from_secs.saturating_sub(before.to_secs) > HOUR {
            continue;
        }
        let step = |a, b| {
            rise(
                Point::new(before.to_secs, a),
                Point::new(after.from_secs, b),
            )
        };
        if let (Some(f), Some(w)) = (step(a, b), step(&before.weekly, &after.weekly)) {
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
            reset = Some(at + period * (1 + (now - at) / period));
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

    /// Fills up at a reset. What the login loses at its first one goes into `lost`.
    fn refill(&mut self, t: u64, lost: &mut Option<(f64, u64)>) {
        if let Some(at) = self.reset.filter(|at| *at <= t) {
            lost.get_or_insert((self.left, at));
            self.left = self.full;
            self.reset = (!self.slides).then_some(at + self.period);
        }
        if let Some(five) = self
            .five
            .as_mut()
            .filter(|f| f.reset.is_some_and(|at| at <= t))
        {
            five.left = 100.0;
            five.reset = None;
        }
    }

    /// Spend points that both limits allow.
    fn take(&mut self, taken: f64, t: u64) {
        if self.slides {
            self.reset.get_or_insert(t + self.period);
        }
        if let Some(five) = &mut self.five {
            five.reset.get_or_insert(t + FIVE_HOURS);
            let rate = five.per_week / self.size;
            five.left -= taken * rate;
        }
        self.left -= taken;
    }

    /// The login must have used up a window that the reset covers. A reserve or a
    /// session refusal alone never qualifies it.
    fn credit(&self, t: u64) -> Option<u64> {
        if t < self.claim_after {
            return None;
        }
        let wait = if self.slides { HOUR } else { DAY };
        let full = |left: f64, reset: Option<u64>| {
            left <= NOTHING && reset.is_some_and(|at| at > t.saturating_add(wait))
        };
        let short = self.slides && self.five.as_ref().is_some_and(|f| full(f.left, f.reset));
        if !short && !full(self.left, self.reset) {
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
            let next = t + self.period;
            if self.left <= NOTHING {
                self.claim_after = self.claim_after.max(next);
            }
            self.reset = Some(next);
        }
        self.left = self.full;
        if let Some(five) = &mut self.five {
            five.left = 100.0;
            five.reset = None;
        }
    }
}

/// Recheck who holds the reserve as logins drain and refill.
fn next(pool: &[Tank], t: u64, reserve: bool) -> Option<(usize, f64)> {
    let holders = if reserve {
        pool.iter()
            .filter(|tank| tank.holds_at(t) == Some(t))
            .count()
    } else {
        0
    };
    pool.iter()
        .enumerate()
        .filter_map(|(i, tank)| {
            let keep = reserve && holders <= usize::from(tank.holds_at(t) == Some(t));
            let room = tank.available(t, keep);
            (room > NOTHING).then_some((i, room))
        })
        .min_by_key(|(i, _)| pool[*i].order())
}

/// Both limits must let work through. A reserve ends before a reset, an empty limit at it.
fn back_for_sessions(pool: &[Tank], t: u64, reserve: bool) -> Option<u64> {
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
    let natural = pool.iter().filter_map(|tank| {
        let ready = |keep| tank.ready_at(t, |left, reset| opens(left, reset, keep));
        let other = holder.filter(|(_, id)| *id != tank.id);
        let shared = other.and_then(|(at, _)| ready(false).map(|back| at.max(back)));
        ready(reserve).into_iter().chain(shared).min()
    });
    let claims = pool.iter().filter_map(|tank| {
        let at = tank.claim_after;
        (at > t && tank.credit(at).is_some()).then_some(at)
    });
    natural.chain(claims).min()
}

/// Use the credit that will expire first.
fn claimable(pool: &[Tank], t: u64) -> Option<usize> {
    pool.iter()
        .enumerate()
        .filter_map(|(i, tank)| Some((tank.credit(t)?, i)))
        .min()
        .map(|(_, i)| i)
}

struct Walk {
    /// When sessions have to wait, and when the first login can take work again.
    dry: Option<(u64, Option<u64>)>,
    /// The last reset that is known now. The walk ends there.
    end: u64,
    /// What expires unused at each login's next reset, and when.
    lost: Vec<(f64, u64)>,
    /// The points that are left at each step, also those held back.
    path: Vec<(u64, f64)>,
}

impl Walk {
    /// Speeds are in points a second.
    fn new(mut pool: Vec<Tank>, now: u64, recent: f64, usual: f64, reserve: bool) -> Self {
        let end = pool.iter().filter_map(|t| t.reset).max();
        // No plan has a limit longer than a month.
        let end = end.unwrap_or(now + WEEK).min(now + 5 * WEEK);
        let mut lost = vec![None; pool.len()];
        let mut dry = None;
        let total = |pool: &[Tank]| pool.iter().map(|t| t.left).sum::<f64>();
        let mut path = Vec::new();
        let mut t = now;
        while t < end {
            for (tank, lost) in pool.iter_mut().zip(&mut lost) {
                tank.refill(t, lost);
            }
            path.push((t, total(&pool)));
            let speed = if t < now + FIVE_HOURS { recent } else { usual };
            let mut need = speed * STEP as f64;
            while need > NOTHING {
                if let Some((i, room)) = next(&pool, t, reserve) {
                    let taken = need.min(room);
                    pool[i].take(taken, t);
                    need -= taken;
                } else if let Some(i) = claimable(&pool, t) {
                    // Only the balance before the first reset belongs to this week.
                    lost[i].get_or_insert((pool[i].left, t));
                    pool[i].claim(t);
                } else {
                    break;
                }
            }
            if need <= NOTHING {
                t += STEP;
                continue;
            }
            path.push((t, total(&pool)));
            let back = back_for_sessions(&pool, t, reserve);
            if back.is_none_or(|at| at >= t + OUTAGE) {
                dry.get_or_insert((t, back));
            }
            let Some(at) = back else { break };
            t = at.max(t + 1);
        }
        for (tank, lost) in pool.iter_mut().zip(&mut lost) {
            tank.refill(end, lost);
        }
        path.push((end, total(&pool)));
        Self {
            dry,
            end,
            lost: lost.into_iter().flatten().collect(),
            path,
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
        HOUR..DAY | WEEK.. => clock(at, now, utc_offset),
        _ => about(at, now, utc_offset),
    }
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
    let minutes = (at.saturating_sub(now) + 30) / 60;
    if minutes < 60 {
        return format!("in {}m", minutes.max(1));
    }
    Wall::new(at, utc_offset, HOUR as i64).words(now, utc_offset)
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
