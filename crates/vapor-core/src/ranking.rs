// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which login a session uses first, what it leaves for mission managers, and when a
//! limit lifts.

use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, HostId, ModelTier, ProviderKind,
    QuotaWindow,
};

use crate::contracts::{LimitDecision, RoutingPolicy};

/// What work leaves for mission managers in the last login with room: a tenth.
pub const RESERVE: BasisPoints = BasisPoints(1_000);

/// The reserve of a login ends this long before its reset, which would waste it.
pub const RESERVE_ENDS_SECS: u64 = 3_600;

/// The place of a login in the order Vapor uses them. The lowest key goes first, so that
/// the allowance that expires first is used first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RankKey {
    /// A session would soon have to leave a login whose five-hour limit is nearly full.
    pub demoted_5h: bool,
    /// Without a scheduled reset nothing expires, so this login can wait.
    pub unscheduled: bool,
    /// Zero without a scheduled reset.
    pub resets_at_secs: u64,
    pub account_id: AccountId,
}

/// Context for deciding how to respond when an active session hits a provider limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitContext {
    pub current_provider: ProviderKind,
    pub has_queued_images: bool,
    pub current_tier: ModelTier,
    pub earned_reset_tried: bool,
    pub host_id: HostId,
    pub now_secs: u64,
    pub current_account: AccountId,
    pub exclude_accounts: Vec<AccountId>,
}

/// Whether at most a tenth of the account's five-hour limit is left. Once its reset has
/// passed, the limit is empty and what was used of it doesn't matter.
pub fn is_five_hour_demoted(account: &AccountRecord, now_secs: u64) -> bool {
    let five_hour = account.usage.as_ref().and_then(|u| u.five_hour.as_ref());
    five_hour.is_some_and(|w| {
        w.used >= BasisPoints::NINETY_PERCENT
            && w.resets_at_secs.is_none_or(|reset| reset > now_secs)
    })
}

/// Computes the place of an account in the order at `now_secs`. Its week sets the reset. A
/// login without one goes by its five-hour limit.
pub fn rank_key(account: &AccountRecord, now_secs: u64) -> RankKey {
    let resets = account
        .usage
        .as_ref()
        .and_then(|u| u.weekly.as_ref().or(u.five_hour.as_ref()))
        .and_then(|w| w.resets_at_secs)
        .filter(|reset| *reset > now_secs);
    RankKey {
        demoted_5h: is_five_hour_demoted(account, now_secs),
        unscheduled: resets.is_none(),
        resets_at_secs: resets.unwrap_or(0),
        account_id: account.id.clone(),
    }
}

/// Puts accounts in the order Vapor uses them.
pub fn rank_accounts(accounts: &[AccountRecord], now_secs: u64) -> Vec<&AccountRecord> {
    let mut ranked: Vec<&AccountRecord> = accounts.iter().collect();
    ranked.sort_by_cached_key(|account| rank_key(account, now_secs));
    ranked
}

/// What is left in the tightest of an account's shared windows, in basis points. A window
/// that resets by `at_secs` says nothing about what is left then, so it doesn't count.
/// `None` when no window counts.
pub fn left_at(account: &AccountRecord, at_secs: u64) -> Option<u16> {
    let usage = account.usage.as_ref()?;
    usage
        .five_hour
        .iter()
        .chain(&usage.weekly)
        .filter(|window| window.resets_at_secs.is_none_or(|reset| reset > at_secs))
        .map(|window| window.used.remaining())
        .min()
}

/// The accounts that hold the reserve for a mission manager: signed in, with at least a
/// tenth left. A parked Antigravity login counts, because Vapor switches to it once the
/// active one is empty. Without it, work would stop at a tenth of the active one and the
/// switch would never come.
pub fn reserve_holders<'a>(
    accounts: impl IntoIterator<Item = &'a AccountRecord>,
    now_secs: u64,
) -> Vec<AccountId> {
    accounts
        .into_iter()
        .filter(|account| account.readiness == AccountReadiness::Ready)
        .filter(|account| left_at(account, now_secs).is_some_and(|left| left >= RESERVE.0))
        .map(|account| account.id.clone())
        .collect()
}

/// Whether work may start or go on with this account. It may when more than a tenth is left,
/// when the account resets within the hour, and when another account holds the reserve.
pub fn leaves_reserve(account: &AccountRecord, holders: &[AccountId], now_secs: u64) -> bool {
    left_at(account, now_secs.saturating_add(RESERVE_ENDS_SECS)).is_none_or(|left| left > RESERVE.0)
        || holders.iter().any(|id| id != &account.id)
}

