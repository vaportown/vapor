// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure planner for host-exclusive login slot providers (such as Antigravity).
//!
//! Unlike concurrent-profile providers (`CLAUDE_CONFIG_DIR` / `CODEX_HOME`), an
//! exclusive-slot provider exposes one active login per host at a time. Switching
//! harnesses requires draining active leases on the slot, signing out, and signing
//! into the target harness through its Vapor Browser profile.

use std::collections::BTreeMap;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, DrainStrategy, ExclusiveSlotMeta,
    ExclusiveSlotState, HarnessHealthSummary, HostId, Lease, ProviderConcurrency, ProviderKind,
};

use crate::health::rank_accounts_with_health;

/// Decision produced by [`plan_slot_switch`] for one host's exclusive login slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotSwitchPlan {
    /// Provider uses concurrent isolated profiles; no host slot switch applies.
    NotExclusiveProvider,
    /// Current active harness still has usable headroom or an earned reset available.
    KeepActive { account_id: AccountId },
    /// Active harness is exhausted, but live leases must drain before signing out.
    DrainRequired {
        active_account_id: AccountId,
        target_account_id: AccountId,
        active_lease_count: u32,
    },
    /// Safe to log out of `from` (if any) and sign in to `to` via `browser_profile`.
    SwitchTo {
        from: Option<AccountId>,
        to: AccountId,
        email: Option<String>,
        browser_profile: String,
    },
    /// No alternate parked harness has headroom right now; wait for the earliest reset.
    WaitForReset { earliest_reset_secs: Option<u64> },
}

/// Resolves which local enrolled harness currently owns `host_id`'s exclusive slot for `provider`.
#[must_use]
pub fn active_slot_account<'a>(
    accounts: &'a [AccountRecord],
    provider: ProviderKind,
    host_id: &HostId,
) -> Option<&'a AccountRecord> {
    let local: Vec<&AccountRecord> = accounts
        .iter()
        .filter(|acc| is_local_slot_member(acc, provider, host_id))
        .collect();
    if local.is_empty() {
        return None;
    }
    if let Some(explicit) = local.iter().copied().find(|acc| {
        ExclusiveSlotMeta::from_record(acc)
            .is_some_and(|meta| meta.state == ExclusiveSlotState::Active)
    }) {
        return Some(explicit);
    }
    // Backward compatibility: a single legacy enrollment without slot metadata is active.
    if local.len() == 1 && ExclusiveSlotMeta::from_record(local[0]).is_none() {
        return Some(local[0]);
    }
    None
}

/// Resolves a local exclusive-slot harness by observed lowercase email address.
#[must_use]
pub fn match_slot_by_email<'a>(
    accounts: &'a [AccountRecord],
    provider: ProviderKind,
    host_id: &HostId,
    observed_email: &str,
) -> Option<&'a AccountRecord> {
    let needle = observed_email.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    accounts.iter().find(|acc| {
        is_local_slot_member(acc, provider, host_id)
            && ExclusiveSlotMeta::email_for(acc).is_some_and(|email| email == needle)
    })
}

