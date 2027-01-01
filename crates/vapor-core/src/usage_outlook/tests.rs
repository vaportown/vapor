// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use std::slice::from_ref;
use vapor_proto::home::Refill;

/// Thursday, 17 December 2026, 3pm UTC.
const NOW: u64 = 1_797_519_600;
const MINUTE: u64 = 60;

/// A time in December 2026.
fn dec(day: u64, hour: u64) -> u64 {
    NOW + (day * 24 + hour) * HOUR - (17 * 24 + 15) * HOUR
}

fn window(used: f64, resets: u64, secs: u64) -> QuotaWindow {
    QuotaWindow {
        used: BasisPoints((used * 100.0).round() as u16),
        resets_at_secs: Some(resets),
        window_secs: secs,
    }
}

fn reading(at: u64, used: f64, resets: u64) -> UsageReading {
    UsageReading {
        from_secs: at,
        to_secs: at,
        weekly: window(used, resets, WEEK),
        five_hour: None,
    }
}

fn meter(id: &str, readings: Vec<UsageReading>) -> Meter {
    Meter {
        id: id.into(),
        client: Client::Claude,
        usable: true,
        readings,
        agents: None,
        size: 1.0,
        slides: id.starts_with("Codex"),
        parked: false,
        stays: false,
        limited_until: 0,
        claim_after: 0,
        claim_cooldown: 0,
        credits: Vec::new(),
        to_claim: 0,
    }
}

/// Hourly readings up to `age` seconds ago. `recent` is the speed of the last three hours.
struct History {
    left: f64,
    resets: u64,
    speed: f64,
    recent: f64,
    age: u64,
    hours: u64,
}

impl History {
    fn new(left: f64, resets: u64, speed: f64) -> Self {
        Self {
            left,
            resets,
            speed,
            recent: speed,
            age: 60,
            hours: 48,
        }
    }

    fn of(&self, id: &str) -> Meter {
        let mut used = 100.0 - self.left;
        let mut readings = Vec::new();
        for hour in 0..=self.hours {
            used -= match hour {
                0 => 0.0,
                1..=3 => self.recent,
                _ => self.speed,
            };
            assert!(used > -1e-9, "{id} would start below zero");
            let at = NOW - self.age - hour * HOUR;
            readings.push(reading(at, used.max(0.0), self.resets));
        }
        readings.reverse();
        meter(id, readings)
    }
}

fn login(id: &str, left: f64, resets: u64, speed: f64) -> Meter {
    History::new(left, resets, speed).of(id)
}

/// The five-hour limit of the last reading.
fn with_five(mut meter: Meter, left: f64, resets: u64) -> Meter {
    let last = meter.readings.last_mut().unwrap();
    last.five_hour = Some(window(100.0 - left, resets, FIVE_HOURS));
    meter
}

fn a() -> Meter {
    login("Claude A", 50.0, dec(21, 19), 1.0)
}

fn b() -> Meter {
    login("Claude B", 49.0, dec(21, 13), 0.8)
}

/// What the line says about these logins.
fn outlook(meters: &[Meter], now: u64, reserve: bool) -> Outlook {
    forecast(meters, now, reserve, true).all
}

fn curve(meters: &[Meter], now: u64, reserve: bool) -> Option<Curve> {
    forecast(meters, now, reserve, true).curve
}

fn check(name: &str, meters: &[Meter], expected: Outlook) {
    assert_eq!(outlook(meters, NOW, false), expected, "{name}");
}

fn depleted(at: u64, resets: u64) -> Outlook {
    Outlook::Depleted {
        at,
        resets: Some(resets),
        to_claim: 0,
    }
}

fn on_pace(resets: u64) -> Outlook {
    Outlook::OnPace { resets }
}

#[test]
fn a_pool_that_runs_out_names_the_time_and_the_next_reset() {
    let two = depleted(NOW + 198_000, dec(21, 13));
    check("two logins", &[a(), b()], two);
    let held = Meter {
        usable: false,
        ..login("Claude C", 90.0, dec(22, 9), 0.0)
    };
    check("and one on hold", &[a(), b(), held], two);
    check(
        "one login",
        &[login("Claude A", 35.0, dec(21, 13), 1.2)],
        depleted(NOW + 104_400, dec(21, 13)),
    );
    let fast = History {
        recent: 5.0,
        ..History::new(3.0, dec(21, 13), 1.0)
    };
    check(
        "within the hour, at the speed of the last three",
        &[fast.of("Claude A")],
        depleted(NOW + 30 * MINUTE, dec(21, 13)),
    );
    let twice = Meter { size: 2.0, ..a() };
    check(
        "A holds twice as much",
        &[twice, b()],
        depleted(NOW + 191_700, dec(21, 13)),
    );
}

#[test]
fn a_pool_that_lasts_is_on_pace_or_has_some_to_spare() {
    check(
        "a reset comes before the end",
        &[
            login("Claude A", 80.0, dec(21, 19), 0.4),
            login("Claude B", 30.0, dec(18, 13), 1.4),
        ],
        on_pace(dec(21, 19)),
    );
    let spare = |percent, expires, several| Outlook::Spare {
        percent,
        expires,
        several,
    };
    check(
        "spare on one login",
        &[
            login("Claude A", 80.0, dec(23, 13), 0.1),
            login("Claude B", 43.0, dec(21, 13), 0.4),
        ],
        spare(26, dec(23, 13), false),
    );
    check(
        "spare on two",
        &[
            login("Claude A", 71.0, dec(21, 19), 0.1),
            login("Claude B", 43.0, dec(21, 13), 0.1),
        ],
        spare(47, dec(21, 13), true),
    );
    check(
        "spare on the only one",
        &[login("Claude A", 70.0, dec(21, 13), 0.4)],
        spare(32, dec(21, 13), false),
    );
    let many: Vec<_> = (0..12)
        .map(|n| login(&format!("Claude {n}"), 5.0, dec(21, 13), 0.0))
        .collect();
    check(
        "a little on each of many",
        &many,
        spare(5, dec(21, 13), false),
    );
    check(
        "a gap of a quarter of an hour is no run-out",
        &[login("Claude A", 48.4, NOW + 48 * HOUR, 1.0)],
        on_pace(NOW + 48 * HOUR),
    );
}

// Trial 69. [usage.line]
#[test]
fn the_line_and_the_curve_count_points_of_the_same_full_week() {
    let expires = NOW + 30 * HOUR;
    let spare = |percent| Outlook::Spare {
        percent,
        expires,
        several: false,
    };
    // 116 of 300 points remain. In 30 hours the three logins spend 54,
    // leaving 62 of 300 to expire.
    let meters = [("A", 48.0), ("B", 36.0), ("C", 32.0)].map(|(id, left)| {
        History {
            age: 0,
            ..History::new(left, expires, 0.6)
        }
        .of(id)
    });
    let curve = curve(&meters, NOW, false).unwrap();
    assert_eq!(curve.past.last(), Some(&387));
    check("39% left", &meters, spare(21));
    let mut big = login("A", 92.0, expires, 0.0);
    check("all that is left expires", from_ref(&big), spare(92));
    big.size = 2.0;
    check(
        "two shares and one",
        &[big, login("B", 11.0, expires, 0.0)],
        spare(65),
    );
    check(
        "less than half a point",
        &[login("A", 0.4, expires, 0.0)],
        on_pace(expires),
    );
}

// [usage.line]
#[test]
fn a_fraction_left_counts_before_there_is_a_forecast() {
    let meters = [
        meter("A", vec![reading(NOW, 99.7, NOW + DAY)]),
        meter("B", vec![reading(NOW, 100.0, NOW + DAY)]),
    ];
    assert_eq!(left(&meters, NOW), Some(1));
    check("a little left", &meters, Outlook::TooSoon { left: 1 });
}

