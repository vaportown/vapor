// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Relates local native accounts discovered during import and prevents duplicate seats.
use crate::native_codex_display::{NativeCodexDisplay, ProfileStamp};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use vapor_core::PoolLedger;
use vapor_core::lease::provider_readiness;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, HostId, ImportAccountsResponse, ImportInventoryRow,
    ImportSource, ImportStatus, ProviderKind,
};

#[derive(Default)]
pub struct LocalAccountInventory {
    notices: Vec<ImportInventoryRow>,
    candidates: Vec<Candidate>,
    enrollment_revisions: Option<BTreeMap<AccountId, u64>>,
    native_displays: Vec<NativeCodexDisplay>,
    claude_baseline: Vec<AccountRecord>,
    home_host: Option<HostId>,
}

struct Candidate {
    reason: Option<String>,
    record: AccountRecord,
    identity: Option<String>,
    source: ImportSource,
    login: Option<String>,
}

#[derive(Copy, Clone)]
pub enum Reconcile {
    Import,
    Enrolled,
}

pub struct AppliedImport {
    pub response: ImportAccountsResponse,
    /// New accounts and provider-managed readiness transitions, for persistence and events.
    pub changed: Vec<AccountRecord>,
    pub native_displays: Vec<NativeCodexDisplay>,
}

/// Capture the enrolled rows and their revisions together before starting native commands.
pub struct EnrollmentScan {
    accounts: Vec<AccountRecord>,
    revisions: BTreeMap<AccountId, u64>,
    host_id: Option<HostId>,
}

impl EnrollmentScan {
    pub fn new(ledger: &PoolLedger) -> Self {
        Self {
            accounts: ledger.accounts().cloned().collect(),
            revisions: ledger.account_revisions(),
            host_id: None,
        }
    }

    pub fn for_host(ledger: &PoolLedger, host_id: HostId) -> Self {
        Self {
            accounts: ledger.accounts().cloned().collect(),
            revisions: ledger.account_revisions(),
            host_id: Some(host_id),
        }
    }

    pub fn discover(self, home: &std::path::Path) -> LocalAccountInventory {
        let loaded_host = self
            .host_id
            .or_else(|| crate::host_identity::load_host_id(home));
        let mut inventory =
            discover_local_inventory_for_host(home, &self.accounts, loaded_host.as_ref());
        inventory.enrollment_revisions = Some(self.revisions);
        inventory
    }
}

fn include_enrolled_local_codex(
    accounts: &mut Vec<AccountRecord>,
    existing: &[AccountRecord],
    host_id: Option<&HostId>,
    hostname: &str,
) {
    let mut matched_existing: BTreeSet<AccountId> = BTreeSet::new();
    for candidate in accounts
        .iter()
        .filter(|r| r.provider == ProviderKind::Codex)
    {
        if let Some(matched) = existing
            .iter()
            .find(|row| row.id == candidate.id)
            .or_else(|| {
                let dir = candidate.config_dir.as_deref()?;
                existing.iter().find(|row| {
                    row.config_dir
                        .as_deref()
                        .is_some_and(|d| clean_path(d) == clean_path(dir))
                })
            })
        {
            matched_existing.insert(matched.id.clone());
        }
    }
    let mut seen_ids: BTreeSet<AccountId> = accounts.iter().map(|r| r.id.clone()).collect();

    for row in existing {
        if row.provider != ProviderKind::Codex
            || is_retired_managed_codex(row)
            || row.readiness == AccountReadiness::SignedOut
            || !crate::host_identity::local_enrollment(row, host_id, hostname)
            || matched_existing.contains(&row.id)
            || seen_ids.contains(&row.id)
        {
            continue;
        }
        let Some(raw_dir) = row.config_dir.as_deref() else {
            continue;
        };
        if clean_path(raw_dir).is_empty() {
            continue;
        }
        seen_ids.insert(row.id.clone());
        accounts.push(AccountRecord {
            facets: Default::default(),
            id: row.id.clone(),
            label: row.label.clone(),
            provider: ProviderKind::Codex,
            host_id: row.host_id.clone(),
            pinned_host: row.pinned_host.clone(),
            config_dir: row.config_dir.clone(),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: row.supports_images,
        });
    }
    accounts.sort_by(|a, b| a.id.cmp(&b.id));
}

