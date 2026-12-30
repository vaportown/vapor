// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The words of the forecast line, on the reader's clock.
//!
//! A run-out is an estimate, so it shows the hour. A reset is scheduled, so it keeps its
//! minutes within a day.
//!
//! [`lasts`] says how long one login lasts. Every part that shows this time asks there, so no
//! two of them differ.

use crate::view::{CellWidth, Tone, age};
use vapor_core::ranking::RESERVE_ENDS_SECS;
use vapor_core::usage_outlook::{LATE, curves::empty_at};
pub use vapor_core::usage_outlook::{about, clock, day, short, until, when};
use vapor_proto::home::{Curve, Family, Login, LoginState, Outlook, Secs, Usage, Window};

/// A limit of a login, and how long what is left of it is enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit<'a> {
    pub window: &'a Window,
    pub lasts: Lasts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lasts {
    /// At the login's speed nothing is left then, and that is before it resets.
    Until(Secs),
    /// It resets before it is empty.
    PastReset,
    /// Nothing is left until this reset. Without a time nobody knows when it ends.
    Empty(Option<Secs>),
    /// There is no forecast: the history is too short, or the last reading is old.
    Unknown,
}

impl Lasts {
    /// Emphasize an estimated time to empty wherever the login appears.
    pub(crate) fn estimate(self, now: Secs) -> Option<(String, Tone)> {
        let tone = if self == Self::PastReset {
            Tone::Quiet
        } else {
            Tone::Text
        };
        self.word(now).map(|word| (word, tone))
    }

    /// In at most eight cells: `~35m`, `~1h 40m`, `~22h`, `~3d`, or `to reset`. Nothing while it is
    /// empty or unknown.
    pub fn word(self, now: Secs) -> Option<String> {
        match self {
            Self::Until(at) => Some(roughly(at.saturating_sub(now))),
            Self::PastReset => Some("to reset".into()),
            Self::Empty(_) | Self::Unknown => None,
        }
    }
}

/// The limit that ends first for a session with this model, or with any model. A client that
/// is paid by use has none.
///
/// ```text
/// let first = forecast::lasts(login, Some(Family::Fable), now)?;
/// first.window.left      // 21
/// first.lasts.word(now)  // "~1h 40m"
/// ```
/// Whether an independent quota pool (such as Antigravity's third-party Claude models) has
/// room on `login`. Returns `None` for models that share the login's primary quota pool, or
/// when no independent pool window has been reported yet.
pub fn own_pool_room(login: &Login, family: Family) -> Option<bool> {
    if !family.is_antigravity_third_party() {
        return None;
    }
    let mut own = login
        .windows
        .iter()
        .filter(|window| window.families.contains(&family))
        .peekable();
    own.peek()?;
    Some(own.all(|window| window.left > 0))
}

pub fn lasts(login: &Login, family: Option<Family>, now: Secs) -> Option<Limit<'_>> {
    // An independent quota pool (such as Antigravity's third-party Claude models) governs
    // only its listed families, and those families are governed only by it (never falling
    // back to Gemini's windows).
    let use_own_pool = family.is_some_and(|f| {
        f.is_antigravity_third_party()
            || login
                .windows
                .iter()
                .any(|window| window.families.contains(&f))
    });
    let windows = login.windows.iter().filter(|window| {
        if use_own_pool {
            family.is_some_and(|f| window.families.contains(&f))
        } else {
            window.families.is_empty() && (window.only.is_none() || window.only == family)
        }
    });
    // When the model and the login have the same share left, both resets matter.
    let least = windows
        .clone()
        .filter(|w| !w.is_five_hours())
        .map(|w| w.left)
        .min();
    let limits = windows.filter(|w| w.is_five_hours() || Some(w.left) == least);
    let limits = limits.map(|window| limit(login, window, now));
    limits.min_by_key(|limit| match limit.lasts {
        // With two empty ones, work goes on after the later reset.
        Lasts::Empty(resets) => (0, Secs::MAX - resets.unwrap_or(Secs::MAX)),
        Lasts::Until(at) => (1, at),
        Lasts::PastReset | Lasts::Unknown => (2, limit.window.left.into()),
    })
}

