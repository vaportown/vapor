// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The words of the forecast line, on the reader's clock.
//!
//! A run-out is an estimate, so it shows the hour. A reset is scheduled, so it keeps its
//! minutes within a day.

use crate::view::{CellWidth, age};
use vapor_core::ranking::RESERVE_ENDS_SECS;
pub use vapor_core::usage_outlook::{about, day, until, when};
use vapor_proto::home::{LoginState, Outlook, Secs, Usage};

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

/// The line above the logins. Before the first login there is none: first run takes its place.
pub fn line(outlook: Outlook, now: Secs, utc_offset: i32) -> Option<String> {
    let when = |at| when(at, now, utc_offset);
    let then = |resets: Option<Secs>, to_claim: u32| match (to_claim, resets) {
        (0, None) => String::new(),
        (0, Some(at)) => format!(", resets {}", when(at)),
        (1, _) => ", 1 reset to claim".into(),
        (n, _) => format!(", {n} resets to claim"),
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
            let at = about(at, now, utc_offset);
            format!("Depleted {at}{}", then(resets, to_claim))
        }
        Outlook::OnPace { resets } => format!("On pace, resets {}", when(resets)),
        Outlook::Spare {
            percent,
            expires,
            several,
        } => {
            let percent = (u32::from(percent) + 2) / 5 * 5;
            let from = if several { "from " } else { "" };
            format!("Speed up: {percent}% expires {from}{}", when(expires))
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
    let main = line.split_once(", ").map(|(main, _)| main);
    let main = main.or_else(|| line.strip_prefix("Speed up: "));
    main.map_or_else(|| line.clone(), str::to_owned)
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
        assert_eq!(out(198_000, monday, 0), "Depleted Sat 10pm, resets Mon 1pm");
        assert_eq!(out(104_400, monday, 0), "Depleted Fri 8pm, resets Mon 1pm");
        assert_eq!(out(1_800, monday, 0), "Depleted in 30m, resets Mon 1pm");
        assert_eq!(out(7_200, NOW + 16_200, 0), "Depleted 5pm, resets 7:30pm");
        assert_eq!(
            out(198_000, monday, 1),
            "Depleted Sat 10pm, 1 reset to claim"
        );
        assert_eq!(
            out(198_000, monday, 2),
            "Depleted Sat 10pm, 2 resets to claim"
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
        assert_eq!(spare(42, false), "Speed up: 40% expires Mon 1pm");
        assert_eq!(spare(46, false), "Speed up: 45% expires Mon 1pm");
        assert_eq!(spare(82, true), "Speed up: 80% expires from Mon 1pm");
        assert_eq!(spare(98, false), "Speed up: 100% expires Mon 1pm");
        let empty = |resets, to_claim| says(Outlook::Empty { resets, to_claim });
        assert_eq!(empty(Some(NOW + 2_640), 0), "Empty, resets in 44m");
        assert_eq!(empty(Some(monday), 0), "Empty, resets Mon 1pm");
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
        assert_eq!(
            phone("Depleted Sat 10pm, resets Sun 5am"),
            "Depleted Sat 10pm"
        );
        assert_eq!(phone("Empty, resets Mon 1pm"), "Empty, resets Mon 1pm");
        assert_eq!(
            phone("Speed up: 80% expires from Mon 1pm"),
            "80% expires from Mon 1pm"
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
        fn every_line_fits_in_a_narrow_pane(
            outlook in outlooks(),
            utc_offset in -12 * 3_600..14 * 3_600i32,
        ) {
            let line = line(outlook, NOW, utc_offset).unwrap();
            prop_assert!(line.chars().count() < 40, "{line}");
        }
    }
}
