// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Relates the seats returned by a profile manager to local native accounts during import.
use crate::native_codex_display::{ManagedCodexDisplay, NativeCodexDisplay, ProfileStamp};
use std::collections::BTreeMap;
use vapor_core::PoolLedger;
use vapor_core::lease::provider_readiness;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ImportAccountsResponse, ImportInventoryRow,
    ImportSource, ImportStatus, ProviderKind,
};

pub use crate::managed_codex::ManagedCodexSeat as ManagedCandidate;

#[derive(Default)]
pub struct LocalAccountInventory {
    notices: Vec<ImportInventoryRow>,
    managed_displays: Vec<ManagedCodexDisplay>,
    legacy_managed: Vec<(AccountId, String, Option<AccountId>)>,
    missing_managed_reason: Option<&'static str>,
    candidates: Vec<Candidate>,
    enrollment_revisions: Option<BTreeMap<AccountId, u64>>,
    native_displays: Vec<NativeCodexDisplay>,
    claude_baseline: Vec<AccountRecord>,
}

struct Candidate {
    reason: Option<String>,
    record: AccountRecord,
    identity: Option<String>,
    source: ImportSource,
    login: Option<String>,
}

#[derive(Copy, Clone)]
pub enum Reconcile<'a> {
    Import,
    Enrolled,
    Qualify(&'a AccountId),
}

pub struct AppliedImport {
    pub response: ImportAccountsResponse,
    /// New accounts and provider-managed readiness transitions, for persistence and events.
    pub changed: Vec<AccountRecord>,
    pub native_displays: Vec<NativeCodexDisplay>,
    pub managed_displays: Vec<ManagedCodexDisplay>,
}

/// Capture the enrolled rows and their revisions together before starting native commands.
pub struct EnrollmentScan {
    accounts: Vec<AccountRecord>,
    revisions: BTreeMap<AccountId, u64>,
}

impl EnrollmentScan {
    pub fn new(ledger: &PoolLedger) -> Self {
        Self {
            accounts: ledger.accounts().cloned().collect(),
            revisions: ledger.account_revisions(),
        }
    }

    pub fn discover(self, home: &std::path::Path) -> LocalAccountInventory {
        let mut inventory = discover_local_inventory(home, &self.accounts);
        inventory.enrollment_revisions = Some(self.revisions);
        inventory
    }
}

/// Read the declared local profile sources. Other machines' directories and
/// credential stores are never scanned. Import callers own the ledger mutation.
pub fn discover_local_inventory(
    home: &std::path::Path,
    existing: &[AccountRecord],
) -> LocalAccountInventory {
    use crate::{codex_rpc, managed_codex};
    use std::path::Path;
    use std::time::{Duration, Instant};
    let mut out = LocalAccountInventory::default();
    let seats = match managed_codex::inventory(home) {
        Ok(seats) => {
            out.missing_managed_reason = Some("unavailable");
            seats
        }
        Err(_) => {
            out.missing_managed_reason = Some("authority_offline");
            out.notice(ImportSource::Managed, "authority_offline");
            Vec::new()
        }
    };
    out.collect_managed_aliases(home, existing);
    let accounts = crate::import::discover_local_accounts(home);
    let compare = !seats.is_empty()
        || accounts
            .iter()
            .filter(|r| r.provider == ProviderKind::Codex)
            .count()
            > 1;
    for seat in seats {
        out.add_managed(seat);
    }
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
    let mut codex_deadline = None;
    let same_user = std::env::var_os("HOME").is_some_and(|value| Path::new(&value) == home);
    let root = home.join(".config/vapor/profiles");
    for mut record in accounts {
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
        if record.provider == ProviderKind::Codex
            && let Some(path) = path
        {
            if managed_codex::owns_profile(home, path) {
                continue;
            }
            let remaining = codex_deadline
                .get_or_insert_with(|| Instant::now() + Duration::from_secs(10))
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(5));
            // Native helpers consult the OS user's keychain. When inspecting another home,
            // report the candidate without attributing the current user's login to it.
            let stamp = ProfileStamp::read(path);
            let login = if same_user && !remaining.is_zero() {
                codex_rpc::onboarding_login(&bin, path, compare, remaining)
            } else {
                None
            };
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

use crate::managed_codex::valid_key as digest;

const DUPLICATE_SEAT: &str = "Duplicate provider seat";
const UNVERIFIED_SEAT: &str = "Local seat identity unavailable";
const RECHECK_SEAT: &str = "Checking local login";

pub fn duplicate_readiness(state: &AccountReadiness) -> bool {
    matches!(state, AccountReadiness::Limited { reason, .. } if reason == DUPLICATE_SEAT)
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
                && (matches!(other.readiness, AccountReadiness::Held { .. })
                    || blocked_until(other, now_secs) > remaining)
        })
    {
        return false;
    }
    ledger.observe_account_readiness(
        id,
        AccountReadiness::Limited {
            reason: RECHECK_SEAT.into(),
            resets_at_secs: None,
        },
    );
    true
}

