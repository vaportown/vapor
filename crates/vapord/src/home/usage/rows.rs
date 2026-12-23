// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The logins as the screen lists them, and what the forecast knows about each.

use std::collections::BTreeSet;
use vapor_core::ranking::{
    HELD_UNTIL, account_limit_until, leaves_reserve, lifts_at, operator_hold, rank_key,
    reserve_holders,
};
use vapor_core::usage_outlook::{Meter, RECENT, USUAL, outlook, speed};
use vapor_proto::home::{Family, Login, LoginState, Outlook, Secs, Window};
use vapor_proto::{
    AccountReadiness, AccountRecord, BasisPoints, ExclusiveSlotMeta, ExclusiveSlotState,
    ProviderKind, QuotaWindow, UsageReading,
};
use vapor_providers::model_cache::client;
use vapor_providers::onboarding::duplicate_readiness;

/// The forecast, and the rows in the order Vapor uses the logins. `reserve` is on while a
/// mission is active.
pub(super) fn read(rows: &[AccountRecord], reserve: bool, now: Secs) -> (Outlook, Vec<Login>) {
    let holders = reserve_holders(rows, now);
    let mut counted = BTreeSet::<&str>::new();
    let mut meters = Vec::new();
    let mut listed = Vec::new();
    for row in rows {
        let kept = reserve && !leaves_reserve(row, &holders, now);
        let state = state(row, kept, now);
        let meter = Meter {
            id: row.id.0.clone(),
            // Two harnesses of one login share its allowance.
            usable: !matches!(state, LoginState::SignedOut | LoginState::OnHold { .. })
                && !duplicate_readiness(&row.readiness)
                && !row.same_login_as().any(|id| counted.contains(id)),
            readings: reading(row).into_iter().collect(),
            size: 1.0,
            slides: row.provider == ProviderKind::Codex,
            parked: state == LoginState::Parked,
            credits: Vec::new(),
            to_claim: 0,
        };
        if meter.usable {
            counted.insert(row.id.0.as_str());
        }
        // Those with room first, then the empty ones as they reset.
        let back = (state == LoginState::Empty).then(|| empty_until(row, now));
        listed.push(((back, rank_key(row, now)), login(row, state, &meter, now)));
        meters.push(meter);
    }
    listed.sort_by(|(a, _), (b, _)| a.cmp(b));
    let logins: Vec<_> = listed.into_iter().map(|(_, login)| login).collect();
    let next = |login: &Login| {
        let first =
            |other: &Login| other.client == login.client && other.state == LoginState::Ready;
        (
            logins.iter().position(first).unwrap_or(usize::MAX),
            login.client,
        )
    };
    let mut grouped = logins.clone();
    grouped.sort_by_key(next);
    (outlook(&meters, now, reserve), grouped)
}

fn login(row: &AccountRecord, state: LoginState, meter: &Meter, now: Secs) -> Login {
    let tenths = |look| speed(meter, now, look).map(|speed| (speed * 10.0).round() as u32);
    Login {
        id: row.id.0.clone(),
        client: client(row.provider),
        name: row.display_name().to_owned(),
        plan: row.login_plan().map(str::to_owned),
        state,
        windows: windows(row, now),
        speed: tenths(RECENT),
        usual_speed: tenths(USUAL),
        sessions: row.active_sessions,
        read: row.usage.as_ref().map(|usage| usage.observed_at_secs),
        trouble: None,
        to_claim: 0,
        claim_by: None,
        claims_itself: false,
        sign_in_expires: None,
    }
}