/// Whether a quota window is full and its reset is still pending.
pub fn window_limited(window: &QuotaWindow, observed: u64, now: u64) -> bool {
    const FRESH_SECS: u64 = 15 * 60;
    window.used == BasisPoints::FULL
        && now.checked_sub(observed).is_some_and(|age| {
            window
                .resets_at_secs
                .map_or(age <= FRESH_SECS, |reset| reset > now)
        })
}

/// Whether a full five-hour or weekly allowance still blocks this harness.
pub fn account_limit(account: &AccountRecord, now_secs: u64) -> bool {
    account.usage.as_ref().is_some_and(|usage| {
        let limited = |window| window_limited(window, usage.observed_at_secs, now_secs);
        if account.provider == ProviderKind::Antigravity && !usage.groups.is_empty() {
            // Antigravity summarizes its most constrained group in the top-level
            // fields. Other groups may still have capacity.
            return usage
                .groups
                .iter()
                .all(|group| group.five_hour.iter().chain(&group.weekly).any(limited));
        }
        usage.five_hour.iter().chain(&usage.weekly).any(limited)
    })
}

/// Why Vapor set a harness `Limited` after one of its sessions showed a usage limit. The
/// state lifts by itself at its reset.
pub const LIMIT_SEEN: &str = "Usage limit reached in a session";

/// Why Vapor set a harness `Limited` after its meter reported 100% usage. The state lifts by
/// itself at its reset or when a fresher meter reading reports room.
pub const METER_LIMIT: &str = "Usage limit reached";

/// When this window stops blocking a lease, including the fallback for a missing reset.
pub fn window_limit_until(window: &QuotaWindow, observed: u64, now: u64) -> Option<u64> {
    const FALLBACK_SECS: u64 = 15 * 60;
    window_limited(window, observed, now).then(|| {
        window
            .resets_at_secs
            .unwrap_or_else(|| observed.saturating_add(FALLBACK_SECS).saturating_add(1))
    })
}

/// When a full meter stops blocking this harness (`Some(until)`), or `None` when its meters
/// leave room.
pub fn account_limit_until(account: &AccountRecord, now_secs: u64) -> Option<u64> {
    let usage = account.usage.as_ref()?;
    let until = |window| window_limit_until(window, usage.observed_at_secs, now_secs);
    if account.provider == ProviderKind::Antigravity && !usage.groups.is_empty() {
        // Antigravity summarizes its most constrained group in the top-level fields. The
        // harness is blocked only while every group has at least one full window, and
        // unblocks as soon as the earliest blocked group resets.
        let mut earliest_group_unblock: Option<u64> = None;
        for group in &usage.groups {
            let group_unblock = group
                .five_hour
                .iter()
                .chain(&group.weekly)
                .filter_map(until)
                .max()?;
            earliest_group_unblock =
                Some(earliest_group_unblock.map_or(group_unblock, |cur| cur.min(group_unblock)));
        }
        return earliest_group_unblock;
    }
    usage
        .five_hour
        .iter()
        .chain(&usage.weekly)
        .filter_map(until)
        .max()
}

/// What starts the reason of a hold placed until a time (`vapor harness hold --until`).
/// The hold lifts by itself then.
pub const HELD_UNTIL: &str = "Held until ";

/// The state a hold puts a harness in: `Held` until someone lifts it, or, with `until`,
/// `Limited` until that time, when it lifts by itself.
pub fn hold_readiness(reason: String, until: Option<u64>) -> AccountReadiness {
    match until {
        None => AccountReadiness::Held { reason },
        Some(at) => AccountReadiness::Limited {
            resets_at_secs: Some(at),
            reason: format!("{HELD_UNTIL}reset: {reason}"),
        },
    }
}

/// Whether an operator manually held the harness, with or without a deadline.
pub fn operator_hold(readiness: &AccountReadiness) -> bool {
    matches!(readiness, AccountReadiness::Held { .. }) || timed_hold(readiness)
}

/// Whether the operator's hold names an expiry. This state never authorizes reset spending.
pub fn timed_hold(readiness: &AccountReadiness) -> bool {
    matches!(
        readiness,
        AccountReadiness::Limited { reason, resets_at_secs: Some(_) }
            if reason.starts_with(HELD_UNTIL)
    )
}

/// How long a limit seen in a session holds a harness when no meter names a reset.
const LIMIT_SEEN_SECS: u64 = 3_600;

