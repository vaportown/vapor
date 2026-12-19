// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure in-memory `PoolLedger` managing accounts and monotonic-token leases.

use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, Lease, LeaseToken, ModelTier,
    PoolSnapshot, UsageSnapshot,
};

use crate::contracts::RoutingPolicy;
use crate::ranking::{
    LIMIT_SEEN, METER_LIMIT, account_limit, account_limit_until, can_use_frontier,
    is_account_eligible, lifts_at, select_cross_provider_tier, timed_hold,
};

const TEMPORARY_READINESS: &str = "vapor.temporary_readiness";

#[derive(Serialize, Deserialize)]
struct TemporaryReadiness {
    provider: AccountReadiness,
    limit_until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit_noted_at: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    meter_derived: bool,
}

impl TemporaryReadiness {
    fn current(account: &AccountRecord) -> Option<Self> {
        let until = lifts_at(&account.readiness)?;
        let is_meter = matches!(
            &account.readiness,
            AccountReadiness::Limited { reason, .. } if reason == METER_LIMIT
        );
        Some(
            account
                .facets
                .get(TEMPORARY_READINESS)
                .and_then(|value| Self::deserialize(value).ok())
                .unwrap_or_else(|| Self {
                    provider: AccountReadiness::Ready,
                    limit_until: (!timed_hold(&account.readiness)).then_some(until),
                    limit_noted_at: None,
                    meter_derived: is_meter,
                }),
        )
    }

    fn remember(&self, account: &mut AccountRecord) {
        account.facets.insert(
            TEMPORARY_READINESS.into(),
            serde_json::to_value(self).expect("serialize temporary readiness"),
        );
    }
}

/// Provider readiness underneath a temporary restriction. Routing uses the visible restriction.
pub fn provider_readiness(account: &AccountRecord) -> Cow<'_, AccountReadiness> {
    TemporaryReadiness::current(account).map_or_else(
        || Cow::Borrowed(&account.readiness),
        |saved| Cow::Owned(saved.provider),
    )
}

/// The login is limited until both the session cooldown and the full
/// meter expire. A temporary operator hold can hide either one.
pub fn account_quota_deadline(account: &AccountRecord, now_secs: u64) -> Option<u64> {
    TemporaryReadiness::current(account)
        .and_then(|saved| saved.limit_until)
        .filter(|until| *until > now_secs)
        .max(account_limit_until(account, now_secs))
}

/// When an active session-observed limit (`LIMIT_SEEN`, possibly underneath a timed hold)
/// was noted: `Some(Some(ts))` when recorded, or `Some(None)` for a legacy record
/// without a `limit_noted_at` timestamp. Returns `None` when no unexpired session limit
/// is active.
pub fn session_limit_noted_at(account: &AccountRecord, now_secs: u64) -> Option<Option<u64>> {
    let saved = TemporaryReadiness::current(account)?;
    (!saved.meter_derived && saved.limit_until.is_some_and(|until| until > now_secs))
        .then_some(saved.limit_noted_at)
}

#[cfg(test)]
fn quota_readiness(until: u64) -> AccountReadiness {
    quota_readiness_for(until, false)
}

fn quota_readiness_for(until: u64, meter_derived: bool) -> AccountReadiness {
    AccountReadiness::Limited {
        resets_at_secs: Some(until),
        reason: if meter_derived {
            METER_LIMIT
        } else {
            LIMIT_SEEN
        }
        .into(),
    }
}

fn readiness_at(account: &mut AccountRecord, now_secs: u64) -> bool {
    if !lifts_at(&account.readiness).is_some_and(|at| at <= now_secs) {
        return false;
    }
    let saved = TemporaryReadiness::current(account).expect("timed readiness has a deadline");
    if let Some(until) = saved.limit_until.filter(|until| *until > now_secs) {
        account.readiness = quota_readiness_for(until, saved.meter_derived);
        saved.remember(account);
    } else {
        account.readiness = saved.provider;
        account.facets.remove(TEMPORARY_READINESS);
    }
    true
}

/// Error returned when removing an account from [`PoolLedger`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveAccountError {
    /// No account with the requested ID exists in the ledger.
    NotFound,
    /// Account still holds active sessions and `force` was `false`.
    ActiveSessions(u32),
}

/// Resolve an exclusive login from all enrollments before ranking. A host
/// that checked the physical slot can accept its owner's local pin aliases.
pub enum SlotAdmission {
    /// Callers without an installation identity keep ordinary host pin checks.
    ByPin,
    Unavailable,
    Owner(AccountId),
}

impl SlotAdmission {
    /// A meter refresh can lift a limit, but cannot grant a different host's login.
    pub fn eligible(&self, acc: &AccountRecord, req: &AcquireLeaseRequest, now_secs: u64) -> bool {
        let host = match (self, acc.provider) {
            (SlotAdmission::Unavailable, vapor_proto::ProviderKind::Antigravity) => return false,
            (SlotAdmission::Owner(owner), vapor_proto::ProviderKind::Antigravity) => {
                if owner != &acc.id {
                    return false;
                }
                acc.pinned_host.as_ref().unwrap_or(&req.host_id)
            }
            _ => &req.host_id,
        };
        is_account_eligible(
            acc,
            host,
            &req.exclude_accounts,
            req.has_queued_images,
            now_secs,
        )
    }
}

/// Optional inputs to the same selection passes used by the standalone pool.
pub struct LeaseSelection<'a> {
    pub slot: &'a SlotAdmission,
    pub preferred_account: Option<&'a AccountId>,
    pub health: &'a BTreeMap<AccountId, vapor_proto::HarnessHealthSummary>,
    pub strategy: vapor_proto::DrainStrategy,
    pub pressure: vapor_proto::FuelPressureBand,
}

impl Default for LeaseSelection<'_> {
    fn default() -> Self {
        static EMPTY: BTreeMap<AccountId, vapor_proto::HarnessHealthSummary> = BTreeMap::new();
        Self {
            slot: &SlotAdmission::ByPin,
            preferred_account: None,
            health: &EMPTY,
            strategy: vapor_proto::DrainStrategy::Spread,
            pressure: vapor_proto::FuelPressureBand::Abundant,
        }
    }
}

/// Pure in-memory ledger of pooled accounts and active leases with monotonic `LeaseToken` fencing.
#[derive(Debug, Clone)]
pub struct PoolLedger {
    leases: BTreeMap<LeaseToken, Lease>,
    next_token: u64,
    accounts: BTreeMap<AccountId, (u64, AccountRecord)>,
    last_account_edit: u64,
}

impl Default for PoolLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl PoolLedger {
    /// Creates an empty ledger whose first issued token will be `LeaseToken(1)`.
    pub fn new() -> Self {
        Self {
            accounts: BTreeMap::new(),
            last_account_edit: 0,
            leases: BTreeMap::new(),
            next_token: 1,
        }
    }

    /// Inserts or updates an account record while preserving exact live lease counts.
    pub fn upsert_account(&mut self, mut account: AccountRecord) {
        if lifts_at(&account.readiness).is_none() {
            account.facets.remove(TEMPORARY_READINESS);
        } else if let Some(prior) = self.get_account(&account.id)
            && prior.readiness == account.readiness
            && let Some(restriction) = prior.facets.get(TEMPORARY_READINESS)
        {
            account
                .facets
                .insert(TEMPORARY_READINESS.into(), restriction.clone());
        }
        let (active, frontier) = self.count_leases_for_account(&account.id);
        account.active_sessions = active;
        account.active_frontier_sessions = frontier;
        self.last_account_edit += 1;
        self.accounts
            .insert(account.id.clone(), (self.last_account_edit, account));
    }

    /// Restores unexpired leases (e.g. from persisted `pool.json`), advances `next_token`
    /// past all restored fencing tokens, and recomputes account active session counts.
    pub fn restore_leases(&mut self, leases: Vec<Lease>, now_secs: u64) {
        for lease in leases {
            // Even expired/removed records fence every token previously observed.
            self.next_token = self.next_token.max(lease.token.0.saturating_add(1));
            if lease.expires_at_secs <= now_secs {
                continue;
            }
            if lease.token.0 == 0
                || lease.token.0 == u64::MAX
                || !self
                    .get_account(&lease.account_id)
                    .is_some_and(|account| account.provider == lease.provider)
            {
                continue;
            }
            self.leases.entry(lease.token).or_insert(lease);
        }

        // Recount the final map once. It includes live leases from earlier batches
        // and only the first accepted record for each fencing token.
        for (_, account) in self.accounts.values_mut() {
            account.active_sessions = 0;
            account.active_frontier_sessions = 0;
        }
        for lease in self.leases.values() {
            if let Some((_, account)) = self.accounts.get_mut(&lease.account_id) {
                count_session(account, lease.tier);
            }
        }
    }

    /// Restores the durable fencing watermark even when no active leases remain.
    pub fn restore_token_watermark(&mut self, watermark: u64) {
        self.next_token = self.next_token.max(watermark.saturating_add(1));
    }

    /// Insert-only import of discovered accounts.
    ///
    /// Skips any account whose `id` OR normalized `config_dir` is already present in the ledger,
    /// ensuring existing `usage`, `label`, and `Held`/`Limited` state are never clobbered.
    pub fn import_accounts(
        &mut self,
        discovered: Vec<AccountRecord>,
    ) -> (Vec<AccountRecord>, Vec<AccountId>) {
        let mut existing_dirs: BTreeSet<String> = self
            .accounts()
            .filter_map(|acc| acc.config_dir.as_deref().map(normalize_config_dir))
            .collect();

        let mut imported = Vec::new();
        let mut skipped = Vec::new();

        for acc in discovered {
            let norm_dir = acc.config_dir.as_deref().map(normalize_config_dir);
            let dir_exists = norm_dir
                .as_ref()
                .is_some_and(|dir| existing_dirs.contains(dir));
            if self.accounts.contains_key(&acc.id) || dir_exists {
                skipped.push(acc.id);
                continue;
            }
            if let Some(dir) = norm_dir {
                existing_dirs.insert(dir);
            }
            let id = acc.id.clone();
            self.upsert_account(acc);
            if let Some(stored) = self.get_account(&id).cloned() {
                imported.push(stored);
            }
        }

        (imported, skipped)
    }