/// Plans whether `host_id`'s exclusive login slot for `provider` should stay put,
/// drain active sessions, switch to a parked harness, or wait for a reset.
#[must_use]
pub fn plan_slot_switch(
    accounts: &[AccountRecord],
    leases: &[Lease],
    health: &BTreeMap<AccountId, HarnessHealthSummary>,
    provider: ProviderKind,
    host_id: &HostId,
    now_secs: u64,
    excluded: &[AccountId],
) -> SlotSwitchPlan {
    if provider.concurrency_mode() != ProviderConcurrency::ExclusiveHostSlot {
        return SlotSwitchPlan::NotExclusiveProvider;
    }

    let local: Vec<AccountRecord> = accounts
        .iter()
        .filter(|acc| is_local_slot_member(acc, provider, host_id))
        .cloned()
        .collect();
    if local.is_empty() {
        return SlotSwitchPlan::WaitForReset {
            earliest_reset_secs: None,
        };
    }

    // Never plan another switch while a local harness on this slot is already transitioning.
    if local.iter().any(|acc| {
        ExclusiveSlotMeta::from_record(acc)
            .is_some_and(|meta| meta.state == ExclusiveSlotState::Switching)
    }) {
        return SlotSwitchPlan::WaitForReset {
            earliest_reset_secs: None,
        };
    }

    let active = active_slot_account(&local, provider, host_id);
    if let Some(current) = active
        && can_keep_active(current, now_secs)
        && !excluded.contains(&current.id)
    {
        return SlotSwitchPlan::KeepActive {
            account_id: current.id.clone(),
        };
    }

    let active_id = active.map(|acc| acc.id.clone());
    let ranked =
        rank_accounts_with_health(&local, health, DrainStrategy::SequentialDrain, now_secs);

    let candidate = ranked.into_iter().find(|acc| {
        active_id.as_ref() != Some(&acc.id)
            && !excluded.contains(&acc.id)
            && has_available_or_reset_quota(acc, now_secs)
            && ExclusiveSlotMeta::email_for(acc).is_some()
    });

    let Some(target) = candidate else {
        let earliest_reset_secs = local
            .iter()
            .filter_map(|acc| earliest_future_reset(acc, now_secs))
            .min();
        return SlotSwitchPlan::WaitForReset {
            earliest_reset_secs,
        };
    };

    let live_on_slot = leases
        .iter()
        .filter(|lease| {
            lease.provider == provider
                && lease.host_id == *host_id
                && lease.expires_at_secs > now_secs
        })
        .count() as u32;
    let active_count = live_on_slot.max(active.map_or(0, |a| a.active_sessions));
    if active_count > 0 {
        return SlotSwitchPlan::DrainRequired {
            active_account_id: active_id.unwrap_or_else(|| target.id.clone()),
            target_account_id: target.id.clone(),
            active_lease_count: active_count,
        };
    }

    SlotSwitchPlan::SwitchTo {
        from: active_id,
        to: target.id.clone(),
        email: ExclusiveSlotMeta::email_for(target),
        browser_profile: ExclusiveSlotMeta::browser_profile_for(target),
    }
}

fn is_local_slot_member(acc: &AccountRecord, provider: ProviderKind, host_id: &HostId) -> bool {
    if acc.provider != provider {
        return false;
    }
    if let Some(origin) = &acc.host_id
        && origin != host_id
    {
        return false;
    }
    if let Some(pinned) = &acc.pinned_host
        && pinned != host_id
    {
        return false;
    }
    true
}

fn can_keep_active(acc: &AccountRecord, now_secs: u64) -> bool {
    let earned_reset = acc
        .usage
        .as_ref()
        .is_some_and(|usage| usage.earned_reset_available);
    match &acc.readiness {
        AccountReadiness::SignedOut | AccountReadiness::Held { .. } => false,
        AccountReadiness::Ready => earned_reset || has_available_or_reset_quota(acc, now_secs),
        AccountReadiness::Limited { resets_at_secs, .. } => {
            resets_at_secs.is_some_and(|reset| reset <= now_secs)
                || (earned_reset && !crate::ranking::timed_hold(&acc.readiness))
        }
    }
}

fn has_available_or_reset_quota(acc: &AccountRecord, now_secs: u64) -> bool {
    let windows_ok = |usage: &vapor_proto::UsageSnapshot| {
        let window_ok = |window: Option<&vapor_proto::QuotaWindow>| {
            window.is_none_or(|w| {
                w.used < BasisPoints::FULL
                    || w.resets_at_secs.is_some_and(|reset| reset <= now_secs)
            })
        };
        window_ok(usage.five_hour.as_ref()) && window_ok(usage.weekly.as_ref())
    };
    match &acc.readiness {
        AccountReadiness::Held { .. } => false,
        AccountReadiness::Limited { resets_at_secs, .. } => {
            resets_at_secs.is_some_and(|reset| reset <= now_secs)
                && acc.usage.as_ref().is_none_or(windows_ok)
        }
        AccountReadiness::SignedOut | AccountReadiness::Ready => {
            acc.usage.as_ref().is_none_or(windows_ok)
        }
    }
}

