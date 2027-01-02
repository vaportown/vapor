// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The logins as the screen lists them, and what the forecast knows about each.

use super::Banked;
use super::DEFAULT_HOLD_REASON;
use crate::auto_claim::unattended_allowed;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::SystemTime;
use vapor_core::codes::codes;
use vapor_core::lease::provider_readiness;
use vapor_core::ranking::{
    HELD_UNTIL, LIMIT_SEEN, account_limit_until, for_new_work, leaves_reserve, lifts_at,
    only_by_name, operator_hold, rank_key, reserve_holders,
};
use vapor_core::usage_outlook::{
    AgentMinutes, LATE, Meter, RECENT, USUAL, curves, forecast, left, speed,
};
use vapor_proto::home::{
    AntigravityLogin, Change, ClientUse, Curve, FIVE_HOURS, Family, Login, LoginState, Secs, Usage,
    Uses, Window,
};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, ExclusiveSlotMeta, ExclusiveSlotState,
    ProviderKind, QuotaWindow, UsageReading,
};
use vapor_providers::codex_rpc::{AUTO_CLAIM_COOLDOWN_SECS, automatic_claim_after};
use vapor_providers::interrupted::account_held;
use vapor_providers::model_cache::client;
use vapor_providers::onboarding::{duplicate_readiness, signed_out_of_codex};

const WEEK: Secs = 7 * 24 * 3_600;

/// What each login's limits read over the last week.
pub(super) type History = BTreeMap<AccountId, Vec<UsageReading>>;

/// What the rows are made of, apart from the history.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Facts {
    pub plans: BTreeMap<AccountId, super::plans::Series>,
    pub agents: BTreeMap<AccountId, AgentMinutes>,
    /// This machine's logins.
    pub rows: Vec<AccountRecord>,
    /// Why a login's last reading failed.
    pub trouble: BTreeMap<AccountId, String>,
    /// The free resets that a login can use.
    pub banked: BTreeMap<AccountId, Banked>,
    /// Cooldowns start before a claim reaches the journal.
    pub cooldowns: BTreeMap<AccountId, Secs>,
    /// A claim can change the journal before the next reading changes the meter.
    pub journal: Option<(PathBuf, Option<SystemTime>)>,
    /// What the person or a session did with a login last.
    pub changed: BTreeMap<AccountId, Change>,
    /// Whose instructions and tools a login has.
    pub uses: BTreeMap<AccountId, Uses>,
    /// Vapor claims free resets by itself.
    pub claims: bool,
    /// Vapor signs a parked login in once the active one is empty.
    pub switches: bool,
    /// The sessions of a client whose logins are all empty go on in another one.
    pub crosses: bool,
    /// A mission is active, and its manager's reserve is held back.
    pub reserve: bool,
}

impl Facts {
    /// What the curves depend on, apart from the readings and the time.
    pub(super) fn without_use(&self) -> Self {
        let mut facts = self.clone();
        facts.agents.clear();
        for row in &mut facts.rows {
            row.usage = None;
            (row.active_sessions, row.active_frontier_sessions) = (0, 0);
        }
        facts
    }

    /// The forecast, and the rows in the order Vapor uses the logins.
    pub(super) fn read(&self, history: &History, now: Secs) -> Usage {
        let holders = reserve_holders(&self.rows, now);
        let codes = codes(self.rows.iter().map(|row| {
            let name = row.last_email().unwrap_or(&row.label);
            (client(row.provider), row.id.0.as_str(), name)
        }));
        // The forecasts are about the logins among which sessions move.
        let together = for_new_work(&self.rows).into_iter();
        let together: BTreeSet<_> = together.map(|row| row.id.0.as_str()).collect();
        let mut meters = Vec::<Meter>::new();
        let mut listed = Vec::new();
        for row in &self.rows {
            let kept = self.reserve && !leaves_reserve(row, &holders, now);
            let state = state(row, kept, now);
            // Its provider may have stopped serving a login that is signed in and has room.
            let served = !account_held(row);
            let usable = match state {
                _ if !served => false,
                LoginState::SignedOut | LoginState::OnHold { .. } => false,
                // Work gets there only by a switch.
                LoginState::Parked => self.switches,
                _ => !duplicate_readiness(&row.readiness),
            };
            let (resets, itself) = self.resets(row, now);
            let codex = row.provider == ProviderKind::Codex;
            let claim_after = if codex && itself && !resets.is_empty() {
                self.journal.as_ref().map_or(Secs::MAX, |(path, _)| {
                    automatic_claim_after(path, &row.id.0)
                        .unwrap_or(Secs::MAX)
                        .max(self.cooldowns.get(&row.id).copied().unwrap_or(0))
                })
            } else {
                0
            };
            let limited_until = match &row.readiness {
                AccountReadiness::Limited { reason, .. } if reason == LIMIT_SEEN => {
                    lifts_at(&row.readiness).unwrap_or(0)
                }
                _ => 0,
            };
            let known = history.get(&row.id).map(Vec::as_slice);
            let since = self.plans.get(&row.id).map_or(0, |s| s.since);
            let readings = readings(row, known.unwrap_or_default(), now, since);
            // A fresh five-hour reading can leave the week unchanged. One
            // agent count also cannot say which independent meter a model used.
            let agents = self.agents.get(&row.id).copied().filter(|_| {
                now.saturating_sub(since) >= RECENT
                    && readings
                        .last()
                        .is_some_and(|r| now.saturating_sub(r.to_secs) <= LATE)
                    && row.usage.as_ref().is_some_and(|u| {
                        !u.groups
                            .iter()
                            .any(vapor_providers::antigravity::is_third_party_group)
                    })
            });
            let meter = Meter {
                id: row.id.0.clone(),
                client: client(row.provider),
                usable,
                readings,
                agents,
                size: 1.0,
                slides: codex,
                parked: state == LoginState::Parked,
                stays: row.is_separate(),
                limited_until,
                claim_after,
                claim_cooldown: if codex { AUTO_CLAIM_COOLDOWN_SECS } else { 0 },
                credits: resets
                    .iter()
                    .filter(|_| itself)
                    .map(|by| by.unwrap_or(Secs::MAX))
                    .collect(),
                to_claim: if itself { 0 } else { count(&resets) },
            };
            // Those with room first, then the empty ones as they reset.
            let back = (state == LoginState::Empty).then(|| empty_until(row, now));
            let tenths = |m: &Meter, look| speed(m, now, look).map(|s| (s * 10.0).round() as u32);
            // Two days without use are only known after two days.
            let first = meter.readings.first();
            let two_days = first.is_some_and(|first| now.saturating_sub(first.from_secs) >= USUAL);
            let tp_stats = third_party_stats(row, history, &meter, now, since);
            let login = Login {
                expiring: None,
                same_login_as: row.same_login_as().map(str::to_owned).collect(),
                id: row.id.0.clone(),
                client: client(row.provider),
                name: row.display_name().to_owned(),
                antigravity: AntigravityLogin::from_record(row),
                code: codes.get(row.id.0.as_str()).cloned().unwrap_or_default(),
                plan: row.login_plan().map(str::to_owned),
                windows: windows(
                    row,
                    meter.readings.last().filter(|_| codex),
                    tp_stats.as_ref(),
                    now,
                ),
                speed: tenths(&meter, RECENT),
                usual_speed: tenths(&meter, USUAL).filter(|_| two_days),
                sessions: row.active_sessions,
                agents: None,
                read: row.usage.as_ref().map(|usage| usage.observed_at_secs),
                trouble: self.trouble(row, &state),
                to_claim: count(&resets),
                claim_by: resets.iter().flatten().min().copied(),
                claims_itself: itself && !resets.is_empty() && claim_after <= now,
                sign_in_expires: row
                    .facets
                    .get(crate::claude_login::FACET)
                    .filter(|_| served)
                    .and_then(|facet| facet["expires_at_secs"].as_u64()),
                uses: self.uses.get(&row.id).cloned(),
                by_name: row.readiness == AccountReadiness::Ready && only_by_name(row, &self.rows),
                changed: self.changed.get(&row.id).cloned(),
                week: curves::week(&meter, now),
                day: curves::day(&meter, now),
                state,
            };
            listed.push(((back, rank_key(row, now)), login));
            if !together.contains(row.id.0.as_str()) {
                continue;
            }
            // Two entries of one login share its week, and what one uses shows in both.
            let twin = |other: &&mut Meter| row.same_login_as().any(|id| id == other.id);
            let works = |meter: &Meter| {
                (
                    meter.usable,
                    !meter.parked,
                    meter.readings.last().map(|r| r.to_secs),
                )
            };
            match meters.iter_mut().find(twin) {
                Some(other)
                    if works(other) < works(&meter)
                        || (works(other) == works(&meter) && meter.id < other.id) =>
                {
                    *other = meter
                }
                Some(_) => {}
                None => meters.push(meter),
            }
        }
        super::plans::weight(&self.plans, &mut meters, now);
        listed.sort_by(|(a, _), (b, _)| a.cmp(b));
        let logins: Vec<_> = listed.into_iter().map(|(_, login)| login).collect();
        let place = |login: &Login| {
            let first =
                |other: &Login| other.client == login.client && other.state == LoginState::Ready;
            let first = logins.iter().position(first).unwrap_or(usize::MAX);
            (first, login.client)
        };
        let mut grouped = logins.clone();
        grouped.sort_by_key(place);
        let mut forecast = forecast(&meters, now, self.reserve, self.crosses);
        for login in &mut grouped {
            login.expiring = forecast.expiring.remove(&login.id);
        }
        let groups = grouped.chunk_by(|a, b| a.client == b.client);
        let clients = groups.map(|logins| {
            let mine = logins[0].client;
            let logins = logins.iter();
            let logins = logins.filter(|l| together.contains(&*l.id) && !l.by_name);
            ClientUse {
                client: mine,
                outlook: forecast.clients[&mine],
                left: left(meters.iter().filter(|meter| meter.client == mine), now),
                next: next(logins, self.switches).map(|login| login.id.clone()),
            }
        });
        Usage {
            outlook: forecast.all,
            clients: clients.collect(),
            logins: grouped,
            curve: forecast.curve,
            rates: None,
        }
    }