fn state(row: &AccountRecord, kept: bool, now: Secs) -> LoginState {
    match &row.readiness {
        AccountReadiness::SignedOut => return LoginState::SignedOut,
        AccountReadiness::Held { reason } => {
            let reason = reason.clone();
            return LoginState::OnHold {
                until: None,
                reason,
            };
        }
        AccountReadiness::Limited {
            resets_at_secs: until,
            reason,
        } if operator_hold(&row.readiness) => {
            let said = reason.strip_prefix(HELD_UNTIL).unwrap_or(reason);
            let reason = said.split_once(": ").map_or(said, |(_, why)| why).into();
            return LoginState::OnHold {
                until: *until,
                reason,
            };
        }
        _ => {}
    }
    let active = |slot: ExclusiveSlotMeta| slot.state == ExclusiveSlotState::Active;
    if ExclusiveSlotMeta::from_record(row).is_some_and(|slot| !active(slot)) {
        LoginState::Parked
    } else if empty_until(row, now).is_some() {
        LoginState::Empty
    } else if row.readiness != AccountReadiness::Ready || row.usage.is_none() {
        LoginState::Unknown
    } else if kept {
        LoginState::Kept
    } else {
        LoginState::Ready
    }
}

/// When the limit that this login reached lifts, or nothing while it has room.
fn empty_until(row: &AccountRecord, now: Secs) -> Option<Secs> {
    account_limit_until(row, now).max(lifts_at(&row.readiness))
}

fn reading(row: &AccountRecord) -> Option<UsageReading> {
    let usage = row.usage.as_ref()?;
    Some(UsageReading {
        from_secs: usage.observed_at_secs,
        to_secs: usage.observed_at_secs,
        weekly: usage.weekly.clone()?,
        five_hour: usage.five_hour.clone(),
    })
}

/// The limits that every model shares come first.
fn windows(row: &AccountRecord, now: Secs) -> Vec<Window> {
    let Some(usage) = &row.usage else {
        return Vec::new();
    };
    let show = |name: String, only, window: &QuotaWindow| {
        let over = window.resets_at_secs.is_some_and(|at| at <= now);
        let used = if over { BasisPoints::ZERO } else { window.used };
        // An unused week of Codex starts at its first use.
        let waits = row.provider == ProviderKind::Codex && used == BasisPoints::ZERO;
        Window {
            name,
            left: whole(used),
            resets: window.resets_at_secs.filter(|_| !over && !waits),
            only,
        }
    };
    let week = usage.weekly.iter().map(|w| show("Week".into(), None, w));
    let five_hours = usage
        .five_hour
        .iter()
        .map(|w| show("5 hours".into(), None, w));
    let models = usage.groups.iter().filter_map(|group| {
        let own = |family: &Family| {
            family.client() == client(row.provider)
                && group.name.eq_ignore_ascii_case(family.name())
        };
        let family = Family::ALL.into_iter().find(own)?;
        let week = group.weekly.as_ref()?;
        Some(show(format!("{} week", family.name()), Some(family), week))
    });
    week.chain(five_hours).chain(models).collect()
}