fn probe_codex_logins(
    accounts: &[AccountRecord],
    existing: &[AccountRecord],
    bin: &str,
    host_id: Option<&HostId>,
    hostname: &str,
    same_user: bool,
) -> Vec<(
    Option<ProfileStamp>,
    Option<crate::codex_rpc::OnboardingLogin>,
)> {
    let multiple_codex = accounts
        .iter()
        .filter(|r| r.provider == ProviderKind::Codex)
        .count()
        > 1;
    let retired_active = existing.iter().any(|row| {
        crate::host_identity::local_enrollment(row, host_id, hostname) && retired_in_use(row)
    });

    let mut stamps: Vec<Option<ProfileStamp>> = vec![None; accounts.len()];
    let mut unique_paths: Vec<(&Path, bool, Vec<usize>)> = Vec::new();
    let mut by_clean: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, record) in accounts.iter().enumerate() {
        if record.provider != ProviderKind::Codex {
            continue;
        }
        let Some(raw_dir) = record.config_dir.as_deref() else {
            continue;
        };
        let path = Path::new(raw_dir);
        stamps[idx] = ProfileStamp::read(path);
        if same_user {
            // A former alias can be the last profile on disk. Its email alone
            // cannot clear the block, even when there is no peer left to scan.
            let compare = multiple_codex
                || (existing.iter().any(|row| {
                    row.provider == ProviderKind::Codex
                        && row.config_dir.as_deref().map(clean_path) == Some(clean_path(raw_dir))
                        && needs_verified_seat(&provider_readiness(row))
                }) && !retired_active);
            let cleaned = clean_path(raw_dir).to_owned();
            if let Some(&slot) = by_clean.get(&cleaned) {
                unique_paths[slot].1 |= compare;
                unique_paths[slot].2.push(idx);
            } else {
                let slot = unique_paths.len();
                by_clean.insert(cleaned, slot);
                unique_paths.push((path, compare, vec![idx]));
            }
        }
    }

    let mut logins: Vec<Option<crate::codex_rpc::OnboardingLogin>> =
        (0..accounts.len()).map(|_| None).collect();
    if !unique_paths.is_empty() {
        let deadline = Instant::now() + Duration::from_secs(12);
        let next = AtomicUsize::new(0);
        let workers = unique_paths.len().min(4);
        let worker_results: Vec<Vec<(usize, Option<crate::codex_rpc::OnboardingLogin>)>> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..workers)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut local = Vec::new();
                            loop {
                                let pos = next.fetch_add(1, Ordering::Relaxed);
                                let Some((path, compare, _)) = unique_paths.get(pos) else {
                                    break;
                                };
                                let remaining = deadline
                                    .saturating_duration_since(Instant::now())
                                    .min(Duration::from_secs(5));
                                let login = (!remaining.is_zero())
                                    .then(|| {
                                        crate::codex_rpc::onboarding_login(
                                            bin, path, *compare, remaining,
                                        )
                                    })
                                    .flatten();
                                local.push((pos, login));
                            }
                            local
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_default())
                    .collect()
            });
        for chunk in worker_results {
            for (pos, login) in chunk {
                for &idx in &unique_paths[pos].2 {
                    logins[idx] = login.clone();
                }
            }
        }
    }

    stamps.into_iter().zip(logins).collect()
}

/// Read the declared local profile sources. Other machines' directories and
/// credential stores are never scanned. Import callers own the ledger mutation.
pub fn discover_local_inventory(
    home: &std::path::Path,
    existing: &[AccountRecord],
) -> LocalAccountInventory {
    let loaded_host = crate::host_identity::load_host_id(home);
    discover_local_inventory_for_host(home, existing, loaded_host.as_ref())
}