/// When a `Limited` state that Vapor set lifts by itself: a meter-reported limit, a limit
/// seen in a session, or a hold placed until a time. `None` for any other state, which lifts
/// only when its owner lifts it.
pub fn lifts_at(readiness: &AccountReadiness) -> Option<u64> {
    match readiness {
        AccountReadiness::Limited {
            resets_at_secs: Some(at),
            reason,
        } if reason == LIMIT_SEEN || reason == METER_LIMIT || reason.starts_with(HELD_UNTIL) => {
            Some(*at)
        }
        _ => None,
    }
}

/// Until when a harness whose session showed a usage limit is kept out of routing: the
/// latest reset among its full meters (whole-harness or per model), else the earliest reset
/// any meter names capped at an hour (`LIMIT_SEEN_SECS`), else an hour. A limit the client
/// showed outranks a meter that says there is room without locking a harness out for days
/// when no meter is full.
pub fn limit_seen_until(account: &AccountRecord, now_secs: u64) -> u64 {
    let mut earliest = now_secs.saturating_add(LIMIT_SEEN_SECS);
    let Some(usage) = &account.usage else {
        return earliest;
    };
    let grouped = usage
        .groups
        .iter()
        .flat_map(|g| g.five_hour.iter().chain(&g.weekly));
    let mut latest_full = None;
    for window in usage.five_hour.iter().chain(&usage.weekly).chain(grouped) {
        let Some(at) = window.resets_at_secs.filter(|&at| at > now_secs) else {
            continue;
        };
        if window.used >= BasisPoints::FULL {
            latest_full = latest_full.max(Some(at));
        } else {
            earliest = earliest.min(at);
        }
    }
    latest_full.unwrap_or(earliest)
}

/// Returns `true` if `account` satisfies basic eligibility constraints for a request.
pub fn is_account_eligible(
    account: &AccountRecord,
    host_id: &HostId,
    exclude: &[AccountId],
    has_queued_images: bool,
    now_secs: u64,
) -> bool {
    if account.readiness != AccountReadiness::Ready || account_limit(account, now_secs) {
        return false;
    }
    if let Some(slot) = vapor_proto::ExclusiveSlotMeta::from_record(account)
        && slot.state != vapor_proto::ExclusiveSlotState::Active
    {
        return false;
    }
    if exclude.contains(&account.id) {
        return false;
    }
    if let Some(pinned) = &account.pinned_host
        && pinned != host_id
    {
        return false;
    }
    !(has_queued_images && !account.supports_images)
}