/// Percent left. `0%` says that nothing is left, so a rest below one percent shows as 1%.
fn whole(used: BasisPoints) -> u8 {
    let left = used.remaining();
    let percent = ((left + 50) / 100).max(u16::from(left > 0));
    u8::try_from(percent).unwrap_or(100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::ranking::hold_readiness;
    use vapor_proto::{AccountId, QuotaGroup, UsageSnapshot};

    const NOW: Secs = 1_800_000_000;
    const HOUR: Secs = 3_600;
    const DAY: Secs = 24 * HOUR;

    fn window(left: u16, resets_in: Secs) -> QuotaWindow {
        QuotaWindow {
            used: BasisPoints(10_000 - left),
            resets_at_secs: Some(NOW + resets_in),
            window_secs: 7 * DAY,
        }
    }

    /// A login that has this much of its week left, in basis points.
    fn row(id: &str, provider: ProviderKind, left: u16, resets_in: Secs) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: NOW,
                weekly: Some(window(left, resets_in)),
                ..Default::default()
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    fn states(rows: &[AccountRecord], reserve: bool) -> Vec<(String, LoginState)> {
        let (_, logins) = read(rows, reserve, NOW);
        logins.into_iter().map(|l| (l.id, l.state)).collect()
    }

    #[test]
    fn the_rows_are_in_the_order_vapor_uses_the_logins() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let mut signed_out = row("d", Codex, 8_800, 2 * DAY);
        signed_out.readiness = AccountReadiness::SignedOut;
        let rows = [
            row("claude", Claude, 5_000, 3 * DAY),
            row("a", Codex, 0, DAY),
            row("b", Codex, 5_900, 3 * DAY),
            row("c", Codex, 0, HOUR),
            signed_out,
            row("e", Codex, 100, 2 * DAY + HOUR),
            row("agy", Antigravity, 0, HOUR),
        ];
        let order: Vec<_> = states(&rows, false).into_iter().map(|(id, _)| id).collect();
        // Codex has the login that Vapor uses first, and Antigravity has none with room.
        assert_eq!(order, ["d", "e", "b", "c", "a", "claude", "agy"]);
    }

    #[test]
    fn every_state_has_its_word() {
        let ready = row("a", ProviderKind::Claude, 5_000, DAY);
        let mut unread = ready.clone();
        unread.usage = None;
        let held = |until| {
            let mut row = ready.clone();
            row.readiness = hold_readiness("travel: Rome".into(), until);
            row
        };
        let on_hold = |until| LoginState::OnHold {
            until,
            reason: "travel: Rome".into(),
        };
        let mut limited = ready.clone();
        limited.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(NOW + HOUR),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        let mut unverified = ready.clone();
        unverified.readiness = vapor_providers::claude_auth::unverified();
        let mut parked = ready.clone();
        parked.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({ "state": "parked" }),
        );
        let low = row("a", ProviderKind::Claude, 1_000, DAY);
        for (row, reserve, expected) in [
            (ready.clone(), true, LoginState::Ready),
            (unread, false, LoginState::Unknown),
            (held(None), false, on_hold(None)),
            (held(Some(NOW + DAY)), false, on_hold(Some(NOW + DAY))),
            (limited, false, LoginState::Empty),
            (unverified, false, LoginState::Unknown),
            (parked, false, LoginState::Parked),
            (low.clone(), false, LoginState::Ready),
            (low, true, LoginState::Kept),
        ] {
            assert_eq!(states(&[row], reserve), [("a".to_owned(), expected)]);
        }
    }

    #[test]
    fn a_window_shows_what_is_left_now() {
        let mut row = row("a", ProviderKind::Claude, 4, DAY);
        let usage = row.usage.as_mut().unwrap();
        // Its reset passed after the last reading.
        usage.five_hour = Some(QuotaWindow {
            resets_at_secs: Some(NOW - 1),
            ..window(0, 0)
        });
        for name in ["fable", "other"] {
            usage.groups.push(QuotaGroup {
                name: name.into(),
                models: Vec::new(),
                five_hour: None,
                weekly: Some(window(0, DAY)),
            });
        }
        let seen = windows(&row, NOW);
        let seen: Vec<_> = seen
            .iter()
            .map(|w| (w.name.as_str(), w.left, w.resets, w.only))
            .collect();
        let tomorrow = Some(NOW + DAY);
        assert_eq!(
            seen,
            [
                ("Week", 1, tomorrow, None),
                ("5 hours", 100, None, None),
                ("Fable week", 0, tomorrow, Some(Family::Fable)),
            ]
        );
        assert_eq!(whole(BasisPoints(4_149)), 59);
        assert_eq!(whole(BasisPoints::ZERO), 100);
    }

    #[test]
    fn the_screen_starts_with_help_only_when_no_login_is_set_up() {
        let line = |rows: &[AccountRecord]| read(rows, false, NOW).0;
        assert_eq!(line(&[]), Outlook::NotSetUp);
        let mut rows = [row("a", ProviderKind::Claude, 5_000, DAY)];
        assert_eq!(line(&rows), Outlook::TooSoon { left: 50 });
        rows[0].usage = None;
        assert_eq!(line(&rows), Outlook::NotRead);
    }
}