// [usage.forecast]
#[test]
fn an_unrepresentable_period_never_invents_another_reset() {
    let login = |resets| {
        let mut sample = reading(NOW - HOUR, 90.0, resets);
        sample.weekly.window_secs = u64::MAX;
        meter("A", vec![sample])
    };
    let expired = login(NOW - 1);
    let tank = Tank::new(&expired, NOW).unwrap();
    assert_eq!((tank.left, tank.reset), (100.0, None));

    let current = login(NOW + HOUR);
    let mut tank = Tank::new(&current, NOW).unwrap();
    assert_eq!(tank.refill(NOW + HOUR, &mut None), Some((NOW + HOUR, 90.0)));
    assert_eq!(tank.reset, None);
    tank.slides = true;
    tank.take(100.0, NOW + HOUR);
    assert_eq!(tank.reset, None);
    tank.credits.push(NOW + DAY);
    tank.claim(NOW + HOUR);
    assert_eq!(tank.reset, None);
    assert_eq!(tank.claim_after, u64::MAX);
}

// [usage.line]
#[test]
fn a_far_reset_cannot_wrap_into_a_countdown() {
    assert_eq!(when(u64::MAX, 0, 0), day(u64::MAX, 0));
}

#[test]
fn an_empty_pool_names_its_first_reset() {
    let empty = |resets, to_claim| Outlook::Empty {
        resets: Some(resets),
        to_claim,
    };
    check(
        "soon",
        &[
            login("Claude A", 0.0, NOW + 44 * MINUTE, 1.0),
            login("Claude B", 0.0, dec(21, 13), 1.0),
        ],
        empty(NOW + 44 * MINUTE, 0),
    );
    check(
        "days away",
        &[
            login("Claude A", 0.0, dec(21, 19), 1.0),
            login("Claude B", 0.0, dec(21, 13), 1.0),
        ],
        empty(dec(21, 13), 0),
    );
    let offer = Meter {
        to_claim: 1,
        ..login("Claude A", 0.0, dec(21, 19), 1.0)
    };
    check(
        "a person can claim a reset",
        &[offer],
        empty(dec(21, 19), 1),
    );
}

// [usage.forecast]
#[test]
fn a_reset_counts_only_if_vapor_claims_it_by_itself_and_in_time() {
    let offer = Meter { to_claim: 1, ..a() };
    check(
        "an offer never moves the time",
        &[offer, b()],
        Outlook::Depleted {
            at: NOW + 198_000,
            resets: Some(dec(21, 13)),
            to_claim: 1,
        },
    );
    let codex = |expires| {
        let a = login("Codex A", 50.0, dec(21, 19), 1.0);
        let credits = vec![expires];
        [
            Meter { credits, ..a },
            login("Codex B", 49.0, dec(21, 13), 0.8),
        ]
    };
    check("a credit", &codex(dec(31, 9)), on_pace(dec(21, 19)));
    check(
        "a credit that expires before the end",
        &codex(dec(18, 9)),
        depleted(NOW + 198_000, dec(21, 13)),
    );
}

// Finding 2. [usage.forecast]
#[test]
fn a_saved_reset_can_end_a_wait_only_while_the_credit_is_valid() {
    let eligible = NOW + 2 * HOUR;
    let tomorrow = NOW + DAY;
    let mut login = meter(
        "Codex",
        vec![
            reading(NOW - RECENT, 96.0, tomorrow),
            reading(NOW, 99.0, tomorrow),
        ],
    );
    login.claim_after = eligible;
    login.credits = vec![eligible + 1];
    check(
        "wait for eligibility",
        from_ref(&login),
        depleted(NOW + HOUR, eligible),
    );
    let curve = curve(from_ref(&login), NOW, false).unwrap();
    assert_eq!(&curve.ahead[..3], &[0, 1_000, 990]);
    assert_eq!(curve.refills[0].at, eligible);
    login.credits = vec![eligible];
    check(
        "expires at eligibility",
        from_ref(&login),
        depleted(NOW + HOUR, tomorrow),
    );
    login.claim_after = NOW + HOUR;
    check("eligible at exhaustion", &[login], on_pace(tomorrow));
}

// Finding 5. [usage.forecast]
#[test]
fn a_login_at_a_session_limit_joins_the_pool_when_the_limit_lifts() {
    let until = NOW + HOUR;
    let mut blocked = login("Codex", 60.0, NOW + DAY, 0.0);
    blocked.limited_until = until;
    blocked.credits.push(NOW + DAY);
    let mut other = History::new(1.0, NOW + 2 * DAY, 2.0);
    other.age = 0;
    let meters = [blocked, other.of("Claude")];
    check(
        "wait for the session limit",
        &meters,
        depleted(NOW + HOUR / 2, until),
    );
    let curve = curve(&meters, NOW, false).unwrap();
    assert_eq!(&curve.ahead[..2], &[300, 290]);
}

#[test]
fn a_claimed_week_of_claude_keeps_its_own_reset() {
    let with_credit = |id, left, resets, speed| Meter {
        credits: vec![dec(31, 9)],
        ..login(id, left, resets, speed)
    };
    // All five points left today are spent. The 57 that expire after the
    // claim belong to the new allowance.
    check(
        "a future credit cannot expire out of today's balance",
        &[with_credit("Claude A", 5.0, NOW + 48 * HOUR, 1.0)],
        on_pace(NOW + 48 * HOUR),
    );
    // It is empty after 12 hours and a half, and again 62 hours and a half later.
    check(
        "an own reset days later",
        &[with_credit("Claude A", 20.0, dec(21, 19), 1.6)],
        depleted(NOW + 270_000, dec(21, 19)),
    );
    let tomorrow = dec(18, 11);
    check(
        "Vapor waits for a reset within the day",
        &[with_credit("Claude A", 10.0, tomorrow, 1.0)],
        depleted(NOW + 36_000, tomorrow),
    );
    check(
        "a week of Codex starts over",
        &[with_credit("Codex A", 10.0, tomorrow, 1.0)],
        on_pace(tomorrow),
    );
}

// [usage.forecast] Vapor claims nothing for a full five-hour limit alone.
#[test]
fn five_full_hours_end_at_their_reset_although_a_credit_is_there() {
    let resets = NOW + 4 * HOUR;
    let mut login = login("Codex A", 60.0, dec(21, 13), 0.5);
    login.credits = vec![dec(31, 9)];
    check(
        "the five hours are full",
        &[with_five(login, 0.0, resets)],
        Outlook::Empty {
            resets: Some(resets),
            to_claim: 0,
        },
    );
}

#[test]
fn a_week_that_has_not_started_has_no_reset() {
    check(
        "Codex A starts its seven days at its first use",
        &[
            login("Codex A", 100.0, dec(24, 15), 0.0),
            login("Codex B", 12.0, dec(19, 1), 1.0),
        ],
        on_pace(dec(19, 1)),
    );
    check(
        "nothing used and nothing scheduled",
        &[login("Codex A", 100.0, dec(24, 15), 0.0)],
        Outlook::TooSoon { left: 100 },
    );
}

// [usage.forecast] A five-hour window can reopen with less than one tenth of a
// percent left. The next increase in the combined balance is days later.
#[test]
fn the_curve_reaches_the_refill_after_a_short_opening() {
    let make = |id, left, reset, speed| {
        History {
            age: 0,
            hours: 3,
            ..History::new(left, reset, speed)
        }
        .of(id)
    };
    let a = Meter {
        size: 32.0,
        ..make("A", 80.5, NOW + 6 * DAY, 3.5)
    };
    let b = with_five(make("B", 25.7, NOW + WEEK, 0.0), 100.0, NOW + HOUR);
    let forecast = forecast(&[a, b], NOW, false, true);
    assert_eq!(forecast.all, depleted(NOW + 23 * HOUR, NOW + 28 * HOUR));
    let curve = forecast.curve.unwrap();
    assert_eq!(curve.past.last(), Some(&788));
    assert!(curve.ahead[22..104].iter().all(|&left| left == 0));
    assert_eq!(curve.ahead.get(143), Some(&970));
    assert_eq!(
        curve.refills[0],
        Refill {
            at: NOW + 6 * DAY,
            before: 0,
            after: 970
        }
    );
}