fn earliest_future_reset(acc: &AccountRecord, now_secs: u64) -> Option<u64> {
    let mut best: Option<u64> = None;
    if let AccountReadiness::Limited {
        resets_at_secs: Some(reset),
        ..
    } = &acc.readiness
        && *reset > now_secs
    {
        best = Some(*reset);
    }
    if let Some(usage) = &acc.usage {
        for window in [usage.five_hour.as_ref(), usage.weekly.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(reset) = window.resets_at_secs
                && reset > now_secs
            {
                best = Some(best.map_or(reset, |cur| cur.min(reset)));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::{LeaseToken, ModelTier, QuotaWindow, SessionId, UsageSnapshot};

    fn agy_harness(
        id: &str,
        email: &str,
        state: ExclusiveSlotState,
        used_pct: u8,
        earned_reset: bool,
        resets_at: Option<u64>,
    ) -> AccountRecord {
        let mut record = AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Antigravity,
            host_id: Some(HostId("mac".into())),
            pinned_host: Some(HostId("mac".into())),
            config_dir: None,
            readiness: if used_pct >= 100 {
                AccountReadiness::Limited {
                    resets_at_secs: resets_at,
                    reason: "quota reached".into(),
                }
            } else {
                AccountReadiness::Ready
            },
            usage: Some(UsageSnapshot {
                observed_at_secs: 1_000,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::from_percent(used_pct),
                    resets_at_secs: resets_at,
                    window_secs: 18_000,
                }),
                weekly: None,
                groups: vec![],
                earned_reset_available: earned_reset,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };
        ExclusiveSlotMeta {
            state,
            email: Some(email.into()),
            browser_profile: Some(id.into()),
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut record);
        record
    }

    #[test]
    fn local_identity_never_uses_another_host_or_an_ambiguous_legacy_slot() {
        let provider = ProviderKind::Antigravity;
        let host = HostId("mac".into());
        let active = |rows: &[AccountRecord]| {
            active_slot_account(rows, provider, &host).map(|a| a.id.clone())
        };
        let a = agy_harness(
            "a",
            "one@example.com",
            ExclusiveSlotState::Active,
            0,
            false,
            None,
        );
        let mut remote = a.clone();
        remote.host_id = Some(HostId("other".into()));
        let mut pinned = a.clone();
        pinned.pinned_host = remote.host_id.clone();
        let mut different = a.clone();
        different.provider = ProviderKind::Claude;
        let mut accounts = vec![remote, pinned, different];
        assert_eq!(active(&accounts), None);
        assert!(match_slot_by_email(&accounts, provider, &host, "one@example.com").is_none());
        accounts.push(a.clone());
        assert_eq!(
            match_slot_by_email(&accounts, provider, &host, " ONE@EXAMPLE.COM "),
            Some(&a)
        );
        assert!(match_slot_by_email(&accounts, provider, &host, "  ").is_none());
        let mut first = a;
        first.facets.clear();
        assert_eq!(active(std::slice::from_ref(&first)), Some(first.id.clone()));
        let mut second = first.clone();
        second.id = AccountId("b".into());
        assert_eq!(active(&[first, second]), None);
    }

    #[test]
    fn a_switch_waits_for_the_local_slot_and_the_targets_reset() {
        use ExclusiveSlotState::*;
        use ProviderKind::Antigravity;
        use SlotSwitchPlan::*;
        let plan = |rows: &[AccountRecord], provider, now| {
            plan_slot_switch(
                rows,
                &[],
                &BTreeMap::new(),
                provider,
                &HostId("mac".into()),
                now,
                &[],
            )
        };
        let waiting = WaitForReset {
            earliest_reset_secs: None,
        };
        assert_eq!(plan(&[], ProviderKind::Claude, 1_000), NotExclusiveProvider);
        assert_eq!(plan(&[], Antigravity, 1_000), waiting);
        let mut a = agy_harness("a", "one@example.com", Active, 100, false, Some(2_000));
        let b = agy_harness("b", "two@example.com", Parked, 100, false, Some(1_500));
        let changing = agy_harness("c", "three@example.com", Switching, 0, false, None);
        assert_eq!(plan(&[a.clone(), changing], Antigravity, 1_000), waiting);
        a.readiness = AccountReadiness::Ready;
        let mut accounts = [a, b];
        assert_eq!(
            plan(&accounts, Antigravity, 1_499),
            WaitForReset {
                earliest_reset_secs: Some(1_500)
            }
        );
        assert!(
            matches!(plan(&accounts, Antigravity, 1_500), SwitchTo { to, .. } if to == accounts[1].id)
        );
        // An earned reset can clear a quota limit, never an operator's hold.
        accounts[0].usage.as_mut().unwrap().earned_reset_available = true;
        accounts[0].readiness = crate::ranking::hold_readiness("pause".into(), Some(1_600));
        assert!(
            matches!(plan(&accounts, Antigravity, 1_599), SwitchTo { to, .. } if to == accounts[1].id)
        );
        assert!(
            matches!(plan(&accounts, Antigravity, 1_600), KeepActive { account_id } if account_id == accounts[0].id)
        );
        accounts[0].readiness = AccountReadiness::SignedOut;
        accounts[1].readiness = AccountReadiness::Held {
            reason: "paused".into(),
        };
        assert!(matches!(
            plan(&accounts, Antigravity, 1_500),
            WaitForReset { .. }
        ));
        accounts[0].readiness = AccountReadiness::Ready;
        accounts[0].usage = None;
        assert!(matches!(
            plan(&accounts, Antigravity, 1_500),
            KeepActive { .. }
        ));
    }

    #[test]
    fn switches_when_active_exhausted_without_reset_and_slot_idle() {
        let a = agy_harness(
            "antigravity:one",
            "one@example.com",
            ExclusiveSlotState::Active,
            100,
            false,
            Some(9_000),
        );
        let b = agy_harness(
            "antigravity:two",
            "two@example.com",
            ExclusiveSlotState::Parked,
            0,
            false,
            None,
        );
        let plan = plan_slot_switch(
            &[a.clone(), b.clone()],
            &[],
            &BTreeMap::new(),
            ProviderKind::Antigravity,
            &HostId("mac".into()),
            1_000,
            &[],
        );
        assert_eq!(
            plan,
            SlotSwitchPlan::SwitchTo {
                from: Some(a.id),
                to: b.id,
                email: Some("two@example.com".into()),
                browser_profile: "antigravity:two".into(),
            }
        );
    }

    #[test]
    fn keeps_active_when_earned_reset_is_available() {
        let a = agy_harness(
            "antigravity:one",
            "one@example.com",
            ExclusiveSlotState::Active,
            100,
            true,
            Some(9_000),
        );
        let b = agy_harness(
            "antigravity:two",
            "two@example.com",
            ExclusiveSlotState::Parked,
            0,
            false,
            None,
        );
        let plan = plan_slot_switch(
            &[a.clone(), b],
            &[],
            &BTreeMap::new(),
            ProviderKind::Antigravity,
            &HostId("mac".into()),
            1_000,
            &[],
        );
        assert_eq!(plan, SlotSwitchPlan::KeepActive { account_id: a.id });
    }

    #[test]
    fn requires_drain_when_active_lease_holds_host_slot() {
        let a = agy_harness(
            "antigravity:one",
            "one@example.com",
            ExclusiveSlotState::Active,
            100,
            false,
            Some(9_000),
        );
        let b = agy_harness(
            "antigravity:two",
            "two@example.com",
            ExclusiveSlotState::Parked,
            0,
            false,
            None,
        );
        let lease = Lease {
            token: LeaseToken(1),
            session_id: SessionId("sess-1".into()),
            host_id: HostId("mac".into()),
            account_id: a.id.clone(),
            provider: ProviderKind::Antigravity,
            tier: ModelTier::Standard,
            acquired_at_secs: 900,
            expires_at_secs: 2_000,
        };
        let plan = plan_slot_switch(
            &[a.clone(), b.clone()],
            &[lease],
            &BTreeMap::new(),
            ProviderKind::Antigravity,
            &HostId("mac".into()),
            1_000,
            &[],
        );
        assert_eq!(
            plan,
            SlotSwitchPlan::DrainRequired {
                active_account_id: a.id,
                target_account_id: b.id,
                active_lease_count: 1,
            }
        );
    }

    proptest! {
        #[test]
        fn never_switches_into_held_or_excluded_harness(
            active_used in prop_oneof![Just(100u8), 0u8..100],
            parked_used in 0u8..=100,
            hold_parked in any::<bool>(),
            exclude_parked in any::<bool>(),
        ) {
            let a = agy_harness(
                "antigravity:one",
                "one@example.com",
                ExclusiveSlotState::Active,
                active_used,
                false,
                Some(9_000),
            );
            let mut b = agy_harness(
                "antigravity:two",
                "two@example.com",
                ExclusiveSlotState::Parked,
                parked_used,
                false,
                Some(8_000),
            );
            if hold_parked {
                b.readiness = AccountReadiness::Held { reason: "paused".into() };
            }
            let excluded = if exclude_parked { std::slice::from_ref(&b.id) } else { &[] };
            let plan = plan_slot_switch(
                &[a, b.clone()],
                &[],
                &BTreeMap::new(),
                ProviderKind::Antigravity,
                &HostId("mac".into()),
                1_000,
                excluded,
            );
            let switched_to_b = matches!(plan, SlotSwitchPlan::SwitchTo { ref to, .. } if *to == b.id);
            prop_assert_eq!(switched_to_b, active_used == 100 && parked_used < 100 && !hold_parked && !exclude_parked);
        }
    }
}