/// How long this one of the login's limits lasts.
pub fn limit<'a>(login: &Login, window: &'a Window, now: Secs) -> Limit<'a> {
    let curve = if !window.families.is_empty() {
        window.curve.as_ref()
    } else {
        match window.only {
            _ if window.is_five_hours() => login.day.as_ref(),
            None => login.week.as_ref(),
            // Nobody measures how fast the limit of one model goes.
            Some(_) => None,
        }
    };
    let new = login
        .read
        .is_some_and(|read| now.saturating_sub(read) <= LATE);
    let lasts = match curve {
        _ if window.left == 0 => Lasts::Empty(window.resets.filter(|at| *at > now)),
        Some(curve) if new && !curve.ahead.is_empty() => match runs_out(curve, window.resets) {
            Some(at) => Lasts::Until(at),
            None if window.resets.is_some_and(|at| at > now) => Lasts::PastReset,
            None => Lasts::Unknown,
        },
        _ => Lasts::Unknown,
    };
    Limit { window, lasts }
}

/// When nothing is left, if that is before the reset. A curve reaches a few days ahead, and
/// the use goes on in the same way after that.
fn runs_out(curve: &Curve, resets: Option<Secs>) -> Option<Secs> {
    let later = || {
        // The last of it can go between two points, and at the second one the login is full
        // again.
        let used = curve.ahead.iter().take_while(|left| **left < 1_000).count();
        let mut points = curve.past.iter().chain(&curve.ahead[..used]);
        let last = Secs::from(*points.next_back()?);
        let before = Secs::from(*points.next_back()?);
        let more = (last * curve.step).checked_div(before.checked_sub(last)?)?;
        Some(curve.read + used as Secs * curve.step + more)
    };
    let at = empty_at(curve).or_else(later)?;
    resets.is_none_or(|resets| at < resets).then_some(at)
}

/// Tenths of a percent an hour after the next five hours. Until then a forecast keeps the
/// speed of the last three. Nothing, if the login is empty or full again before that.
pub fn later(login: &Login) -> Option<u32> {
    let [_, _, _, _, five, six, ..] = login.week.as_ref()?.ahead[..] else {
        return None;
    };
    let used = five.checked_sub(six).filter(|_| six > 0)?;
    // A new login has no average of two days yet, but its curve goes on at some speed.
    Some(login.usual_speed.unwrap_or(used.into()))
}

/// In steps of five minutes below ten hours, so that it doesn't change with each reading.
fn roughly(secs: Secs) -> String {
    let (fives, hours) = ((secs + 150) / 300, (secs + 1_800) / 3_600);
    match (fives, hours) {
        (..=1, _) => "~5m".into(),
        (..12, _) => format!("~{}m", fives * 5),
        (..120, _) if fives % 12 == 0 => format!("~{}h", fives / 12),
        (..120, _) => format!("~{}h {}m", fives / 12, fives % 12 * 5),
        (_, ..48) => format!("~{hours}h"),
        _ => format!("~{}d", (hours + 12) / 24),
    }
}

/// A login can take work before the combined balance rises. Show the time of
/// the rise from the same forecast that draws it. [usage.line]
pub(crate) fn separate_refill(usage: &Usage, now: Secs) -> Option<(Secs, Secs, Secs)> {
    let (pause, back) = match usage.outlook {
        Outlook::Depleted {
            at,
            resets: Some(back),
            to_claim: 0,
        } => (at, back),
        Outlook::Empty {
            resets: Some(back),
            to_claim: 0,
        } => (now, back),
        _ => return None,
    };
    let curve = usage.curve.as_ref()?;
    let refill = crate::curve::refills(curve).find(|r| r.at > pause)?.at;
    (back > now.max(pause) && back < refill).then_some((pause, back, refill))
}