    /// When each reset that this login can claim expires, and whether Vapor claims it by
    /// itself.
    fn resets(&self, row: &AccountRecord, now: Secs) -> (Vec<Option<Secs>>, bool) {
        let Banked { mut ends, by_vapor } = self.banked.get(&row.id).cloned().unwrap_or_default();
        ends.retain(|by| by.is_none_or(|by| by > now));
        (ends, by_vapor && self.claims && unattended_allowed(row))
    }

    fn trouble(&self, row: &AccountRecord, state: &LoginState) -> Option<String> {
        if duplicate_readiness(&row.readiness) {
            return Some("This login is set up twice, and Vapor uses the other one".into());
        }
        if let Some(reason) =
            vapor_providers::interrupted::hold_reason(row.provider, &provider_readiness(row))
        {
            return Some(reason.to_owned());
        }
        let unsure = *state == LoginState::Unknown && row.readiness != AccountReadiness::Ready;
        let known = self.trouble.get(&row.id).cloned();
        known.or_else(|| unsure.then(|| "Vapor couldn't tell who is signed in".into()))
    }
}

/// Which of one client's logins, in the order Vapor uses them, gets work after the one that
/// has it.
fn next<'a>(
    mut logins: impl Iterator<Item = &'a Login> + Clone,
    switches: bool,
) -> Option<&'a Login> {
    let mut ready = logins.clone().filter(|l| l.state == LoginState::Ready);
    let first = ready.next().filter(|first| first.sessions == 0);
    let parked = |login: &&Login| {
        let mut shared = login.windows.iter().filter(|window| window.only.is_none());
        switches && login.state == LoginState::Parked && shared.all(|window| window.left > 0)
    };
    first
        .or_else(|| ready.next())
        .or_else(|| logins.find(parked))
}

fn count(resets: &[Option<Secs>]) -> u32 {
    u32::try_from(resets.len()).unwrap_or(u32::MAX)
}

/// The history, with the reading that the ledger has when it is newer.
fn readings(
    row: &AccountRecord,
    known: &[UsageReading],
    now: Secs,
    since: Secs,
) -> Vec<UsageReading> {
    // The reset page can confirm a new week before Claude Code gives its numbers.
    // The old week's history no longer describes the login.
    if row.usage.as_ref().is_none_or(|usage| {
        usage.weekly.is_none()
            && usage.five_hour.is_none()
            && (row.provider == ProviderKind::Codex
                || row.provider == ProviderKind::Claude && usage.groups.is_empty())
    }) {
        return Vec::new();
    }
    let latest = vapor_store::usage_readings::latest_reading_time(now);
    let mut readings = current_series(known, since, latest);
    if let Some(usage) = &row.usage
        && usage.observed_at_secs <= latest
        && readings
            .last()
            .is_none_or(|last| last.to_secs <= usage.observed_at_secs)
    {
        let (weekly, five_hour) = usage.shared_limits();
        if let Some(weekly) = weekly {
            append(&mut readings, usage.observed_at_secs, weekly, five_hour);
        } else if let Some(last) = readings.last_mut().filter(|_| five_hour.is_some()) {
            // Codex can report its five hours alone. They count at once, and the week stays as
            // old as it is.
            last.five_hour = five_hour.cloned();
        }
    }
    readings
}

/// A run of identical percentages can straddle a plan change, including a return to
/// an earlier plan. Only the part on this side can measure speed.
fn current_series(known: &[UsageReading], since: Secs, latest: Secs) -> Vec<UsageReading> {
    let mut readings = known[..known.partition_point(|r| r.from_secs <= latest)].to_vec();
    if let Some(last) = readings.last_mut().filter(|r| r.to_secs > latest) {
        last.to_secs = last.from_secs;
    }
    readings.retain(|r| r.to_secs >= since);
    if let Some(first) = readings.first_mut() {
        first.from_secs = first.from_secs.max(since);
    }
    readings
}

fn append(
    readings: &mut Vec<UsageReading>,
    at: Secs,
    weekly: &QuotaWindow,
    five_hour: Option<&QuotaWindow>,
) {
    if let Some(last) = readings.last_mut().filter(|r| r.to_secs == at) {
        if last.weekly == *weekly && last.five_hour.as_ref() == five_hour {
            return;
        }
        if last.from_secs == at {
            readings.pop();
        } else {
            last.to_secs = last.from_secs;
        }
    }
    readings.push(UsageReading {
        from_secs: at,
        to_secs: at,
        weekly: weekly.clone(),
        five_hour: five_hour.cloned(),
    });
}

