// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] The common forecast already models the last three
//! hours, the usual pace, switches, scheduled resets and the reserve.
//! Check the actual subscription as well. A pool can have spare time
//! even when the next login will need every point it has.

use super::*;
use crate::ranking::{RESERVE, account_limit_until, per_token};
use vapor_proto::home::{LoginState, Outlook, Usage};
use vapor_proto::{AccountReadiness, AccountRecord, ProviderKind, QuotaWindow};

/// How quickly to admit independent assignments. The forecast is checked
/// again at each admission. Never bank unused opportunities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub expires: Secs,
    pub spacing: Secs,
    pub simultaneous: usize,
}

fn spare(outlook: &Outlook, now: Secs) -> Option<(u8, Secs)> {
    let Outlook::Spare {
        percent, expires, ..
    } = *outlook
    else {
        return None;
    };
    ((1..=100).contains(&percent) && expires > now).then_some((percent, expires))
}

impl Capacity {
    /// Never borrow from a fresh week. Require at least the opening margin
    /// and look ahead at most two days. The lower of the projected surplus
    /// and the remaining weekly and short balances sets the pace.
    fn pace(expires: Secs, now: Secs, pool: u8, residual: u16, short: u16) -> Option<Self> {
        let left = expires.checked_sub(now)?;
        if left <= MARGIN
            || left > 2 * DAY
            || short <= 2 * RESERVE.0
            || residual <= RESERVE.0 + 200
            || pool == 0
        {
            return None;
        }
        // After the reserve, spend more often when a larger share will
        // expire sooner. Keep a five-hour cushion for foreground sessions.
        let room = (residual - RESERVE.0).min(u16::from(pool) * 100);
        let per_day = u64::from(room) * DAY / left;
        let (spacing, simultaneous) = if per_day >= 2500 && room >= 1000 && short >= 5000 {
            (10 * MINUTE, 3)
        } else if per_day >= 750 && room >= 500 && short >= 3500 {
            (30 * MINUTE, 2)
        } else {
            (2 * HOUR, 1)
        };
        Some(Self {
            expires,
            spacing,
            simultaneous,
        })
    }
}

/// [missions.reserve] An absent short window is ambiguous. Only a
/// provider-confirmed weekly plan can use its week as the sole limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Windows {
    SessionAndWeek,
    WeeklyOnly,
}