    /// Sets readiness without touching usage, the label, or active lease counts.
    pub fn set_account_readiness(
        &mut self,
        id: &AccountId,
        readiness: AccountReadiness,
    ) -> Option<AccountRecord> {
        let (revision, acc) = self.accounts.get_mut(id)?;
        self.last_account_edit += 1;
        *revision = self.last_account_edit;
        if timed_hold(&readiness) {
            let saved = TemporaryReadiness::current(acc).unwrap_or_else(|| TemporaryReadiness {
                provider: match &acc.readiness {
                    AccountReadiness::Held { .. } => AccountReadiness::Ready,
                    other => other.clone(),
                },
                limit_until: None,
                limit_noted_at: None,
                meter_derived: false,
            });
            saved.remember(acc);
        } else {
            acc.facets.remove(TEMPORARY_READINESS);
        }
        acc.readiness = readiness;
        Some(acc.clone())
    }

    /// Records a provider observation while leaving any temporary restriction in effect.
    pub fn observe_account_readiness(
        &mut self,
        id: &AccountId,
        readiness: AccountReadiness,
    ) -> Option<AccountRecord> {
        let (revision, account) = self.accounts.get_mut(id)?;
        if let Some(mut saved) = TemporaryReadiness::current(account) {
            self.last_account_edit += 1;
            *revision = self.last_account_edit;
            saved.provider = readiness;
            saved.remember(account);
            Some(account.clone())
        } else {
            self.set_account_readiness(id, readiness)
        }
    }

    /// Cools a routed harness while keeping any operator hold in effect.
    pub fn note_account_limit(
        &mut self,
        id: &AccountId,
        until: u64,
        now_secs: u64,
    ) -> Option<AccountRecord> {
        let (revision, account) = self.accounts.get_mut(id)?;
        let mut saved =
            TemporaryReadiness::current(account).unwrap_or_else(|| TemporaryReadiness {
                provider: account.readiness.clone(),
                limit_until: None,
                limit_noted_at: None,
                meter_derived: false,
            });
        // A second Antigravity session can reach a limit during a probe.
        // Its refusal starts a new observation and invalidates that probe,
        // even when the previous cooldown has a later deadline.
        let later_refusal = account.provider == vapor_proto::ProviderKind::Antigravity
            && saved.limit_noted_at.is_some_and(|noted| now_secs > noted);
        if saved.provider != AccountReadiness::Ready
            || (!saved.meter_derived
                && !later_refusal
                && saved.limit_until.is_some_and(|at| at > now_secs))
        {
            return None;
        }
        let until = saved
            .limit_until
            .filter(|_| saved.meter_derived || later_refusal)
            .map_or(until, |prior| prior.max(until));
        if !timed_hold(&account.readiness) {
            account.readiness = quota_readiness_for(until, false);
        }
        self.last_account_edit += 1;
        *revision = self.last_account_edit;
        saved.limit_until = Some(until);
        saved.limit_noted_at = Some(now_secs);
        saved.meter_derived = false;
        saved.remember(account);
        Some(account.clone())
    }

    /// Lifts the operator hold, leaving a reported quota limit in place until its reset.
    pub fn release_account_hold(
        &mut self,
        id: &AccountId,
        readiness: AccountReadiness,
        now_secs: u64,
    ) -> Option<AccountRecord> {
        let (revision, account) = self.accounts.get_mut(id)?;
        if let Some(mut saved) = TemporaryReadiness::current(account)
            && let Some(until) = saved.limit_until.filter(|at| *at > now_secs)
        {
            saved.provider = readiness;
            account.readiness = quota_readiness_for(until, saved.meter_derived);
            saved.remember(account);
            self.last_account_edit += 1;
            *revision = self.last_account_edit;
            Some(account.clone())
        } else {
            self.set_account_readiness(id, readiness)
        }
    }

    /// Clears a confirmed quota reset and leaves any operator hold in place.
    pub fn confirm_account_quota_reset(&mut self, id: &AccountId) -> Option<AccountRecord> {
        let (revision, account) = self.accounts.get_mut(id)?;
        let mut saved = TemporaryReadiness::current(account)?;
        saved.limit_until.take()?;
        saved.limit_noted_at = None;
        saved.meter_derived = false;
        if timed_hold(&account.readiness) {
            saved.remember(account);
        } else {
            account.readiness = saved.provider;
            account.facets.remove(TEMPORARY_READINESS);
        }
        self.last_account_edit += 1;
        *revision = self.last_account_edit;
        Some(account.clone())
    }

    /// Synchronizes an account's visible readiness with its meter readings without
    /// overwriting operator holds, sign-outs, or unexpired session limits.
    pub fn sync_meter_readiness(&mut self, account_id: &AccountId, now_secs: u64) -> bool {
        let Some((revision, account)) = self.accounts.get_mut(account_id) else {
            return false;
        };
        let expired = readiness_at(account, now_secs);
        if expired {
            self.last_account_edit += 1;
            *revision = self.last_account_edit;
        }
        if let Some(until) = account_limit_until(account, now_secs) {
            let observed = account.usage.as_ref().map(|u| u.observed_at_secs);
            if account.readiness == AccountReadiness::Ready {
                account.readiness = quota_readiness_for(until, true);
                TemporaryReadiness {
                    provider: AccountReadiness::Ready,
                    limit_until: Some(until),
                    limit_noted_at: observed,
                    meter_derived: true,
                }
                .remember(account);
                if !expired {
                    self.last_account_edit += 1;
                    *revision = self.last_account_edit;
                }
                return true;
            }
            if let Some(mut saved) = TemporaryReadiness::current(account)
                && (saved.meter_derived || saved.limit_until.is_none())
                && saved.limit_until != Some(until)
            {
                // Keep the operator's deadline visible even when the first
                // full reading arrives during a pause.
                if !timed_hold(&account.readiness) {
                    account.readiness = quota_readiness_for(until, true);
                }
                saved.meter_derived = true;
                saved.limit_until = Some(until);
                saved.limit_noted_at = observed.or(saved.limit_noted_at);
                saved.remember(account);
                if !expired {
                    self.last_account_edit += 1;
                    *revision = self.last_account_edit;
                }
                return true;
            }
            return expired;
        }

        let Some(mut saved) = TemporaryReadiness::current(account) else {
            return expired;
        };
        let Some(until) = saved.limit_until else {
            return expired;
        };
        let meter_cleared = saved.meter_derived && account.usage.is_none();
        let fresh_clear = saved.meter_derived
            && account.usage.as_ref().is_some_and(|usage| {
                !account_limit(account, now_secs)
                    && saved
                        .limit_noted_at
                        .is_none_or(|noted| usage.observed_at_secs >= noted)
            });
        if until <= now_secs || meter_cleared || fresh_clear {
            saved.limit_until = None;
            saved.limit_noted_at = None;
            saved.meter_derived = false;
            if timed_hold(&account.readiness) {
                saved.remember(account);
            } else {
                account.readiness = saved.provider;
                account.facets.remove(TEMPORARY_READINESS);
            }
            if !expired {
                self.last_account_edit += 1;
                *revision = self.last_account_edit;
            }
            return true;
        }
        expired
    }

    /// Returns harnesses whose limit seen in a session, or whose hold until a time, has
    /// reached its reset, with their underlying readiness restored.
    pub fn expire_limits(&mut self, now_secs: u64) -> Vec<AccountRecord> {
        let mut expired = Vec::new();
        for (revision, account) in self.accounts.values_mut() {
            if readiness_at(account, now_secs) {
                self.last_account_edit += 1;
                *revision = self.last_account_edit;
                expired.push(account.clone());
            }
        }
        expired
    }

    /// Updates ONLY `account.usage` for an existing account without clobbering `readiness`,
    /// `label`, or resurrecting a removed account.
    pub fn update_account_usage(
        &mut self,
        id: &AccountId,
        usage: UsageSnapshot,
    ) -> Option<AccountRecord> {
        let (_, acc) = self.accounts.get_mut(id)?;
        acc.usage = Some(usage);
        Some(acc.clone())
    }

    /// Clears an enrollment's last meter and any active reset offer after an identity change.
    pub fn clear_account_usage(&mut self, id: &AccountId) -> Option<AccountRecord> {
        let (_, row) = self.accounts.get_mut(id)?;
        row.usage = None;
        Some(row.clone())
    }

    /// Removes an account from the ledger.
    ///
    /// - Returns `Err(RemoveAccountError::NotFound)` if `id` does not exist.
    /// - Returns `Err(RemoveAccountError::ActiveSessions(n))` if `active_sessions > 0` and `!force`.
    /// - Otherwise revokes any active leases for `id`, removes the account, and returns the
    ///   revoked leases.
    pub fn remove_account(
        &mut self,
        id: &AccountId,
        force: bool,
    ) -> Result<Vec<Lease>, RemoveAccountError> {
        if !self.accounts.contains_key(id) {
            return Err(RemoveAccountError::NotFound);
        }
        let (active, _) = self.count_leases_for_account(id);
        if active > 0 && !force {
            return Err(RemoveAccountError::ActiveSessions(active));
        }

        let tokens_to_revoke: Vec<LeaseToken> = self
            .leases
            .iter()
            .filter_map(|(&token, lease)| (&lease.account_id == id).then_some(token))
            .collect();
        let mut revoked = Vec::with_capacity(tokens_to_revoke.len());
        for token in tokens_to_revoke {
            if let Some(lease) = self.release(token) {
                revoked.push(lease);
            }
        }
        self.accounts.remove(id);
        Ok(revoked)
    }

    /// Returns a reference to an account by ID.
    pub fn get_account(&self, id: &AccountId) -> Option<&AccountRecord> {
        self.accounts.get(id).map(|(_, row)| row)
    }

    /// Fences observations across edits, repeated holds, and removal/re-enrollment.
    /// Usage samples and lease counts do not invalidate an enrollment.
    pub fn account_revision(&self, id: &AccountId) -> Option<u64> {
        self.accounts.get(id).map(|(revision, _)| *revision)
    }