// spec[impl harness.identity.not-fungible]
fn discover_local_inventory_for_host(
    home: &Path,
    existing: &[AccountRecord],
    host_id: Option<&HostId>,
) -> LocalAccountInventory {
    let mut out = LocalAccountInventory {
        home_host: host_id.cloned(),
        ..Default::default()
    };
    let hostname = crate::host_identity::local_hostname();
    let mut accounts = crate::import::discover_local_accounts(home);
    include_enrolled_local_codex(&mut accounts, existing, host_id, &hostname);
    let bin = std::env::var("VAPOR_CODEX_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "codex".into());
    let claude = crate::claude_auth::bin();
    out.claude_baseline = existing
        .iter()
        .filter(|row| row.provider == ProviderKind::Claude)
        .cloned()
        .collect();
    let claude_deadline = Instant::now() + Duration::from_secs(6);
    let same_user = std::env::var_os("HOME").is_some_and(|value| Path::new(&value) == home);
    let mut codex_results =
        probe_codex_logins(&accounts, existing, &bin, host_id, &hostname, same_user);
    let root = home.join(".config/vapor/profiles");
    for (idx, mut record) in accounts.into_iter().enumerate() {
        let path = record.config_dir.as_deref().map(Path::new);
        let managed_by_vapor = path.is_some_and(|p| p.starts_with(&root));
        let mut key = None;
        let mut login_hint = None;
        if record.provider == ProviderKind::Claude
            && let Some(path) = path
        {
            let timeout = claude_deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(3));
            let status = same_user
                .then(|| crate::claude_auth::status(&claude, path, timeout))
                .flatten();
            record.readiness = crate::claude_auth::readiness(status.as_ref());
        }
        if record.provider == ProviderKind::Codex && path.is_some() {
            // Native helpers consult the OS user's keychain. When inspecting another home,
            // report the candidate without attributing the current user's login to it.
            let (stamp, login) = std::mem::take(&mut codex_results[idx]);
            if let Some(login) = login {
                key = login.identity;
                login_hint = Some(login.email.to_lowercase());
                if !managed_by_vapor
                    && let Some(stamp) = stamp
                    && let Ok(time) =
                        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    && let Some(display) = NativeCodexDisplay::capture(
                        &record,
                        stamp,
                        login.email,
                        login.plan,
                        time.as_secs(),
                    )
                {
                    out.native_displays.push(display);
                }
            } else {
                record.readiness = AccountReadiness::Limited {
                    reason: "Local login unavailable".into(),
                    resets_at_secs: None,
                };
            }
        }
        out.add_native_with_login(record, key, managed_by_vapor, login_hint);
    }
    out
}

use crate::trail::valid_account_key as digest;

const DUPLICATE_SEAT: &str = "Duplicate provider seat";
const UNVERIFIED_SEAT: &str = "Local seat identity unavailable";
const RECHECK_SEAT: &str = "Checking local login";
const RECHECK_SEAT_SINCE: &str = "vapor.recheck_seat_since";
/// Maximum time a verified Codex harness stays deferred in `Checking local login`
/// when a restricted peer fails to report its login.
pub const RECHECK_SEAT_FALLBACK_SECS: u64 = 300;

pub fn duplicate_readiness(state: &AccountReadiness) -> bool {
    matches!(state, AccountReadiness::Limited { reason, .. } if reason == DUPLICATE_SEAT)
}

pub fn rechecking_seat(state: &AccountReadiness) -> bool {
    matches!(state, AccountReadiness::Limited { reason, .. } if reason == RECHECK_SEAT)
}

fn needs_verified_seat(state: &AccountReadiness) -> bool {
    duplicate_readiness(state)
        || matches!(state, AccountReadiness::Limited { reason, .. } if reason == UNVERIFIED_SEAT)
}

fn set_recheck_facet(
    ledger: &mut PoolLedger,
    id: &AccountId,
    since: Option<u64>,
) -> Option<AccountRecord> {
    let mut row = ledger.get_account(id)?.clone();
    let changed = match since {
        Some(ts) => {
            let next = serde_json::json!(ts);
            let same = row.facets.get(RECHECK_SEAT_SINCE) == Some(&next);
            if !same {
                row.facets.insert(RECHECK_SEAT_SINCE.into(), next);
            }
            !same
        }
        None => row.facets.remove(RECHECK_SEAT_SINCE).is_some(),
    };
    if !changed {
        return None;
    }
    ledger.upsert_account(row);
    ledger.get_account(id).cloned()
}