// [usage.forecast] A smaller login can refill and run out between two samples.
#[test]
fn a_refill_spent_in_half_an_hour_stays_on_the_curve() {
    let a = Meter {
        size: 10.0,
        ..History {
            age: 0,
            hours: 3,
            ..History::new(10.0, NOW + 6 * DAY, 20.0)
        }
        .of("A")
    };
    let opens = NOW + 75 * MINUTE;
    let b = login("B", 0.0, opens, 0.0);
    let forecast = forecast(&[a, b], NOW, false, true);
    assert_eq!(forecast.all, depleted(NOW + 30 * MINUTE, opens));
    let curve = forecast.curve.unwrap();
    assert_eq!(curve.ahead[..2], [0, 0]);
    assert_eq!(
        curve.refills[0],
        Refill {
            at: opens,
            before: 0,
            after: 91
        }
    );
}

// [usage.forecast] The last scheduled refill can fall between two hourly samples.
#[test]
fn the_curve_includes_the_last_reset_between_hours() {
    let reset = NOW + 5 * HOUR + 10 * MINUTE;
    let only = History {
        age: 0,
        hours: 3,
        ..History::new(1.0, reset, 1.0)
    };
    let forecast = forecast(&[only.of("A")], NOW, false, true);
    assert_eq!(forecast.all, depleted(NOW + HOUR, reset));
    let curve = forecast.curve.unwrap();
    assert_eq!(curve.ahead, [0, 0, 0, 0, 0, 1_000]);
    assert_eq!(
        curve.refills,
        [Refill {
            at: reset,
            before: 0,
            after: 1_000
        }]
    );
}

#[test]
fn a_full_five_hour_limit_blocks_its_login() {
    let resets = NOW + 4 * HOUR + 30 * MINUTE;
    let busy = History {
        recent: 5.0,
        ..History::new(45.0, dec(21, 13), 0.5)
    };
    check(
        "it fills this afternoon",
        &[with_five(busy.of("Claude A"), 40.0, resets)],
        depleted(NOW + 2 * HOUR, resets),
    );
    check(
        "it is full",
        &[with_five(
            login("Claude A", 60.0, dec(21, 13), 0.5),
            0.0,
            NOW + 44 * MINUTE,
        )],
        Outlook::Empty {
            resets: Some(NOW + 44 * MINUTE),
            to_claim: 0,
        },
    );
}

#[test]
fn old_readings_count_only_where_nothing_could_have_changed() {
    let passed = History {
        age: 15 * MINUTE,
        ..History::new(5.0, NOW - 10 * MINUTE, 1.0)
    };
    check(
        "a login is full again after its reset",
        &[
            passed.of("Claude A"),
            login("Claude B", 30.0, dec(21, 13), 1.2),
        ],
        depleted(NOW + 213_300, dec(21, 13)),
    );
    let unused = History {
        age: 48 * HOUR,
        ..History::new(80.0, dec(22, 9), 0.0)
    };
    let parked = Meter {
        parked: true,
        ..unused.of("Antigravity A")
    };
    check("parked", &[a(), b(), parked], on_pace(dec(22, 9)));
    let aged = |left, resets, speed| History {
        age: 2 * HOUR + MINUTE,
        ..History::new(left, resets, speed)
    };
    check(
        "two hours old",
        &[
            aged(50.0, dec(21, 19), 1.0).of("Claude A"),
            aged(49.0, dec(21, 13), 0.8).of("Claude B"),
        ],
        Outlook::Stale {
            read: NOW - 2 * HOUR - MINUTE,
        },
    );
}

#[test]
fn a_late_reading_goes_on_at_the_last_speed() {
    // On 22 December 2026 four sessions used 55% of one login's week in five and a half
    // hours, and Vapor's reading of that login had stopped at the start.
    let busy = |left, age| {
        History {
            recent: 10.0,
            age,
            ..History::new(left, dec(21, 13), 0.1)
        }
        .of("Claude A")
    };
    let out = depleted(NOW + 4 * HOUR, dec(21, 13));
    check("read now", &[busy(40.0, 0)], out);
    check("read an hour ago", &[busy(50.0, HOUR)], out);
    let old = busy(62.0, 5 * HOUR + 30 * MINUTE);
    let stale = Outlook::Stale {
        read: NOW - 5 * HOUR - 30 * MINUTE,
    };
    check("read before the work began", from_ref(&old), stale);
    let full = login("Claude B", 100.0, dec(23, 13), 0.0);
    check("next to a full login", &[old, full.clone()], stale);
    // Older readings cannot supply observations for the last three hours.
    let last = [busy(20.0, 5 * HOUR + 30 * MINUTE), full];
    let gone = last.each_ref().map(|m| gone_on(m, NOW));
    assert_eq!(gone, last);
    assert_eq!(speed(&gone[0], NOW, RECENT), None);
}

#[test]
fn without_enough_to_go_on_it_says_what_is_missing() {
    let short = History {
        hours: 2,
        ..History::new(62.0, dec(21, 13), 1.0)
    };
    check(
        "two hours of readings",
        &[short.of("Claude A")],
        Outlook::TooSoon { left: 62 },
    );
    let held = Meter {
        usable: false,
        ..a()
    };
    check("all on hold", &[held], Outlook::NoneUsable);
    check("no login", &[], Outlook::NotSetUp);
    check("not read", &[meter("Claude A", vec![])], Outlook::NotRead);
}

#[test]
fn a_mission_holds_back_the_last_tenth_of_the_last_login() {
    let one = [login("Claude A", 35.0, dec(21, 13), 1.2)];
    let Outlook::Depleted { at, .. } = outlook(&one, NOW, true) else {
        panic!("25 points last less than a day");
    };
    assert_eq!(at, NOW + 74_700, "25 points instead of 35");
    let little = [login("Claude A", 9.0, dec(21, 13), 1.2)];
    assert_eq!(outlook(&little, NOW, true), depleted(NOW, dec(21, 12)));
    let soon = [login("Claude A", 9.0, NOW + 50 * MINUTE, 1.2)];
    assert_eq!(
        outlook(&soon, NOW, true),
        outlook(&soon, NOW, false),
        "nothing is held in the last hour"
    );
}

// Finding 4. [missions.reserve] [usage.forecast]
#[test]
fn sessions_stop_at_the_reserve_and_resume_in_the_last_hour() {
    let noon = dec(17, 12);
    let reset = noon + 4 * HOUR;
    let mut only = meter("Codex", vec![reading(noon, 95.0, reset)]);
    only.credits.push(noon + DAY);
    let mut only = with_five(only, 80.0, reset);
    assert_eq!(
        outlook(from_ref(&only), noon, true),
        depleted(noon, reset - HOUR)
    );
    only.readings[0].to_secs = reset - HOUR - 1;
    assert_eq!(
        outlook(from_ref(&only), reset - HOUR - 1, true),
        depleted(reset - HOUR - 1, reset - HOUR)
    );
    assert_eq!(
        outlook(from_ref(&only), reset - HOUR, true),
        Outlook::Spare {
            percent: 5,
            expires: reset,
            several: false,
        }
    );

    // 12% left, using 2% an hour. The last 10% stays until 3pm.
    let work = meter(
        "Claude",
        vec![
            reading(noon - RECENT, 82.0, reset),
            reading(noon, 88.0, reset),
        ],
    );
    assert_eq!(
        outlook(from_ref(&work), noon, true),
        depleted(noon + HOUR, reset - HOUR)
    );
    // Start the curve halfway through the hour so it samples the released 10% before reset.
    let curve = curve(&[work], noon + HOUR / 2, true).unwrap();
    assert_eq!(curve.ahead, [100, 100, 90, 1_000]);
    assert_eq!(curve.refills[0].at, reset);
}