    /// Revisions for committing provider observations collected outside the ledger lock.
    pub fn account_revisions(&self) -> BTreeMap<AccountId, u64> {
        self.accounts
            .iter()
            .map(|(id, (revision, _))| (id.clone(), *revision))
            .collect()
    }

    /// Returns a reference to a live lease by fencing token.
    pub fn get_lease(&self, token: LeaseToken) -> Option<&Lease> {
        self.leases.get(&token)
    }

    /// Returns an iterator over all enrolled accounts in deterministic `AccountId` order.
    pub fn accounts(&self) -> impl Iterator<Item = &AccountRecord> {
        self.accounts.values().map(|(_, row)| row)
    }

    /// Returns an iterator over all live leases in deterministic `LeaseToken` order.
    pub fn leases(&self) -> impl Iterator<Item = &Lease> {
        self.leases.values()
    }

    /// Acquires a lease for the best-ranked eligible account matching `req` and `policy`.
    pub fn acquire(
        &mut self,
        req: &AcquireLeaseRequest,
        now_secs: u64,
        policy: &RoutingPolicy,
    ) -> Option<Lease> {
        self.acquire_with_preferred(req, now_secs, policy, None)
    }

    /// Prioritizes a plugin suggestion within the existing provider/tier passes.
    /// Eligibility, host pins, exclusions, image support and frontier limits still apply.
    pub fn acquire_with_preferred(
        &mut self,
        req: &AcquireLeaseRequest,
        now_secs: u64,
        policy: &RoutingPolicy,
        preferred_account: Option<&AccountId>,
    ) -> Option<Lease> {
        self.acquire_with_selection(
            req,
            now_secs,
            policy,
            LeaseSelection {
                preferred_account,
                ..Default::default()
            },
        )
    }

    /// Acquires a lease using health-aware ranking, drain strategy, and pool fuel pressure.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_with_governor(
        &mut self,
        req: &AcquireLeaseRequest,
        now_secs: u64,
        policy: &RoutingPolicy,
        preferred_account: Option<&AccountId>,
        health: &BTreeMap<AccountId, vapor_proto::HarnessHealthSummary>,
        strategy: vapor_proto::DrainStrategy,
        pressure: vapor_proto::FuelPressureBand,
    ) -> Option<Lease> {
        self.acquire_with_selection(
            req,
            now_secs,
            policy,
            LeaseSelection {
                preferred_account,
                health,
                strategy,
                pressure,
                slot: &SlotAdmission::ByPin,
            },
        )
    }

    /// Apply the slot decision to each pass, including a plugin preference.
    /// Keep the request and stored records unchanged for renewal and recovery.
    pub fn acquire_with_selection(
        &mut self,
        req: &AcquireLeaseRequest,
        now_secs: u64,
        policy: &RoutingPolicy,
        selection: LeaseSelection<'_>,
    ) -> Option<Lease> {
        if self.accounts.is_empty() {
            return None;
        }
        let LeaseSelection {
            preferred_account,
            health,
            strategy,
            pressure,
            slot,
        } = selection;
        let allow_model_fallback = policy.allow_model_fallback && req.allow_model_fallback;
        let allow_cross_provider = policy.allow_cross_provider && req.allow_cross_provider;

        self.expire_limits(now_secs);
        let effective_tier = if allow_model_fallback {
            crate::fuel_governor::modulate_model_tier(req.tier, pressure)
        } else {
            req.tier
        };
        // spec[impl routing.router.single]
        // The first possible pass wins. A preference breaks ties within one
        // pass. Use the same keys as the public rankers for the final tie.
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum Pass {
            Requested,
            LowerTier,
            CrossProvider,
        }
        let candidates = self
            .accounts()
            .filter(|acc| slot.eligible(acc, req, now_secs))
            .filter_map(|acc| {
                let (pass, tier) = if acc.provider == req.provider {
                    if effective_tier != ModelTier::Frontier || can_use_frontier(acc, policy) {
                        (Pass::Requested, effective_tier)
                    } else if allow_model_fallback {
                        (Pass::LowerTier, ModelTier::Standard)
                    } else {
                        return None;
                    }
                } else if allow_cross_provider {
                    let tier = select_cross_provider_tier(acc, effective_tier, policy);
                    let tier = if allow_model_fallback {
                        crate::fuel_governor::modulate_model_tier(tier, pressure)
                    } else {
                        tier
                    };
                    (Pass::CrossProvider, tier)
                } else {
                    return None;
                };
                Some(((pass, preferred_account != Some(&acc.id)), acc, tier))
            });
        let (_, chosen, tier) = if health.is_empty()
            && strategy == vapor_proto::DrainStrategy::Spread
        {
            candidates.min_by_key(|(priority, acc, _)| {
                (*priority, crate::ranking::rank_key(acc, now_secs))
            })
        } else {
            candidates.min_by_key(|(priority, acc, _)| {
                (
                    *priority,
                    crate::health::health_rank_key(acc, health.get(&acc.id), strategy, now_secs),
                )
            })
        }?;
        let (account_id, provider) = (chosen.id.clone(), chosen.provider);

        let token = LeaseToken(self.next_token);
        self.next_token = self.next_token.checked_add(1)?;

        let lease = Lease {
            token,
            session_id: req.session_id.clone(),
            host_id: req.host_id.clone(),
            account_id: account_id.clone(),
            provider,
            tier,
            acquired_at_secs: now_secs,
            expires_at_secs: now_secs.saturating_add(req.ttl_secs),
        };

        self.leases.insert(token, lease.clone());
        if let Some((_, acc)) = self.accounts.get_mut(&account_id) {
            count_session(acc, tier);
        }

        Some(lease)
    }

    /// Renews a live, non-expired lease until `now_secs + ttl_secs`.
    ///
    /// Returns `false` if the token is unknown or already expired (`expires_at_secs <= now_secs`).
    pub fn renew(&mut self, token: LeaseToken, now_secs: u64, ttl_secs: u64) -> bool {
        let Some(lease) = self.leases.get_mut(&token) else {
            return false;
        };
        if lease.expires_at_secs <= now_secs {
            return false;
        }
        lease.expires_at_secs = now_secs.saturating_add(ttl_secs);
        true
    }

    /// Releases a live lease by fencing token, decrementing the account's active counts.
    pub fn release(&mut self, token: LeaseToken) -> Option<Lease> {
        let lease = self.leases.remove(&token)?;
        if let Some((_, acc)) = self.accounts.get_mut(&lease.account_id) {
            acc.active_sessions = acc.active_sessions.saturating_sub(1);
            if lease.tier == ModelTier::Frontier {
                acc.active_frontier_sessions = acc.active_frontier_sessions.saturating_sub(1);
            }
        }
        Some(lease)
    }

    /// Expires and removes all leases with `expires_at_secs <= now_secs`.
    pub fn expire_stale(&mut self, now_secs: u64) -> Vec<Lease> {
        let stale_tokens: Vec<LeaseToken> = self
            .leases
            .iter()
            .filter_map(|(&token, lease)| (lease.expires_at_secs <= now_secs).then_some(token))
            .collect();

        let mut expired = Vec::with_capacity(stale_tokens.len());
        for token in stale_tokens {
            if let Some(lease) = self.release(token) {
                expired.push(lease);
            }
        }
        expired
    }

    /// Shows timed readiness at this instant without mutating observations or leases.
    pub fn accounts_at(&self, now_secs: u64) -> impl Iterator<Item = AccountRecord> {
        self.accounts().cloned().map(move |mut account| {
            readiness_at(&mut account, now_secs);
            account
        })
    }

    /// Captures a deterministic `PoolSnapshot` at `now_secs`.
    pub fn snapshot(&self, now_secs: u64) -> PoolSnapshot {
        PoolSnapshot {
            generated_at_secs: now_secs,
            accounts: self.accounts_at(now_secs).collect(),
            leases: self.leases.values().cloned().collect(),
            metadata: BTreeMap::from([(
                "lease_token_watermark".to_string(),
                self.next_token.saturating_sub(1).to_string(),
            )]),
        }
    }

    /// Checks all ledger accounting and fencing invariants.
    pub fn verify_invariants(&self) -> Result<(), String> {
        // Map keys are unique. Matching each token to its key also proves that
        // no (session, token) pair occurs twice.
        for (&token, lease) in &self.leases {
            if lease.token != token {
                return Err(format!(
                    "map key {:?} disagrees with lease.token {:?}",
                    token, lease.token
                ));
            }
            if token.0 >= self.next_token {
                return Err(format!(
                    "live token {} >= next_token {}",
                    token.0, self.next_token
                ));
            }
            if !self.accounts.contains_key(&lease.account_id) {
                return Err(format!(
                    "lease {} names missing account {}",
                    token.0, lease.account_id.0
                ));
            }
        }

        for (id, (_, acc)) in &self.accounts {
            if acc.active_frontier_sessions > acc.active_sessions {
                return Err(format!(
                    "account {} active_frontier_sessions={} > active_sessions={}",
                    id.0, acc.active_frontier_sessions, acc.active_sessions
                ));
            }
            let (active, frontier) = self.count_leases_for_account(id);
            if acc.active_sessions != active {
                return Err(format!(
                    "account {} active_sessions={} != live leases {}",
                    id.0, acc.active_sessions, active
                ));
            }
            if acc.active_frontier_sessions != frontier {
                return Err(format!(
                    "account {} active_frontier_sessions={} != live frontier leases {}",
                    id.0, acc.active_frontier_sessions, frontier
                ));
            }
        }

        Ok(())
    }

    fn count_leases_for_account(&self, account_id: &AccountId) -> (u32, u32) {
        let mut active = 0u32;
        let mut frontier = 0u32;
        for lease in self.leases.values() {
            if &lease.account_id == account_id {
                active = active.saturating_add(1);
                if lease.tier == ModelTier::Frontier {
                    frontier = frontier.saturating_add(1);
                }
            }
        }
        (active, frontier)
    }
}

fn count_session(account: &mut AccountRecord, tier: ModelTier) {
    account.active_sessions = account.active_sessions.saturating_add(1);
    if tier == ModelTier::Frontier {
        account.active_frontier_sessions = account.active_frontier_sessions.saturating_add(1);
    }
}