fn blocked_until(row: &AccountRecord, now: u64) -> Option<u64> {
    vapor_core::lease::account_quota_deadline(row, now)
        .max(vapor_core::ranking::lifts_at(&row.readiness).filter(|t| *t > now))
}

/// A fresh meter or a confirmed reset can move a deadline earlier than a
/// pause on another profile. Withhold the login under the same lock until
/// inventory has established which profiles actually share a seat.
pub fn defer_early_recovery(
    ledger: &mut PoolLedger,
    id: &AccountId,
    previous_limit: Option<u64>,
    now_secs: u64,
) -> bool {
    let Some(previous) = previous_limit else {
        return false;
    };
    let Some(row) = ledger.get_account(id) else {
        return false;
    };
    let remaining = blocked_until(row, now_secs);
    if row.provider != ProviderKind::Codex
        || remaining >= Some(previous)
        || *provider_readiness(row) != AccountReadiness::Ready
        || !ledger.accounts().any(|other| {
            other.provider == ProviderKind::Codex
                && other.id != *id
                && !is_retired_managed_codex(other)
                && (matches!(other.readiness, AccountReadiness::Held { .. })
                    || blocked_until(other, now_secs) > remaining)
        })
    {
        return false;
    }
    set_recheck_facet(ledger, id, Some(now_secs));
    ledger.observe_account_readiness(
        id,
        AccountReadiness::Limited {
            reason: RECHECK_SEAT.into(),
            resets_at_secs: None,
        },
    );
    true
}

/// A retired harness cannot start a client or claim a reset. Its sessions can finish.
pub const RETIRED_CODEX_NOTICE: &str = "This retired Codex harness has no local profile. Use `vapor harness rm` after its sessions finish. Add a local Codex profile for new work.";

/// Retired `codex:managed:*` enrollments without a `config_dir` came from a removed
/// external profile manager and must never fall back to `~/.codex`.
pub fn is_retired_managed_codex(account: &AccountRecord) -> bool {
    account.provider == ProviderKind::Codex
        && account.config_dir.is_none()
        && account.id.0.starts_with("codex:managed:")
}

fn retired_in_use(account: &AccountRecord) -> bool {
    account.active_sessions > 0 && is_retired_managed_codex(account)
}

impl LocalAccountInventory {
    pub fn add_native(
        &mut self,
        record: AccountRecord,
        identity: Option<String>,
        vapor_profile: bool,
    ) {
        self.add_native_with_login(record, identity, vapor_profile, None);
    }

    pub fn add_native_with_login(
        &mut self,
        record: AccountRecord,
        identity: Option<String>,
        vapor_profile: bool,
        login: Option<String>,
    ) {
        let reason = match &record.readiness {
            AccountReadiness::SignedOut if record.provider == ProviderKind::Claude => {
                Some("signed_out".into())
            }
            AccountReadiness::Limited { reason, .. }
                if reason == "Local login unavailable"
                    || reason == crate::claude_auth::UNVERIFIED =>
            {
                Some("unavailable".into())
            }
            _ => None,
        };
        self.candidates.push(Candidate {
            record,
            source: if vapor_profile {
                ImportSource::VaporProfile
            } else {
                ImportSource::Local
            },
            identity: identity.filter(|s| digest(s)),
            login,
            reason,
        });
    }

    pub fn apply(self, ledger: &mut PoolLedger, now_secs: u64) -> AppliedImport {
        let host = self.home_host.clone();
        let hostname = crate::host_identity::local_hostname();
        self.reconcile(ledger, Reconcile::Import, now_secs, move |row| {
            crate::host_identity::local_enrollment(row, host.as_ref(), &hostname)
        })
    }