#[test]
fn each_shared_window_keeps_its_last_tenth_until_its_own_last_hour() {
    let reset = NOW + 4 * HOUR;
    let short = with_five(login("A", 60.0, NOW + DAY, 0.0), 5.0, reset);
    let week = login("B", 9.0, NOW + 6 * HOUR, 0.0);
    assert_eq!(
        outlook(&[short, week], NOW, true),
        depleted(NOW, reset - HOUR)
    );
    let both = with_five(login("A", 5.0, NOW + 6 * HOUR, 0.0), 5.0, reset);
    assert_eq!(outlook(&[both], NOW, true), depleted(NOW, NOW + 5 * HOUR));

    // Once A's five hours reset, its 10% can cover the reserve for B.
    let a = with_five(login("A", 10.0, NOW + DAY, 0.0), 0.0, reset);
    let b = login("B", 8.0, NOW + 2 * DAY, 0.0);
    assert_eq!(outlook(&[a, b], NOW, true), depleted(NOW, reset));
}

#[test]
fn only_use_counts_as_speed() {
    let day = dec(21, 13);
    let used = |readings: &[(u64, f64, u64)]| {
        let readings = readings
            .iter()
            .map(|&(ago, used, resets)| reading(NOW - ago * MINUTE, used, resets));
        used_and_open(&[meter("Claude A", readings.collect())], NOW, USUAL).0
    };
    assert_eq!(used(&[(60, 10.0, day), (0, 14.0, day)]), 4.0);
    assert_eq!(used(&[(60, 10.5, day), (0, 10.2, day)]), 0.0, "it wavered");
    let later = day + WEEK;
    assert_eq!(used(&[(60, 90.0, day), (0, 3.0, later)]), 0.0, "a reset");
    assert_eq!(
        used(&[(600, 90.0, day), (0, 3.0, later)]),
        0.0,
        "a reset in a long gap"
    );
    assert_eq!(
        used(&[(5, 10.0, day), (0, 80.0, later)]),
        0.0,
        "another login took this one's place"
    );
    assert_eq!(
        used(&[(60, 0.0, day), (0, 2.0, day + 2 * HOUR)]),
        2.0,
        "a week that starts"
    );
}

// [usage.forecast]
#[test]
fn a_correction_counts_only_when_the_meter_passes_its_previous_high() {
    let day = NOW + DAY;
    let make = |values: &[f64]| {
        let samples = values.iter().rev().enumerate().map(|(hours, &used)| {
            let mut sample = reading(NOW - hours as u64 * HOUR, used, day);
            if used.fract() == 0.0 {
                sample.weekly.resets_at_secs = None;
            }
            sample
        });
        meter("a", samples.rev().collect())
    };
    let used = |values: &[f64]| used_and_open(&[make(values)], NOW, RECENT);
    assert_eq!(used(&[20.0, 19.5, 20.0, 20.0]), (0.0, RECENT));
    assert_eq!(used(&[20.0, 21.0, 20.4, 23.0]), (3.0, RECENT));
    assert_eq!(used(&[20.0, 21.0, 5.0, 8.0]), (4.0, 2 * HOUR));
    // The dip began before the recent interval, and one reading spans an hour.
    let mut login = make(&[36.0, 35.7, 35.7, 36.0, 37.0]);
    login.readings.remove(2);
    login.readings[1].to_secs += HOUR;
    assert_eq!(used_and_open(&[login], NOW, RECENT), (1.0, RECENT));
    // A correction changes the visible balance even before usage catches up.
    assert_eq!(left(&[make(&[20.0, 20.0, 20.0, 19.1])], NOW), Some(81));
}

// [usage.forecast]
#[test]
fn an_idle_reading_between_reports_of_the_same_week_cannot_spend_it_twice() {
    let week = NOW + 4 * DAY;
    let used = |next| {
        let samples = vec![
            reading(NOW - RECENT, 0.0, week),
            reading(NOW - 2 * HOUR, 1.0, week),
            reading(NOW - HOUR, 0.0, NOW + WEEK),
            reading(NOW, 2.0, next),
        ];
        used_and_open(&[meter("Codex", samples)], NOW, RECENT).0
    };
    assert_eq!(used(week), 2.0);
    assert_eq!(used(NOW + WEEK), 3.0, "a new week starts at zero");
}

// [usage.forecast]
#[test]
fn an_undated_return_after_zero_counts_again_only_in_a_new_week() {
    let old = NOW + 4 * DAY;
    let new = NOW + WEEK;
    let used = |zero, confirmed, look| {
        let mut blank = reading(NOW - HOUR, 0.0, new);
        blank.weekly.resets_at_secs = zero;
        let mut back = reading(NOW - HOUR / 2, 1.0, old);
        back.weekly.resets_at_secs = None;
        let login = meter(
            "Codex",
            vec![
                reading(NOW - RECENT, 0.0, old),
                reading(NOW - 2 * HOUR, 1.0, old),
                blank,
                back,
                reading(NOW, 1.0, confirmed),
            ],
        );
        used_and_open(&[login], NOW, look).0
    };
    for zero in [Some(new), None, Some(old)] {
        assert_eq!(used(zero, old, RECENT), 1.0);
        assert_eq!(used(zero, new, RECENT), 2.0);
        // The date confirms the earlier rise. It adds nothing in the last half hour.
        assert_eq!(used(zero, new, HOUR / 2), 0.0);
    }

    let mut blank = reading(NOW - HOUR, 0.0, old);
    blank.weekly.resets_at_secs = None;
    for (next, expected) in [(old, 1.0), (new, 2.0)] {
        let samples = vec![
            reading(NOW - RECENT, 1.0, old),
            blank.clone(),
            reading(NOW, 2.0, next),
        ];
        assert_eq!(
            used_and_open(&[meter("Codex", samples)], NOW, RECENT).0,
            expected
        );
    }
}

// [usage.forecast]
#[test]
fn undated_corrections_do_not_skew_the_five_hour_ratio() {
    let start = NOW - 5 * HOUR;
    let samples = [
        (0.0, 0.0),
        (1.0, 3.0),
        (0.0, 0.0),
        (1.0, 2.0),
        (4.0, 12.0),
        (7.0, 21.0),
    ];
    let mut readings = Vec::new();
    for (n, (weekly, short)) in samples.into_iter().enumerate() {
        let mut r = reading(start + n as u64 * HOUR, weekly, NOW + DAY);
        let mut five = window(short, NOW + HOUR, FIVE_HOURS);
        if n == 2 {
            r.weekly.resets_at_secs = Some(NOW + WEEK);
            five.resets_at_secs = Some(NOW + FIVE_HOURS);
        }
        if n == 3 {
            r.weekly.resets_at_secs = None;
            five.resets_at_secs = None;
        }
        r.five_hour = Some(five);
        readings.push(r);
    }
    assert_eq!(five_per_week(&readings), 3.0);
}

// [usage.forecast]
#[test]
fn an_undated_reading_cannot_extend_the_previous_window_past_its_reset() {
    let due = NOW - 90 * MINUTE;
    let mut readings = Vec::new();
    for (n, used) in [4.0, 4.0, 0.0, 3.0].into_iter().enumerate() {
        let at = NOW - RECENT + n as u64 * HOUR;
        let mut r = reading(at, used, if at < due { due } else { NOW + WEEK });
        let mut short = window(
            used,
            if at < due { due } else { due + FIVE_HOURS },
            FIVE_HOURS,
        );
        if n == 1 {
            r.weekly.resets_at_secs = None;
            short.resets_at_secs = None;
        }
        r.five_hour = Some(short);
        readings.push(r);
    }
    let login = meter("a", readings);
    assert_eq!(
        used_and_open(from_ref(&login), NOW, RECENT),
        (3.0, 2 * HOUR)
    );
    let short = points(&login, NOW, |r| r.five_hour.as_ref());
    let changes: Vec<_> = rises(&short).map(|(_, _, rise)| rise).collect();
    assert_eq!(changes, [0.0, 3.0]);

    // If the gap spans the reset, the first observation after it cannot
    // establish the new pace on either limit.
    let mut missed = login;
    missed.readings.remove(2);
    for r in &mut missed.readings[..2] {
        r.from_secs -= 2 * HOUR;
        r.to_secs -= 2 * HOUR;
    }
    assert_eq!(speed(&missed, NOW, RECENT), None);
    assert_eq!(curves::week(&missed, NOW), None);
    assert_eq!(curves::day(&missed, NOW), None);
    for r in &mut missed.readings {
        r.weekly.resets_at_secs = Some(NOW + WEEK);
    }
    assert!(curves::week(&missed, NOW).is_some());
    assert_eq!(curves::day(&missed, NOW), None);
}