fn normalize_config_dir(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() && !raw.trim().is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::{AccountReadiness, HostId, ProviderKind, SessionId};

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

    #[test]
    fn full_harness_is_skipped_for_initial_and_fallback_leases_until_reset() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};

        for weekly in [false, true] {
            let mut ledger = PoolLedger::new();
            let mut exhausted = make_account("claude:full", ProviderKind::Claude);
            let window = QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(200),
                window_secs: if weekly { 604_800 } else { 18_000 },
            };
            exhausted.usage = Some(UsageSnapshot {
                observed_at_secs: 100,
                five_hour: (!weekly).then(|| window.clone()),
                weekly: weekly.then_some(window),
                groups: vec![],
                earned_reset_available: false,
            });
            ledger.upsert_account(exhausted);
            let policy = RoutingPolicy::default();

            let request = make_req("initial", ProviderKind::Claude, ModelTier::Standard);
            assert!(ledger.acquire(&request, 199, &policy).is_none());
            let request = make_req("fallback", ProviderKind::Codex, ModelTier::Standard);
            assert!(ledger.acquire(&request, 199, &policy).is_none());
            let lease = ledger.acquire(&request, 200, &policy).unwrap();
            assert_eq!(lease.account_id.0, "claude:full");
            ledger.verify_invariants().unwrap();
        }
    }

    #[test]
    fn antigravity_remains_eligible_while_any_quota_group_has_room() {
        use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

        let mut ledger = PoolLedger::new();
        let mut account = make_account("agy:local", ProviderKind::Antigravity);
        let full = QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(200),
            window_secs: 18_000,
        };
        let group = |name: &str, five_hour| QuotaGroup {
            name: name.into(),
            five_hour: Some(five_hour),
            weekly: None,
            models: vec![],
        };
        account.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: Some(full.clone()),
            groups: vec![
                group("third-party", full.clone()),
                group(
                    "gemini",
                    QuotaWindow {
                        used: BasisPoints::from_percent(20),
                        ..full.clone()
                    },
                ),
            ],
            ..UsageSnapshot::default()
        });
        ledger.upsert_account(account.clone());
        let request = make_req("initial", ProviderKind::Antigravity, ModelTier::Hydrogen);
        let policy = RoutingPolicy::default();
        assert!(ledger.acquire(&request, 199, &policy).is_some());

        account.usage.as_mut().unwrap().groups[1].five_hour = Some(full);
        ledger.upsert_account(account);
        assert!(ledger.acquire(&request, 199, &policy).is_none());
    }

    fn make_req(session: &str, provider: ProviderKind, tier: ModelTier) -> AcquireLeaseRequest {
        AcquireLeaseRequest {
            session_id: SessionId(session.to_string()),
            host_id: HostId("host-1".to_string()),
            provider,
            tier,
            exclude_accounts: vec![],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        }
    }

    #[test]
    fn releasing_a_pause_preserves_the_session_deadline_and_latest_sign_in_state() {
        let mut ledger = PoolLedger::default();
        let mut row = make_account("work", ProviderKind::Claude);
        let id = row.id.clone();
        row.readiness = crate::ranking::hold_readiness("maintenance".into(), None);
        ledger.upsert_account(row);
        let pause = crate::ranking::hold_readiness("maintenance".into(), Some(300));
        ledger.set_account_readiness(&id, pause).unwrap();
        let mut edited = ledger.note_account_limit(&id, 200, 100).unwrap();
        // An edit to the label need not know how the ledger stores a cooldown.
        edited.facets.clear();
        edited.label = "renamed".into();
        ledger.upsert_account(edited);
        let before = ledger.account_revisions();
        let released = ledger
            .release_account_hold(&id, AccountReadiness::SignedOut, 110)
            .unwrap();
        assert!(ledger.account_revisions()[&id] > before[&id]);
        assert_eq!(released.readiness, quota_readiness(200));
        assert_eq!(*provider_readiness(&released), AccountReadiness::SignedOut);
        assert_eq!(account_quota_deadline(&released, 199), Some(200));
        assert_eq!(account_quota_deadline(&released, 200), None);
        let expired = ledger.expire_limits(200);
        assert_eq!(expired[0].readiness, AccountReadiness::SignedOut);
        assert_eq!(
            *provider_readiness(&expired[0]),
            AccountReadiness::SignedOut
        );
        let signed_in = ledger
            .observe_account_readiness(&id, AccountReadiness::Ready)
            .unwrap();
        assert_eq!(signed_in.readiness, AccountReadiness::Ready);
    }

    #[test]
    fn clearing_a_revised_meter_lifts_only_its_own_limit() {
        let mut ledger = PoolLedger::new();
        let row = make_account("work", ProviderKind::Claude);
        let id = row.id.clone();
        assert!(!ledger.sync_meter_readiness(&id, 100));
        ledger.upsert_account(row);
        for (at, until) in [(100, 180), (110, 220)] {
            ledger
                .update_account_usage(
                    &id,
                    UsageSnapshot {
                        observed_at_secs: at,
                        weekly: Some(weekly(10_000, Some(until))),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(ledger.sync_meter_readiness(&id, at));
            let updated = ledger.get_account(&id).unwrap();
            assert_eq!(lifts_at(&updated.readiness), Some(until));
            assert_eq!(account_quota_deadline(updated, at), Some(until));
        }
        let pause = crate::ranking::hold_readiness("pause".into(), Some(300));
        ledger.set_account_readiness(&id, pause.clone()).unwrap();
        ledger.clear_account_usage(&id).unwrap();
        assert!(ledger.sync_meter_readiness(&id, 120));
        let held = ledger.get_account(&id).unwrap();
        assert_eq!(held.readiness, pause);
        assert_eq!(account_quota_deadline(held, 120), None);
        let rev = ledger.account_revision(&id);
        assert!(!ledger.sync_meter_readiness(&id, 121));
        assert_eq!(ledger.account_revision(&id), rev);
        let released = ledger
            .release_account_hold(&id, AccountReadiness::Ready, 122)
            .unwrap();
        assert_eq!(released.readiness, AccountReadiness::Ready);
    }

    #[test]
    fn an_expired_timed_hold_does_not_restore_a_signed_out_harness() {
        let mut ledger = PoolLedger::new();
        let mut account = make_account("claude:a", ProviderKind::Claude);
        account.readiness = AccountReadiness::SignedOut;
        let id = account.id.clone();
        ledger.upsert_account(account);
        ledger.set_account_readiness(
            &id,
            crate::ranking::hold_readiness("maintenance".into(), Some(120)),
        );
        assert!(crate::ranking::timed_hold(
            &ledger.get_account(&id).unwrap().readiness
        ));
        assert_eq!(
            ledger.snapshot(120).accounts[0].readiness,
            AccountReadiness::SignedOut
        );
        assert_eq!(
            ledger.expire_limits(120)[0].readiness,
            AccountReadiness::SignedOut
        );
        assert!(
            ledger
                .acquire(
                    &make_req("s", ProviderKind::Claude, ModelTier::Standard),
                    121,
                    &RoutingPolicy::default()
                )
                .is_none()
        );
    }

    #[test]
    fn observations_and_a_restart_preserve_both_readiness_and_the_timed_hold() {
        let mut ledger = PoolLedger::new();
        let account = make_account("claude:a", ProviderKind::Claude);
        let id = account.id.clone();
        ledger.upsert_account(account);
        ledger.set_account_readiness(
            &id,
            crate::ranking::hold_readiness("maintenance".into(), Some(120)),
        );
        let duplicate = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "Duplicate provider seat".into(),
        };
        ledger.observe_account_readiness(&id, duplicate.clone());

        let saved = serde_json::to_vec(&ledger.snapshot(100)).unwrap();
        let mut restarted = PoolLedger::new();
        for row in serde_json::from_slice::<PoolSnapshot>(&saved)
            .unwrap()
            .accounts
        {
            restarted.upsert_account(row);
        }
        assert_eq!(restarted.snapshot(120).accounts[0].readiness, duplicate);
        restarted.observe_account_readiness(&id, AccountReadiness::Ready);
        assert!(crate::ranking::timed_hold(
            &restarted.snapshot(119).accounts[0].readiness
        ));
        assert_eq!(
            restarted.expire_limits(120)[0].readiness,
            AccountReadiness::Ready
        );
    }

    #[test]
    fn a_quota_report_during_a_hold_and_a_sign_out_expire_independently() {
        let mut ledger = PoolLedger::new();
        let account = make_account("claude:a", ProviderKind::Claude);
        let id = account.id.clone();
        ledger.upsert_account(account);
        ledger.set_account_readiness(
            &id,
            crate::ranking::hold_readiness("maintenance".into(), Some(120)),
        );
        ledger.note_account_limit(&id, 150, 110).unwrap();
        assert!(timed_hold(&ledger.snapshot(119).accounts[0].readiness));
        assert_eq!(ledger.expire_limits(120)[0].readiness, quota_readiness(150));
        ledger.observe_account_readiness(&id, AccountReadiness::SignedOut);
        assert_eq!(
            ledger.snapshot(149).accounts[0].readiness,
            quota_readiness(150)
        );
        assert_eq!(
            ledger.expire_limits(150)[0].readiness,
            AccountReadiness::SignedOut
        );
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn a_new_antigravity_refusal_invalidates_a_probe_and_keeps_the_later_deadline() {
        let mut ledger = PoolLedger::new();
        let account = make_account("antigravity:local", ProviderKind::Antigravity);
        let id = account.id.clone();
        ledger.upsert_account(account);
        ledger.note_account_limit(&id, 500, 100).unwrap();
        let probing = ledger.account_revision(&id);
        assert!(ledger.note_account_limit(&id, 420, 100).is_none());
        assert_eq!(ledger.account_revision(&id), probing);
        let later = ledger.note_account_limit(&id, 400, 200).unwrap();
        assert_ne!(ledger.account_revision(&id), probing);
        assert_eq!(session_limit_noted_at(&later, 210), Some(Some(200)));
        assert_eq!(later.readiness, quota_readiness(500));
        assert!(ledger.note_account_limit(&id, 420, 150).is_none());
        let later = ledger.note_account_limit(&id, 600, 300).unwrap();
        assert_eq!(later.readiness, quota_readiness(600));
        assert_eq!(session_limit_noted_at(&later, 310), Some(Some(300)));
        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn an_earned_reset_leaves_the_operator_hold_in_place() {
        let mut ledger = PoolLedger::new();
        let account = make_account("codex:a", ProviderKind::Codex);
        let id = account.id.clone();
        ledger.upsert_account(account);
        ledger.set_account_readiness(
            &id,
            crate::ranking::hold_readiness("maintenance".into(), Some(120)),
        );
        ledger.note_account_limit(&id, 150, 110).unwrap();
        let restored = ledger.confirm_account_quota_reset(&id).unwrap();
        assert!(timed_hold(&restored.readiness));
        assert_eq!(
            ledger.expire_limits(120)[0].readiness,
            AccountReadiness::Ready
        );
    }

    #[test]
    fn snapshots_make_expired_holds_visible_to_route_selection() {
        let mut ledger = PoolLedger::new();
        let mut account = make_account("claude:a", ProviderKind::Claude);
        account.readiness = crate::ranking::hold_readiness("maintenance".into(), Some(120));
        ledger.upsert_account(account);
        let before = ledger.snapshot(119);
        assert_ne!(before.accounts[0].readiness, AccountReadiness::Ready);
        let after = ledger.snapshot(120);
        assert_eq!(after.accounts[0].readiness, AccountReadiness::Ready);
        assert_ne!(
            ledger
                .get_account(&AccountId("claude:a".into()))
                .unwrap()
                .readiness,
            AccountReadiness::Ready
        );
    }

    #[test]
    fn governor_keeps_exact_host_pins_when_reducing_the_tier() {
        let mut ledger = PoolLedger::new();
        let mut other = make_account("a", ProviderKind::Claude);
        other.pinned_host = Some(HostId("elsewhere".into()));
        ledger.upsert_account(other.clone());
        ledger.upsert_account(make_account("b", ProviderKind::Claude));
        let lease = ledger
            .acquire_with_governor(
                &make_req("s", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &RoutingPolicy::default(),
                Some(&other.id),
                &BTreeMap::new(),
                vapor_proto::DrainStrategy::SequentialDrain,
                vapor_proto::FuelPressureBand::Conserving,
            )
            .unwrap();
        assert_eq!(lease.tier, ModelTier::Standard);
        assert_eq!(lease.account_id.0, "b");
    }

    // spec[verify harness.slot.exclusive-switching]
    #[test]
    fn a_preference_and_a_tier_fallback_cannot_change_the_host_login() {
        use ProviderKind::Antigravity;
        let mut ledger = PoolLedger::new();
        let legacy = make_account("a", Antigravity);
        let mut owner = make_account("b", Antigravity);
        owner.pinned_host = Some(HostId("installation".into()));
        ledger.upsert_account(legacy.clone());
        ledger.upsert_account(owner.clone());

        let mut req = make_req("s", Antigravity, ModelTier::Frontier);
        let policy = RoutingPolicy {
            frontier_sessions_per_account: 0,
            ..Default::default()
        };
        let acquire = |ledger: &mut PoolLedger, req: &AcquireLeaseRequest, slot: &SlotAdmission| {
            ledger.acquire_with_selection(
                req,
                100,
                &policy,
                LeaseSelection {
                    slot,
                    preferred_account: Some(&legacy.id),
                    ..Default::default()
                },
            )
        };
        assert!(acquire(&mut ledger, &req, &SlotAdmission::Unavailable).is_none());
        let local = SlotAdmission::Owner(owner.id.clone());
        let lease = acquire(&mut ledger, &req, &local).unwrap();
        assert_eq!(lease.account_id, owner.id);
        assert_eq!(lease.host_id, req.host_id);
        assert_eq!(lease.tier, ModelTier::Standard);
        req.exclude_accounts.push(owner.id);
        assert!(acquire(&mut ledger, &req, &local).is_none());
        assert!(ledger.verify_invariants().is_ok());
    }

    #[test]
    fn acquire_renew_release_expire_lifecycle() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("c1", ProviderKind::Claude));
        let policy = RoutingPolicy::default();

        let lease1 = ledger
            .acquire(
                &make_req("s1", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
            )
            .expect("should acquire lease1");
        assert_eq!(lease1.token, LeaseToken(1));
        assert_eq!(lease1.expires_at_secs, 160);
        assert_eq!(
            ledger
                .get_account(&AccountId("c1".into()))
                .unwrap()
                .active_sessions,
            1
        );
        assert_eq!(
            ledger
                .get_account(&AccountId("c1".into()))
                .unwrap()
                .active_frontier_sessions,
            1
        );

        // Renew before expiry succeeds.
        assert!(ledger.renew(lease1.token, 130, 60));
        assert_eq!(ledger.get_lease(lease1.token).unwrap().expires_at_secs, 190);

        // Renew at or after expiry fails.
        assert!(!ledger.renew(lease1.token, 190, 60));

        // Upsert account preserves live lease counts.
        let mut updated = make_account("c1", ProviderKind::Claude);
        updated.active_sessions = 999;
        updated.active_frontier_sessions = 999;
        ledger.upsert_account(updated);
        assert_eq!(
            ledger
                .get_account(&AccountId("c1".into()))
                .unwrap()
                .active_sessions,
            1
        );
        assert_eq!(
            ledger
                .get_account(&AccountId("c1".into()))
                .unwrap()
                .active_frontier_sessions,
            1
        );

        // Expire stale at 190 removes lease1 and zeroes counts.
        let expired = ledger.expire_stale(190);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].token, LeaseToken(1));
        assert_eq!(
            ledger
                .get_account(&AccountId("c1".into()))
                .unwrap()
                .active_sessions,
            0
        );
        assert_eq!(
            ledger
                .get_account(&AccountId("c1".into()))
                .unwrap()
                .active_frontier_sessions,
            0
        );

        // Double release is safe and does not underflow.
        assert!(ledger.release(lease1.token).is_none());
        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn snapshot_reflects_current_state() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("c1", ProviderKind::Claude));
        let policy = RoutingPolicy::default();
        let lease = ledger
            .acquire(
                &make_req("s1", ProviderKind::Claude, ModelTier::Standard),
                50,
                &policy,
            )
            .unwrap();
        let snap = ledger.snapshot(55);
        assert_eq!(snap.generated_at_secs, 55);
        assert_eq!(snap.accounts.len(), 1);
        assert_eq!(snap.leases, vec![lease]);
    }

    #[test]
    fn acquire_enforces_frontier_cap_and_falls_back_to_standard_and_cross_provider() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("c1", ProviderKind::Claude));
        ledger.upsert_account(make_account("agy1", ProviderKind::Antigravity));

        let policy = RoutingPolicy {
            allow_model_fallback: true,
            allow_cross_provider: true,
            frontier_sessions_per_account: 1,
            preferred_host: None,
        };

        // First frontier lease takes c1 at Frontier.
        let l1 = ledger
            .acquire(
                &make_req("s1", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
            )
            .unwrap();
        assert_eq!(l1.account_id, AccountId("c1".into()));
        assert_eq!(l1.tier, ModelTier::Frontier);

        // Second frontier lease hits cap=1 on c1, falls back to Standard on c1.
        let l2 = ledger
            .acquire(
                &make_req("s2", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
            )
            .unwrap();
        assert_eq!(l2.account_id, AccountId("c1".into()));
        assert_eq!(l2.tier, ModelTier::Standard);

        // Excluding c1 falls back cross-provider to agy1 at Frontier.
        let mut req3 = make_req("s3", ProviderKind::Claude, ModelTier::Frontier);
        req3.exclude_accounts = vec![AccountId("c1".into())];
        let l3 = ledger.acquire(&req3, 100, &policy).unwrap();
        assert_eq!(l3.account_id, AccountId("agy1".into()));
        assert_eq!(l3.provider, ProviderKind::Antigravity);
        assert_eq!(l3.tier, ModelTier::Frontier);

        // Another cross-provider request when agy1 is at frontier cap falls back to Hydrogen.
        let l4 = ledger.acquire(&req3, 100, &policy).unwrap();
        assert_eq!(l4.account_id, AccountId("agy1".into()));
        assert_eq!(l4.tier, ModelTier::Hydrogen);

        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn a_preference_cannot_activate_a_parked_or_switching_slot() {
        use vapor_proto::{DrainStrategy, ExclusiveSlotMeta, ExclusiveSlotState, FuelPressureBand};
        for state in [
            ExclusiveSlotState::Active,
            ExclusiveSlotState::Parked,
            ExclusiveSlotState::Switching,
        ] {
            let mut ledger = PoolLedger::new();
            let mut local = make_account("local", ProviderKind::Claude);
            let preferred = local.id.clone();
            ExclusiveSlotMeta {
                state,
                email: None,
                browser_profile: None,
                last_active_at_secs: None,
                last_switch_error: None,
            }
            .apply_to_record(&mut local);
            ledger.upsert_account(local);
            ledger.upsert_account(make_account("other", ProviderKind::Codex));
            let mut req = make_req("s", ProviderKind::Claude, ModelTier::Frontier);
            req.allow_model_fallback = false;
            let mut acquire = |req: &AcquireLeaseRequest| {
                ledger.acquire_with_governor(
                    req,
                    100,
                    &RoutingPolicy::default(),
                    Some(&preferred),
                    &BTreeMap::new(),
                    DrainStrategy::SequentialDrain,
                    FuelPressureBand::ProtectedReserve,
                )
            };
            if state != ExclusiveSlotState::Active {
                req.allow_cross_provider = false;
                assert!(acquire(&req).is_none());
                req.allow_cross_provider = true;
            }
            let lease = acquire(&req).unwrap();
            assert_eq!(
                lease.account_id,
                if state == ExclusiveSlotState::Active {
                    preferred
                } else {
                    AccountId("other".into())
                }
            );
            assert_eq!(lease.tier, ModelTier::Frontier);
            ledger.verify_invariants().unwrap();
        }
    }

    #[test]
    fn the_invariant_check_detects_each_broken_link_between_tokens_and_counts() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("a", ProviderKind::Claude));
        let req = make_req("s", ProviderKind::Claude, ModelTier::Frontier);
        let lease = ledger
            .acquire(&req, 100, &RoutingPolicy::default())
            .unwrap();
        ledger.verify_invariants().unwrap();
        let mut wrong_key = ledger.clone();
        wrong_key.leases.get_mut(&lease.token).unwrap().token = LeaseToken(0);
        assert!(wrong_key.verify_invariants().is_err());
        let mut orphan = ledger.clone();
        orphan.accounts.remove(&lease.account_id);
        assert!(orphan.verify_invariants().is_err());
        let mut stale = ledger.clone();
        stale.next_token = lease.token.0;
        assert!(stale.verify_invariants().is_err());
        let mut impossible = ledger.clone();
        impossible
            .accounts
            .get_mut(&lease.account_id)
            .unwrap()
            .1
            .active_sessions = 0;
        assert!(impossible.verify_invariants().is_err());
        let mut extra = ledger.clone();
        extra
            .accounts
            .get_mut(&lease.account_id)
            .unwrap()
            .1
            .active_sessions += 1;
        assert!(extra.verify_invariants().is_err());
        ledger
            .accounts
            .get_mut(&lease.account_id)
            .unwrap()
            .1
            .active_frontier_sessions = 0;
        assert!(ledger.verify_invariants().is_err());
    }

    #[test]
    fn import_accounts_is_insert_only_by_id_and_config_dir() {
        assert_eq!(normalize_config_dir(" /// "), "/");
        assert_ne!(normalize_config_dir(" "), normalize_config_dir("/"));
        let mut ledger = PoolLedger::new();
        let mut existing = make_account("claude:work", ProviderKind::Claude);
        existing.label = "Custom Label".to_string();
        existing.config_dir = Some("/home/dev/.claude".to_string());
        existing.readiness = AccountReadiness::Held {
            reason: "maintenance".to_string(),
        };
        existing.usage = Some(UsageSnapshot {
            observed_at_secs: 500,
            five_hour: None,
            weekly: None,
            groups: vec![],
            earned_reset_available: false,
        });
        ledger.upsert_account(existing.clone());

        let mut dup_by_id = make_account("claude:work", ProviderKind::Claude);
        dup_by_id.config_dir = Some("/home/dev/other-dir".to_string());

        let mut dup_by_dir = make_account("claude:default", ProviderKind::Claude);
        dup_by_dir.config_dir = Some("/home/dev/.claude/".to_string());

        let mut fresh = make_account("codex:default", ProviderKind::Codex);
        fresh.config_dir = Some("/home/dev/.codex".to_string());

        let (imported, skipped) =
            ledger.import_accounts(vec![dup_by_id, dup_by_dir, fresh.clone()]);
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].id, fresh.id);
        assert_eq!(
            skipped,
            vec![
                AccountId("claude:work".into()),
                AccountId("claude:default".into()),
            ]
        );

        // Existing account must remain untouched.
        let stored = ledger
            .get_account(&AccountId("claude:work".into()))
            .unwrap();
        assert_eq!(stored, &existing);
        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn hold_unhold_and_usage_update_do_not_clobber_each_other() {
        let mut ledger = PoolLedger::new();
        let mut acc = make_account("claude:a", ProviderKind::Claude);
        acc.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: None,
            weekly: None,
            groups: vec![],
            earned_reset_available: false,
        });
        ledger.upsert_account(acc);

        let held = ledger
            .set_account_readiness(
                &AccountId("claude:a".into()),
                AccountReadiness::Held {
                    reason: "operator pause".to_string(),
                },
            )
            .unwrap();
        assert_eq!(
            held.readiness,
            AccountReadiness::Held {
                reason: "operator pause".to_string()
            }
        );
        assert_eq!(held.usage.as_ref().unwrap().observed_at_secs, 100);

        // Background probe usage update preserves Held readiness.
        let probed = ledger
            .update_account_usage(
                &AccountId("claude:a".into()),
                UsageSnapshot {
                    observed_at_secs: 200,
                    five_hour: None,
                    weekly: None,
                    groups: vec![],
                    earned_reset_available: true,
                },
            )
            .unwrap();
        assert_eq!(
            probed.readiness,
            AccountReadiness::Held {
                reason: "operator pause".to_string()
            }
        );
        assert_eq!(probed.usage.as_ref().unwrap().observed_at_secs, 200);

        let unheld = ledger
            .set_account_readiness(&AccountId("claude:a".into()), AccountReadiness::Ready)
            .unwrap();
        assert_eq!(unheld.readiness, AccountReadiness::Ready);
        assert_eq!(unheld.usage.as_ref().unwrap().observed_at_secs, 200);
        assert!(
            ledger
                .set_account_readiness(&AccountId("missing".into()), AccountReadiness::Ready)
                .is_none()
        );
    }

    #[test]
    fn remove_account_respects_active_sessions_and_force_flag() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("claude:a", ProviderKind::Claude));
        let policy = RoutingPolicy::default();

        assert_eq!(
            ledger.remove_account(&AccountId("missing".into()), false),
            Err(RemoveAccountError::NotFound)
        );

        let lease = ledger
            .acquire(
                &make_req("s1", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
            )
            .unwrap();

        assert_eq!(
            ledger.remove_account(&AccountId("claude:a".into()), false),
            Err(RemoveAccountError::ActiveSessions(1))
        );
        assert!(ledger.get_account(&AccountId("claude:a".into())).is_some());

        let revoked = ledger
            .remove_account(&AccountId("claude:a".into()), true)
            .unwrap();
        assert_eq!(revoked, vec![lease]);
        assert!(ledger.get_account(&AccountId("claude:a".into())).is_none());
        assert!(ledger.leases().next().is_none());
        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn preferred_account_does_not_override_provider_tier_or_frontier_capacity() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("a", ProviderKind::Claude));
        ledger.upsert_account(make_account("b", ProviderKind::Claude));
        ledger.upsert_account(make_account("other", ProviderKind::Codex));
        let policy = RoutingPolicy {
            frontier_sessions_per_account: 1,
            ..RoutingPolicy::default()
        };
        let first = ledger
            .acquire_with_preferred(
                &make_req("one", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
                Some(&AccountId("b".into())),
            )
            .unwrap();
        assert_eq!(first.account_id.0, "b");
        let second = ledger
            .acquire_with_preferred(
                &make_req("two", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
                Some(&AccountId("b".into())),
            )
            .unwrap();
        assert_eq!(second.account_id.0, "a");
        assert_eq!(second.tier, ModelTier::Frontier);
        let third = ledger
            .acquire_with_preferred(
                &make_req("three", ProviderKind::Claude, ModelTier::Standard),
                100,
                &policy,
                Some(&AccountId("other".into())),
            )
            .unwrap();
        assert_eq!(third.provider, ProviderKind::Claude);

        // Both Claude logins are at the Frontier cap. A lower tier on Claude
        // takes priority over the preferred login on another provider.
        let other = AccountId("other".into());
        let fourth = ledger
            .acquire_with_preferred(
                &make_req("four", ProviderKind::Claude, ModelTier::Frontier),
                100,
                &policy,
                Some(&other),
            )
            .unwrap();
        assert_eq!(fourth.provider, ProviderKind::Claude);
        assert_eq!(fourth.tier, ModelTier::Standard);

        let mut request = make_req("five", ProviderKind::Claude, ModelTier::Frontier);
        request.allow_model_fallback = false;
        let fifth = ledger
            .acquire_with_preferred(&request, 100, &policy, Some(&other))
            .unwrap();
        assert_eq!(fifth.account_id, other);
        assert_eq!(fifth.tier, ModelTier::Frontier);
        ledger.verify_invariants().unwrap();
    }

    // spec[verify routing.router.single]
    #[test]
    fn empty_pool_refuses_a_lease_without_consuming_a_token() {
        let mut ledger = PoolLedger::new();
        let request = make_req("one", ProviderKind::Claude, ModelTier::Standard);
        let policy = RoutingPolicy::default();
        assert!(ledger.acquire(&request, 100, &policy).is_none());
        ledger.upsert_account(make_account("a", ProviderKind::Claude));
        let lease = ledger.acquire(&request, 101, &policy).unwrap();
        assert_eq!(lease.token, LeaseToken(1));
        ledger.verify_invariants().unwrap();
    }

    fn weekly(used: u16, resets_at_secs: Option<u64>) -> vapor_proto::QuotaWindow {
        vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints(used),
            resets_at_secs,
            window_secs: 604_800,
        }
    }

    // spec[verify routing.router.single]
    #[test]
    fn eligible_leases_follow_the_pool_order_with_and_without_health() {
        use crate::health::{rank_accounts_with_health, summarize_harness_health};
        use vapor_proto::DrainStrategy::{SequentialDrain, Spread};

        let mut paused = make_account("paused", ProviderKind::Claude);
        paused.readiness = crate::ranking::hold_readiness("pause".into(), None);
        let reserve = make_account("reserve", ProviderKind::Claude);
        let mut used = make_account("used", ProviderKind::Claude);
        used.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            weekly: Some(weekly(3_500, Some(604_900))),
            ..Default::default()
        });
        let mut degraded = summarize_harness_health(&reserve, &[], 100);
        degraded.degraded = true;
        let health = BTreeMap::from([(reserve.id.clone(), degraded)]);
        let empty = BTreeMap::new();
        let accounts = [used, reserve];
        for (strategy, scores, first) in [
            (Spread, &empty, "reserve"),
            (Spread, &health, "used"),
            (SequentialDrain, &empty, "used"),
        ] {
            let mut ledger = PoolLedger::new();
            ledger.upsert_account(paused.clone());
            for row in &accounts {
                ledger.upsert_account(row.clone());
            }
            let order = if strategy == Spread && scores.is_empty() {
                crate::ranking::rank_accounts(&accounts, 100)
            } else {
                rank_accounts_with_health(&accounts, scores, strategy, 100)
            };
            assert_eq!(order[0].id.0, first);
            let mut req = make_req("s", ProviderKind::Claude, ModelTier::Standard);
            let mut acquire = |req: &AcquireLeaseRequest| {
                ledger.acquire_with_selection(
                    req,
                    100,
                    &RoutingPolicy::default(),
                    LeaseSelection {
                        preferred_account: Some(&paused.id),
                        health: scores,
                        strategy,
                        ..Default::default()
                    },
                )
            };
            for expected in order {
                let lease = acquire(&req).unwrap();
                assert_eq!(lease.account_id, expected.id);
                req.exclude_accounts.push(lease.account_id);
            }
            assert!(acquire(&req).is_none());
            ledger.verify_invariants().unwrap();
        }
    }

    #[test]
    fn a_harness_whose_meter_is_used_up_is_not_leased_until_it_resets() {
        // Regression: a harness at 100% of its weekly meter ranked like any other, so a
        // launch went to it and stopped at the limit at once.
        let mut ledger = PoolLedger::new();
        let mut full = make_account("claude:full", ProviderKind::Claude);
        full.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: 100,
            weekly: Some(weekly(10_000, Some(5_000))),
            ..Default::default()
        });
        ledger.upsert_account(full);
        let mut roomy = make_account("claude:room", ProviderKind::Claude);
        roomy.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: 100,
            weekly: Some(weekly(9_000, Some(200_000))),
            ..Default::default()
        });
        ledger.upsert_account(roomy);
        let policy = RoutingPolicy::default();
        let req = make_req("s1", ProviderKind::Claude, ModelTier::Standard);
        let lease = ledger.acquire(&req, 200, &policy).unwrap();
        assert_eq!(lease.account_id.0, "claude:room");
        let mut only_full = req.clone();
        only_full
            .exclude_accounts
            .push(AccountId("claude:room".into()));
        assert_eq!(ledger.acquire(&only_full, 200, &policy), None);
        // After its reset the harness takes sessions again.
        assert_eq!(
            ledger
                .acquire(&only_full, 5_001, &policy)
                .unwrap()
                .account_id
                .0,
            "claude:full"
        );
        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn a_limit_vapor_set_lifts_at_its_reset_and_no_other_state_does() {
        let mut ledger = PoolLedger::new();
        let limited = |reason: &str, at: Option<u64>| AccountReadiness::Limited {
            resets_at_secs: at,
            reason: reason.into(),
        };
        let states = [
            ("seen", limited(crate::ranking::LIMIT_SEEN, Some(500))),
            (
                "until",
                limited("Held until reset: weekly limit", Some(500)),
            ),
            ("later", limited(crate::ranking::LIMIT_SEEN, Some(900))),
            ("operator", limited("Local login unavailable", Some(500))),
            (
                "held",
                AccountReadiness::Held {
                    reason: "weekly limit".into(),
                },
            ),
        ];
        for (id, readiness) in &states {
            let mut account = make_account(id, ProviderKind::Claude);
            account.readiness = readiness.clone();
            ledger.upsert_account(account);
        }
        let lifted: Vec<String> = ledger
            .expire_limits(600)
            .into_iter()
            .map(|a| a.id.0)
            .collect();
        assert_eq!(lifted, ["seen", "until"]);
        for (id, readiness) in &states[2..] {
            assert_eq!(
                &ledger
                    .get_account(&AccountId((*id).into()))
                    .unwrap()
                    .readiness,
                readiness
            );
        }
        // A lease request lifts what is due before it ranks.
        let req = make_req("s1", ProviderKind::Claude, ModelTier::Standard);
        let mut only_later = req;
        only_later.exclude_accounts = ["seen", "until", "operator", "held"]
            .iter()
            .map(|id| AccountId((*id).into()))
            .collect();
        assert_eq!(
            ledger.acquire(&only_later, 800, &RoutingPolicy::default()),
            None
        );
        let lease = ledger
            .acquire(&only_later, 900, &RoutingPolicy::default())
            .unwrap();
        assert_eq!(lease.account_id.0, "later");
    }

    #[test]
    fn sync_meter_readiness_marks_full_harnesses_limited_preserves_holds_and_guards_stale_samples()
    {
        let mut ledger = PoolLedger::new();
        let id = AccountId("codex:a".into());
        let mut ready = make_account("codex:a", ProviderKind::Codex);
        ready.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            weekly: Some(weekly(10_000, Some(5_000))),
            ..Default::default()
        });
        ledger.upsert_account(ready);

        // Full meter transitions Ready -> Limited ("Usage limit reached") in pool snapshots.
        assert!(ledger.sync_meter_readiness(&id, 200));
        assert!(!ledger.sync_meter_readiness(&id, 200));
        assert_eq!(
            ledger.get_account(&id).unwrap().readiness,
            AccountReadiness::Limited {
                resets_at_secs: Some(5_000),
                reason: crate::ranking::METER_LIMIT.into(),
            }
        );

        // A fresher meter reading with headroom restores Ready immediately.
        ledger.update_account_usage(
            &id,
            UsageSnapshot {
                observed_at_secs: 300,
                weekly: Some(weekly(4_000, Some(605_000))),
                ..Default::default()
            },
        );
        assert!(ledger.sync_meter_readiness(&id, 305));
        assert_eq!(
            ledger.get_account(&id).unwrap().readiness,
            AccountReadiness::Ready
        );

        // Runtime session `note_account_limit` at t=400 is not prematurely cleared by
        // the older pre-limit `observed_at_secs=300` sample.
        ledger.note_account_limit(&id, 4_000, 400).unwrap();
        assert!(!ledger.sync_meter_readiness(&id, 410));
        assert_eq!(
            ledger.get_account(&id).unwrap().readiness,
            AccountReadiness::Limited {
                resets_at_secs: Some(4_000),
                reason: crate::ranking::LIMIT_SEEN.into(),
            }
        );

        // A post-limit usage poll showing `< 100%` (such as 42% or 99%) does not lift
        // a session-observed `LIMIT_SEEN` cooldown before its `until` deadline, because
        // usage APIs lag 429 enforcement, round sub-percent headroom, and omit sub-caps.
        for bps in [4_200, 9_900] {
            ledger.update_account_usage(
                &id,
                UsageSnapshot {
                    observed_at_secs: 500,
                    weekly: Some(weekly(bps, Some(605_000))),
                    ..Default::default()
                },
            );
            assert!(!ledger.sync_meter_readiness(&id, 505));
            assert_eq!(
                ledger.get_account(&id).unwrap().readiness,
                AccountReadiness::Limited {
                    resets_at_secs: Some(4_000),
                    reason: crate::ranking::LIMIT_SEEN.into(),
                }
            );
        }

        // At `t = 4_000`, `sync_meter_readiness` expires `LIMIT_SEEN` and restores Ready,
        // and `confirm_account_quota_reset` lifts an active `LIMIT_SEEN` on confirmation.
        assert!(ledger.sync_meter_readiness(&id, 4_000));
        assert_eq!(
            ledger.get_account(&id).unwrap().readiness,
            AccountReadiness::Ready
        );
        ledger.note_account_limit(&id, 8_000, 4_100).unwrap();
        assert_eq!(
            session_limit_noted_at(ledger.get_account(&id).unwrap(), 4_100),
            Some(Some(4_100))
        );
        assert_eq!(
            session_limit_noted_at(ledger.get_account(&id).unwrap(), 8_000),
            None
        );
        ledger.confirm_account_quota_reset(&id).unwrap();
        assert_eq!(
            session_limit_noted_at(ledger.get_account(&id).unwrap(), 4_100),
            None
        );
        assert_eq!(
            ledger.get_account(&id).unwrap().readiness,
            AccountReadiness::Ready
        );

        // Held and SignedOut accounts are never overwritten by a 100% meter reading.
        for readiness in [
            AccountReadiness::Held {
                reason: "manual".into(),
            },
            AccountReadiness::SignedOut,
        ] {
            ledger.set_account_readiness(&id, readiness.clone());
            ledger.update_account_usage(
                &id,
                UsageSnapshot {
                    observed_at_secs: 600,
                    weekly: Some(weekly(10_000, Some(9_000))),
                    ..Default::default()
                },
            );
            assert!(!ledger.sync_meter_readiness(&id, 610));
            assert_eq!(ledger.get_account(&id).unwrap().readiness, readiness);
        }
        ledger.verify_invariants().unwrap();
    }

    proptest! {
        #[test]
        fn a_full_meter_arriving_during_a_pause_survives_a_restart(
            pause in 2_u64..10_000, reset in 2_u64..10_000,
        ) {
            let mut ledger = PoolLedger::new();
            let account = make_account("codex", ProviderKind::Codex);
            let id = account.id.clone();
            ledger.upsert_account(account);
            let held = crate::ranking::hold_readiness("pause".into(), Some(pause));
            ledger.set_account_readiness(&id, held.clone());
            ledger.update_account_usage(&id, UsageSnapshot {
                observed_at_secs: 1,
                weekly: Some(weekly(10_000, Some(reset))),
                ..Default::default()
            });
            prop_assert!(ledger.sync_meter_readiness(&id, 1));
            prop_assert!(!ledger.sync_meter_readiness(&id, 1));
            let row = ledger.get_account(&id).unwrap();
            prop_assert_eq!(&row.readiness, &held);
            let mut restored = PoolLedger::new();
            restored.upsert_account(row.clone());
            restored.expire_limits(pause);
            let state = &restored.get_account(&id).unwrap().readiness;
            prop_assert_eq!(state == &AccountReadiness::Ready, pause >= reset);
            restored.expire_limits(pause.max(reset));
            prop_assert_eq!(&restored.get_account(&id).unwrap().readiness, &AccountReadiness::Ready);
            prop_assert!(restored.verify_invariants().is_ok());
        }

        #[test]
        fn preferred_account_cannot_bypass_eligibility(
            held in any::<bool>(), pinned_elsewhere in any::<bool>(),
            excluded in any::<bool>(), lacks_images in any::<bool>(),
        ) {
            let mut ledger = PoolLedger::new();
            ledger.upsert_account(make_account("fallback", ProviderKind::Claude));
            let mut preferred = make_account("preferred", ProviderKind::Claude);
            if held { preferred.readiness = AccountReadiness::Held { reason: "test".into() }; }
            if pinned_elsewhere { preferred.pinned_host = Some(HostId("another-host".into())); }
            preferred.supports_images = !lacks_images;
            ledger.upsert_account(preferred);
            let mut req = make_req("session", ProviderKind::Claude, ModelTier::Standard);
            req.has_queued_images = true;
            if excluded { req.exclude_accounts.push(AccountId("preferred".into())); }
            let lease = ledger.acquire_with_preferred(
                &req, 100, &RoutingPolicy::default(), Some(&AccountId("preferred".into())),
            ).unwrap();
            let expected = if held || pinned_elsewhere || excluded || lacks_images { "fallback" } else { "preferred" };
            prop_assert_eq!(lease.account_id.0, expected);
            prop_assert!(ledger.verify_invariants().is_ok());
        }
    }

    #[test]
    fn restoring_in_batches_counts_only_the_first_live_owner_of_each_token() {
        let mut ledger = PoolLedger::new();
        let mut a = make_account("a", ProviderKind::Claude);
        let b = make_account("b", ProviderKind::Claude);
        ledger.upsert_account(a.clone());
        ledger.upsert_account(b.clone());
        let req = make_req("s", ProviderKind::Claude, ModelTier::Frontier);
        let live = ledger
            .acquire(&req, 100, &RoutingPolicy::default())
            .unwrap();
        assert_eq!(live.account_id, a.id);
        let revisions = ledger.account_revisions();
        let other = Lease {
            account_id: b.id.clone(),
            tier: ModelTier::Standard,
            ..live.clone()
        };
        let next = Lease {
            token: LeaseToken(2),
            ..other.clone()
        };
        // A collision with a live lease, then a replay that changes its tier.
        ledger.restore_leases(vec![other, next.clone()], 101);
        ledger.restore_leases(
            vec![Lease {
                tier: ModelTier::Frontier,
                ..next.clone()
            }],
            102,
        );
        ledger.verify_invariants().unwrap();
        assert_eq!(ledger.get_lease(live.token), Some(&live));
        assert_eq!(ledger.get_lease(next.token), Some(&next));
        a.active_sessions = 1;
        a.active_frontier_sessions = 1;
        assert_eq!(ledger.get_account(&a.id), Some(&a));
        assert_eq!(ledger.get_account(&b.id).unwrap().active_sessions, 1);
        assert_eq!(
            ledger.get_account(&b.id).unwrap().active_frontier_sessions,
            0
        );
        assert_eq!(ledger.account_revisions(), revisions);
    }

    #[test]
    fn restore_leases_filters_expired_advances_next_token_and_recomputes_counts() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("claude:a", ProviderKind::Claude));
        ledger.upsert_account(make_account("codex:b", ProviderKind::Codex));

        let leases = vec![
            Lease {
                token: LeaseToken(10),
                session_id: SessionId("s-expired".into()),
                host_id: HostId("mac-1".into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                acquired_at_secs: 100,
                expires_at_secs: 200, // expired at now=200
            },
            Lease {
                token: LeaseToken(11),
                session_id: SessionId("s-live-frontier".into()),
                host_id: HostId("mac-1".into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                acquired_at_secs: 150,
                expires_at_secs: 300,
            },
            Lease {
                token: LeaseToken(15),
                session_id: SessionId("s-live-standard".into()),
                host_id: HostId("mac-1".into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Standard,
                acquired_at_secs: 160,
                expires_at_secs: 350,
            },
            Lease {
                token: LeaseToken(20),
                session_id: SessionId("s-orphan".into()),
                host_id: HostId("mac-1".into()),
                account_id: AccountId("missing:account".into()),
                provider: ProviderKind::Claude,
                tier: ModelTier::Standard,
                acquired_at_secs: 160,
                expires_at_secs: 350,
            },
        ];

        ledger.restore_leases(leases, 200);
        ledger.verify_invariants().unwrap();

        assert!(ledger.get_lease(LeaseToken(10)).is_none());
        assert!(ledger.get_lease(LeaseToken(11)).is_some());
        assert!(ledger.get_lease(LeaseToken(15)).is_some());
        assert!(ledger.get_lease(LeaseToken(20)).is_none());

        let acc = ledger.get_account(&AccountId("claude:a".into())).unwrap();
        assert_eq!(acc.active_sessions, 2);
        assert_eq!(acc.active_frontier_sessions, 1);

        // Even orphaned/expired records retain their previously observed fence.
        let policy = RoutingPolicy::default();
        let next = ledger
            .acquire(
                &make_req("s-new", ProviderKind::Codex, ModelTier::Frontier),
                210,
                &policy,
            )
            .expect("acquire next lease");
        assert_eq!(next.token, LeaseToken(21));
        ledger.verify_invariants().unwrap();
    }

    #[test]
    fn restore_watermark_survives_released_leases_and_exhaustion_fails_closed() {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(make_account("claude:a", ProviderKind::Claude));
        let request = make_req("s", ProviderKind::Claude, ModelTier::Standard);
        let first = ledger
            .acquire(&request, 100, &RoutingPolicy::default())
            .unwrap();
        ledger.release(first.token);
        let snapshot = ledger.snapshot(101);
        assert!(snapshot.leases.is_empty());
        let mut restored = PoolLedger::new();
        restored.upsert_account(make_account("claude:a", ProviderKind::Claude));
        restored
            .restore_token_watermark(snapshot.metadata["lease_token_watermark"].parse().unwrap());
        let next = restored
            .acquire(&request, 101, &RoutingPolicy::default())
            .unwrap();
        assert!(next.token > first.token);
        restored.restore_token_watermark(u64::MAX);
        assert!(
            restored
                .acquire(&request, 102, &RoutingPolicy::default())
                .is_none()
        );
        restored.verify_invariants().unwrap();
    }

    #[derive(Debug, Clone)]
    enum LedgerOp {
        Acquire {
            session_idx: u8,
            provider: ProviderKind,
            tier: ModelTier,
            ttl: u64,
        },
        Release {
            token_idx: usize,
        },
        Renew {
            token_idx: usize,
            ttl: u64,
        },
        Restart,
        Upsert {
            acc_idx: usize,
        },
        Expire {
            advance_secs: u64,
        },
    }

    fn arb_op() -> impl Strategy<Value = LedgerOp> {
        prop_oneof![
            (
                0u8..8,
                prop_oneof![
                    Just(ProviderKind::Claude),
                    Just(ProviderKind::Codex),
                    Just(ProviderKind::Antigravity),
                ],
                prop_oneof![
                    Just(ModelTier::Frontier),
                    Just(ModelTier::Standard),
                    Just(ModelTier::Hydrogen),
                ],
                1u64..120,
            )
                .prop_map(|(session_idx, provider, tier, ttl)| LedgerOp::Acquire {
                    session_idx,
                    provider,
                    tier,
                    ttl,
                }),
            (0usize..32, 1u64..120).prop_map(|(token_idx, ttl)| LedgerOp::Renew { token_idx, ttl }),
            (0usize..32).prop_map(|token_idx| LedgerOp::Release { token_idx }),
            (0u64..80).prop_map(|advance_secs| LedgerOp::Expire { advance_secs }),
            (0usize..4).prop_map(|acc_idx| LedgerOp::Upsert { acc_idx }),
            Just(LedgerOp::Restart),
        ]
    }

    proptest! {
        #[test]
        fn lease_conservation_across_arbitrary_sequences(
            ops in prop::collection::vec(arb_op(), 1..100)
        ) {
            let mut ledger = PoolLedger::new();
            let accounts = [
                make_account("claude-a", ProviderKind::Claude),
                make_account("claude-b", ProviderKind::Claude),
                make_account("codex-a", ProviderKind::Codex),
                make_account("agy-a", ProviderKind::Antigravity),
            ];
            for acc in &accounts {
                ledger.upsert_account(acc.clone());
            }

            let policy = RoutingPolicy::default();
            let mut now = 1_000u64;
            let mut issued_tokens: Vec<LeaseToken> = Vec::new();
            let mut last_token = 0u64;

            for op in ops {
                match op {
                    LedgerOp::Acquire { session_idx, provider, tier, ttl } => {
                        let mut req = make_req(&format!("sess-{session_idx}"), provider, tier);
                        req.ttl_secs = ttl;
                        if let Some(lease) = ledger.acquire(&req, now, &policy) {
                            prop_assert!(lease.token.0 > last_token, "tokens must be strictly monotonic");
                            last_token = lease.token.0;
                            issued_tokens.push(lease.token);
                        }
                    }
                    LedgerOp::Renew { token_idx, ttl } => {
                        if !issued_tokens.is_empty() {
                            let token = issued_tokens[token_idx % issued_tokens.len()];
                            let _ = ledger.renew(token, now, ttl);
                        }
                    }
                    LedgerOp::Release { token_idx } => {
                        if !issued_tokens.is_empty() {
                            let token = issued_tokens[token_idx % issued_tokens.len()];
                            let _ = ledger.release(token);
                        }
                    }
                    LedgerOp::Expire { advance_secs } => {
                        now = now.saturating_add(advance_secs);
                        let _ = ledger.expire_stale(now);
                    }
                    LedgerOp::Upsert { acc_idx } => {
                        let mut acc = accounts[acc_idx % accounts.len()].clone();
                        acc.active_sessions = 42;
                        acc.active_frontier_sessions = 42;
                        ledger.upsert_account(acc);
                    }
                    LedgerOp::Restart => {
                        let snapshot = ledger.snapshot(now);
                        let mut restored = PoolLedger::new();
                        for account in snapshot.accounts { restored.upsert_account(account); }
                        restored.restore_token_watermark(snapshot.metadata["lease_token_watermark"].parse().unwrap());
                        restored.restore_leases(snapshot.leases, now);
                        // A restart that dropped every lease could still balance its counts.
                        prop_assert_eq!(restored.snapshot(now), ledger.snapshot(now));
                        ledger = restored;
                    }
                }
                prop_assert!(ledger.verify_invariants().is_ok());
            }

            // Expire far in the future: all leases must drain and all counts return to 0.
            let _ = ledger.expire_stale(u64::MAX);
            prop_assert!(ledger.leases().next().is_none());
            for acc in ledger.accounts() {
                prop_assert_eq!(acc.active_sessions, 0);
                prop_assert_eq!(acc.active_frontier_sessions, 0);
            }
            prop_assert!(ledger.verify_invariants().is_ok());
        }
    }
}
