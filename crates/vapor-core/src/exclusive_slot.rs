// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pure planner for host-exclusive login slot providers (such as Antigravity).
//!
//! Switching the shared sign-in requires draining its leases before signing out.
//! A private Antigravity profile has its own sign-in and stays out of that switch.

use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, ExclusiveSlotMeta, ExclusiveSlotState,
    HostId, Lease, ProviderConcurrency, ProviderKind,
};

use crate::ranking::rank_accounts;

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
    /// Wait for room or for the person to lift a hold.
    WaitForReset { earliest_reset_secs: Option<u64> },
}

/// Resolves which local enrolled harness currently owns `host_id`'s exclusive slot for `provider`.
#[must_use]
pub fn active_slot_account<'a>(
    accounts: &'a [AccountRecord],
    provider: ProviderKind,
    host_id: &HostId,
) -> Option<&'a AccountRecord> {
    active_member(
        accounts
            .iter()
            .filter(|acc| is_local_slot_member(acc, provider, host_id)),
    )
}

/// Resolve the shared owner among all local registrations of one client.
/// A missing slot is a legacy login. A malformed slot vetoes the reading.
pub fn active_member<'a>(
    local: impl Iterator<Item = &'a AccountRecord>,
) -> Option<&'a AccountRecord> {
    let mut legacy = None;
    let mut count = 0usize;
    let mut owner = None;
    for row in local.filter(|row| !row.has_agy_profile()) {
        count += 1;
        if !row.facets.contains_key(vapor_proto::EXCLUSIVE_SLOT_FACET) {
            legacy = Some(row);
            continue;
        }
        match ExclusiveSlotMeta::from_record(row)?.state {
            ExclusiveSlotState::Parked => {}
            ExclusiveSlotState::Active if owner.is_none() => owner = Some(row),
            ExclusiveSlotState::Active | ExclusiveSlotState::Switching => return None,
        }
    }
    owner.or(if count == 1 { legacy } else { None })
}

/// Plans whether `host_id`'s exclusive login slot for `provider` should stay put,
/// drain active sessions, switch to a parked harness, or wait for a reset.
#[must_use]
pub fn plan_slot_switch(
    accounts: &[AccountRecord],
    leases: &[Lease],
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
    let mut live = leases
        .iter()
        .filter(|lease| {
            lease.provider == provider
                && lease.expires_at_secs > now_secs
                && !accounts
                    .iter()
                    .any(|row| row.id == lease.account_id && row.has_agy_profile())
                && (lease.host_id == *host_id
                    || (lease.host_id.0 == "local"
                        && local.iter().any(|row| row.id == lease.account_id)))
        })
        .count() as u32;
    // Sessions stay on the registration they leased, even after it is
    // parked. Only use counters for leases missing from the snapshot.
    for row in local.iter().filter(|row| row.active_sessions > 0) {
        let known = leases
            .iter()
            .filter(|lease| lease.account_id == row.id)
            .count() as u32;
        live = live.saturating_add(row.active_sessions.saturating_sub(known));
    }
    plan_local_slot_switch(&local, live, now_secs, excluded)
}

/// Plan for one exclusive slot after the listener resolves local registrations
/// and counts live leases across all of them, including parked logins.
#[must_use]
pub fn plan_local_slot_switch(
    local: &[AccountRecord],
    active_count: u32,
    now_secs: u64,
    excluded: &[AccountId],
) -> SlotSwitchPlan {
    // Never plan another switch while a local harness on this slot is already transitioning.
    if local.iter().any(|acc| {
        ExclusiveSlotMeta::from_record(acc)
            .is_some_and(|meta| meta.state == ExclusiveSlotState::Switching)
    }) {
        return SlotSwitchPlan::WaitForReset {
            earliest_reset_secs: None,
        };
    }

    let active = active_member(local.iter());
    if let Some(current) = active
        && slot_on_hold(current, now_secs)
    {
        return SlotSwitchPlan::WaitForReset {
            earliest_reset_secs: crate::ranking::lifts_at(&current.readiness),
        };
    }
    if let Some(current) = active
        && can_keep_active(current, now_secs)
        && !excluded.contains(&current.id)
    {
        return SlotSwitchPlan::KeepActive {
            account_id: current.id.clone(),
        };
    }

    let active_id = active.map(|acc| acc.id.clone());
    let candidate = rank_accounts(local, now_secs)
        .into_iter()
        .filter(|acc| {
            active_id.as_ref() != Some(&acc.id)
                && !excluded.contains(&acc.id)
                && has_available_or_reset_quota(acc, now_secs)
        })
        .find_map(|acc| {
            let email = ExclusiveSlotMeta::from_record(acc)?.email?;
            let address = email.trim();
            (!address.is_empty()).then(|| (acc, address.to_ascii_lowercase()))
        });

    let Some((target, email)) = candidate else {
        let earliest_reset_secs = local
            .iter()
            .filter(|row| !row.has_agy_profile())
            .filter_map(|acc| earliest_future_reset(acc, now_secs))
            .min();
        return SlotSwitchPlan::WaitForReset {
            earliest_reset_secs,
        };
    };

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
        email: Some(email),
        browser_profile: ExclusiveSlotMeta::browser_profile_for(target),
    }
}