// [usage.forecast]
#[test]
fn only_the_logins_that_supply_the_balance_set_its_pace() {
    let active = a();
    let duplicate = Meter {
        id: "held".into(),
        usable: false,
        ..active.clone()
    };
    let away = Meter {
        client: Client::Codex,
        usable: false,
        ..b()
    };
    for crosses in [true, false] {
        let expected = forecast(from_ref(&active), NOW, false, crosses);
        let actual = forecast(
            &[active.clone(), duplicate.clone(), away.clone()],
            NOW,
            false,
            crosses,
        );
        assert_eq!(actual.all, expected.all);
        assert_eq!(actual.clients[&Client::Claude], expected.all);
        assert_eq!(actual.clients[&Client::Codex], Outlook::NoneUsable);
        assert_eq!(actual.curve, expected.curve);
    }
    let new = meter("new", vec![reading(NOW, 10.0, NOW + DAY)]);
    let short = forecast(&[new, duplicate], NOW, false, true);
    assert_eq!(short.all, Outlook::TooSoon { left: 90 });
    assert_eq!(short.curve, None);
}

// [usage.forecast]
#[test]
fn clients_that_cannot_exchange_work_keep_their_own_pace() {
    let a = a();
    let b = Meter {
        client: Client::Codex,
        ..History {
            hours: 6,
            ..History::new(30.0, dec(21, 13), 2.0)
        }
        .of("Codex")
    };
    let alone = |login: &Meter| forecast(from_ref(login), NOW, false, false).all;
    let check = |a: &Meter, b: &Meter, crosses| {
        let pair = forecast(&[a.clone(), b.clone()], NOW, false, crosses);
        assert_eq!(pair.clients[&a.client], alone(a));
        assert_eq!(pair.clients[&b.client], alone(b));
    };
    check(&a, &b, false);
    check(&a, &Meter { stays: true, ..b }, true);
}

// [usage.forecast]
#[test]
fn the_combined_forecast_waits_for_each_independent_pace() {
    let login = |client, left, speed, hours| Meter {
        client,
        ..History {
            hours,
            age: 0,
            ..History::new(left, NOW + DAY, speed)
        }
        .of(client.name())
    };
    let a = login(Client::Claude, 10.0, 10.0, 3);
    let mut b = login(Client::Codex, 30.0, 20.0, 2);
    let alone = forecast(from_ref(&a), NOW, false, false);
    for (crosses, separate) in [
        (false, None),
        (true, Some(a.client)),
        (true, Some(b.client)),
    ] {
        let mut pair = [a.clone(), b.clone()];
        for m in &mut pair {
            m.stays = Some(m.client) == separate;
        }
        let said = forecast(&pair, NOW, false, crosses);
        assert_eq!(said.clients[&a.client], alone.all);
        assert_eq!(said.clients[&b.client], Outlook::TooSoon { left: 30 });
        assert_eq!(said.all, Outlook::TooSoon { left: 20 });
        assert_eq!(said.curve, None);
    }
    b.readings.insert(0, reading(NOW - RECENT, 10.0, NOW + DAY));
    let ready = forecast(&[a.clone(), b.clone()], NOW, false, false);
    assert_eq!(ready.all, depleted(NOW + 90 * MINUTE, NOW + DAY));
    assert!(!ready.curve.unwrap().ahead.is_empty());
    // A client already empty at its first reading has no measured pace
    // for the work it could take after the reset.
    let empty = login(Client::Codex, 0.0, 0.0, 48);
    let partial = forecast(&[a.clone(), empty], NOW, false, false);
    assert_eq!(partial.all, Outlook::TooSoon { left: 5 });
    assert_eq!(partial.clients[&a.client], alone.all);
    assert!(matches!(partial.clients[&b.client], Outlook::Empty { .. }));
    assert_eq!(partial.curve, None);
    b.readings.clear();
    let unread = forecast(&[a, b], NOW, false, false);
    assert_eq!(unread.all, alone.all);
    assert_eq!(unread.curve, alone.curve);
}

// [usage.forecast]
#[test]
fn a_waiting_client_cannot_take_the_last_quarter_hour_from_another() {
    let login = |id, client, left| {
        let history = History {
            age: 0,
            ..History::new(left, NOW + 4 * DAY, 1.0)
        };
        Meter {
            client,
            ..history.of(id)
        }
    };
    for (early, late) in [
        (Client::Codex, Client::Claude),
        (Client::Claude, Client::Codex),
    ] {
        for separate in [None, Some(early), Some(late)] {
            let mut pair = [login("a", early, 5.0), login("b", late, 50.0)];
            for m in &mut pair {
                m.stays = Some(m.client) == separate;
            }
            let said = forecast(&pair, NOW, false, separate.is_some());
            let end = depleted(NOW + 50 * HOUR, NOW + 4 * DAY);
            assert_eq!(said.clients[&late], end);
            assert_eq!(said.all, end);
        }
    }
}

// [usage.forecast]
#[test]
fn the_five_hour_ratio_ignores_corrections_in_both_limits() {
    let samples = [(0.0, 0.0), (5.0, 15.0), (4.0, 14.5), (6.0, 18.0)];
    let readings = samples
        .into_iter()
        .enumerate()
        .map(|(n, (week, five))| UsageReading {
            five_hour: Some(window(five, NOW + HOUR, FIVE_HOURS)),
            ..reading(NOW - RECENT + n as u64 * HOUR, week, NOW + DAY)
        })
        .collect::<Vec<_>>();
    assert_eq!(five_per_week(&readings), 3.0);
}

#[test]
fn speed_is_measured_while_a_login_has_room() {
    let busy = History {
        recent: 5.0,
        ..History::new(45.0, dec(21, 13), 0.5)
    };
    let busy = busy.of("Claude A");
    let recent = speed(&busy, NOW, RECENT).unwrap();
    assert!((recent - 5.0).abs() < 0.1, "{recent}");
    let usual = speed(&busy, NOW, USUAL).unwrap();
    assert!((usual - 0.78).abs() < 0.02, "{usual}");
    let twice = Meter { size: 2.0, ..busy };
    assert_eq!(speed(&twice, NOW, RECENT), Some(recent), "its own percent");
    // Empty for two days, then a reset ten minutes ago and one point since.
    let back = NOW - 10 * MINUTE;
    let readings = vec![
        reading(NOW - 48 * HOUR, 100.0, back),
        reading(back - MINUTE, 100.0, back),
        reading(back + MINUTE, 0.0, back + WEEK),
        reading(NOW, 1.0, back + WEEK),
    ];
    assert_eq!(speed(&meter("a", readings), NOW, RECENT), Some(1.0));
}

#[test]
fn a_new_login_has_no_speed_and_no_curve_before_there_is_something_to_measure() {
    let known = |ago: &[u64]| {
        let readings = ago.iter().map(|ago| UsageReading {
            five_hour: Some(window(10.0, NOW + HOUR, FIVE_HOURS)),
            ..reading(NOW - ago, 20.0, NOW + DAY)
        });
        let new = meter("a", readings.collect());
        let curves = [
            curves::week(&new, NOW),
            curves::day(&new, NOW),
            curve(std::slice::from_ref(&new), NOW, false),
        ];
        let speeds = [RECENT, USUAL].map(|look| speed(&new, NOW, look));
        (speeds, curves.map(|curve| curve.is_some()))
    };
    let nothing = ([None, None], [false; 3]);
    assert_eq!(known(&[]), nothing);
    assert_eq!(known(&[0]), nothing);
    assert_eq!(known(&[USUAL]), nothing);
    assert_eq!(known(&[USUAL, USUAL]), nothing);
    assert_eq!(known(&[3 * HOUR - 1, 0]), nothing);
    // Three hours without use are a speed.
    assert_eq!(known(&[3 * HOUR, 0]), ([Some(0.0); 2], [true; 3]));
}