pub fn managed_readiness(ready: bool, reason: &str) -> AccountReadiness {
    if ready {
        AccountReadiness::Ready
    } else {
        AccountReadiness::Limited {
            resets_at_secs: None,
            reason: format!("Managed profile: {reason}"),
        }
    }
}

pub fn managed_readiness_owned(state: &AccountReadiness) -> bool {
    matches!(state, AccountReadiness::Ready)
        || matches!(state,AccountReadiness::Limited{reason,..} if reason.starts_with("Managed profile: "))
}

/// A restriction on new launches applies to every verified alias of this seat.
pub fn managed_blocks_alias(state: &AccountReadiness) -> bool {
    matches!(
        state,
        AccountReadiness::Limited { reason, .. }
            if matches!(reason.strip_prefix("Managed profile: "),
                Some("quota_limited" | "reserve_held" | "busy" | "other_machine"))
    )
}

/// Managed-seat failure reasons that only affect the manager's local folder or custody
/// state (not the underlying provider account or a machine/reserve policy).
pub fn managed_folder_blocked_reason(reason: &str) -> bool {
    matches!(reason, "needs_reconciliation" | "qualification_expired")
}

/// A folder fault normally allows a different local profile to take over.
/// During a cooldown keep the original profile responsible for the login.
/// After reset the next folder observation triggers a fresh comparison.
pub fn managed_folder_limited(
    row: &AccountRecord,
    observed: &AccountReadiness,
    now_secs: u64,
) -> bool {
    managed_folder_blocked_readiness(observed)
        && vapor_core::lease::account_quota_deadline(row, now_secs).is_some()
}

pub fn managed_folder_blocked_readiness(state: &AccountReadiness) -> bool {
    matches!(
        state,
        AccountReadiness::Limited { reason, .. }
            if reason
                .strip_prefix("Managed profile: ")
                .is_some_and(managed_folder_blocked_reason)
    )
}

impl LocalAccountInventory {
    pub fn notice(&mut self, source: ImportSource, reason: &str) {
        self.notices.push(ImportInventoryRow {
            provider: ProviderKind::Codex,
            account_id: None,
            source,
            status: ImportStatus::Unavailable,
            reason: Some(reason.to_owned()),
        });
    }

    pub fn collect_managed_aliases(&mut self, home: &std::path::Path, rows: &[AccountRecord]) {
        use std::path::Path;
        for row in rows.iter().filter(|r| r.provider == ProviderKind::Codex) {
            let Some(raw) = row.config_dir.as_ref() else {
                continue;
            };
            let path = Path::new(raw);
            if !crate::managed_codex::owns_profile(home, path) {
                continue;
            }
            let real = path.canonicalize().unwrap_or_else(|_| path.to_owned());
            let target = real.ancestors().find_map(|dir| {
                let key = dir.file_name()?.to_str()?;
                let parent = dir.parent()?.file_name()?.to_str()?;
                (digest(key) && matches!(parent, "codex-personal" | "codex-profiles"))
                    .then(|| AccountId(format!("codex:managed:{key}")))
            });
            self.legacy_managed
                .push((row.id.clone(), raw.clone(), target));
        }
    }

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