fn times((pause, back, refill): (Secs, Secs, Secs), now: Secs, utc_offset: i32) -> String {
    // Rounding to the hour can put the return after the refill, or on a
    // different day. Keep the minutes when adjacent times are close.
    let close = back - pause < 3_600;
    let time = |at, minutes| {
        if minutes {
            format!("~{}", clock(at, now, utc_offset))
        } else {
            estimate(at, now, utc_offset)
        }
    };
    let pause = if pause <= now {
        "Sessions paused".to_owned()
    } else {
        format!("Pause {}", time(pause, close))
    };
    let opens = time(back, close || refill - back < 3_600);
    let what = if opens.len() <= 8 {
        "login back"
    } else {
        "back"
    };
    let refill = clock(refill, now, utc_offset);
    format!("{pause}, {what} {opens}, refill {refill}")
}

fn estimate(at: Secs, now: Secs, utc_offset: i32) -> String {
    let at = about(at, now, utc_offset);
    if at.starts_with("in ") {
        at
    } else {
        format!("~{at}")
    }
}

/// The time work resumes can be the end of a reserve, an hour before the reset.
pub(crate) fn for_logins(usage: &Usage, now: Secs, utc_offset: i32) -> Option<String> {
    if let Outlook::Stale { read } = usage.outlook
        && usage
            .logins
            .iter()
            .any(|login| login.read.is_some_and(|at| at > read))
    {
        return Some(format!("A login was last read {} ago", age(now, read)));
    }
    if matches!(usage.outlook, Outlook::TooSoon { .. })
        && usage.logins.iter().all(|login| login.speed.is_none())
        && let Some(read) = usage.logins.iter().filter_map(|login| login.read).max()
    {
        return Some(match age(now, read).as_str() {
            "now" => "Usage read now".into(),
            ago => format!("Usage last read {ago} ago"),
        });
    }
    // A session can reach a limit before the meters show it. Routing knows when to
    // try again, but the provider hasn't confirmed a reset at that time.
    if usage.logins.iter().any(crate::usage::unread_limit) {
        match usage.outlook {
            Outlook::Empty {
                resets: Some(at), ..
            } => return Some(format!("At limit, retry {}", when(at, now, utc_offset))),
            Outlook::Depleted {
                at,
                resets: Some(end),
                ..
            } if at > now => {
                return Some(format!(
                    "Sessions pause {}, retry {}",
                    about(at, now, utc_offset),
                    when(end, now, utc_offset)
                ));
            }
            _ => {}
        }
    }
    if let Some(dates) = separate_refill(usage, now) {
        return Some(times(dates, now, utc_offset));
    }
    // A five-hour limit can stop work with most of the week left. [usage.line]
    if let Outlook::Empty { resets, to_claim } = usage.outlook
        && usage
            .clients
            .iter()
            .any(|c| c.left.is_some_and(|left| left > 0))
        && usage
            .logins
            .iter()
            .any(|l| crate::usage::short_limit(l).is_some())
    {
        return Some(match (to_claim, resets) {
            (0, Some(at)) => format!("Sessions paused {}", until(at, now, utc_offset)),
            (0, None) => "Sessions paused".into(),
            (n, _) => format!("Sessions paused, {}", offer(n)),
        });
    }
    let reserve_ends = |back, empty: bool| {
        usage.logins.iter().any(|login| {
            (!empty || login.state == LoginState::Empty)
                && login.windows.iter().any(|window| {
                    window.only.is_none()
                        && (!empty || (1..=10).contains(&window.left))
                        && window
                            .resets
                            .is_some_and(|reset| reset.saturating_sub(back) == RESERVE_ENDS_SECS)
                })
        })
    };
    match usage.outlook {
        // A five-hour reset can free only the managers' share of the week.
        Outlook::Empty {
            resets: Some(back), ..
        } if reserve_ends(back, true) => {
            return Some(format!("Sessions paused {}", until(back, now, utc_offset)));
        }
        Outlook::Depleted { at, resets, .. } if at > now => {
            let kept = usage
                .logins
                .iter()
                .any(|login| login.state == LoginState::Kept);
            if kept || resets.is_some_and(|back| reserve_ends(back, false)) {
                let at = about(at, now, utc_offset);
                return Some(match resets {
                    Some(end) => {
                        format!("Sessions pause {at}, back {}", when(end, now, utc_offset))
                    }
                    None => format!("Sessions pause {at}"),
                });
            }
        }
        _ => {}
    }
    line(usage.outlook, now, utc_offset)
}