// Usage finding 7 and start finding 10. [usage.forecast]
#[test]
fn a_speed_needs_two_distinct_times_on_the_same_window() {
    let old = meter(
        "old",
        vec![
            reading(NOW - 13 * HOUR, 20.0, NOW + DAY),
            reading(NOW - 10 * HOUR, 20.0, NOW + DAY),
        ],
    );
    let new = meter("new", vec![reading(NOW, 80.0, NOW + 2 * DAY)]);
    assert_eq!(speed(&old, NOW, RECENT), None);
    assert_eq!(speed(&old, NOW, USUAL), Some(0.0));
    assert_eq!(curves::week(&old, NOW), None);
    let both = [old, new];
    check(
        "no recent readings",
        &both,
        Outlook::Stale {
            read: NOW - 10 * HOUR,
        },
    );
    assert_eq!(curve(&both, NOW, false), None);

    let reset = meter(
        "changed",
        vec![
            reading(NOW - RECENT, 90.0, NOW - HOUR),
            reading(NOW, 10.0, NOW + WEEK),
        ],
    );
    assert_eq!(speed(&reset, NOW, RECENT), None);
    assert_eq!(curves::week(&reset, NOW), None);
    assert_eq!(curve(from_ref(&reset), NOW, false), None);
    assert!(!matches!(
        outlook(&[reset], NOW, false),
        Outlook::Spare { .. }
    ));
}

#[test]
fn a_pool_that_was_empty_for_days_keeps_its_curve() {
    let empty = |ago| reading(NOW - ago, 100.0, NOW + DAY);
    let readings = [70, 50, 0].map(|hours| empty(hours * HOUR));
    let curve = curve(&[meter("a", readings.into())], NOW, false).unwrap();
    assert_eq!((curve.past.len(), curve.past.last()), (71, Some(&0)));
}

#[test]
fn the_five_hour_rate_comes_from_the_logins_own_readings() {
    let read = |step: u64, five: f64, week: f64| {
        let mut r = reading(NOW - DAY + step * 10 * MINUTE, week, dec(21, 13));
        r.five_hour = Some(window(five, NOW, FIVE_HOURS));
        r
    };
    let steps = |last: u64| (0..=last).map(|n| read(n, n as f64 * 6.0, n as f64 * 2.0));
    assert_eq!(five_per_week(&steps(5).collect::<Vec<_>>()), 3.0);
    let few: Vec<_> = steps(2).collect();
    assert_eq!(five_per_week(&few), FIVE_PER_WEEK, "four points say little");
}

#[test]
fn the_run_out_stays_until_the_estimate_has_moved_enough() {
    let out = |hours: u64| depleted(NOW + hours * HOUR, dec(21, 13));
    let shown = |old, new| steady(Some(out(old)), out(new), NOW);
    assert_eq!(shown(50, 42), out(50), "eight hours of 42 is under a fifth");
    assert_eq!(shown(50, 41), out(41));
    assert_eq!(shown(3, 4), out(4), "an hour of four");
    assert_eq!(shown(50, 1), out(1), "within the hour every minute counts");
    let release = depleted(NOW + 42 * HOUR, NOW + 44 * HOUR);
    assert_eq!(steady(Some(out(50)), release, NOW), release);
    assert_eq!(steady(None, out(9), NOW), out(9));
    let pace = on_pace(dec(21, 13));
    assert_eq!(steady(Some(out(50)), pace, NOW), pace);
}

#[test]
fn steady_uses_current_resets_and_claims_even_when_it_keeps_the_old_time() {
    let old = depleted(u64::MAX - 50, u64::MAX - 1);
    let at = u64::MAX - 48;
    let new = Outlook::Depleted {
        at,
        resets: Some(u64::MAX),
        to_claim: 3,
    };
    assert_eq!(
        steady(Some(old), new, 0),
        Outlook::Depleted {
            at: u64::MAX - 50,
            resets: Some(u64::MAX),
            to_claim: 3
        }
    );
    assert_eq!(steady(Some(old), new, u64::MAX), new);
    assert_eq!(steady(Some(depleted(4000, 5000)), new, 1), new);
}

#[test]
fn forecast_decisions_match_wide_arithmetic_at_each_threshold() {
    let times = [
        0,
        1,
        3600,
        3601,
        7199,
        7200,
        14399,
        14400,
        18000,
        u64::MAX - 1,
        u64::MAX,
    ];
    for now in [0, 1, 3600, u64::MAX - 1, u64::MAX] {
        for shown in times {
            for at in times {
                for resets in [None, Some(0), Some(shown), Some(shown.saturating_add(1))] {
                    let diff = u128::from(shown.abs_diff(at));
                    let expected = u128::from(shown.min(at)) > u128::from(now) + 3600
                        && (diff < 3600 || diff * 5 + u128::from(now) <= u128::from(at))
                        && resets.is_none_or(|back| back > shown);
                    assert_eq!(keep_forecast(shown, at, now, resets), expected);
                    #[cfg(feature = "blood")]
                    assert_eq!(
                        crate::blood::forecast(shown, at, now, resets),
                        Some(expected)
                    );
                }
            }
        }
    }
}

#[test]
fn times_are_short_and_on_the_readers_clock() {
    let says = |at| when(at, NOW, 0);
    assert_eq!(says(NOW - 5), "now");
    assert_eq!(says(NOW + 20), "in 1m");
    assert_eq!(says(NOW + 44 * MINUTE), "in 44m");
    assert_eq!(says(NOW + 4 * HOUR + 30 * MINUTE), "7:30pm");
    assert_eq!(says(NOW + 3 * HOUR), "6pm");
    assert_eq!(says(dec(18, 1) + 15 * MINUTE), "Fri 1:15am");
    assert_eq!(says(dec(18, 0)), "Fri 12am");
    assert_eq!(says(dec(18, 12)), "Fri 12pm");
    assert_eq!(says(dec(21, 13) - MINUTE), "Mon 1pm");
    assert_eq!(says(dec(24, 14)), "Thu 2pm", "a time today has no day");
    assert_eq!(says(dec(24, 15)), "24 Dec");
    assert_eq!(says(dec(34, 9)), "3 Jan");
    assert_eq!(about(NOW + 4 * HOUR + 40 * MINUTE, NOW, 0), "8pm");
    assert_eq!(about(NOW, NOW, 0), "in 1m");
    let brief = |at| short(at, NOW, 0);
    assert_eq!(brief(NOW + 20 * MINUTE), "3:20p", "it is no countdown");
    assert_eq!(brief(NOW + 3 * HOUR), "6p");
    assert_eq!(brief(dec(18, 0)), "Fri 12a");
    assert_eq!(brief(dec(19, 18) + 42 * MINUTE), "Sat 6:42p");
    assert_eq!(brief(dec(24, 15)), "24 Dec");
    // Half past eight in the evening in India, where the day ends sooner.
    let india = 5 * 3_600 + 1_800;
    assert_eq!(when(NOW + 4 * HOUR, NOW, india), "Fri 12:30am");
    assert_eq!(when(NOW + 3 * HOUR, NOW, india), "11:30pm");
    assert_eq!(day_and_time(NOW + 4 * HOUR + 30 * MINUTE, 0), "Thu 7:30pm");
    let returns = |at| back(at, NOW, 0);
    assert_eq!(returns(NOW - 5), "back now");
    assert_eq!(returns(NOW + 13 * MINUTE), "back at 3:13pm");
    assert_eq!(returns(NOW + 3 * HOUR), "back at 6pm");
    assert_eq!(returns(dec(18, 1) + 15 * MINUTE), "back Fri 1:15am");
    assert_eq!(returns(dec(34, 9)), "back 3 Jan");
    assert_eq!(back(NOW + 4 * HOUR, NOW, india), "back Fri 12:30am");
    assert_eq!(day(1_835_395_200, 0), "29 Feb", "a leap year");
    assert_eq!(day(1_835_395_200, -3_600), "28 Feb");
}