    pub fn reconcile(
        mut self,
        ledger: &mut PoolLedger,
        scope: Reconcile,
        now_secs: u64,
        local: impl Fn(&AccountRecord) -> bool,
    ) -> AppliedImport {
        if matches!(scope, Reconcile::Enrolled) {
            // Quota refresh operates only on enrollments still present at commit.
            self.candidates
                .retain(|c| existing(ledger, &c.record).is_some());
        }
        // An existing alias can only be released when other potentially local seats
        // have been accounted for. A timed-out or undiscovered canonical login is unknown.
        let mut checked = std::collections::BTreeSet::new();
        let mut uncertain = BTreeMap::new();
        // Retired rows have no native identity to compare. Recheck the ledger
        // before releasing any alias, since discovery ran outside its lock.
        let retired_lease_active = ledger
            .accounts()
            .any(|row| retired_in_use(row) && local(row));
        for c in &self.candidates {
            if c.record.provider == ProviderKind::Codex
                && let Some(id) = existing(ledger, &c.record)
            {
                checked.insert(id.clone());
                if c.identity.is_none() {
                    let unblocked_unavailable = c.reason.as_deref() == Some("unavailable")
                        && ledger.get_account(&id).is_some_and(|r| {
                            !vapor_core::ranking::operator_hold(&r.readiness)
                                && blocked_until(r, now_secs).is_none()
                                && matches!(
                                    provider_readiness(r).as_ref(),
                                    AccountReadiness::Limited { reason, .. }
                                        if reason == "Local login unavailable"
                                )
                        });
                    if !unblocked_unavailable {
                        uncertain.insert(id, c.login.clone());
                    }
                }
            }
        }
        for r in ledger.accounts().filter(|r| {
            local(r)
                && r.provider == ProviderKind::Codex
                && r.readiness != AccountReadiness::SignedOut
                && !is_retired_managed_codex(r)
        }) {
            if !checked.contains(&r.id) {
                uncertain.insert(r.id.clone(), None);
            }
        }
        // Distinct signed-in emails distinguish subjects, even when native rate limits
        // omit the payer ID. An equal email alone never proves a shared workspace seat.
        let declared_logins: Vec<_> = self
            .candidates
            .iter()
            .filter(|c| c.record.provider == ProviderKind::Codex && c.identity.is_some())
            .map(|c| c.login.clone())
            .collect();
        let mut available_unkeyed = std::collections::BTreeSet::new();
        // Apply holds and active deadlines to the verified login before preferring
        // a live session or a previous choice.
        self.candidates.sort_by_key(|c| {
            let prior = existing(ledger, &c.record).and_then(|id| ledger.get_account(&id));
            // The owner must stay unavailable until the last restriction on
            // this login lifts, even if another profile has a live session.
            (
                prior.is_none_or(|p| !matches!(p.readiness, AccountReadiness::Held { .. })),
                std::cmp::Reverse(prior.and_then(|p| blocked_until(p, now_secs))),
                prior.is_none(),
                prior.is_none_or(|p| p.active_sessions == 0),
                prior.is_some_and(|p| duplicate_readiness(&provider_readiness(p))),
                prior.is_none_or(|p| p.readiness != AccountReadiness::Ready),
                c.reason.is_some(),
            )
        });
        let mut identities = BTreeMap::<String, AccountId>::new();
        let mut imported = Vec::new();
        let mut skipped = Vec::new();
        let mut changed = Vec::new();
        for candidate in self.candidates {
            let Candidate {
                mut record,
                source,
                identity,
                mut reason,
                login,
            } = candidate;
            let provider = record.provider;
            let known = existing(ledger, &record);
            let mut id = known.clone().unwrap_or_else(|| record.id.clone());
            // An explicit removal during discovery wins over the old native reading.
            if provider == ProviderKind::Claude
                && known.is_none()
                && self.claude_baseline.iter().any(|old| {
                    old.id == record.id
                        || old
                            .config_dir
                            .as_deref()
                            .map(clean_path)
                            .is_some_and(|dir| {
                                Some(dir) == record.config_dir.as_deref().map(clean_path)
                            })
                })
            {
                skipped.push(record.id);
                continue;
            }
            if let Some(ref known_id) = known
                && let Some(prior) = ledger.get_account(known_id)
                && (!local(prior)
                    || prior.provider != provider
                    || (matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
                        && prior.config_dir.as_deref().map(clean_path)
                            != record.config_dir.as_deref().map(clean_path)))
            {
                skipped.push(record.id);
                self.notices.push(ImportInventoryRow {
                    provider,
                    source,
                    status: ImportStatus::Unavailable,
                    account_id: None,
                    reason: Some("conflict".into()),
                });
                continue;
            }
            if provider == ProviderKind::Codex
                && identity.is_none()
                && record.readiness == AccountReadiness::Ready
                && let Some(email) = &login
                && (declared_logins
                    .iter()
                    .any(|other| other.as_ref().is_none_or(|e| e == email))
                    || !available_unkeyed.insert(email.clone()))
            {
                record.readiness = AccountReadiness::Limited {
                    reason: UNVERIFIED_SEAT.into(),
                    resets_at_secs: None,
                };
                reason = Some("identity_unverified".into());
            }
            let complete_comparison = uncertain.iter().all(|(peer, hint)| {
                peer == &id || matches!((&login,hint),(Some(a),Some(b)) if a!=b)
            });
            let alias = identity
                .as_ref()
                .and_then(|i| identities.get(i))
                .filter(|other| **other != id);
            let (status, reason) = if let Some(other) = alias {
                skipped.push(record.id.clone());
                let next = AccountReadiness::Limited {
                    reason: DUPLICATE_SEAT.to_owned(),
                    resets_at_secs: None,
                };
                if known.is_some()
                    && let Some(prior) = ledger.get_account(&id)
                    && let readiness = provider_readiness(prior)
                    && *readiness != AccountReadiness::SignedOut
                    && !vapor_core::ranking::operator_hold(&readiness)
                    && *readiness != next
                    && let Some(updated) = ledger.observe_account_readiness(&id, next)
                {
                    let final_row = set_recheck_facet(ledger, &id, None).unwrap_or(updated);
                    changed.push(final_row);
                }
                id = other.clone();
                (ImportStatus::Alias, Some("duplicate".into()))
            } else {
                let was_known = known.is_some();
                if was_known {
                    skipped.push(record.id.clone());
                    if provider == ProviderKind::Claude
                        && let Some(current) = ledger.get_account(&id)
                    {
                        // The provider command ran outside the ledger lock. Reconcile only
                        // the enrollment and authentication state it was collected against.
                        let unchanged = self.claude_baseline.iter().any(|old| {
                            old.id == id
                                && old.config_dir == current.config_dir
                                && old.host_id == current.host_id
                                && old.pinned_host == current.pinned_host
                                && old.readiness == current.readiness
                        });
                        let same_enrollment =
                            self.enrollment_revisions.as_ref().is_none_or(|versions| {
                                versions.get(&id).copied() == ledger.account_revision(&id)
                            });
                        if unchanged && same_enrollment {
                            let next = crate::claude_auth::updated(
                                &provider_readiness(current),
                                &record.readiness,
                            );
                            let clear = current.usage.is_some()
                                && (next.is_some()
                                    || record.readiness == AccountReadiness::SignedOut);
                            let mut updated =
                                next.and_then(|next| ledger.observe_account_readiness(&id, next));
                            if clear {
                                updated = ledger.clear_account_usage(&id);
                            }
                            if let Some(row) = updated {
                                changed.push(row);
                            }
                        }
                        // Report the state that was actually left in the pool.
                        if let Some(row) = ledger.get_account(&id) {
                            reason = match &row.readiness {
                                AccountReadiness::SignedOut => Some("signed_out".into()),
                                AccountReadiness::Held { .. } => Some("held".into()),
                                AccountReadiness::Limited { .. } => Some("unavailable".into()),
                                AccountReadiness::Ready => None,
                            };
                        }
                    }
                    if let Some(prior) = ledger.get_account(&id)
                        && prior.provider == ProviderKind::Codex
                        && record.provider == ProviderKind::Codex
                    {
                        let readiness = provider_readiness(prior).into_owned();
                        let recheck_since = prior
                            .facets
                            .get(RECHECK_SEAT_SINCE)
                            .and_then(|v| v.as_u64());
                        // A missing or inconclusive comparison cannot clear a prior block.
                        let rechecking = rechecking_seat(&readiness);
                        let needs_identity = rechecking || needs_verified_seat(&readiness);
                        // Only a previously eligible login can reuse the initial
                        // distinct-email check. Duplicate seats need a verified key.
                        let distinct_native = rechecking
                            && login.is_some()
                            && record.readiness == AccountReadiness::Ready;
                        let no_email_collision = login.is_some()
                            && uncertain
                                .iter()
                                .all(|(peer, hint)| peer == &id || hint.as_ref() != login.as_ref());
                        let same_dir_in_uncertain = uncertain.keys().any(|peer_id| {
                            peer_id != &id
                                && ledger.get_account(peer_id).is_some_and(|peer| {
                                    same_config_dir(
                                        peer.config_dir.as_deref(),
                                        record.config_dir.as_deref(),
                                    )
                                })
                        });
                        let fallback_expired = rechecking
                            && !retired_lease_active
                            && !same_dir_in_uncertain
                            && record.readiness == AccountReadiness::Ready
                            && no_email_collision
                            && recheck_since.is_some_and(|since| {
                                now_secs.saturating_sub(since) >= RECHECK_SEAT_FALLBACK_SECS
                            });
                        let recovered = needs_identity
                            && (rechecking || !retired_lease_active)
                            && ((complete_comparison && (identity.is_some() || distinct_native))
                                || fallback_expired);
                        if reason.is_none() && needs_identity && !recovered {
                            reason = Some("unavailable".into());
                        }
                        let refresh_native = prior.config_dir.as_deref().map(clean_path)
                            == record.config_dir.as_deref().map(clean_path)
                            && (recovered
                                || readiness == AccountReadiness::Ready
                                || matches!(&readiness, AccountReadiness::Limited { reason, .. } if reason == "Local login unavailable"));
                        if refresh_native && readiness != record.readiness {
                            if let Some(updated) =
                                ledger.observe_account_readiness(&id, record.readiness)
                            {
                                let final_row =
                                    set_recheck_facet(ledger, &id, None).unwrap_or(updated);
                                changed.push(final_row);
                            }
                        } else if rechecking
                            && !recovered
                            && recheck_since.is_none()
                            && let Some(stamped) = set_recheck_facet(ledger, &id, Some(now_secs))
                        {
                            changed.push(stamped);
                        } else if !rechecking
                            && recheck_since.is_some()
                            && let Some(cleaned) = set_recheck_facet(ledger, &id, None)
                        {
                            changed.push(cleaned);
                        }
                    }
                } else {
                    let (added, skips) = ledger.import_accounts(vec![record]);
                    changed.extend(added.iter().cloned());
                    imported.extend(added);
                    skipped.extend(skips);
                }
                if let Some(i) = identity {
                    identities.insert(i, id.clone());
                }
                (
                    if reason.is_some() {
                        ImportStatus::Unavailable
                    } else if was_known {
                        ImportStatus::Existing
                    } else {
                        ImportStatus::Imported
                    },
                    reason,
                )
            };
            self.notices.push(ImportInventoryRow {
                provider,
                account_id: Some(id),
                source,
                status,
                reason,
            });
        }
        AppliedImport {
            response: ImportAccountsResponse {
                imported,
                skipped,
                inventory: self.notices,
            },
            changed,
            native_displays: self.native_displays,
        }
    }
}

fn clean_path(raw: &str) -> &str {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() && !raw.trim().is_empty() {
        "/"
    } else {
        trimmed
    }
}

fn same_config_dir(a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a.map(clean_path), b.map(clean_path)) else {
        return false;
    };
    if a == b {
        return true;
    }
    matches!(
        (Path::new(a).canonicalize(), Path::new(b).canonicalize()),
        (Ok(ca), Ok(cb)) if ca == cb
    )
}

fn existing(ledger: &PoolLedger, record: &AccountRecord) -> Option<AccountId> {
    ledger
        .get_account(&record.id)
        .map(|a| a.id.clone())
        .or_else(|| {
            let path = record.config_dir.as_deref()?;
            ledger
                .accounts()
                .find(|a| {
                    a.config_dir
                        .as_deref()
                        .is_some_and(|d| clean_path(d) == clean_path(path))
                })
                .map(|a| a.id.clone())
        })
}