/// A person can sign in to a held login outside Vapor. Leave it signed
/// in without making it available for new sessions.
#[must_use]
pub fn slot_on_hold(account: &AccountRecord, now_secs: u64) -> bool {
    crate::ranking::operator_hold(&account.readiness)
        && crate::ranking::lifts_at(&account.readiness).is_none_or(|at| at > now_secs)
}

fn is_local_slot_member(acc: &AccountRecord, provider: ProviderKind, host_id: &HostId) -> bool {
    if acc.provider != provider || acc.has_agy_profile() {
        return false;
    }
    if let Some(origin) = &acc.host_id
        && origin != host_id
    {
        return false;
    }
    if let Some(pinned) = &acc.pinned_host
        && pinned != host_id
        && pinned.0 != "local"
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
        AccountReadiness::Limited { .. } => {
            has_available_or_reset_quota(acc, now_secs)
                || (earned_reset && !slot_on_hold(acc, now_secs))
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

    // [usage.actions]
    #[test]
    fn private_profiles_neither_own_nor_delay_the_shared_slot() {
        use ExclusiveSlotState::{Active, Parked};
        let host = HostId("mac".into());
        let provider = ProviderKind::Antigravity;
        let active = agy_harness("a", "a@example.com", Active, 100, false, Some(9_000));
        let other = agy_harness("b", "b@example.com", Parked, 0, false, None);
        let mut private = agy_harness("c", "c@example.com", Parked, 0, false, Some(1_100));
        private.config_dir = Some("/private/c".into());
        private.active_sessions = 2;
        let lease = Lease {
            token: LeaseToken(1),
            session_id: SessionId("session".into()),
            host_id: host.clone(),
            account_id: private.id.clone(),
            provider,
            tier: ModelTier::Standard,
            acquired_at_secs: 900,
            expires_at_secs: 2_000,
        };
        for marker in [
            serde_json::json!({"email":"c@example.com", "version":"1.6.7"}),
            serde_json::Value::Null,
        ] {
            private
                .facets
                .insert(vapor_proto::AGY_PROFILE.into(), marker);
            let rows = [active.clone(), private.clone(), other.clone()];
            assert_eq!(active_slot_account(&rows, provider, &host), Some(&active));
            assert_eq!(
                plan_slot_switch(
                    &rows,
                    std::slice::from_ref(&lease),
                    provider,
                    &host,
                    1_000,
                    &[]
                ),
                SlotSwitchPlan::SwitchTo {
                    from: Some(active.id.clone()),
                    to: other.id.clone(),
                    email: Some("b@example.com".into()),
                    browser_profile: "b".into(),
                }
            );
            assert_eq!(
                plan_local_slot_switch(&rows[..2], 0, 1_000, &[]),
                SlotSwitchPlan::WaitForReset {
                    earliest_reset_secs: Some(9_000)
                }
            );
        }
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
        assert_eq!(active(&[remote, pinned, different]), None);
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
            plan_slot_switch(rows, &[], provider, &HostId("mac".into()), now, &[])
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
        assert_eq!(
            plan(&accounts, Antigravity, 1_599),
            WaitForReset {
                earliest_reset_secs: Some(1_600)
            }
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

    #[test]
    fn an_outside_sign_in_leaves_sessions_on_the_parked_login() {
        use ExclusiveSlotState::*;
        let mut rows = [
            agy_harness("a", "one@example.com", Parked, 0, false, None),
            agy_harness("b", "two@example.com", Active, 100, false, Some(9_000)),
        ];
        rows[0].pinned_host = Some(HostId("local".into()));
        rows[0].active_sessions = 1;
        rows[1].active_sessions = 1;
        let host = HostId("mac".into());
        let plan = |leases: &[Lease]| {
            plan_slot_switch(&rows, leases, ProviderKind::Antigravity, &host, 1_000, &[])
        };
        // A snapshot without lease details can still show the host is busy.
        assert!(matches!(
            plan(&[]),
            SlotSwitchPlan::DrainRequired {
                active_lease_count: 2,
                ..
            }
        ));
        let mut leases = [0usize, 1].map(|i| Lease {
            token: LeaseToken(i as u64 + 1),
            session_id: SessionId(format!("session-{i}")),
            host_id: host.clone(),
            account_id: rows[i].id.clone(),
            provider: ProviderKind::Antigravity,
            tier: ModelTier::Standard,
            acquired_at_secs: 900,
            expires_at_secs: 2_000,
        });
        leases[0].host_id = HostId("local".into());
        for known in [&leases[..1], &leases[..]] {
            assert!(matches!(
                plan(known),
                SlotSwitchPlan::DrainRequired {
                    active_lease_count: 2,
                    ..
                }
            ));
        }
        // Counters include expired leases until the next sweep.
        leases[0].expires_at_secs = 1_000;
        leases[1].host_id = HostId("elsewhere".into());
        assert!(matches!(plan(&leases), SlotSwitchPlan::SwitchTo { .. }));
    }

    #[test]
    fn a_display_address_cannot_make_a_parked_login_a_target() {
        let mut row = agy_harness("a", "", ExclusiveSlotState::Parked, 0, false, None);
        row.facets.insert(
            vapor_proto::NATIVE_LOGIN.into(),
            serde_json::json!({"email":"alex@example.com"}),
        );
        assert!(matches!(
            plan_local_slot_switch(&[row], 0, 1_000, &[]),
            SlotSwitchPlan::WaitForReset { .. }
        ));
    }

    #[test]
    fn switches_when_expired_limit_leaves_full_meter_without_earned_reset() {
        let mut a = agy_harness(
            "antigravity:one",
            "one@example.com",
            ExclusiveSlotState::Active,
            100,
            false,
            Some(2_000),
        );
        let b = agy_harness(
            "antigravity:two",
            "two@example.com",
            ExclusiveSlotState::Parked,
            0,
            false,
            None,
        );
        for readiness in [
            crate::ranking::hold_readiness("pause".into(), Some(1_600)),
            AccountReadiness::Limited {
                resets_at_secs: Some(1_600),
                reason: crate::ranking::LIMIT_SEEN.into(),
            },
        ] {
            a.readiness = readiness;
            let plan = plan_slot_switch(
                &[a.clone(), b.clone()],
                &[],
                ProviderKind::Antigravity,
                &HostId("mac".into()),
                1_600,
                &[],
            );
            assert_eq!(
                plan,
                SlotSwitchPlan::SwitchTo {
                    from: Some(a.id.clone()),
                    to: b.id.clone(),
                    email: Some("two@example.com".into()),
                    browser_profile: "antigravity:two".into(),
                }
            );
        }
        // Once the meter window also resets, the expired limit keeps the active login.
        assert_eq!(
            plan_slot_switch(
                &[a.clone(), b],
                &[],
                ProviderKind::Antigravity,
                &HostId("mac".into()),
                2_000,
                &[],
            ),
            SlotSwitchPlan::KeepActive { account_id: a.id }
        );
    }

    #[test]
    fn active_slot_account_rejects_duplicate_active_switching_and_malformed_facet() {
        let host = HostId("mac".into());
        let active = |rows: &[AccountRecord]| {
            active_slot_account(rows, ProviderKind::Antigravity, &host).map(|a| a.id.clone())
        };
        let a = agy_harness(
            "a",
            "one@example.com",
            ExclusiveSlotState::Active,
            0,
            false,
            None,
        );
        let b_active = agy_harness(
            "b",
            "two@example.com",
            ExclusiveSlotState::Active,
            0,
            false,
            None,
        );
        let b_switching = agy_harness(
            "b",
            "two@example.com",
            ExclusiveSlotState::Switching,
            0,
            false,
            None,
        );
        let b_parked = agy_harness(
            "b",
            "two@example.com",
            ExclusiveSlotState::Parked,
            0,
            false,
            None,
        );
        let mut legacy = a.clone();
        legacy.id = AccountId("antigravity:local".into());
        legacy.facets.clear();

        // Duplicate Active or Active beside Switching has no unambiguous owner.
        assert_eq!(active(&[a.clone(), b_active]), None);
        assert_eq!(active(&[a.clone(), b_switching]), None);

        // Sole record with malformed slot facet must not fall back to legacy ownership.
        let mut malformed = legacy.clone();
        malformed.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!("not-an-object"),
        );
        assert_eq!(active(&[malformed]), None);

        // Named Active wins over legacy alias in either order; Parked beside legacy has no owner.
        assert_eq!(active(&[legacy.clone(), a.clone()]), Some(a.id.clone()));
        assert_eq!(active(&[a, legacy.clone()]), Some(AccountId("a".into())));
        assert_eq!(active(&[legacy, b_parked]), None);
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