/// Decides how to handle a provider limit hit:
/// 1. Earned reset on the same account (if available and not yet tried).
/// 2. Another account of the same provider, in pool order.
/// 3. An account of another provider if `policy.allow_cross_provider`.
/// 4. Otherwise `LimitDecision::Wait { reason }`.
///
/// The session keeps the tier it asked for in every case.
pub fn decide_on_limit(
    accounts: &[AccountRecord],
    ctx: &LimitContext,
    policy: &RoutingPolicy,
) -> LimitDecision {
    if !ctx.earned_reset_tried
        && let Some(current) = accounts.iter().find(|a| a.id == ctx.current_account)
        && !operator_hold(&current.readiness)
        && current.readiness != AccountReadiness::SignedOut
        && current
            .usage
            .as_ref()
            .is_some_and(|u| u.earned_reset_available)
    {
        return LimitDecision::RedeemEarnedReset {
            account_id: current.id.clone(),
        };
    }

    let next = rank_accounts(accounts, ctx.now_secs)
        .into_iter()
        .filter(|acc| acc.provider == ctx.current_provider || policy.allow_cross_provider)
        .filter(|acc| {
            acc.id != ctx.current_account
                && is_account_eligible(
                    acc,
                    &ctx.host_id,
                    &ctx.exclude_accounts,
                    ctx.has_queued_images,
                    ctx.now_secs,
                )
        })
        // Equal keys keep the pool order.
        .min_by_key(|acc| acc.provider != ctx.current_provider);
    match next {
        Some(acc) => LimitDecision::SwitchAccount {
            account_id: acc.id.clone(),
            provider: acc.provider,
            tier: ctx.current_tier,
        },
        None => LimitDecision::Wait {
            reason: format!(
                "no eligible ready harness available for provider {}",
                ctx.current_provider.as_str()
            ),
        },
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_limit_seen_in_a_session_holds_until_the_reset_its_meters_name() {
        use vapor_proto::{QuotaGroup, QuotaWindow, UsageSnapshot};
        let window = |used: u16, at: Option<u64>| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: at,
            window_secs: 604_800,
        };
        let mut account = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        // No meter: an hour.
        assert_eq!(limit_seen_until(&account, 100), 3_700);
        assert_eq!(limit_seen_until(&account, u64::MAX - 1), u64::MAX);
        // The meter that says there is room is wrong, and a model meter is full: its reset.
        account.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: Some(window(2_000, Some(1_000))),
            weekly: Some(window(5_100, Some(90_000))),
            groups: vec![QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(window(10_000, Some(80_000))),
            }],
            earned_reset_available: false,
        });
        assert_eq!(limit_seen_until(&account, 100), 80_000);
        // A full model window outlasts a full summary. Neither holds past its reset.
        account.usage.as_mut().unwrap().five_hour = Some(window(10_000, Some(1_000)));
        assert_eq!(limit_seen_until(&account, 100), 80_000);
        assert_eq!(limit_seen_until(&account, 80_000), 83_600);
        account.usage.as_mut().unwrap().five_hour = Some(window(2_000, Some(1_000)));
        // No meter is full: earliest reset if within an hour, otherwise capped at an hour.
        account.usage.as_mut().unwrap().groups.clear();
        assert_eq!(limit_seen_until(&account, 100), 1_000);
        assert_eq!(limit_seen_until(&account, 1_000), 4_600);
        // Only a multi-day weekly meter with headroom: cap cooldown at an hour, not days.
        account.usage.as_mut().unwrap().five_hour = None;
        assert_eq!(limit_seen_until(&account, 100), 3_700);
        assert!(!account_limit(&account, 100));
        account.usage.as_mut().unwrap().weekly = Some(window(10_000, Some(90_000)));
        assert!(account_limit(&account, 100));
        assert!(!account_limit(&account, 90_000));
        assert_eq!(lifts_at(&account.readiness), None);
        assert_eq!(
            lifts_at(&AccountReadiness::Limited {
                resets_at_secs: Some(9),
                reason: LIMIT_SEEN.into()
            }),
            Some(9)
        );
    }

    #[test]
    fn account_limit_until_tracks_reset_deadlines_fallbacks_and_antigravity_groups() {
        use vapor_proto::{QuotaGroup, QuotaWindow, UsageSnapshot};
        let window = |used: u16, at: Option<u64>| QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs: at,
            window_secs: 18_000,
        };
        let mut claude = make_account("claude:a", ProviderKind::Claude);
        assert_eq!(account_limit_until(&claude, 100), None);

        // Full 5h and weekly windows block until the latest full reset; without a named
        // reset, a fresh 100% reading blocks through `observed_at_secs + 900` and lifts at
        // `observed_at_secs + 901`.
        claude.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: Some(window(10_000, Some(2_000))),
            weekly: Some(window(10_000, Some(80_000))),
            groups: vec![],
            earned_reset_available: false,
        });
        assert_eq!(account_limit_until(&claude, 150), Some(80_000));
        assert_eq!(account_limit_until(&claude, 80_000), None);

        claude.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: Some(window(10_000, None)),
            weekly: None,
            groups: vec![],
            earned_reset_available: false,
        });
        assert_eq!(account_limit_until(&claude, 200), Some(1_001));
        assert_eq!(account_limit_until(&claude, 1_000), Some(1_001));
        assert_eq!(account_limit_until(&claude, 1_001), None);

        // Antigravity unblocks as soon as any group unblocks, and is not blocked when one
        // group has capacity.
        let mut agy = make_account("antigravity:a", ProviderKind::Antigravity);
        agy.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: Some(window(10_000, Some(90_000))),
            weekly: None,
            groups: vec![
                QuotaGroup {
                    name: "gemini".into(),
                    models: vec!["gemini-3.1-pro-high".into()],
                    five_hour: Some(window(8_000, Some(2_000))),
                    weekly: None,
                },
                QuotaGroup {
                    name: "3p".into(),
                    models: vec!["claude-sonnet-4-6".into()],
                    five_hour: Some(window(10_000, Some(90_000))),
                    weekly: None,
                },
            ],
            earned_reset_available: false,
        });
        assert_eq!(account_limit_until(&agy, 150), None);

        agy.usage.as_mut().unwrap().groups[0].five_hour = Some(window(10_000, Some(2_500)));
        assert_eq!(account_limit_until(&agy, 150), Some(2_500));
        assert_eq!(
            lifts_at(&AccountReadiness::Limited {
                resets_at_secs: Some(2_500),
                reason: METER_LIMIT.into(),
            }),
            Some(2_500)
        );
    }

    use super::*;
    use proptest::prelude::*;
    use vapor_proto::UsageSnapshot;

    const WEEK_SECS: u64 = 604_800;
    const FIVE_H_SECS: u64 = 18_000;

    fn make_account(id: &str, provider: ProviderKind) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: id.to_string(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    fn with_usage(
        mut acc: AccountRecord,
        now: u64,
        five_h_pct: Option<u8>,
        weekly_pct: Option<u8>,
        weekly_secs_left: Option<u64>,
        earned_reset: bool,
    ) -> AccountRecord {
        acc.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: five_h_pct.map(|p| QuotaWindow {
                used: BasisPoints::from_percent(p),
                resets_at_secs: Some(now + FIVE_H_SECS / 2),
                window_secs: FIVE_H_SECS,
            }),
            weekly: weekly_pct.map(|p| QuotaWindow {
                used: BasisPoints::from_percent(p),
                resets_at_secs: weekly_secs_left.map(|s| now + s),
                window_secs: WEEK_SECS,
            }),
            groups: vec![],
            earned_reset_available: earned_reset,
        });
        acc
    }

    #[test]
    fn the_login_that_resets_soonest_goes_first_whatever_is_left_and_however_busy() {
        let now = 1_000_000;
        let login = |id: &str, used, secs_left| {
            with_usage(
                make_account(id, ProviderKind::Claude),
                now,
                Some(10),
                Some(used),
                secs_left,
                false,
            )
        };
        let mut soonest = login("z", 89, Some(3_600));
        soonest.active_sessions = 9;
        soonest.active_frontier_sessions = 9;
        let accounts = [
            make_account("c-never-read", ProviderKind::Claude),
            login("b-later", 0, Some(7_200)),
            login("d-no-reset", 0, None),
            login("a-later", 95, Some(7_200)),
            soonest,
        ];
        let ids = |accounts: &[AccountRecord]| -> Vec<String> {
            let ranked = rank_accounts(accounts, now);
            ranked.iter().map(|a| a.id.0.clone()).collect()
        };
        assert_eq!(
            ids(&accounts),
            ["z", "a-later", "b-later", "c-never-read", "d-no-reset"]
        );
        // Without a week, the five-hour limit says when an allowance expires.
        let mut short = login("short", 0, Some(1));
        short.usage.as_mut().unwrap().weekly = None;
        assert_eq!(rank_key(&short, now).resets_at_secs, now + FIVE_H_SECS / 2);
    }

    #[test]
    fn a_nearly_full_five_hour_limit_puts_a_login_behind_a_later_reset() {
        let now = 1_000_000;
        let first = |five_hour, resets_at_secs| {
            let soon = make_account("soon", ProviderKind::Claude);
            let mut soon = with_usage(soon, now, Some(five_hour), Some(10), Some(60), false);
            let window = soon.usage.as_mut().unwrap().five_hour.as_mut().unwrap();
            window.resets_at_secs = resets_at_secs;
            let accounts = [soon, make_account("unread", ProviderKind::Claude)];
            rank_accounts(&accounts, now)[0].id.0.clone()
        };
        assert_eq!(first(89, Some(now + 1)), "soon");
        assert_eq!(first(90, Some(now + 1)), "unread");
        assert_eq!(first(90, None), "unread");
        // Its five hours are over, so all of the limit is there again.
        assert_eq!(first(100, Some(now)), "soon");
    }

    #[test]
    fn work_takes_the_last_tenth_only_while_another_login_holds_the_reserve() {
        let now = 1_000_000;
        let week = |id: &str, used: u16, resets_at_secs| {
            let mut account = make_account(id, ProviderKind::Claude);
            account.usage = Some(UsageSnapshot {
                observed_at_secs: now,
                weekly: Some(QuotaWindow {
                    used: BasisPoints(used),
                    resets_at_secs,
                    window_secs: WEEK_SECS,
                }),
                ..Default::default()
            });
            account
        };
        let far = Some(now + 2 * WEEK_SECS);
        let may_use = |account: &AccountRecord, others: &[AccountRecord]| {
            let all = others.iter().chain([account]);
            leaves_reserve(account, &reserve_holders(all, now), now)
        };

        // Alone, a login is used down to a tenth and no further.
        assert!(may_use(&week("a", 8_999, far), &[]));
        assert!(!may_use(&week("a", 9_000, far), &[]));
        assert!(!may_use(&week("a", 9_000, None), &[]));
        // Another login with a tenth left holds the reserve instead, on any client.
        let mut other = week("b", 9_000, far);
        other.provider = ProviderKind::Codex;
        assert!(may_use(
            &week("a", 9_999, far),
            std::slice::from_ref(&other)
        ));
        assert!(!may_use(&week("a", 9_999, far), &[week("b", 9_001, far)]));
        // A login that can't take a turn holds nothing. Nor does one that nobody has read.
        for readiness in [
            AccountReadiness::SignedOut,
            hold_readiness("pause".into(), None),
            hold_readiness("pause".into(), Some(now + 60)),
        ] {
            let mut away = other.clone();
            away.readiness = readiness;
            assert!(!may_use(&week("a", 9_999, far), &[away]));
        }
        let unread = make_account("b", ProviderKind::Claude);
        assert!(!may_use(
            &week("a", 9_999, far),
            std::slice::from_ref(&unread)
        ));
        assert!(may_use(&unread, &[]));
        // The reserve ends in the hour before the reset, which would waste it.
        assert!(!may_use(&week("a", 9_999, Some(now + 3_601)), &[]));
        assert!(may_use(&week("a", 9_999, Some(now + 3_600)), &[]));
        // The tightest window counts, and each one by its own reset.
        let mut both = week("a", 1_000, far);
        both.usage.as_mut().unwrap().five_hour = Some(QuotaWindow {
            used: BasisPoints(9_500),
            resets_at_secs: Some(now + 7_200),
            window_secs: FIVE_H_SECS,
        });
        assert_eq!(left_at(&both, now), Some(500));
        assert!(!may_use(&both, &[]));
        assert_eq!(left_at(&both, now + 7_200), Some(9_000));
        let five_hour = both.usage.as_mut().unwrap().five_hour.as_mut().unwrap();
        five_hour.resets_at_secs = Some(now + 60);
        assert!(may_use(&both, &[]));
    }

    #[test]
    fn a_login_whose_reset_has_passed_waits_behind_one_with_a_reset() {
        let now = 1_797_347_765;
        let mut stale = make_account("claude:stale", ProviderKind::Claude);
        stale.usage = Some(UsageSnapshot {
            observed_at_secs: 1_797_009_041,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(5_100),
                resets_at_secs: Some(1_797_267_600), // expired 22h ago
                window_secs: WEEK_SECS,
            }),
            groups: vec![],
            earned_reset_available: false,
        });
        let mut fresh = make_account("claude:fresh", ProviderKind::Claude);
        fresh.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(0),
                resets_at_secs: Some(now + 546_235),
                window_secs: WEEK_SECS,
            }),
            groups: vec![],
            earned_reset_available: false,
        });

        let unscheduled = |resets_at_secs| {
            let mut account = stale.clone();
            let usage = account.usage.as_mut().unwrap();
            usage.weekly.as_mut().unwrap().resets_at_secs = resets_at_secs;
            rank_key(&account, now).unscheduled
        };
        assert!(rank_key(&stale, now).unscheduled);
        assert!(unscheduled(Some(now)));
        assert!(unscheduled(None));
        assert!(!unscheduled(Some(now + 1)));

        let accounts = [stale, fresh];
        let ranked = rank_accounts(&accounts, now);
        assert_eq!(ranked[0].id, AccountId("claude:fresh".into()));
        assert_eq!(ranked[1].id, AccountId("claude:stale".into()));
    }

    #[test]
    fn a_hold_never_spends_an_earned_reset() {
        let mut current = make_account("paused", ProviderKind::Claude);
        current.usage = Some(UsageSnapshot {
            earned_reset_available: true,
            ..Default::default()
        });
        let alt = make_account("available", current.provider);
        let ctx = LimitContext {
            current_account: current.id.clone(),
            current_provider: current.provider,
            current_tier: ModelTier::Standard,
            host_id: HostId("host".into()),
            exclude_accounts: vec![],
            earned_reset_tried: false,
            has_queued_images: false,
            now_secs: 100,
        };
        let policy = RoutingPolicy::default();
        for state in [
            hold_readiness("pause".into(), Some(200)),
            hold_readiness("pause".into(), None),
            AccountReadiness::SignedOut,
        ] {
            current.readiness = state;
            assert_eq!(
                decide_on_limit(&[current.clone(), alt.clone()], &ctx, &policy),
                LimitDecision::SwitchAccount {
                    account_id: alt.id.clone(),
                    provider: alt.provider,
                    tier: ctx.current_tier,
                }
            );
            assert!(matches!(
                decide_on_limit(std::slice::from_ref(&current), &ctx, &policy),
                LimitDecision::Wait { .. }
            ));
        }
    }

    #[test]
    fn decide_on_limit_tries_the_reset_then_this_provider_then_another() {
        let now = 1_000_000;
        let policy = RoutingPolicy::default();
        let mut current = with_usage(
            make_account("claude-1", ProviderKind::Claude),
            now,
            Some(100),
            Some(40),
            Some(WEEK_SECS / 2),
            true,
        );
        current.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(now + 3600),
            reason: "5h limit".into(),
        };
        // Neither a week that is nearly used up nor two sessions at once lowers the model.
        let mut alt = with_usage(
            make_account("claude-2", ProviderKind::Claude),
            now,
            Some(10),
            Some(85),
            Some(WEEK_SECS / 2),
            false,
        );
        alt.active_frontier_sessions = 2;
        let mut agy = with_usage(
            make_account("agy-1", ProviderKind::Antigravity),
            now,
            Some(10),
            Some(85),
            Some(WEEK_SECS / 3),
            false,
        );
        agy.active_frontier_sessions = 2;
        let mut ctx = LimitContext {
            current_account: current.id.clone(),
            current_provider: ProviderKind::Claude,
            current_tier: ModelTier::Frontier,
            host_id: HostId("host-1".into()),
            exclude_accounts: vec![],
            earned_reset_tried: false,
            has_queued_images: false,
            now_secs: now,
        };
        let accounts = [current.clone(), alt.clone(), agy.clone()];
        assert_eq!(
            decide_on_limit(&accounts, &ctx, &policy),
            LimitDecision::RedeemEarnedReset {
                account_id: current.id.clone()
            }
        );

        ctx.earned_reset_tried = true;
        let switch = |to: &AccountRecord| LimitDecision::SwitchAccount {
            account_id: to.id.clone(),
            provider: to.provider,
            tier: ModelTier::Frontier,
        };
        assert_eq!(decide_on_limit(&accounts, &ctx, &policy), switch(&alt));
        ctx.exclude_accounts.push(alt.id.clone());
        assert_eq!(decide_on_limit(&accounts, &ctx, &policy), switch(&agy));
        let stay = RoutingPolicy {
            allow_cross_provider: false,
            ..policy
        };
        assert!(matches!(
            decide_on_limit(&accounts, &ctx, &stay),
            LimitDecision::Wait { .. }
        ));
    }

    #[test]
    fn decide_on_limit_respects_pinned_host_and_images() {
        let now = 1_000_000;
        let policy = RoutingPolicy::default();
        let mut current = make_account("claude-1", ProviderKind::Claude);
        current.readiness = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "limited".into(),
        };
        let mut wrong_host = make_account("claude-2", ProviderKind::Claude);
        wrong_host.pinned_host = Some(HostId("other-host".into()));

        let mut no_images = make_account("claude-3", ProviderKind::Claude);
        no_images.supports_images = false;

        let ctx = LimitContext {
            current_account: AccountId("claude-1".into()),
            current_provider: ProviderKind::Claude,
            current_tier: ModelTier::Frontier,
            host_id: HostId("host-1".into()),
            exclude_accounts: vec![],
            earned_reset_tried: true,
            has_queued_images: true,
            now_secs: now,
        };

        let decision = decide_on_limit(&[current, wrong_host, no_images], &ctx, &policy);
        assert!(matches!(decision, LimitDecision::Wait { .. }));
    }

    fn arb_quota_window() -> impl Strategy<Value = Option<QuotaWindow>> {
        prop::option::of(
            (
                0u16..=10_000,
                prop::option::of(0u64..2_000_000),
                0u64..1_000_000,
            )
                .prop_map(|(used, resets_at_secs, window_secs)| QuotaWindow {
                    used: BasisPoints(used),
                    resets_at_secs,
                    window_secs,
                }),
        )
    }

    fn arb_account() -> impl Strategy<Value = AccountRecord> {
        (
            "[a-z]{1,6}",
            prop_oneof![
                Just(ProviderKind::Claude),
                Just(ProviderKind::Codex),
                Just(ProviderKind::Antigravity),
            ],
            prop::option::of((arb_quota_window(), arb_quota_window(), any::<bool>())),
            0u32..32,
            0u32..8,
            any::<bool>(),
        )
            .prop_map(
                |(
                    id,
                    provider,
                    usage,
                    active_sessions,
                    active_frontier_sessions,
                    supports_images,
                )| {
                    AccountRecord {
                        facets: Default::default(),
                        id: AccountId(id.clone()),
                        label: id,
                        provider,
                        host_id: None,
                        pinned_host: None,
                        config_dir: None,
                        readiness: AccountReadiness::Ready,
                        usage: usage.map(|(five_hour, weekly, earned_reset_available)| {
                            UsageSnapshot {
                                observed_at_secs: 1_000_000,
                                five_hour,
                                weekly,
                                groups: vec![],
                                earned_reset_available,
                            }
                        }),
                        active_sessions,
                        active_frontier_sessions,
                        supports_images,
                    }
                },
            )
    }

    proptest! {
        #[test]
        fn rank_key_is_total_order_and_transitive(
            a in arb_account(),
            b in arb_account(),
            c in arb_account(),
            now in 0u64..2_000_000,
        ) {
            let ka = rank_key(&a, now);
            let kb = rank_key(&b, now);
            let kc = rank_key(&c, now);

            // Reflexivity
            prop_assert_eq!(ka.cmp(&ka), std::cmp::Ordering::Equal);
            // Antisymmetry
            prop_assert_eq!(ka.cmp(&kb), kb.cmp(&ka).reverse());
            // Transitivity
            if ka <= kb && kb <= kc {
                prop_assert!(ka <= kc);
            }
        }

        #[test]
        fn rank_accounts_is_deterministic_regardless_of_input_order(
            mut accounts in prop::collection::vec(arb_account(), 1..20),
            now in 0u64..2_000_000,
        ) {
            // Ensure unique IDs for strict determinism comparison.
            for (idx, acc) in accounts.iter_mut().enumerate() {
                acc.id = AccountId(format!("acc-{idx:02}"));
            }
            let forward: Vec<AccountId> = rank_accounts(&accounts, now)
                .into_iter()
                .map(|a| a.id.clone())
                .collect();
            let mut reversed_input = accounts.clone();
            reversed_input.reverse();
            let backward: Vec<AccountId> = rank_accounts(&reversed_input, now)
                .into_iter()
                .map(|a| a.id.clone())
                .collect();
            prop_assert_eq!(forward, backward);
        }

        #[test]
        fn five_hour_demotion_strictly_dominates_all_non_demoted(
            accounts in prop::collection::vec(arb_account(), 1..20),
            now in 0u64..2_000_000,
        ) {
            let ranked = rank_accounts(&accounts, now);
            let mut seen_demoted = false;
            for acc in ranked {
                let demoted = is_five_hour_demoted(acc, now);
                if seen_demoted {
                    prop_assert!(demoted, "non-demoted account appeared after demoted account");
                }
                if demoted {
                    seen_demoted = true;
                }
            }
        }

        #[test]
        fn no_login_waits_behind_a_later_reset(
            accounts in prop::collection::vec(arb_account(), 1..20),
            now in 0u64..2_000_000,
        ) {
            let resets = |acc: &AccountRecord| {
                let usage = acc.usage.as_ref()?;
                let window = usage.weekly.as_ref().or(usage.five_hour.as_ref())?;
                window.resets_at_secs.filter(|at| *at > now)
            };
            for pair in rank_accounts(&accounts, now).windows(2) {
                if is_five_hour_demoted(pair[0], now) == is_five_hour_demoted(pair[1], now)
                    && let Some(second) = resets(pair[1])
                {
                    prop_assert!(resets(pair[0]).is_some_and(|first| first <= second));
                }
            }
        }

        #[test]
        fn work_never_takes_the_last_reserve(
            accounts in prop::collection::vec(arb_account(), 1..8),
            now in 0u64..2_000_000,
        ) {
            let holders = reserve_holders(&accounts, now);
            for account in accounts.iter().filter(|a| leaves_reserve(a, &holders, now)) {
                let spends = left_at(account, now + RESERVE_ENDS_SECS)
                    .is_some_and(|left| left <= RESERVE.0);
                let kept = accounts.iter().any(|other| {
                    other.id != account.id && left_at(other, now).is_some_and(|l| l >= RESERVE.0)
                });
                prop_assert!(!spends || kept);
            }
        }
    }
}