fn state(row: &AccountRecord, kept: bool, now: Secs) -> LoginState {
    let on_hold = |until, reason: &str| LoginState::OnHold {
        until,
        // Omit the placeholder that older versions wrote.
        reason: match reason {
            DEFAULT_HOLD_REASON => String::new(),
            reason => reason.to_owned(),
        },
    };
    if row.has_agy_profile() && row.agy_profile().is_none() {
        return LoginState::SignedOut;
    }
    match &row.readiness {
        AccountReadiness::SignedOut => return LoginState::SignedOut,
        readiness if *readiness == signed_out_of_codex() => return LoginState::SignedOut,
        AccountReadiness::Held { reason } => return on_hold(None, reason),
        AccountReadiness::Limited {
            resets_at_secs: until,
            reason,
        } if operator_hold(&row.readiness) => {
            let said = reason.strip_prefix(HELD_UNTIL).unwrap_or(reason);
            return on_hold(*until, said.split_once(": ").map_or(said, |(_, why)| why));
        }
        _ => {}
    }
    let active = |slot: ExclusiveSlotMeta| slot.state == ExclusiveSlotState::Active;
    if ExclusiveSlotMeta::from_record(row).is_some_and(|slot| !active(slot)) {
        LoginState::Parked
    } else if account_held(row) {
        LoginState::Unknown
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

/// Velocity and curves for Antigravity's independent third-party (`3p`) quota pool.
struct ThirdPartyStats {
    speed: Option<u32>,
    usual_speed: Option<u32>,
    week: Option<Curve>,
    day: Option<Curve>,
}

fn third_party_stats(
    row: &AccountRecord,
    history: &History,
    base: &Meter,
    now: Secs,
    since: Secs,
) -> Option<ThirdPartyStats> {
    if row.provider != ProviderKind::Antigravity {
        return None;
    }
    let usage = row.usage.as_ref()?;
    let group = usage
        .groups
        .iter()
        .find(|g| vapor_providers::antigravity::is_third_party_group(g))?;
    let tp_key = vapor_store::usage_readings::group_reading_key(
        &row.id,
        vapor_store::usage_readings::THIRD_PARTY_GROUP,
    );
    let known = history.get(&tp_key).map(Vec::as_slice).unwrap_or_default();
    let latest = vapor_store::usage_readings::latest_reading_time(now);
    let mut tp_readings = current_series(known, since, latest);
    if usage.observed_at_secs <= latest
        && tp_readings
            .last()
            .is_none_or(|last| last.to_secs <= usage.observed_at_secs)
        && let Some(weekly) = &group.weekly
    {
        append(
            &mut tp_readings,
            usage.observed_at_secs,
            weekly,
            group.five_hour.as_ref(),
        );
    }
    let tp_meter = Meter {
        readings: tp_readings,
        agents: None,
        ..base.clone()
    };
    let tenths = |look| speed(&tp_meter, now, look).map(|s| (s * 10.0).round() as u32);
    let two_days = tp_meter
        .readings
        .first()
        .is_some_and(|first| first.from_secs + USUAL <= now);
    Some(ThirdPartyStats {
        speed: tenths(RECENT),
        usual_speed: tenths(USUAL).filter(|_| two_days),
        week: curves::week(&tp_meter, now),
        day: curves::day(&tp_meter, now),
    })
}

/// The limits that every model shares come first. The five hours can be read alone, and the
/// week is the one from the reading before then.
fn windows(
    row: &AccountRecord,
    before: Option<&UsageReading>,
    third_party: Option<&ThirdPartyStats>,
    now: Secs,
) -> Vec<Window> {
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
            families: Vec::new(),
            short: false,
            speed: None,
            usual_speed: None,
            curve: None,
        }
    };
    let (week, five_hours) = usage.shared_limits();
    let before = before.filter(|_| five_hours.is_some());
    let week = week.or(before.map(|before| &before.weekly)).map(|w| {
        let name = if w.window_secs > WEEK {
            "Month"
        } else {
            "Week"
        };
        show(name.into(), None, w)
    });
    let five_hours = five_hours.map(|w| show(FIVE_HOURS.into(), None, w));
    let models = usage.groups.iter().filter_map(|group| {
        let own = |family: &Family| {
            family.client() == client(row.provider)
                && group.name.eq_ignore_ascii_case(family.name())
        };
        let family = Family::ALL.into_iter().find(own)?;
        let week = group.weekly.as_ref()?;
        Some(show(format!("{} week", family.name()), Some(family), week))
    });
    let mut agy_third_party = Vec::new();
    if row.provider == ProviderKind::Antigravity
        && let Some(group) = usage
            .groups
            .iter()
            .find(|g| vapor_providers::antigravity::is_third_party_group(g))
    {
        let families = vec![Family::AntigravityOpus, Family::AntigravitySonnet];
        if let Some(w) = group.weekly.as_ref() {
            let mut win = show("Claude week".into(), None, w);
            win.families = families.clone();
            if let Some(stats) = third_party {
                win.speed = stats.speed;
                win.usual_speed = stats.usual_speed;
                win.curve = stats.week.clone();
            }
            agy_third_party.push(win);
        }
        if let Some(w) = group.five_hour.as_ref() {
            let mut win = show("Claude 5h".into(), None, w);
            win.families = families;
            win.short = true;
            if let Some(stats) = third_party {
                win.speed = stats.speed;
                win.usual_speed = stats.usual_speed;
                win.curve = stats.day.clone();
            }
            agy_third_party.push(win);
        }
    }
    week.into_iter()
        .chain(five_hours)
        .chain(models)
        .chain(agy_third_party)
        .collect()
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
    use vapor_core::contracts::RoutingPolicy;
    use vapor_core::lease::PoolLedger;
    use vapor_core::ranking::hold_readiness;
    use vapor_proto::home::{Client, Outlook};
    use vapor_proto::{
        AcquireLeaseRequest, HostId, ModelTier, QuotaGroup, SessionId, UsageSnapshot,
    };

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

    fn read(rows: &[AccountRecord], reserve: bool) -> Usage {
        let facts = Facts {
            rows: rows.to_vec(),
            reserve,
            ..Default::default()
        };
        facts.read(&History::new(), NOW)
    }

    fn states(rows: &[AccountRecord], reserve: bool) -> Vec<(String, LoginState)> {
        let logins = read(rows, reserve).logins.into_iter();
        logins.map(|l| (l.id, l.state)).collect()
    }

    // [usage.forecast] A fresh five-hour reading need not refresh the week.
    #[test]
    fn working_agents_shift_only_a_recent_weekly_reading() {
        let mut login = row("codex:a", ProviderKind::Codex, 2_000, DAY);
        let usage = login.usage.as_mut().unwrap();
        usage.weekly = None;
        usage.five_hour = Some(QuotaWindow {
            window_secs: 5 * HOUR,
            ..window(8_000, HOUR)
        });
        let id = login.id.clone();
        let minutes = AgentMinutes {
            last_hour: 240,
            previous_two: 120,
        };
        let facts = Facts {
            rows: vec![login],
            agents: BTreeMap::from([(id.clone(), minutes)]),
            ..Facts::default()
        };
        let ahead = |age: Secs| {
            let history = [2_600, 2_500, 2_400, 2_000]
                .into_iter()
                .enumerate()
                .map(|(i, left)| {
                    let at = NOW - age - (3 - i as u64) * HOUR;
                    UsageReading {
                        from_secs: at,
                        to_secs: at,
                        weekly: window(left, DAY),
                        five_hour: None,
                    }
                });
            let usage = facts.read(&History::from([(id.clone(), history.collect())]), NOW);
            usage.logins[0].week.as_ref().unwrap().ahead[0]
        };
        assert_eq!(ahead(0), 170);
        assert_eq!(ahead(LATE + 1), 180);
    }

    // [usage.order]
    #[test]
    fn the_rows_are_in_the_order_vapor_uses_the_logins() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let mut signed_out = row("d", Codex, 8_800, 2 * DAY);
        signed_out.readiness = AccountReadiness::SignedOut;
        let five_hours = |id: &str, left| {
            let mut row = row(id, Codex, 5_000, HOUR);
            row.usage.as_mut().unwrap().five_hour = Some(window(left, HOUR));
            row
        };
        let rows = [
            row("claude", Claude, 5_000, 3 * DAY),
            row("a", Codex, 0, DAY),
            row("b", Codex, 5_900, 3 * DAY),
            row("c", Codex, 0, HOUR),
            signed_out,
            row("e", Codex, 100, 2 * DAY + HOUR),
            five_hours("f", 1_000),
            five_hours("g", 1_001),
            row("agy", Antigravity, 0, HOUR),
        ];
        let order: Vec<_> = states(&rows, false).into_iter().map(|(id, _)| id).collect();
        // Codex has the login that Vapor uses first, and Antigravity has none with room.
        assert_eq!(order, ["g", "d", "e", "b", "f", "c", "a", "claude", "agy"]);

        let mut pool = PoolLedger::new();
        rows.into_iter().for_each(|row| pool.upsert_account(row));
        let mut request = AcquireLeaseRequest {
            session_id: SessionId("session".into()),
            host_id: HostId("host".into()),
            provider: Codex,
            tier: ModelTier::Frontier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: false,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let mut used = Vec::new();
        while let Some(lease) = pool.acquire(&request, NOW, &RoutingPolicy::default()) {
            request.exclude_accounts.push(lease.account_id.clone());
            used.push(lease.account_id.0);
        }
        assert_eq!(used, ["g", "e", "b", "f", "claude"]);
    }

    // [missions.reserve] [usage.forecast] Feed real weekly readings
    // through the screen forecast and the optional worker policy.
    #[test]
    fn a_new_burst_of_ordinary_work_removes_spare_capacity() {
        use vapor_core::missions::scaling::{Windows, capacity};
        let mut login = row("a", ProviderKind::Claude, 6_000, DAY);
        login.usage.as_mut().unwrap().five_hour = Some(QuotaWindow {
            window_secs: 5 * HOUR,
            ..window(5_000, 4 * HOUR)
        });
        let facts = Facts {
            rows: vec![login.clone()],
            reserve: true,
            ..Default::default()
        };
        assert!(
            capacity(
                &facts.read(&History::new(), NOW),
                &login,
                vapor_proto::home::Family::Opus,
                Windows::SessionAndWeek,
                NOW
            )
            .is_none()
        );
        let rate = |spent: u16| {
            let history = History::from([(
                login.id.clone(),
                vec![UsageReading {
                    from_secs: NOW - 3 * HOUR,
                    to_secs: NOW - 3 * HOUR,
                    weekly: window(6_000 + spent, DAY),
                    five_hour: None,
                }],
            )]);
            let shown = facts.read(&history, NOW);
            let space = capacity(
                &shown,
                &login,
                vapor_proto::home::Family::Opus,
                Windows::SessionAndWeek,
                NOW,
            );
            (shown, space.map(|c| c.simultaneous))
        };
        let (quiet, plenty) = rate(150);
        assert!(matches!(quiet.outlook, Outlook::Spare { .. }), "{quiet:?}");
        assert!(plenty.is_some_and(|slots| slots > 1), "{quiet:?}");
        let (busy, extra) = rate(900);
        assert!(busy.logins[0].speed > quiet.logins[0].speed);
        assert_eq!(extra, None);
    }

    // [usage.order] [usage.forecast]
    #[test]
    fn the_forecast_uses_the_same_login_first_as_the_rows() {
        let mut a = row("a", ProviderKind::Claude, 2_100, 20 * HOUR);
        a.usage.as_mut().unwrap().five_hour = Some(QuotaWindow {
            window_secs: 5 * HOUR,
            ..window(1_000, 4 * HOUR)
        });
        let b = row("b", ProviderKind::Claude, 400, 2 * DAY);
        let history = History::from([(
            b.id.clone(),
            vec![UsageReading {
                from_secs: NOW - 3 * HOUR,
                to_secs: NOW - 3 * HOUR,
                weekly: window(700, 2 * DAY),
                five_hour: None,
            }],
        )]);
        let shown = Facts {
            rows: vec![a, b],
            ..Default::default()
        }
        .read(&history, NOW);
        // At one point an hour B lasts until A's five hours reset. A then
        // spends 16 points before its week ends. Five points of 200 expire.
        assert_eq!(shown.logins[0].id, "b");
        assert_eq!(shown.logins[0].speed, Some(10));
        assert_eq!(
            shown.outlook,
            Outlook::Spare {
                percent: 3,
                expires: NOW + 20 * HOUR,
                several: false,
            }
        );
    }

    // [usage.forecast]
    #[test]
    fn the_forecast_leaves_out_a_login_that_no_session_moves_to() {
        let separate = |mut login: AccountRecord| {
            login.set_sharing(vapor_proto::Sharing::Separate);
            login
        };
        let claude = |id, left| row(id, ProviderKind::Claude, left, DAY);
        let work = separate(claude("work", 9_000));
        let left = |rows: &[AccountRecord]| match read(rows, false).outlook {
            Outlook::TooSoon { left } => left,
            other => panic!("{other:?}"),
        };
        assert_eq!(left(&[work.clone(), claude("home", 5_000)]), 50);
        // Every new Claude session goes there, because no other login is left for one.
        assert_eq!(
            left(&[work, row("codex", ProviderKind::Codex, 5_000, DAY)]),
            70
        );
        let first = separate(row("work", ProviderKind::Claude, 9_000, HOUR));
        let next = |rows: &[AccountRecord]| read(rows, false).clients[0].next.clone();
        let both = [first.clone(), claude("home", 5_000)];
        assert_eq!(next(&both).as_deref(), Some("home"));
        assert_eq!(next(&[first]).as_deref(), Some("work"));

        // A mission's manager can't go on with the separate login.
        let rows = [separate(claude("work", 1_000)), claude("home", 900)];
        let states = states(&rows, true).into_iter().map(|(_, state)| state);
        assert_eq!(
            states.collect::<Vec<_>>(),
            [LoginState::Kept, LoginState::Ready]
        );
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
        let mut from_here = ready.clone();
        from_here.readiness = hold_readiness(DEFAULT_HOLD_REASON.into(), Some(NOW + HOUR));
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
            (
                from_here,
                false,
                LoginState::OnHold {
                    until: Some(NOW + HOUR),
                    reason: String::new(),
                },
            ),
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
        let seen = windows(&row, None, None, NOW);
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
        let line = |rows: &[AccountRecord]| read(rows, false).outlook;
        assert_eq!(line(&[]), Outlook::NotSetUp);
        let mut rows = [row("a", ProviderKind::Claude, 5_000, DAY)];
        assert_eq!(line(&rows), Outlook::TooSoon { left: 50 });
        rows[0].usage = None;
        assert_eq!(line(&rows), Outlook::NotRead);
    }

    // [usage.forecast]
    #[test]
    fn a_reset_receipt_does_not_carry_forward_the_full_week() {
        let mut login = row("a", ProviderKind::Claude, 0, 3 * DAY);
        let full = UsageReading {
            from_secs: NOW - HOUR,
            to_secs: NOW - HOUR,
            weekly: window(0, 3 * DAY),
            five_hour: None,
        };
        login.usage = Some(UsageSnapshot {
            observed_at_secs: NOW,
            ..Default::default()
        });
        assert!(readings(&login, &[full], NOW, 0).is_empty());
    }

    // [usage.forecast]
    #[test]
    fn each_client_has_its_own_forecast_and_the_share_that_its_rows_show() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let mut held = row("held", Claude, 9_000, DAY);
        held.readiness = hold_readiness(String::new(), None);
        let rows = [
            row("a", Claude, 3_200, DAY),
            row("b", Claude, 10_000, 2 * DAY),
            row("c", Claude, 0, 3 * DAY),
            held,
            row("d", Codex, 0, DAY),
            row("e", Antigravity, 30, DAY),
        ];
        let usage = read(&rows, false);
        let share = |c: &ClientUse| (c.client, c.left);
        let shares: Vec<_> = usage.clients.iter().map(share).collect();
        // Three weeks hold 300%, and 132% of them are left. The login on hold doesn't count.
        let some = |client, left| (client, Some(left));
        assert_eq!(
            shares,
            [
                some(Client::Claude, 44),
                some(Client::Antigravity, 1),
                some(Client::Codex, 0),
            ]
        );
        let order = usage.logins.chunk_by(|a, b| a.client == b.client);
        let order: Vec<_> = order.map(|logins| logins[0].client).collect();
        assert_eq!(order, shares.iter().map(|(c, _)| *c).collect::<Vec<_>>());
        let codex = usage.clients.iter().find(|c| c.client == Client::Codex);
        let empty = Outlook::Empty {
            resets: Some(NOW + DAY),
            to_claim: 0,
        };
        assert_eq!(codex.unwrap().outlook, empty);
        assert_ne!(usage.outlook, empty);
    }

    /// One of the logins that share Antigravity's sign-in.
    fn slot(id: &str, left: u16, state: ExclusiveSlotState) -> AccountRecord {
        let mut row = row(id, ProviderKind::Antigravity, left, DAY);
        let meta = ExclusiveSlotMeta {
            state,
            email: Some(format!("{id}@example.com")),
            browser_profile: None,
            last_active_at_secs: None,
            last_switch_error: None,
        };
        meta.apply_to_record(&mut row);
        row
    }

    // [usage.actions]
    #[test]
    fn antigravity_profiles_have_room_alongside_the_shared_login() {
        use vapor_proto::{AGY_DEFAULT, AGY_PROFILE};
        let mut private = slot("work", 9_000, ExclusiveSlotState::Parked);
        private.config_dir = Some("/profiles/work".into());
        private.facets.insert(
            AGY_PROFILE.into(),
            serde_json::json!({
                "email":"work@example.com", "version":vapor_proto::AgyProfile::VERSION
            }),
        );
        private.facets.insert(AGY_DEFAULT.into(), true.into());
        let mut facts = Facts {
            rows: vec![
                private,
                slot("home", 5_000, ExclusiveSlotState::Active),
                slot("other", 2_000, ExclusiveSlotState::Parked),
            ],
            ..Default::default()
        };
        let usage = facts.read(&History::new(), NOW);
        let login = |id| usage.logins.iter().find(|l| l.id == id).unwrap();
        assert_eq!(login("home").state, LoginState::Ready);
        assert_eq!(login("work").state, LoginState::Ready);
        let private = login("work").antigravity.unwrap();
        assert!(private.slot.is_none() && private.default);
        assert_eq!(login("other").state, LoginState::Parked);
        assert_eq!(usage.clients[0].left, Some(70));
        facts.rows[0]
            .facets
            .insert(AGY_PROFILE.into(), false.into());
        let usage = facts.read(&History::new(), NOW);
        let broken = usage.logins.iter().find(|l| l.id == "work").unwrap();
        assert_eq!(broken.state, LoginState::SignedOut);
        assert!(broken.antigravity.unwrap().slot.is_none());
        assert_eq!(usage.clients[0].left, Some(50));
    }

    // [usage.forecast]
    #[test]
    fn a_parked_login_counts_only_if_vapor_may_switch_to_it() {
        let rows = vec![
            slot("active", 0, ExclusiveSlotState::Active),
            slot("parked", 9_000, ExclusiveSlotState::Parked),
        ];
        let read = |switches| {
            let facts = Facts {
                rows: rows.clone(),
                switches,
                ..Default::default()
            };
            let usage = facts.read(&History::new(), NOW);
            (usage.outlook, usage.clients[0].left)
        };
        assert_eq!(read(true), (Outlook::TooSoon { left: 45 }, Some(45)));
        let empty = Outlook::Empty {
            resets: Some(NOW + DAY),
            to_claim: 0,
        };
        assert_eq!(read(false), (empty, Some(0)));
    }

    // [usage.order]
    #[test]
    fn next_is_the_login_that_takes_over() {
        use ProviderKind::Claude;
        let next = |rows: &[AccountRecord], switches| {
            let facts = Facts {
                rows: rows.to_vec(),
                switches,
                ..Default::default()
            };
            facts.read(&History::new(), NOW).clients[0].next.clone()
        };
        let mut rows = [
            row("empty", Claude, 0, HOUR),
            row("second", Claude, 9_000, 2 * DAY),
            row("first", Claude, 2_000, DAY),
        ];
        assert_eq!(next(&rows, true).as_deref(), Some("first"));
        // While sessions use the first one, the second gets them once it is empty.
        rows[2].active_sessions = 2;
        assert_eq!(next(&rows, true).as_deref(), Some("second"));
        rows[1].readiness = AccountReadiness::SignedOut;
        assert_eq!(next(&rows, true), None);

        // Nothing goes by itself to one that is billed per token.
        let codex = |id| row(id, ProviderKind::Codex, 0, HOUR);
        let mut paid = codex("paid");
        paid.usage.as_mut().unwrap().weekly = None;
        assert_eq!(next(&[codex("empty"), paid.clone()], true), None);
        assert_eq!(next(&[paid], true).as_deref(), Some("paid"));

        // Vapor can change the shared sign-in when switching is on.
        let mut rows = [
            slot("active", 500, ExclusiveSlotState::Active),
            slot("parked", 9_000, ExclusiveSlotState::Parked),
        ];
        rows[0].active_sessions = 1;
        assert_eq!(next(&rows, true).as_deref(), Some("parked"));
        assert_eq!(next(&rows, false), None);
        rows[1] = slot("parked", 0, ExclusiveSlotState::Parked);
        assert_eq!(next(&rows, true), None);
    }

    #[test]
    fn the_speed_comes_from_the_history_and_the_newest_reading() {
        let row = row("a", ProviderKind::Claude, 4_800, 3 * DAY);
        let was = |left, ago| UsageReading {
            from_secs: NOW - ago,
            to_secs: NOW - ago,
            weekly: QuotaWindow {
                resets_at_secs: Some(NOW + 3 * DAY),
                ..window(left, 0)
            },
            five_hour: None,
        };
        let history = History::from([(
            row.id.clone(),
            vec![was(7_200, 24 * HOUR), was(6_000, 3 * HOUR)],
        )]);
        let facts = Facts {
            rows: vec![row],
            ..Default::default()
        };
        let Usage {
            outlook,
            logins,
            curve,
            ..
        } = facts.read(&history, NOW);
        // 12% in three hours. Nobody knows what the day before this one was like.
        assert_eq!((logins[0].speed, logins[0].usual_speed), (Some(40), None));
        let mut longer = history.clone();
        let readings = longer.values_mut().next().unwrap();
        readings.insert(0, was(7_200, 48 * HOUR));
        let speeds = facts.read(&longer, NOW).logins.remove(0);
        assert_eq!((speeds.speed, speeds.usual_speed), (Some(40), Some(5)));
        let Outlook::Depleted { at, .. } = outlook else {
            panic!("{outlook:?}");
        };
        // The only login and all of them have the same curve behind them.
        let (week, all) = (logins[0].week.clone().unwrap(), curve.unwrap());
        assert_eq!((week.past.len(), &week.past), (25, &all.past));
        assert_eq!(week.ahead[..5], all.ahead[..5]);
        let empty = curves::empty_at(&all).unwrap();
        assert!(empty.abs_diff(at) <= HOUR, "{empty} {at}");
    }

    // Finding 3. [usage.forecast]
    #[test]
    fn the_corrected_meter_wins_before_the_history_write_finishes() {
        let row = row("a", ProviderKind::Codex, 0, DAY);
        let history = History::from([(
            row.id.clone(),
            vec![
                UsageReading {
                    from_secs: NOW - 3 * HOUR,
                    to_secs: NOW - 60,
                    weekly: window(200, DAY),
                    five_hour: None,
                },
                UsageReading {
                    from_secs: NOW + HOUR,
                    to_secs: NOW + HOUR,
                    weekly: window(100, DAY),
                    five_hour: None,
                },
            ],
        )]);
        let shown = Facts {
            rows: vec![row],
            ..Default::default()
        }
        .read(&history, NOW);
        assert_eq!(shown.logins[0].state, LoginState::Empty);
        assert_eq!(
            shown.outlook,
            Outlook::Empty {
                resets: Some(NOW + DAY),
                to_claim: 0
            }
        );
        assert_eq!(shown.curve.unwrap().past.last(), Some(&0));
    }

    // Usage finding 7 and start finding 10. [usage.login] [usage.line]
    #[test]
    fn one_reading_never_proves_inactivity() {
        let mut login = row("a", ProviderKind::Claude, 8_000, DAY);
        for age in [10 * HOUR, 2 * DAY] {
            let read_at = NOW - age;
            login.usage.as_mut().unwrap().observed_at_secs = read_at;
            let shown = read(std::slice::from_ref(&login), false);
            let row = &shown.logins[0];
            assert_eq!((row.speed, row.usual_speed), (None, None));
            assert!(row.week.is_none() && row.day.is_none() && shown.curve.is_none());
            assert_eq!(shown.outlook, Outlook::Stale { read: read_at });
        }
    }

    // Finding 5. [usage.forecast]
    #[test]
    fn a_session_limit_overrides_both_meters_until_routing_tries_again() {
        let mut login = row("a", ProviderKind::Codex, 6_000, DAY);
        let five = QuotaWindow {
            window_secs: 5 * HOUR,
            ..window(2_000, 4 * HOUR)
        };
        login.usage.as_mut().unwrap().five_hour = Some(five.clone());
        let history = History::from([(
            login.id.clone(),
            vec![UsageReading {
                from_secs: NOW - 3 * HOUR,
                to_secs: NOW,
                weekly: window(6_000, DAY),
                five_hour: Some(five),
            }],
        )]);
        let id = login.id.clone();
        let until = vapor_core::ranking::limit_seen_until(&login, NOW);
        assert_eq!(until, NOW + HOUR);
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(login);
        ledger.note_account_limit(&id, until, NOW).unwrap();
        let shown = |now| {
            Facts {
                rows: ledger.accounts_at(now).collect(),
                ..Default::default()
            }
            .read(&history, now)
        };
        let limited = shown(NOW);
        assert_eq!(limited.logins[0].state, LoginState::Empty);
        assert_eq!(
            limited.outlook,
            Outlook::Empty {
                resets: Some(until),
                to_claim: 0
            }
        );
        assert_eq!(shown(until - 1).outlook, limited.outlook);
        let back = shown(until);
        assert_eq!(back.logins[0].state, LoginState::Ready);
        assert!(matches!(back.outlook, Outlook::Spare { .. }));
    }

    // Finding 2. [usage.forecast]
    #[test]
    fn an_unreadable_journal_and_an_unconfirmed_claim_delay_automatic_resets() {
        let dir = crate::TempDir::new("vapord-usage-journal");
        let path = dir.join("codex-resets.json");
        std::fs::write(&path, "{").unwrap();
        let after = |id: &str| automatic_claim_after(&path, id).unwrap_or(Secs::MAX);
        assert_eq!(after("a"), Secs::MAX);
        let updated = NOW - HOUR;
        for (status, wait) in [
            ("pending", 7 * DAY),
            ("not_offered", AUTO_CLAIM_COOLDOWN_SECS),
        ] {
            let journal = serde_json::json!({"entries": [{
                "account_id": "a", "credit_id": "first", "idempotency_key": "test",
                "status": status, "created_at_secs": updated, "updated_at_secs": updated
            }]});
            std::fs::write(&path, journal.to_string()).unwrap();
            assert_eq!(after("a"), updated + wait);
            assert_eq!(after("b"), 0);
        }
    }

    #[test]
    fn a_banked_reset_counts_in_the_forecast_only_when_vapor_claims_it() {
        let dir = crate::TempDir::new("vapord-usage-credits");
        let mut empty = row("a", ProviderKind::Codex, 0, 3 * DAY);
        let read = |row: &AccountRecord, claims, by_vapor| {
            let banked = Banked {
                ends: vec![Some(NOW), Some(NOW + 20 * DAY), None],
                by_vapor,
            };
            let facts = Facts {
                rows: vec![row.clone()],
                banked: BTreeMap::from([(row.id.clone(), banked)]),
                journal: Some((dir.join("codex-resets.json"), None)),
                claims,
                ..Default::default()
            };
            let mut usage = facts.read(&History::new(), NOW);
            let login = usage.logins.remove(0);
            let shown = (login.to_claim, login.claim_by, login.claims_itself);
            (usage.outlook, shown)
        };
        let resets = Some(NOW + 3 * DAY);
        let empty_for = |to_claim| Outlook::Empty { resets, to_claim };
        // One of the three has expired.
        let (outlook, shown) = read(&empty, true, true);
        assert_eq!(shown, (2, Some(NOW + 20 * DAY), true));
        assert_eq!(outlook, Outlook::TooSoon { left: 0 });
        for (claims, by_vapor) in [(false, true), (true, false)] {
            let (outlook, shown) = read(&empty, claims, by_vapor);
            assert_eq!(shown, (2, Some(NOW + 20 * DAY), false));
            assert_eq!(outlook, empty_for(2));
        }
        // Nothing claims for a login that a person holds.
        empty.readiness = hold_readiness("travel".into(), None);
        assert_eq!(read(&empty, true, true).1, (2, Some(NOW + 20 * DAY), false));
    }

    #[test]
    fn the_freshest_usable_alias_supplies_the_share_in_either_order() {
        let mut rows = [
            row("old", ProviderKind::Codex, 8_000, DAY),
            row("current", ProviderKind::Codex, 2_000, DAY),
        ];
        rows[0].usage.as_mut().unwrap().observed_at_secs -= 540;
        same_login(&mut rows);
        for _ in 0..2 {
            assert_eq!(read(&rows, false).clients[0].left, Some(20));
            rows.reverse();
        }
    }

    // [usage.forecast]
    #[test]
    fn an_account_without_limits_cannot_lend_an_old_week_to_a_subscription() {
        let mut paid = row("paid", ProviderKind::Codex, 10_000, DAY);
        paid.usage.as_mut().unwrap().weekly = None;
        let history = History::from([(paid.id.clone(), vec![was(10_000, HOUR, DAY)])]);
        let facts = Facts {
            rows: vec![paid, row("sub", ProviderKind::Codex, 0, DAY)],
            ..Default::default()
        };
        let usage = facts.read(&history, NOW);
        assert_eq!(usage.clients[0].left, Some(0));
        assert!(matches!(usage.outlook, Outlook::Empty { .. }));
    }

    #[test]
    fn two_harnesses_of_one_login_count_once() {
        let mut rows = [
            row("a", ProviderKind::Codex, 6_000, DAY),
            row("b", ProviderKind::Codex, 2_000, DAY),
        ];
        assert_eq!(read(&rows, false).outlook, Outlook::TooSoon { left: 40 });
        same_login(&mut rows);
        assert_eq!(read(&rows, false).outlook, Outlook::TooSoon { left: 60 });
    }

    /// Two entries for one account.
    fn same_login(rows: &mut [AccountRecord; 2]) {
        let ids = rows.each_ref().map(|row| row.id.clone());
        for (row, other) in rows.iter_mut().zip(ids.iter().rev()) {
            let login = serde_json::json!({"email": "a@example.test", "same_login_as": [other]});
            row.facets.insert(vapor_proto::NATIVE_LOGIN.into(), login);
        }
    }

    fn was(left: u16, ago: Secs, resets_in: Secs) -> UsageReading {
        UsageReading {
            from_secs: NOW - ago,
            to_secs: NOW - ago,
            weekly: window(left, resets_in),
            five_hour: None,
        }
    }

    // [usage.forecast] [missions.reserve] The ledger omits the aliases
    // that the forecast saw on the presentation rows. The chosen meter
    // must retain them even when a fresher enrollment wins.
    #[test]
    fn the_representative_of_a_shared_subscription_carries_its_other_ids() {
        for freshest in 0..2 {
            let mut rows = ["a", "b"].map(|id| row(id, ProviderKind::Claude, 8000, 3 * DAY));
            same_login(&mut rows);
            rows[1 - freshest].usage.as_mut().unwrap().observed_at_secs -= 60;
            let history = History::from(
                rows.each_ref()
                    .map(|r| (r.id.clone(), vec![was(8100, 3 * HOUR, 3 * DAY)])),
            );
            let shown = Facts {
                rows: rows.to_vec(),
                reserve: true,
                ..Default::default()
            }
            .read(&history, NOW);
            let found: Vec<_> = shown
                .logins
                .iter()
                .filter(|l| l.expiring.is_some())
                .collect();
            assert_eq!(found.len(), 1);
            let login = found[0];
            assert_eq!(login.id, rows[freshest].id.0);
            assert_eq!(login.same_login_as, [rows[1 - freshest].id.0.clone()]);
            assert_eq!(login.expiring.unwrap().reset, NOW + 3 * DAY);
            let wire = serde_json::to_value(login).unwrap();
            assert!(wire.get("expiring").is_none() && wire.get("same_login_as").is_none());
        }
    }

    // [usage.forecast]
    #[test]
    fn two_entries_of_one_login_spend_its_week_once() {
        let mut rows = ["a", "b"].map(|id| row(id, ProviderKind::Claude, 2_000, 3 * DAY));
        same_login(&mut rows);
        let used = vec![was(5_000, 3 * HOUR, 3 * DAY)];
        let history = History::from(rows.each_ref().map(|row| (row.id.clone(), used.clone())));
        let read = |rows: &[AccountRecord]| {
            let facts = Facts {
                rows: rows.to_vec(),
                ..Default::default()
            };
            facts.read(&history, NOW)
        };
        // 30% went in three hours, so the 20% that are left go in two.
        let end = NOW + 2 * HOUR;
        let out = Outlook::Depleted {
            at: end,
            resets: Some(NOW + 3 * DAY),
            to_claim: 0,
        };
        let usage = read(&rows);
        assert_eq!(usage.outlook, out);
        // The row of each entry says it, too.
        for login in &usage.logins {
            assert_eq!(login.speed, Some(100), "{}", login.id);
            let empty = login.week.as_ref().and_then(curves::empty_at);
            assert_eq!(empty, Some(end), "{}", login.id);
        }
        // One of them is on hold. The other one goes on with the same login.
        for n in 0..2 {
            let mut rows = rows.clone();
            rows[n].readiness = hold_readiness(String::new(), None);
            assert_eq!(read(&rows).outlook, out, "{n}");
        }
    }

    // [usage.forecast] [usage.login]
    #[test]
    fn a_reading_of_the_five_hours_alone_keeps_the_week_from_before() {
        let mut row = row("a", ProviderKind::Codex, 5_000, 3 * DAY);
        let five = |left, resets_in| QuotaWindow {
            window_secs: 5 * HOUR,
            ..window(left, resets_in)
        };
        let before = UsageReading {
            five_hour: Some(five(8_000, HOUR)),
            ..was(5_000, HOUR, 3 * DAY)
        };
        let history = History::from([(row.id.clone(), vec![before])]);
        let usage = row.usage.as_mut().unwrap();
        (usage.weekly, usage.five_hour) = (None, Some(five(0, 4 * HOUR)));
        let facts = Facts {
            rows: vec![row],
            ..Default::default()
        };
        let usage = facts.read(&history, NOW);
        let empty = Outlook::Empty {
            resets: Some(NOW + 4 * HOUR),
            to_claim: 0,
        };
        assert_eq!(usage.outlook, empty);
        let windows = usage.logins[0].windows.iter();
        let windows: Vec<_> = windows.map(|w| (w.name.as_str(), w.left)).collect();
        assert_eq!(windows, [("Week", 50), (FIVE_HOURS, 0)]);
    }

    // [usage.forecast] [usage.login]
    #[test]
    fn a_plan_with_one_limit_for_the_month_counts_like_the_others() {
        let mut row = row("a", ProviderKind::Codex, 0, DAY);
        let usage = row.usage.as_mut().unwrap();
        usage.weekly = None;
        usage.five_hour = Some(QuotaWindow {
            window_secs: 30 * DAY,
            ..window(4_000, 20 * DAY)
        });
        let usage = read(&[row], false);
        assert_eq!(usage.outlook, Outlook::TooSoon { left: 40 });
        let windows = usage.logins[0].windows.iter();
        let windows: Vec<_> = windows.map(|w| (w.name.as_str(), w.left)).collect();
        assert_eq!(windows, [("Month", 40)]);
    }

    // [usage.forecast] [usage.line]
    #[test]
    fn codex_goes_on_while_every_login_of_claude_is_empty() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let monday = 4 * DAY + 20 * HOUR;
        // What is left, what was left three hours ago, and when the week resets.
        let logins = [
            ("one", Claude, 0, 1_500, monday),
            ("two", Claude, 0, 900, monday),
            ("three", Claude, 0, 0, monday),
            ("work", Codex, 2_300, 2_600, 3 * DAY),
            ("home", Codex, 3_000, 3_000, 5 * DAY),
            ("spare", Codex, 1_700, 2_300, 6 * DAY),
            ("agy", Antigravity, 9_400, 9_400, 6 * DAY),
        ];
        let rows = logins.map(|(id, client, left, _, resets)| row(id, client, left, resets));
        let history = logins.map(|(id, _, _, before, resets)| {
            (AccountId(id.into()), vec![was(before, 3 * HOUR, resets)])
        });
        let history = History::from(history);
        let mut facts = Facts {
            rows: rows.to_vec(),
            ..Default::default()
        };
        let read = |facts: &Facts, history: &History| {
            let usage = facts.read(history, NOW);
            let clients = usage.clients.iter();
            let clients = clients.map(|of| (of.client, of.left, of.outlook));
            (clients.collect::<Vec<_>>(), usage.outlook)
        };
        let depleted = |quarters| Outlook::Depleted {
            at: NOW + quarters * HOUR / 4,
            resets: Some(NOW + 3 * DAY),
            to_claim: 0,
        };
        let expires = Outlook::Spare {
            percent: 94,
            expires: NOW + 6 * DAY,
            several: false,
        };
        let back = Outlook::Empty {
            resets: Some(NOW + monday),
            to_claim: 0,
        };
        // Each client does its own work only. Codex has 70% together, and spends 3% an hour.
        // Antigravity rests, and that is 13% of the seven weeks.
        let mut expected = [
            (Client::Codex, Some(23), depleted(93)),
            (Client::Antigravity, Some(94), expires),
            (Client::Claude, Some(0), back),
        ];
        let unused = Outlook::Spare {
            percent: 13,
            expires: NOW + 6 * DAY,
            several: false,
        };
        assert_eq!(read(&facts, &history), (expected.to_vec(), unused));

        // The work of Claude goes to Codex first, so that is empty much earlier. Antigravity
        // does everything after that, and is the last one to be empty. The work of all logins
        // is 11% an hour, and 164% are left for it.
        facts.crosses = true;
        expected[0].2 = depleted(25);
        expected[1].2 = Outlook::Depleted {
            at: NOW + 59 * HOUR / 4,
            resets: Some(NOW + 6 * DAY),
            to_claim: 0,
        };
        assert_eq!(read(&facts, &history), (expected.to_vec(), depleted(59)));

        // At its five-hour limits, Claude is back in an hour. Until then its work costs Codex
        // 6%, which it doesn't have at the end.
        let (mut soon, mut before) = (facts.clone(), history.clone());
        for row in &mut soon.rows[..3] {
            let usage = row.usage.as_mut().unwrap();
            usage.weekly = Some(window(9_000, monday));
            usage.five_hour = Some(window(0, HOUR));
            before.insert(row.id.clone(), vec![was(9_600, 3 * HOUR, monday)]);
        }
        assert_eq!(read(&soon, &before).0[0].2, depleted(85));

        // Sessions on separate logins stay there, and no other ones come to them.
        for separate in [0..3, 3..6] {
            let mut facts = facts.clone();
            for row in &mut facts.rows[separate] {
                row.set_sharing(vapor_proto::Sharing::Separate);
            }
            assert_eq!(read(&facts, &history).0[0].2, depleted(93));
        }

        // Without room in Codex, it goes to Antigravity, which then does everything.
        for row in &mut facts.rows[3..6] {
            row.usage = Some(UsageSnapshot {
                observed_at_secs: NOW,
                weekly: Some(window(0, 3 * DAY)),
                ..Default::default()
            });
        }
        let (clients, all) = read(&facts, &history);
        let end = |outlook| match outlook {
            Outlook::Depleted { at, .. } => at,
            other => panic!("{other:?}"),
        };
        assert_eq!(clients[0].0, Client::Antigravity);
        assert_eq!(end(clients[0].2), end(all));
    }

    // [usage.forecast] [usage.line]
    #[test]
    fn a_client_does_the_work_of_one_that_is_empty_before_it() {
        use ProviderKind::{Antigravity, Claude, Codex};
        // What is left, and what was left three hours ago.
        let logins = [
            ("one", Claude, 2_000, 5_000),
            ("work", Codex, 7_000, 7_900),
            ("agy", Antigravity, 9_400, 9_400),
        ];
        let rows = logins.map(|(id, client, left, _)| row(id, client, left, 4 * DAY));
        let history = logins.map(|(id, _, _, before)| {
            let before = was(before, 3 * HOUR, 4 * DAY);
            (AccountId(id.into()), vec![before])
        });
        let history = History::from(history);
        // When each client is empty, and then all of them, in quarters of an hour.
        let ends = |crosses, separate| {
            let mut rows = rows.to_vec();
            if separate {
                rows[1].set_sharing(vapor_proto::Sharing::Separate);
            }
            let facts = Facts {
                rows,
                crosses,
                ..Default::default()
            };
            let usage = facts.read(&history, NOW);
            let of = |client| usage.clients.iter().find(|of| of.client == client).unwrap();
            let clients = [Client::Claude, Client::Codex, Client::Antigravity];
            let [a, b, c] = clients.map(|client| of(client).outlook);
            [a, b, c, usage.outlook].map(|outlook| match outlook {
                Outlook::Depleted { at, .. } => Some((at - NOW) * 4 / HOUR),
                _ => None,
            })
        };
        // Claude spends 10% an hour, and Codex 3%. After two hours, Codex does both. When that
        // is empty, too, Antigravity does everything.
        assert_eq!(ends(true, false), [Some(8), Some(27), Some(56), Some(56)]);
        // Without these moves, each client has its own work only.
        assert_eq!(ends(false, false), [Some(8), Some(93), None, None]);
        // A separate login of Codex does its own work only, and all the others go on.
        assert_eq!(ends(true, true), [Some(8), Some(93), Some(45), Some(93)]);
    }

    #[test]
    fn a_login_has_one_code_in_every_client_and_while_it_is_signed_out() {
        let address = serde_json::json!({"email": "sam@example.test"});
        let mut rows = [
            row("claude:1", ProviderKind::Claude, 5_000, DAY),
            row("codex:1", ProviderKind::Codex, 4_000, DAY),
            row("codex:work", ProviderKind::Codex, 3_000, DAY),
        ];
        for row in &mut rows[..2] {
            row.facets
                .insert(vapor_proto::NATIVE_LOGIN.into(), address.clone());
        }
        rows[0].readiness = AccountReadiness::SignedOut;
        let logins = read(&rows, false).logins.into_iter();
        let codes: BTreeMap<_, _> = logins.map(|login| (login.id, login.code)).collect();
        let codes: Vec<_> = codes.values().map(String::as_str).collect();
        assert_eq!(codes, ["sam", "sam", "wor"]);
    }

    #[test]
    fn a_row_says_why_vapor_knows_too_little() {
        let ready = row("a", ProviderKind::Claude, 5_000, DAY);
        let mut unverified = ready.clone();
        unverified.readiness = vapor_providers::claude_auth::unverified();
        let mut twice = ready.clone();
        twice.readiness = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "Duplicate provider seat".into(),
        };
        let slow = "Claude Code took over 20 seconds";
        let words = |row: &AccountRecord, trouble: &[&str]| {
            let trouble = trouble.iter().map(|why| (row.id.clone(), why.to_string()));
            let facts = Facts {
                rows: vec![row.clone()],
                trouble: trouble.collect(),
                ..Default::default()
            };
            facts.read(&History::new(), NOW).logins.remove(0).trouble
        };
        assert_eq!(words(&ready, &[]), None);
        assert_eq!(words(&ready, &[slow]).as_deref(), Some(slow));
        assert_eq!(words(&unverified, &[slow]).as_deref(), Some(slow));
        let who = Some("Vapor couldn't tell who is signed in");
        assert_eq!(words(&unverified, &[]).as_deref(), who);
        let other = Some("This login is set up twice, and Vapor uses the other one");
        assert_eq!(words(&twice, &[slow]).as_deref(), other);
    }

    // [usage.login] Having a meter is different from being able to use the model.
    #[test]
    fn a_login_without_a_supported_grok_model_contributes_no_room_to_the_forecast() {
        use vapor_providers::grok::UNLISTED;
        let ready = row("ready", ProviderKind::Grok, 5_000, DAY);
        let alone = read(std::slice::from_ref(&ready), false).outlook;
        let mut missing = row("missing", ProviderKind::Grok, 9_000, DAY);
        missing.readiness = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: UNLISTED.into(),
        };
        let usage = read(&[ready, missing], false);
        assert_eq!(usage.outlook, alone);
        let skipped = usage
            .logins
            .iter()
            .find(|login| login.id == "missing")
            .unwrap();
        assert_eq!(skipped.state, LoginState::Unknown);
        assert_eq!(skipped.trouble.as_deref(), Some(UNLISTED));
    }

    #[test]
    fn a_login_that_its_provider_does_not_serve_says_why_and_offers_no_sign_in() {
        use vapor_providers::interrupted::{CLAUDE_ACCOUNT_HELD, CLAUDE_NO_ACCESS};
        let ready = row("a", ProviderKind::Claude, 1_000, DAY);
        let alone = read(std::slice::from_ref(&ready), false).outlook;
        let mut other = row("b", ProviderKind::Claude, 9_000, DAY);
        let expires = serde_json::json!({"expires_at_secs": NOW + DAY});
        (other.facets).insert(crate::claude_login::FACET.into(), expires);
        for reason in [None, Some(CLAUDE_ACCOUNT_HELD), Some(CLAUDE_NO_ACCESS)] {
            if let Some(reason) = reason {
                other.readiness = AccountReadiness::Limited {
                    resets_at_secs: None,
                    reason: reason.into(),
                };
            }
            let usage = read(&[ready.clone(), other.clone()], false);
            let login = usage.logins.iter().find(|login| login.id == "b").unwrap();
            assert_eq!(login.trouble.as_deref(), reason);
            assert_eq!(login.sign_in_expires.is_some(), reason.is_none());
            // Its room doesn't count either.
            assert_eq!(usage.outlook == alone, reason.is_some());
        }
    }

    #[test]
    fn antigravity_third_party_windows_have_independent_usage_and_velocity() {
        let mut agy = row("antigravity:a", ProviderKind::Antigravity, 6_300, HOUR);
        let tp_reset = NOW + 6 * DAY;
        agy.usage.as_mut().unwrap().groups = vec![
            QuotaGroup {
                name: "gemini".into(),
                models: vec!["Gemini Neon".into()],
                weekly: Some(window(6_300, HOUR)),
                five_hour: Some(QuotaWindow {
                    used: BasisPoints(2_400),
                    resets_at_secs: Some(NOW + HOUR),
                    window_secs: 5 * HOUR,
                }),
            },
            QuotaGroup {
                name: "3p".into(),
                models: vec!["Claude Opus 5.5".into(), "Claude Sonnet 5.5".into()],
                weekly: Some(window(9_000, 6 * DAY)),
                five_hour: Some(QuotaWindow {
                    used: BasisPoints(1_000),
                    resets_at_secs: Some(NOW + 4 * HOUR),
                    window_secs: 5 * HOUR,
                }),
            },
        ];
        let mut history = History::new();
        // Gemini stays flat at 63% left over 3 hours.
        history.insert(
            agy.id.clone(),
            vec![
                UsageReading {
                    from_secs: NOW - 3 * HOUR,
                    to_secs: NOW - 3 * HOUR,
                    weekly: window(6_300, HOUR),
                    five_hour: None,
                },
                UsageReading {
                    from_secs: NOW,
                    to_secs: NOW,
                    weekly: window(6_300, HOUR),
                    five_hour: None,
                },
            ],
        );
        // 3p burns 9% over 3 hours (3.0%/h => 30 tenths).
        let tp_key = vapor_store::usage_readings::group_reading_key(
            &agy.id,
            vapor_store::usage_readings::THIRD_PARTY_GROUP,
        );
        history.insert(
            tp_key,
            vec![
                UsageReading {
                    from_secs: NOW - 3 * HOUR,
                    to_secs: NOW - 3 * HOUR,
                    weekly: window(9_900, 6 * DAY),
                    five_hour: None,
                },
                UsageReading {
                    from_secs: NOW,
                    to_secs: NOW,
                    weekly: window(9_000, 6 * DAY),
                    five_hour: None,
                },
            ],
        );
        let facts = Facts {
            rows: vec![agy],
            ..Default::default()
        };
        let usage = facts.read(&history, NOW);
        let login = &usage.logins[0];
        // Primary Gemini velocity is 0, and client left stays 63% (not averaged with 3p).
        assert_eq!(login.speed, Some(0));
        assert_eq!(usage.clients[0].left, Some(63));
        let tp_week = login
            .windows
            .iter()
            .find(|w| w.name == "Claude week")
            .expect("Claude week window");
        assert_eq!(tp_week.left, 90);
        assert_eq!(tp_week.resets, Some(tp_reset));
        assert_eq!(
            tp_week.families,
            vec![Family::AntigravityOpus, Family::AntigravitySonnet]
        );
        assert_eq!(tp_week.speed, Some(30));
        assert!(tp_week.curve.is_some());
        let tp_5h = login
            .windows
            .iter()
            .find(|w| w.name == "Claude 5h")
            .expect("Claude 5h window");
        assert_eq!(tp_5h.left, 90);
        assert!(tp_5h.short);
        assert_eq!(tp_5h.speed, Some(30));
    }
}
