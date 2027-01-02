// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] The common forecast already models the last three
//! hours, the usual pace, switches, scheduled resets and the reserve.
//! Check the actual subscription as well. A pool can have spare time
//! even when the next login will need every point it has.

use super::*;
use crate::ranking::{RESERVE, account_limit_until, per_token};
use vapor_proto::home::{LoginState, Outlook, Usage};
use vapor_proto::{AccountReadiness, AccountRecord, QuotaWindow};

/// A conservative debit in basis points of each independent window. A
/// reservation stays charged until the task finishes and a newer reading
/// covers it. The mission's fuel meter is separate from this estimate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Debit {
    pub week: u16,
    pub short: u16,
}

impl Debit {
    pub const FULL: Self = Self {
        week: 10_000,
        short: 10_000,
    };

    pub fn plus(self, other: Self) -> Self {
        Self {
            week: self.week.saturating_add(other.week),
            short: self.short.saturating_add(other.short),
        }
    }

    fn slots(self, cost: Self) -> u16 {
        (self.week / cost.week).min(self.short / cost.short)
    }

    fn covers(self, cost: Self) -> bool {
        self.week >= cost.week && self.short >= cost.short
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub expires: Secs,
    pub read: Secs,
    pub spacing: Secs,
    pub simultaneous: usize,
    pub available: Debit,
    pub cost: Debit,
    /// Earlier reservations on this login, including their launch windows.
    pub committed: Debit,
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
    /// Price a bounded pass at one hour of the faster measured rate, with
    /// the previous two-point minimum as a floor for idle logins. Charge
    /// the short window at the ratio used by the forecast for this login.
    fn priced(expires: Secs, now: Secs, read: Secs, available: Debit, cost: Debit) -> Option<Self> {
        let left = expires.checked_sub(now)?;
        if left <= MARGIN || left > 7 * DAY || cost.week == 0 || cost.short == 0 {
            return None;
        }
        let slots = available.slots(cost);
        if slots == 0 {
            return None;
        }
        // Spread starts on this login. Budget one hour to ramp to the full
        // estimate per day left. Recheck each start and never bank a burst.
        let spacing = left.div_ceil(24 * u64::from(slots));
        Some(Self {
            expires,
            read,
            spacing,
            simultaneous: usize::from(slots),
            available,
            cost,
            committed: Debit::default(),
        })
    }

    pub fn reserve(mut self, prior: Debit) -> Option<Self> {
        self.committed = prior;
        self.available.covers(self.required()).then_some(self)
    }

    pub fn required(self) -> Debit {
        self.committed.plus(self.cost)
    }

    /// A changed rate can increase a proposed debit between opening a
    /// worktree and acquiring the first lease. Do not silently reprice it.
    pub fn covers(self, required: Debit, cost: Debit) -> bool {
        required.covers(cost) && cost.covers(self.cost) && self.available.covers(required)
    }

    #[cfg(test)]
    fn pace(expires: Secs, now: Secs, pool: u8, residual: u16, short: u16) -> Option<Self> {
        Self::priced(
            expires,
            now,
            now,
            budget(pool, residual, short)?,
            Debit {
                week: 200,
                short: 780,
            },
        )
    }
}

fn budget(pool: u8, residual: u16, short: u16) -> Option<Debit> {
    // Each login gets at most the spare fraction of the pool and of its
    // client. This holds for any weighting of the subscription sizes.
    // Allow for the half-point rounding in the displayed outlook.
    let share = (u16::from(pool) * 100).saturating_sub(50);
    (residual > RESERVE.0 + 200).then(|| Debit {
        week: (residual - RESERVE.0).min(share),
        short: short.saturating_sub(2 * RESERVE.0),
    })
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
    let client = Client::subscription(account.provider);
    if client != model.client() {
        return None;
    }
    let (all, _) = spare(&usage.outlook, now)?;
    let forecast = usage.clients.iter().find(|c| c.client == client)?;
    let (own, _) = spare(&forecast.outlook, now)?;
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
    let projected = login.expiring?;
    let expires = projected.reset;
    if !(1..=10_000).contains(&projected.weekly_bps) {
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
    let mut short_end = snapshot
        .five_hour
        .as_ref()
        .and_then(|w| w.resets_at_secs)
        .unwrap_or(now);
    let mut short = match (&snapshot.five_hour, windows) {
        (Some(w), Windows::SessionAndWeek) => remaining(w, 5 * HOUR)?,
        // On a single-window plan, apply the foreground cushion to
        // the week itself. Never manufacture a full short balance.
        (None, Windows::WeeklyOnly)
            if matches!(client, Client::Claude | Client::Codex | Client::Grok) =>
        {
            balance
        }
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
            // Weekly-only telemetry cannot price a separate short pool.
            if windows == Windows::WeeklyOnly {
                return None;
            }
            short = short.min(remaining(w, 5 * HOUR)?);
            short_end = short_end.max(w.resets_at_secs?);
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
    let residual = balance
        .saturating_sub(u16::try_from(spend).unwrap_or(u16::MAX))
        .min(projected.weekly_bps);
    let week = u16::try_from(speed.saturating_mul(10)).ok()?.max(200);
    let price = match windows {
        Windows::WeeklyOnly => week,
        Windows::SessionAndWeek => {
            let ratio = projected
                .short_ratio
                .filter(|r| (100..=10_000).contains(r))?;
            // Keep at least 20 points free, or all projected ordinary
            // use plus the manager's reserve if that needs more room.
            let short_spend = (u64::from(speed) * 10)
                .saturating_mul(u64::from(ratio))
                .saturating_mul(short_end.checked_sub(now)?)
                .div_ceil(100 * HOUR);
            let ordinary = projected.short_spend.max(u16::try_from(short_spend).ok()?);
            short = short.saturating_sub(ordinary.saturating_sub(RESERVE.0));
            u16::try_from((u32::from(week) * u32::from(ratio)).div_ceil(100)).ok()?
        }
    };
    Capacity::priced(
        expires,
        now,
        snapshot.observed_at_secs,
        budget(all.min(own), residual, short)?,
        Debit { week, short: price },
    )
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
        assert_eq!(samples, [(7, 515), (3, 1200), (1, 3600)]);
        for (pool, week, hours) in [(0, 9000, 9000), (80, 1200, 9000), (80, 9000, 2000)] {
            assert_eq!(pace(pool, week, hours), None);
        }
        for expires in [0, now, now + MARGIN, now + 7 * DAY + 1, u64::MAX] {
            assert_eq!(Capacity::pace(expires, now, 100, 9000, 9000), None);
        }
    }

    // [missions.reserve] A forecast can already leave a large balance at a
    // reset three days out. Shrinking ordinary demand must not close that window.
    #[test]
    fn a_large_forecast_earlier_in_the_week_can_fund_more_than_three_assignments() {
        let space = Capacity::pace(4 * DAY, DAY, 80, 9000, 9000).expect("large surplus");
        assert!(space.simultaneous > 3);
    }
}