/// Only a fresh, included weekly subscription can fund an extra start.
/// The model order has already excluded separate or incompatible logins.
pub fn capacity(
    usage: &Usage,
    account: &AccountRecord,
    model: Family,
    windows: Windows,
    now: Secs,
) -> Option<Capacity> {
    if !supports(model)
        || account.readiness != AccountReadiness::Ready
        || account.is_separate()
        || per_token(account)
        || account_limit_until(account, now).is_some()
    {
        return None;
    }
    let client = match account.provider {
        ProviderKind::Claude => Client::Claude,
        ProviderKind::Codex => Client::Codex,
        ProviderKind::Antigravity => Client::Antigravity,
    };
    if client != model.client() {
        return None;
    }
    let (all, _) = spare(&usage.outlook, now)?;
    let forecast = usage.clients.iter().find(|c| c.client == client)?;
    let (own, expires) = spare(&forecast.outlook, now)?;
    let left = forecast.left.filter(|n| (1..=100).contains(n))?;
    if own > left {
        return None;
    }
    let login = usage
        .logins
        .iter()
        .find(|l| l.client == client && l.id == account.id.0)?;
    let snapshot = account.usage.as_ref()?;
    if login.state != LoginState::Ready
        || login.by_name
        || login.trouble.is_some()
        || login.read != Some(snapshot.observed_at_secs)
        || now.checked_sub(snapshot.observed_at_secs)? >= usage_outlook::LATE
        || login
            .sign_in_expires
            .is_some_and(|t| t <= now.saturating_add(MARGIN))
    {
        return None;
    }
    let week = snapshot.weekly.as_ref()?;
    if week.resets_at_secs != Some(expires) || (client == Client::Codex && week.used.0 == 0) {
        return None;
    }
    // Never substitute a client's general forecast for a different
    // model pool. Honor tighter model limits even on shared plans.
    if login.windows.iter().any(|w| {
        w.families.contains(&model)
            || (w.only == Some(model)
                && (w.left <= 20 || w.left > 100 || w.resets.is_none_or(|t| t <= now)))
    }) {
        return None;
    }
    let remaining = |w: &QuotaWindow, period| {
        let left = w.resets_at_secs?.checked_sub(now)?;
        (w.window_secs == period && (1..=period).contains(&left)).then(|| w.used.remaining())
    };
    let mut balance = remaining(week, 7 * DAY)?;
    let mut short = match (&snapshot.five_hour, windows) {
        (Some(w), Windows::SessionAndWeek) => remaining(w, 5 * HOUR)?,
        // On a single-window plan, apply the foreground cushion to
        // the week itself. Never manufacture a full short balance.
        (None, Windows::WeeklyOnly) if matches!(client, Client::Claude | Client::Codex) => balance,
        _ => return None,
    };
    // The screen may round a model limit or show only its week. Keep
    // the exact provider readings, including a tighter five-hour window.
    let named = |s: &str| model.name().eq_ignore_ascii_case(s.trim());
    for g in snapshot
        .groups
        .iter()
        .filter(|g| named(&g.name) || g.models.iter().any(|name| named(name)))
    {
        if let Some(w) = &g.five_hour {
            short = short.min(remaining(w, 5 * HOUR)?);
        }
        if let Some(w) = &g.weekly {
            balance = balance.min(remaining(w, 7 * DAY)?);
        }
    }
    for w in login.windows.iter().filter(|w| w.only == Some(model)) {
        balance = balance.min(u16::from(w.left) * 100);
    }
    if windows == Windows::WeeklyOnly {
        short = short.min(balance);
    }
    // Speeds are tenths of a percent per hour. Round projected spending
    // up to a basis point. A burst can invalidate yesterday's surplus.
    let speed = login.speed?.max(login.usual_speed.unwrap_or_default());
    let spend = (u64::from(speed) * 10)
        .saturating_mul(expires.checked_sub(now)?)
        .div_ceil(HOUR);
    let residual = balance.saturating_sub(u16::try_from(spend).unwrap_or(u16::MAX));
    Capacity::pace(expires, now, all.min(own), residual, short)
}

#[cfg(test)]
mod tests {
    use super::*;

    // [missions.reserve] Tightening a forecast or either limit can delay
    // or stop a grant, never authorize a faster pace.
    #[test]
    fn shrinking_budgets_never_raise_the_rate() {
        let now = 10 * DAY;
        let tier = |t, p, w, s| {
            Capacity::pace(t, now, p, w, s).map_or((0, 0), |c| (c.simultaneous, DAY / c.spacing))
        };
        for horizon in [MARGIN + 1, HOUR, DAY / 2, DAY, 2 * DAY] {
            let t = now + horizon;
            for p in 1..=100 {
                for w in [0, 1200, 1201, 1499, 1500, 1999, 2000, 3500, 10_000] {
                    for s in [2000, 2001, 3499, 3500, 4999, 5000, 10_000] {
                        let current = tier(t, p, w, s);
                        for smaller in [
                            tier(t, p - 1, w, s),
                            tier(t, p, w.saturating_sub(1), s),
                            tier(t, p, w, s - 1),
                            tier(t + 1, p, w, s),
                        ] {
                            assert!(current.0 >= smaller.0 && current.1 >= smaller.1);
                        }
                    }
                }
            }
        }
    }

    // [missions.reserve]
    #[test]
    fn pace_falls_as_projected_and_remaining_surpluses_fall() {
        let now = 2 * DAY;
        let pace = |p, w, s| Capacity::pace(now + DAY, now, p, w, s);
        let mut samples = Vec::new();
        for (pool, week, hours) in [(55, 6500, 8000), (20, 3000, 5000), (7, 1500, 2900)] {
            let c = pace(pool, week, hours).unwrap();
            samples.push((c.simultaneous, c.spacing));
        }
        assert_eq!(samples, [(3, 600), (2, 1800), (1, 7200)]);
        for (pool, week, hours) in [(0, 9000, 9000), (80, 1200, 9000), (80, 9000, 2000)] {
            assert_eq!(pace(pool, week, hours), None);
        }
        for expires in [0, now, now + MARGIN, now + 2 * DAY + 1, u64::MAX] {
            assert_eq!(Capacity::pace(expires, now, 100, 9000, 9000), None);
        }
    }
}