    pub fn add_managed(&mut self, seat: ManagedCandidate) {
        let reason = match seat.reason.as_str() {
            "ready" if seat.ready => None,
            s @ ("qualification_expired"
            | "needs_reconciliation"
            | "busy"
            | "quota_limited"
            | "other_machine"
            | "reserve_held"
            | "unavailable") => Some(s.to_owned()),
            _ => Some("unavailable".to_owned()),
        };
        let login = seat
            .label
            .contains('@')
            .then(|| seat.label.trim().to_lowercase());
        let display = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|t| ManagedCodexDisplay::new(&seat.profile_key, seat.label, t.as_secs()));
        let Some((display, placeholder)) =
            display.zip(ManagedCodexDisplay::placeholder(&seat.profile_key))
        else {
            self.notice(ImportSource::Managed, "unavailable");
            return;
        };
        self.managed_displays.push(display);
        self.candidates.push(Candidate {
            record: AccountRecord {
                facets: Default::default(),
                id: AccountId(format!("codex:managed:{}", seat.profile_key)),
                label: placeholder,
                provider: ProviderKind::Codex,
                host_id: None,
                pinned_host: None,
                config_dir: None,
                readiness: managed_readiness(
                    reason.is_none(),
                    reason.as_deref().unwrap_or("ready"),
                ),
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            },
            source: ImportSource::Managed,
            identity: seat.identity.filter(|s| digest(s)),
            login,
            reason,
        });
    }

    pub fn apply(self, ledger: &mut PoolLedger, now_secs: u64) -> AppliedImport {
        self.reconcile(ledger, Reconcile::Import, now_secs, |row| {
            row.host_id.is_none() && row.pinned_host.is_none()
        })
    }

    pub fn reconcile(
        mut self,
        ledger: &mut PoolLedger,
        scope: Reconcile<'_>,
        now_secs: u64,
        local: impl Fn(&AccountRecord) -> bool,
    ) -> AppliedImport {
        let target = if let Reconcile::Qualify(id) = scope {
            Some(id)
        } else {
            None
        };
        let mut target_receipt = None;
        if !matches!(scope, Reconcile::Import) {
            // Qualification and quota refresh operate only on enrollments still present at commit.
            self.candidates
                .retain(|c| existing(ledger, &c.record).is_some());
        }
        // An existing alias can only be released when other potentially local seats
        // have been accounted for. A timed-out or undiscovered canonical login is unknown.
        let mut checked = std::collections::BTreeSet::new();
        let mut uncertain = BTreeMap::new();
        let mut restricted_logins = std::collections::BTreeSet::new();
        for c in &mut self.candidates {
            if c.source == ImportSource::Managed
                && let Some(row) = ledger.get_account(&c.record.id)
                && local(row)
                && row.provider == ProviderKind::Codex
                && row.config_dir.is_none()
                && managed_folder_limited(row, &c.record.readiness, now_secs)
            {
                c.record.readiness = managed_readiness(false, "quota_limited");
                c.reason = Some("quota_limited".into());
            }
            // A denied or busy profile can return a configured login without a seat key.
            // Keep a native fallback with that login out of rotation until we can compare.
            if c.source == ImportSource::Managed
                && c.identity.is_none()
                && managed_blocks_alias(&c.record.readiness)
                && let Some(login) = &c.login
            {
                restricted_logins.insert(login.clone());
            }
            if c.record.provider == ProviderKind::Codex
                && let Some(id) = existing(ledger, &c.record)
            {
                checked.insert(id.clone());
                if c.identity.is_none() {
                    uncertain.insert(id, c.login.clone());
                }
            }
        }
        checked.extend(self.legacy_managed.iter().map(|(id, _, _)| id.clone()));
        for r in ledger.accounts().filter(|r| {
            local(r)
                && r.provider == ProviderKind::Codex
                && r.readiness != AccountReadiness::SignedOut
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
            .filter(|c| {
                c.record.provider == ProviderKind::Codex
                    && (c.source == ImportSource::Managed || c.identity.is_some())
            })
            .map(|c| c.login.clone())
            .collect();
        let mut available_unkeyed = std::collections::BTreeSet::new();
        // Apply holds and managed restrictions to the verified login before preferring
        // a live session or a previous choice. A folder fault can release a native alias.
        self.candidates.sort_by_key(|c| {
            let prior = existing(ledger, &c.record).and_then(|id| ledger.get_account(&id));
            let folder_blocked = c.source == ImportSource::Managed
                && c.reason
                    .as_deref()
                    .is_some_and(managed_folder_blocked_reason);
            // The owner must stay unavailable until the last restriction on
            // this login lifts, even if another profile has a live session.
            (
                !(c.source == ImportSource::Managed && managed_blocks_alias(&c.record.readiness)),
                prior.is_none_or(|p| !matches!(p.readiness, AccountReadiness::Held { .. })),
                std::cmp::Reverse(prior.and_then(|p| blocked_until(p, now_secs))),
                prior.is_none(),
                prior.is_none_or(|p| p.active_sessions == 0),
                folder_blocked,
                prior.is_some_and(|p| duplicate_readiness(&provider_readiness(p))),
                prior.is_none_or(|p| p.readiness != AccountReadiness::Ready),
                c.reason.is_some(),
                c.source != ImportSource::Managed,
            )
        });
        let mut identities = BTreeMap::<String, AccountId>::new();
        let mut imported = Vec::new();
        let mut skipped = Vec::new();
        let mut changed = Vec::new();
        if let Some(reason) = self.missing_managed_reason {
            let declared: std::collections::BTreeSet<_> = self
                .candidates
                .iter()
                .filter(|c| c.source == ImportSource::Managed)
                .map(|c| &c.record.id)
                .collect();
            let absent: Vec<_> = ledger
                .accounts()
                .filter(|r| {
                    local(r)
                        && r.provider == ProviderKind::Codex
                        && r.config_dir.is_none()
                        && r.id
                            .0
                            .strip_prefix(crate::managed_codex::PREFIX)
                            .is_some_and(digest)
                        && !declared.contains(&r.id)
                })
                .map(|r| (r.id.clone(), provider_readiness(r).into_owned()))
                .collect();
            for (id, prior) in absent {
                let next = managed_readiness(false, reason);
                if managed_readiness_owned(&prior)
                    && prior != next
                    && let Some(updated) = ledger.observe_account_readiness(&id, next)
                {
                    changed.push(updated);
                }
                self.notices.push(ImportInventoryRow {
                    provider: ProviderKind::Codex,
                    source: ImportSource::Managed,
                    status: ImportStatus::Unavailable,
                    account_id: Some(id),
                    reason: Some(reason.into()),
                });
            }
        }
        for (id, path, target) in self.legacy_managed {
            let Some(prior) = ledger.get_account(&id) else {
                continue;
            };
            if !local(prior)
                || prior.provider != ProviderKind::Codex
                || prior.config_dir.as_deref() != Some(path.as_str())
            {
                continue;
            }
            let limited = managed_readiness(false, "duplicate");
            let readiness = provider_readiness(prior);
            if !vapor_core::ranking::operator_hold(&readiness)
                && *readiness != AccountReadiness::SignedOut
                && *readiness != limited
                && let Some(updated) = ledger.observe_account_readiness(&id, limited)
            {
                changed.push(updated);
            }
            self.notices.push(ImportInventoryRow {
                provider: ProviderKind::Codex,
                source: ImportSource::Managed,
                status: ImportStatus::Alias,
                account_id: target.or(Some(id)),
                reason: Some("duplicate".into()),
            });
        }
        for candidate in self.candidates {
            let Candidate {
                mut record,
                source,
                identity,
                mut reason,
                login,
            } = candidate;
            let provider = record.provider;
            let requested = target == Some(&record.id);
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
                    || (source == ImportSource::Managed && prior.config_dir.is_some())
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
                && source != ImportSource::Managed
                && record.readiness == AccountReadiness::Ready
                && let Some(email) = &login
                && (restricted_logins.contains(email)
                    || (identity.is_none()
                        && (declared_logins
                            .iter()
                            .any(|other| other.as_ref().is_none_or(|e| e == email))
                            || !available_unkeyed.insert(email.clone()))))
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
                // Keep an alias's known restriction so another observation of the
                // same block does not trigger another inventory scan.
                let next =
                    if source == ImportSource::Managed && managed_blocks_alias(&record.readiness) {
                        record.readiness
                    } else {
                        AccountReadiness::Limited {
                            reason: DUPLICATE_SEAT.to_owned(),
                            resets_at_secs: None,
                        }
                    };
                if known.is_some()
                    && let Some(prior) = ledger.get_account(&id)
                    && let readiness = provider_readiness(prior)
                    && *readiness != AccountReadiness::SignedOut
                    && !vapor_core::ranking::operator_hold(&readiness)
                    && *readiness != next
                    && let Some(updated) = ledger.observe_account_readiness(&id, next)
                {
                    changed.push(updated);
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
                        let readiness = provider_readiness(prior);
                        // A missing or inconclusive comparison cannot clear a prior block.
                        let rechecking = matches!(readiness.as_ref(),
                            AccountReadiness::Limited { reason, .. } if reason == RECHECK_SEAT);
                        let needs_identity = rechecking
                            || duplicate_readiness(&readiness)
                            || matches!(readiness.as_ref(), AccountReadiness::Limited { reason, .. } if reason == UNVERIFIED_SEAT);
                        // Only a previously eligible login can reuse the initial
                        // distinct-email check. Duplicate seats need a verified key.
                        let distinct_native = rechecking
                            && source != ImportSource::Managed
                            && login.is_some()
                            && record.readiness == AccountReadiness::Ready;
                        let recovered = needs_identity
                            && complete_comparison
                            && (identity.is_some() || distinct_native);
                        let uncertain_promotion = source == ImportSource::Managed
                            && record.readiness == AccountReadiness::Ready
                            && *readiness != AccountReadiness::Ready
                            && (!complete_comparison || identity.is_none());
                        if reason.is_none()
                            && (uncertain_promotion || (needs_identity && !recovered))
                        {
                            reason = Some("unavailable".into());
                        }
                        let refresh_managed = source == ImportSource::Managed
                            && prior.config_dir.is_none()
                            && !uncertain_promotion
                            && (recovered
                                || managed_readiness_owned(&readiness)
                                || (duplicate_readiness(&readiness)
                                    && managed_blocks_alias(&record.readiness)));
                        let refresh_native = source != ImportSource::Managed
                            && prior.config_dir == record.config_dir
                            && (recovered
                                || *readiness == AccountReadiness::Ready
                                || matches!(readiness.as_ref(), AccountReadiness::Limited { reason, .. } if reason == "Local login unavailable"));
                        if (refresh_managed || refresh_native)
                            && *readiness != record.readiness
                            && let Some(updated) =
                                ledger.observe_account_readiness(&id, record.readiness)
                        {
                            changed.push(updated);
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
            let receipt = ImportInventoryRow {
                provider,
                account_id: Some(id),
                source,
                status,
                reason,
            };
            if requested {
                target_receipt = Some(receipt.clone());
            }
            self.notices.push(receipt);
        }
        if let Some(target) = target {
            self.notices.retain(|row| {
                row.account_id.as_ref() == Some(target)
                    && row.source == ImportSource::Managed
                    && row.status == ImportStatus::Unavailable
            });
            if let Some(receipt) = target_receipt {
                self.notices = vec![receipt];
            }
            imported.clear();
            skipped = vec![target.clone()];
        }
        AppliedImport {
            response: ImportAccountsResponse {
                imported,
                skipped,
                inventory: self.notices,
            },
            changed,
            native_displays: self.native_displays,
            managed_displays: self.managed_displays,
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