fn offer(n: u32) -> String {
    let noun = if n == 1 { "reset" } else { "resets" };
    format!("{n} {noun} to claim")
}

/// The line above the logins. Before the first login there is none: first run takes its place.
pub fn line(outlook: Outlook, now: Secs, utc_offset: i32) -> Option<String> {
    let when = |at| when(at, now, utc_offset);
    let then = |resets: Option<Secs>, to_claim: u32| match (to_claim, resets) {
        (0, None) => String::new(),
        (0, Some(at)) => format!(", back {}", when(at)),
        (n, _) => format!(", {}", offer(n)),
    };
    Some(match outlook {
        Outlook::NotSetUp => return None,
        Outlook::NoneUsable => "Every login is on hold or signed out".into(),
        Outlook::NotRead => "Reading usage…".into(),
        Outlook::Depleted { at, resets, .. } if at <= now => match resets {
            Some(end) => format!("Sessions paused {}", until(end, now, utc_offset)),
            None => "Sessions paused".into(),
        },
        Outlook::Depleted {
            at,
            resets,
            to_claim,
        } => {
            let at = estimate(at, now, utc_offset);
            format!("Empty {at}{}", then(resets, to_claim))
        }
        Outlook::OnPace { resets } => format!("On pace, resets {}", when(resets)),
        Outlook::Spare {
            percent,
            expires,
            several,
        } => {
            let from = if several { "from " } else { "" };
            format!("{percent}% expires {from}{}", when(expires))
        }
        Outlook::Empty { resets, to_claim } => format!("Empty{}", then(resets, to_claim)),
        Outlook::Stale { read } => {
            let hours = now.saturating_sub(read) / 3_600;
            format!("Usage last read {}h ago", hours.max(1))
        }
        Outlook::TooSoon { left } => format!("{left}% left, no forecast yet"),
    })
}