#[test]
fn a_known_time_keeps_its_minutes_when_about_an_hour_is_left() {
    let now = NOW + 47 * MINUTE;
    let says = |left| when(now + left, now, 0);
    assert_eq!(says(HOUR - 31), "in 59m");
    for left in [HOUR - 30, HOUR - 1, HOUR] {
        assert_eq!(says(left), "4:47pm", "{left} seconds are left");
    }
    assert_eq!(until(now + HOUR - 30, now, 0), "until 4:47pm");
}

fn last_three_hours(id: &str, used: [f64; 4]) -> Meter {
    meter(
        id,
        used.into_iter()
            .enumerate()
            .map(|(i, used)| reading(NOW - (3 - i as u64) * HOUR, used, NOW + DAY))
            .collect(),
    )
}

// [usage.forecast] Claude averaged 4 points per hour and used none in the last hour.
// Codex spent 6 points per hour throughout and has 18 left.
#[test]
fn clients_sharing_work_give_the_last_hour_the_same_weight() {
    let activity = |last_hour, previous_two| {
        Some(AgentMinutes {
            last_hour,
            previous_two,
        })
    };
    let a = Meter {
        agents: activity(0, 120),
        ..last_three_hours("Claude", [0.0, 6.0, 12.0, 12.0])
    };
    let mut b = Meter {
        client: Client::Codex,
        ..last_three_hours("Codex", [64.0, 70.0, 76.0, 82.0])
    };
    for (agents, claude) in [
        (None, 4.0),              // Incomplete activity.
        (activity(60, 0), 4.0),   // The same number worked across both clients.
        (activity(120, 0), 4.0),  // More worked, but usage fell.
        (activity(60, 180), 2.0), // Half as many worked as the three-hour average.
        (activity(0, 0), 0.0),    // Nobody worked in the last hour.
    ] {
        b.agents = agents;
        let pair = [a.clone(), b.clone()];
        let work = demands(&pair, NOW, true).unwrap();
        assert_eq!(work.len(), 2);
        for demand in work {
            let expected = if demand.client == a.client {
                claude
            } else {
                6.0
            };
            assert!(
                (demand.recent * HOUR as f64 - expected).abs() < NOTHING,
                "{agents:?}"
            );
        }
        let said = forecast(&pair, NOW, false, true);
        assert_eq!(
            said.clients[&b.client],
            depleted(NOW + 3 * HOUR, NOW + DAY),
            "{agents:?}"
        );
    }
}

// [usage.forecast] The last hour used 4% after two hours at 1%.
// When the number of agents doubles relative to the three-hour average,
// use the midpoint of the measured rates. Nothing changes the meter.
#[test]
fn working_agents_can_shift_the_estimate_only_toward_measured_use() {
    let mut login = last_three_hours("active", [74.0, 75.0, 76.0, 80.0]);
    let pace = |m: &Meter| {
        let single = from_ref(m);
        let week = curves::week(m, NOW).unwrap();
        let combined = curve(single, NOW, false).unwrap();
        assert_eq!(week.ahead[0], combined.ahead[0]);
        week.ahead[0]
    };
    assert_eq!(pace(&login), 180, "no observation of who worked");
    login.agents = Some(AgentMinutes {
        last_hour: 240,
        previous_two: 120,
    });
    assert_eq!(speed(&login, NOW, RECENT), Some(2.0));
    assert_eq!(pace(&login), 170);
    let mut copy = login.clone();
    copy.usable = false;
    copy.agents = None;
    assert_eq!(
        curve(&[login.clone(), copy], NOW, false).unwrap().ahead[0],
        170
    );
    login.agents = Some(AgentMinutes {
        last_hour: 240,
        previous_two: 480,
    });
    assert_eq!(pace(&login), 180, "same workload");
    login.agents = Some(AgentMinutes {
        last_hour: 60,
        previous_two: 480,
    });
    assert_eq!(pace(&login), 180, "use grew while the team shrank");
    login.readings[1].weekly.used = BasisPoints(7800);
    login.readings[2].weekly.used = BasisPoints(8000);
    assert!(pace(&login) > 180, "use and agent count fell together");
}

#[test]
fn a_login_goes_on_at_its_own_speed_until_its_reset() {
    let mut meter = History {
        age: 0,
        recent: 3.0,
        ..History::new(43.0, NOW + 94 * HOUR, 1.0)
    }
    .of("Claude B");
    let week = curves::week(&meter, NOW).unwrap();
    assert_eq!((week.read, week.step, week.past.len()), (NOW, HOUR, 49));
    assert_eq!(week.past[44..], [530, 520, 490, 460, 430]);
    // Five hours at the speed of the last three, and then at that of the last two days.
    assert_eq!(week.ahead[..6], [400, 370, 340, 310, 280, 269]);
    assert_eq!(
        (week.ahead.len(), week.ahead[92..].to_vec()),
        (94, vec![0, 1_000])
    );
    // 28% are left after the first five hours, and 1.125% are used in each one after them.
    let empty = curves::empty_at(&week).unwrap();
    assert!(empty.abs_diff(NOW + 29 * HOUR + 53 * MINUTE) <= 2 * MINUTE);
    for (usable, parked) in [(false, false), (true, true)] {
        (meter.usable, meter.parked) = (usable, parked);
        let week = curves::week(&meter, NOW).unwrap();
        assert_eq!((week.past.len(), week.ahead), (49, Vec::new()));
        assert_eq!(curves::day(&meter, NOW), None, "it has no five-hour limit");
    }
}

#[test]
fn a_curve_goes_evenly_between_readings_and_up_at_a_reset() {
    let past = |readings| {
        let week = curves::week(&meter("Claude A", readings), NOW).unwrap();
        week.past
    };
    let hours = |ago: u64, used, resets: u64| reading(NOW - ago * HOUR, used, NOW - resets * HOUR);
    let later = |ago: u64, used| reading(NOW - ago * HOUR, used, NOW + DAY);
    // It was full at its reset four hours ago, and nobody knows what was used before that.
    let slept = vec![hours(6, 40.0, 4), later(2, 10.0), later(0, 10.0)];
    assert_eq!(past(slept), [600, 600, 1_000, 950, 900, 900, 900]);
    // A claim brings the limit back before its time.
    let claimed = vec![later(4, 60.0), later(2, 80.0), later(0, 0.0)];
    assert_eq!(past(claimed), [400, 300, 200, 200, 1_000]);
}

#[test]
fn a_day_shows_the_five_hour_limit() {
    let history = History {
        hours: 10,
        ..History::new(43.0, dec(21, 13), 1.9)
    };
    let mut meter = with_five(history.of("Claude B"), 62.0, NOW + 40 * MINUTE);
    assert_eq!(curves::day(&meter, NOW), None, "only one five-hour reading");
    let previous = meter.readings.iter_mut().nth_back(1).unwrap();
    previous.five_hour = Some(window(30.0, NOW + 40 * MINUTE, FIVE_HOURS));
    let day = curves::day(&meter, NOW).unwrap();
    assert_eq!(
        (day.read, day.step, &day.past[..]),
        (NOW - MINUTE, 15 * MINUTE, &[700, 680, 660, 640, 620][..])
    );
    // An hour takes 1.9% of the week and 7.4% of the five hours.
    assert_eq!(day.ahead, [601, 583, 1_000]);
}

/// Percent left, tenths of a percent used each hour, and quarter-hours until the reset.
fn any_login() -> impl Strategy<Value = (u16, u16, u64)> {
    (0u16..=100).prop_flat_map(|left| {
        let fastest = ((100 - left) * 10 / 48).min(40);
        (Just(left), 0..=fastest, 1..7 * 24 * 4u64)
    })
}

fn pool(logins: &[(u16, u16, u64)]) -> Vec<Meter> {
    let meter = |(n, &(left, speed, resets)): (usize, &(u16, u16, u64))| {
        let speed = f64::from(speed) / 10.0;
        login(
            &format!("Claude {n}"),
            f64::from(left),
            NOW + resets * STEP,
            speed,
        )
    };
    logins.iter().enumerate().map(meter).collect()
}

/// How long this pool is known to last: to the run-out, or to the last reset it knows.
fn lasts(meters: &[Meter], reserve: bool) -> u64 {
    match outlook(meters, NOW, reserve) {
        Outlook::Depleted { at, .. } => at,
        Outlook::Empty { .. } => NOW,
        Outlook::OnPace { .. } | Outlook::Spare { .. } => meters
            .iter()
            .filter_map(|m| m.readings.last()?.weekly.resets_at_secs)
            .max()
            .unwrap(),
        other => panic!("{other:?}"),
    }
}

proptest! {
    // [usage.forecast]
    #[test]
    fn repeated_corrections_cannot_spend_more_than_the_highest_reading(
        changes in prop::collection::vec(0u16..400, 1..100),
    ) {
        let mut samples = vec![reading(NOW - RECENT, 20.0, NOW + DAY)];
        for (n, change) in changes.iter().enumerate() {
            let at = NOW - RECENT + (n as u64 + 1) * MINUTE;
            samples.push(reading(at, 20.0 + f64::from(*change) / 100.0, NOW + DAY));
        }
        let (used, _) = used_and_open(&[meter("a", samples)], NOW, RECENT);
        let most = f64::from(*changes.iter().max().unwrap()) / 100.0;
        prop_assert!((used - most).abs() < NOTHING);
    }

    #[test]
    fn an_idle_login_never_brings_the_run_out_forward(
        logins in prop::collection::vec(any_login(), 1..5),
        (left, _, resets) in any_login(),
    ) {
        let mut more = logins.clone();
        more.push((left, 0, resets));
        prop_assert!(lasts(&pool(&more), false) >= lasts(&pool(&logins), false));
    }

    #[test]
    fn more_left_never_brings_the_run_out_forward(
        logins in prop::collection::vec(any_login(), 1..5),
        which in any::<prop::sample::Index>(),
        share in 0u16..=100,
    ) {
        let less = pool(&logins);
        let mut more = less.clone();
        let readings = &mut more[which.index(logins.len())].readings;
        let extra = readings[0].weekly.used.0 / 100 * share;
        for r in readings {
            r.weekly.used.0 -= extra;
        }
        prop_assert!(lasts(&more, false) >= lasts(&less, false));
        prop_assert!(lasts(&less, true) <= lasts(&less, false), "a reserve adds nothing");
    }

    // [usage.forecast]
    #[test]
    fn what_each_client_does_adds_up_to_what_all_logins_do(
        logins in prop::collection::vec((any_login(), 0..3usize), 1..6),
    ) {
        let each: Vec<_> = logins.iter().map(|(login, _)| *login).collect();
        let mut meters = pool(&each);
        for (meter, (_, client)) in meters.iter_mut().zip(&logins) {
            meter.client = Client::ALL[*client];
        }
        let shared = demands(&meters, NOW, true);
        if let Some(work) = &shared {
            let (recent, usual) = speeds(&meters, NOW).unwrap();
            let sum = |of: fn(&Demand) -> f64| work.iter().map(of).sum::<f64>();
            prop_assert!((sum(|work| work.recent) - recent.total()).abs() < NOTHING);
            prop_assert!((sum(|work| work.usual) - usual).abs() < NOTHING);
        }

        let end = |outlook: &Outlook| match *outlook {
            Outlook::Empty { .. } => NOW,
            Outlook::Depleted { at, .. } => at,
            Outlook::OnPace { .. } | Outlook::Spare { .. } => u64::MAX,
            other => panic!("{other:?}"),
        };
        let [moves, stays] = [true, false].map(|crosses| forecast(&meters, NOW, false, crosses));
        let mut some = meters.clone();
        for meter in &mut some {
            meter.stays = meter.client == Client::ALL[0];
        }
        let some = forecast(&some, NOW, false, true);
        // These histories only rise. Each independent group needs at
        // least one login that had room at the start to measure its pace.
        // An empty pool already knows the time of its next reset.
        let left = super::left(&meters, NOW).unwrap();
        let known = |group: fn(Client) -> Option<Client>| {
            left == 0 || meters.iter().all(|m| {
                meters.iter().any(|peer| {
                    group(peer.client) == group(m.client)
                        && peer.readings[0].weekly.used != BasisPoints::FULL
                })
            })
        };
        let apart = known(Some);
        let mixed = known(|c| (c == Client::ALL[0]).then_some(c));
        for (said, measured) in [(&moves, true), (&stays, apart), (&some, mixed)] {
            if !measured {
                prop_assert_eq!(said.all, Outlook::TooSoon { left });
                prop_assert!(said.curve.is_none());
                continue;
            }
            let all = end(&said.all);
            for (client, own) in &said.clients {
                let known = meters.iter().filter(|m| m.client == *client);
                let known = known.filter_map(|m| m.readings.last()?.weekly.resets_at_secs);
                // Nobody knows how long a client lasts after its last reset.
                prop_assert!(end(own) <= all || known.max().unwrap() <= all);
                prop_assert!(said.clients.len() > 1 || *own == said.all);
            }
        }
        // Independent clients measure their own pace. An empty login can
        // have a shorter measurement window. Hold the pace fixed to test
        // what changes when a client takes over another client's work.
        let read = super::pool(&meters, NOW);
        let fixed = shared.map(|mut work| {
            for demand in &mut work {
                demand.stays = true;
            }
            Walk::new(super::pool(&meters, NOW), NOW, &work, false)
        });
        let without_handoffs = |of| say(of, &read, &meters, fixed.as_ref(), NOW, false);
        prop_assert!(end(&moves.all) <= end(&without_handoffs(None)));
        for (client, own) in &moves.clients {
            prop_assert!(end(own) <= end(&without_handoffs(Some(*client))), "{client:?}");
        }
    }

    #[test]
    fn the_curve_of_all_logins_ends_where_the_line_says(
        logins in prop::collection::vec(any_login(), 1..5),
    ) {
        let meters = pool(&logins);
        let curve = curve(&meters, NOW, false).unwrap();
        let left = |hours: u64| curve.ahead.get(usize::try_from(hours).unwrap().checked_sub(1)?);
        let line = outlook(&meters, NOW, false);
        if let Outlook::Spare { percent, .. } = line {
            let left = (*curve.past.last().unwrap() + 5) / 10;
            prop_assert!(percent > 0 && u16::from(percent) <= left);
        }
        if let Outlook::Depleted { at, resets, .. } = line {
            let (before, after) = ((at - NOW) / HOUR, (at - NOW).div_ceil(HOUR));
            if let Some(left) = left(before) {
                // No login is faster than 4% an hour.
                prop_assert!(*left <= 60, "{left} less than an hour before");
            }
            if resets.is_none_or(|at| at > NOW + after * HOUR) && let Some(left) = left(after) {
                prop_assert_eq!(*left, 0);
            }
        }
        for left in curve.past.iter().chain(&curve.ahead) {
            prop_assert!(*left <= 1_000);
        }
        let mut last = curve.read;
        for rise in &curve.refills {
            prop_assert!((last..=NOW + WEEK).contains(&rise.at));
            prop_assert!(rise.before < rise.after && rise.after <= 1_000);
            last = rise.at;
        }
        let now = logins.iter().map(|(left, ..)| f64::from(*left)).sum::<f64>();
        let now = (now / logins.len() as f64 * 10.0).round();
        prop_assert!((f64::from(*curve.past.last().unwrap()) - now).abs() <= 1.0);
    }
}