/// The line for a column with this many cells. A phone has room for its main part.
pub fn within(line: String, cells: usize) -> String {
    if line.width() <= cells {
        return line;
    }
    match line.split_once(", ") {
        Some((main, _)) => main.to_owned(),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Thursday, 17 December 2026, 3pm UTC.
    const NOW: Secs = 1_797_519_600;
    const HOUR: Secs = 3_600;
    const DAY: Secs = 24 * HOUR;

    fn says(outlook: Outlook) -> String {
        line(outlook, NOW, 0).unwrap()
    }

    // [usage.line] Rounding an estimate to the next day must not put a
    // later refill first. A manual reset keeps its action instead.
    #[test]
    fn a_login_returns_before_the_next_refill_even_near_midnight() {
        use vapor_proto::home::Refill;
        let mut usage = crate::sample::busy().usage;
        let opens = NOW + 9 * HOUR - 15 * 60;
        let outlook = |to_claim| Outlook::Depleted {
            at: NOW + 8 * HOUR,
            resets: Some(opens),
            to_claim,
        };
        usage.outlook = outlook(0);
        let curve = usage.curve.as_mut().unwrap();
        curve.read = NOW;
        curve.refills = vec![Refill {
            at: opens + 300,
            before: 0,
            after: 900,
        }];
        let caption = |usage: &Usage| for_logins(usage, NOW, 0).unwrap();
        assert_eq!(
            caption(&usage),
            "Pause ~11pm, login back ~11:45pm, refill 11:50pm"
        );
        usage.outlook = outlook(1);
        assert_eq!(caption(&usage), "Empty ~11pm, 1 reset to claim");
    }

    /// A login with only a week. This much is left of it now, and then after each hour, in
    /// tenths of a percent.
    fn login(week: &[u16], resets: Option<Secs>) -> Login {
        let mut login = crate::sample::quiet().usage.logins.remove(0);
        login.windows.truncate(1);
        login.windows[0].left = (week[0] / 10) as u8;
        login.windows[0].resets = resets;
        login.week = Some(Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR,
            past: vec![week[0]],
            ahead: week[1..].to_vec(),
        });
        (login.read, login.day) = (Some(NOW), None);
        login
    }

    fn word(login: &Login, now: Secs) -> Option<String> {
        lasts(login, None, now).unwrap().lasts.word(now)
    }

    // [usage.login]
    #[test]
    fn a_forecast_goes_on_at_another_speed_after_five_hours() {
        let mut slower = login(&[590, 550, 510, 470, 430, 390, 370, 350], None);
        slower.usual_speed = None;
        assert_eq!(later(&slower), Some(20), "as its curve");
        slower.usual_speed = Some(21);
        assert_eq!(later(&slower), Some(21), "the average of two days is exact");
        for end in [None, Some(0), Some(1_000)] {
            let mut week = vec![590, 550, 510, 470, 430, 390];
            week.extend(end);
            assert_eq!(later(&login(&week, None)), None, "{end:?}");
        }
    }

    #[test]
    fn a_login_lasts_until_its_forecast_is_empty_or_past_its_reset() {
        let resets = Some(NOW + 6 * DAY);
        let fast = login(&[210, 90, 0], resets);
        assert_eq!(word(&fast, NOW).as_deref(), Some("~1h 45m"));
        assert_eq!(word(&fast, NOW + 8 * 60).as_deref(), Some("~1h 35m"));
        assert_eq!(word(&fast, NOW + LATE + 1), None, "the reading is old");

        // It would be empty after an hour and three quarters.
        let refilled = |minutes: Secs| login(&[210, 90, 1_000], Some(NOW + minutes * 60));
        assert_eq!(word(&refilled(105), NOW).as_deref(), Some("to reset"));
        assert_eq!(word(&refilled(115), NOW).as_deref(), Some("~1h 45m"));
        // It resets before the first point of its forecast.
        let mut last = login(&[20, 1_000], Some(NOW + 55 * 60));
        last.week.as_mut().unwrap().past = vec![140, 80, 20];
        assert_eq!(word(&last, NOW).as_deref(), Some("~20m"));
        last.windows[0].resets = Some(NOW + 15 * 60);
        assert_eq!(word(&last, NOW).as_deref(), Some("to reset"));
        let full = login(&[1_000, 1_000, 1_000], resets);
        assert_eq!(word(&full, NOW).as_deref(), Some("to reset"));
        // [usage.login] An idle week can have no scheduled reset yet.
        assert_eq!(word(&login(&[1_000; 4], None), NOW), None);
        let unused = login(&[640; 105], resets);
        assert_eq!(word(&unused, NOW).as_deref(), Some("to reset"));
        assert_eq!(word(&login(&[640], resets), NOW), None, "it is on hold");

        // The curve ends after 104 hours, with 16.8% or 58.4% left.
        let steady = |used: u16, resets| {
            let week: Vec<_> = (0..=104).map(|hour| 1_000 - hour * used).collect();
            word(&login(&week, resets), NOW).unwrap()
        };
        assert_eq!(steady(8, resets), "~5d");
        assert_eq!(steady(4, resets), "to reset");
        assert_eq!(steady(4, None), "~10d");
    }

    #[test]
    fn the_limit_that_ends_first_counts() {
        use vapor_proto::home::FIVE_HOURS;
        let resets = NOW + 3 * DAY;
        let mut login = login(&[430, 400, 370], Some(resets));
        let window = |name: &str, left, only| Window {
            name: name.into(),
            left,
            resets: Some(NOW + 4 * HOUR),
            only,
            families: Vec::new(),
            short: false,
            speed: None,
            usual_speed: None,
            curve: None,
        };
        let first = |login: &Login, family| {
            let first = lasts(login, family, NOW).unwrap();
            (first.window.name.clone(), first.lasts)
        };
        let week = "Week".to_owned();
        assert!(matches!(first(&login, None), (name, Lasts::Until(_)) if name == week));

        login.windows.push(window(FIVE_HOURS, 8, None));
        login.day = Some(Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR / 4,
            past: vec![120, 80],
            ahead: vec![40, 0],
        });
        let until = Lasts::Until(NOW + HOUR / 2);
        assert_eq!(first(&login, None), (FIVE_HOURS.into(), until));

        // A model with a limit of its own can end sooner on the same login.
        let fable = Some(Family::Fable);
        login.windows.push(window("Fable week", 0, fable));
        assert_eq!(first(&login, Some(Family::Opus)).0, FIVE_HOURS);
        let empty = Lasts::Empty(Some(NOW + 4 * HOUR));
        assert_eq!(first(&login, fable), ("Fable week".into(), empty));
        login.windows[2].left = 5;
        assert_eq!(first(&login, fable).0, FIVE_HOURS);
        login.windows.remove(1);
        assert_eq!(first(&login, fable), ("Fable week".into(), Lasts::Unknown));

        login.windows.clear();
        assert_eq!(lasts(&login, None, NOW), None, "it is paid by use");
    }

    // [usage.login]
    #[test]
    fn a_model_waits_for_both_weeks_to_reset() {
        let model = Some(Family::Fable);
        let mut login = login(&[0], Some(NOW + HOUR));
        login.client = vapor_proto::home::Client::Claude;
        let mut own = login.windows[0].clone();
        own.only = model;
        login.windows.push(own);
        let first = |login: &Login| lasts(login, model, NOW).unwrap().lasts;
        for reset in [Some(NOW + 4 * HOUR), None] {
            login.windows[1].resets = reset;
            assert_eq!(first(&login), Lasts::Empty(reset));
            login.windows.reverse();
            assert_eq!(first(&login), Lasts::Empty(reset));
            login.windows.reverse();
        }
    }

    // [usage.login]
    #[test]
    fn equal_weekly_shares_keep_the_shared_run_out_in_either_order() {
        let model = Some(Family::Fable);
        let mut login = login(&[210, 90, 0], Some(NOW + DAY));
        login.client = vapor_proto::home::Client::Claude;
        let mut own = login.windows[0].clone();
        own.only = model;
        login.windows.push(own);
        for _ in 0..2 {
            login.windows.reverse();
            let first = lasts(&login, model, NOW).unwrap();
            assert_eq!(first.lasts, Lasts::Until(NOW + 105 * 60));
        }
    }

    #[test]
    fn independent_pool_windows_govern_only_their_own_families() {
        let gem_resets = NOW + 2 * HOUR;
        let tp_resets = NOW + 6 * DAY;
        let mut login = login(&[630, 630, 630], Some(gem_resets));
        login.client = vapor_proto::home::Client::Antigravity;
        login.windows.push(Window {
            name: "Claude week".into(),
            left: 90,
            resets: Some(tp_resets),
            only: None,
            families: vec![Family::AntigravityOpus, Family::AntigravitySonnet],
            short: false,
            speed: Some(30),
            usual_speed: None,
            curve: Some(Curve {
                refills: Vec::new(),
                read: NOW,
                step: HOUR,
                past: vec![990, 960, 930, 900],
                ahead: vec![870, 840, 810],
            }),
        });
        // Gemini family sees Gemini's Week (63%), ignoring 3p.
        let neon = lasts(&login, Some(Family::Neon), NOW).unwrap();
        assert_eq!(neon.window.name, "Week");
        assert_eq!(neon.window.left, 63);
        // Antigravity 3P Claude models see ONLY Claude week (90%) with its own forecast curve.
        let opus = lasts(&login, Some(Family::AntigravityOpus), NOW).unwrap();
        assert_eq!(opus.window.name, "Claude week");
        assert_eq!(opus.window.left, 90);
        assert!(matches!(opus.lasts, Lasts::Until(_)));
        let sonnet = lasts(&login, Some(Family::AntigravitySonnet), NOW).unwrap();
        assert_eq!(sonnet.window.name, "Claude week");
        assert_eq!(sonnet.window.left, 90);
        assert_eq!(own_pool_room(&login, Family::AntigravityOpus), Some(true));
        assert_eq!(own_pool_room(&login, Family::Neon), None);

        // Without any 3p window reported yet, 3p families do not fall back to Gemini's Week.
        login.windows.retain(|w| w.families.is_empty());
        assert_eq!(lasts(&login, Some(Family::AntigravityOpus), NOW), None);
        assert_eq!(own_pool_room(&login, Family::AntigravityOpus), None);
    }

    // Finding 5. [usage.line]
    #[test]
    fn a_session_limit_names_the_retry_without_promising_a_reset() {
        let mut usage = crate::sample::quiet().usage;
        usage.logins.truncate(1);
        usage.logins[0].state = LoginState::Empty;
        usage.outlook = Outlook::Empty {
            resets: Some(NOW + HOUR),
            to_claim: 0,
        };
        assert_eq!(for_logins(&usage, NOW, 0).unwrap(), "At limit, retry 4pm");
    }

    // Finding 4. [usage.line]
    #[test]
    fn the_first_reset_can_leave_only_the_managers_share() {
        let mut usage = crate::sample::quiet().usage;
        usage.logins.truncate(1);
        let login = &mut usage.logins[0];
        login.state = LoginState::Empty;
        login.windows[0].left = 8;
        login.windows[0].resets = Some(NOW + 9 * HOUR);
        login.windows[1].left = 0;
        login.windows[1].resets = Some(NOW + 4 * HOUR);
        usage.outlook = Outlook::Empty {
            resets: Some(NOW + 8 * HOUR),
            to_claim: 0,
        };
        assert_eq!(
            for_logins(&usage, NOW, 0).unwrap(),
            "Sessions paused until 11pm"
        );
    }

    // Finding 7. [usage.line]
    #[test]
    fn one_stale_login_does_not_date_the_others() {
        let mut usage = crate::sample::quiet().usage;
        usage.logins.truncate(2);
        let read = NOW - 10 * HOUR;
        usage.logins[0].read = Some(read);
        usage.logins[1].read = Some(NOW);
        usage.outlook = Outlook::Stale { read };
        assert_eq!(
            for_logins(&usage, NOW, 0).unwrap(),
            "A login was last read 10h ago"
        );
    }

    // [usage.line]
    #[test]
    fn each_outlook_has_its_words() {
        let monday = NOW + 3 * DAY + 22 * HOUR;
        let out = |at, resets, to_claim| {
            says(Outlook::Depleted {
                at: NOW + at,
                resets: Some(resets),
                to_claim,
            })
        };
        assert_eq!(out(198_000, monday, 0), "Empty ~Sat 10pm, back Mon 1pm");
        assert_eq!(out(104_400, monday, 0), "Empty ~Fri 8pm, back Mon 1pm");
        assert_eq!(out(1_800, monday, 0), "Empty in 30m, back Mon 1pm");
        assert_eq!(out(7_200, NOW + 16_200, 0), "Empty ~5pm, back 7:30pm");
        assert_eq!(out(198_000, monday, 1), "Empty ~Sat 10pm, 1 reset to claim");
        assert_eq!(
            out(198_000, monday, 2),
            "Empty ~Sat 10pm, 2 resets to claim"
        );
        let pace = |resets| says(Outlook::OnPace { resets });
        assert_eq!(pace(NOW + 360_000), "On pace, resets Mon 7pm");
        assert_eq!(pace(NOW + 172_800), "On pace, resets Sat 3pm");
        let spare = |percent, several| {
            says(Outlook::Spare {
                percent,
                expires: monday,
                several,
            })
        };
        assert_eq!(spare(21, false), "21% expires Mon 1pm");
        assert_eq!(spare(82, true), "82% expires from Mon 1pm");
        assert_eq!(spare(98, false), "98% expires Mon 1pm");
        let empty = |resets, to_claim| says(Outlook::Empty { resets, to_claim });
        assert_eq!(empty(Some(NOW + 2_640), 0), "Empty, back in 44m");
        assert_eq!(empty(Some(monday), 0), "Empty, back Mon 1pm");
        assert_eq!(empty(Some(monday), 1), "Empty, 1 reset to claim");
        assert_eq!(empty(None, 0), "Empty");
        let read = NOW - 7_260;
        assert_eq!(says(Outlook::Stale { read }), "Usage last read 2h ago");
        let left = 62;
        assert_eq!(says(Outlook::TooSoon { left }), "62% left, no forecast yet");
        assert_eq!(
            says(Outlook::NoneUsable),
            "Every login is on hold or signed out"
        );
        assert_eq!(says(Outlook::NotRead), "Reading usage…");
        assert_eq!(line(Outlook::NotSetUp, NOW, 0), None);
    }

    #[test]
    fn a_phone_has_the_main_part_of_the_line() {
        let phone = |line: &str| within(line.into(), 27);
        assert_eq!(phone("Empty ~Sat 10pm, back Sun 5am"), "Empty ~Sat 10pm");
        assert_eq!(phone("Empty, back Mon 1pm"), "Empty, back Mon 1pm");
        assert_eq!(
            phone("82% expires from Mon 1pm"),
            "82% expires from Mon 1pm"
        );
        let held = "Every login is on hold or signed out";
        assert_eq!(phone(held), held, "it has no shorter form");
    }

    fn outlooks() -> impl Strategy<Value = Outlook> {
        let time = NOW..NOW + 7 * DAY;
        let resets = prop::option::of(time.clone());
        prop_oneof![
            (time.clone(), resets.clone(), 0..10u32).prop_map(|(at, resets, to_claim)| {
                Outlook::Depleted {
                    at,
                    resets,
                    to_claim,
                }
            }),
            (resets, 0..10u32).prop_map(|(resets, to_claim)| Outlook::Empty { resets, to_claim }),
            time.clone().prop_map(|resets| Outlook::OnPace { resets }),
            (0..=100u8, time, any::<bool>()).prop_map(|(percent, expires, several)| {
                Outlook::Spare {
                    percent,
                    expires,
                    several,
                }
            }),
            (0..NOW).prop_map(|read| Outlook::Stale { read }),
            (0..=100u8).prop_map(|left| Outlook::TooSoon { left }),
        ]
    }

    proptest! {
        #[test]
        fn a_duration_fits_in_seven_cells(secs in 0..60 * DAY) {
            let word = roughly(secs);
            prop_assert!(word.width() <= 7 && !word.contains("~0"), "{word}");
        }

        #[test]
        fn every_line_fits_in_a_narrow_pane(
            outlook in outlooks(),
            utc_offset in -12 * 3_600..14 * 3_600i32,
        ) {
            let line = line(outlook, NOW, utc_offset).unwrap();
            prop_assert!(line.chars().count() < 40, "{line}");
        }
    }
}
