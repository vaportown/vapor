// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

/// Only a new login needs saving. Adding an exclusive slot can also change its owner.
pub enum Addition {
    Existing(AccountRecord),
    New { promoted: Option<AccountRecord> },
}

/// [usage.actions] Ordinary saves, including pre-upgrade clients with a stale
/// copy of the pool, cannot create or remove a private login or pick a default.
pub fn guard_login_edit(
    ledger: &PoolLedger,
    row: &mut AccountRecord,
    allocate: bool,
) -> std::io::Result<()> {
    use vapor_proto::{AGY_DEFAULT, AGY_PROFILE, ExclusiveSlotMeta};
    let saved = (!allocate).then(|| ledger.get_account(&row.id)).flatten();
    if row.provider == ProviderKind::Grok || saved.is_some_and(|r| r.provider == ProviderKind::Grok)
    {
        guard_grok_login(ledger, row, saved, allocate)?;
    }
    let address = ExclusiveSlotMeta::email_for(row);
    if row.facets.contains_key(AGY_PROFILE)
        || saved.is_some_and(AccountRecord::has_agy_profile)
        || row.provider == ProviderKind::Antigravity
            && ledger.accounts().any(|other| {
                other.has_agy_profile()
                    && (row.config_dir.is_some() && row.config_dir == other.config_dir
                        || address
                            .as_deref()
                            .zip(other.last_email())
                            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
            })
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "Use `vapor harness login <id> --private` in your terminal for this Antigravity login.",
        ));
    }
    row.facets.remove(AGY_DEFAULT);
    if row.provider == ProviderKind::Antigravity && saved.is_some_and(AccountRecord::agy_default) {
        row.facets.insert(AGY_DEFAULT.into(), true.into());
    }
    Ok(())
}

/// [usage.actions] Check under the ledger lock. A sign-in can finish after a
/// provider restriction arrives, or while a pause from an earlier release applies.
pub fn keep_login_restriction(live: &AccountRecord, edit: &AccountRecord) -> bool {
    same_login(live, edit)
        && (vapor_core::ranking::operator_hold(&live.readiness)
            || crate::interrupted::account_held(live))
}

const GROK_FOLDER_TAKEN: &str = "Another Grok subscription uses this folder.";

/// The same folder and subscription may be saved twice. A second folder for
/// that subscription must not create room in the pool, and a new subscription
/// cannot inherit the sessions and limits of a saved profile. [usage.actions]
fn guard_grok_login(
    ledger: &PoolLedger,
    row: &AccountRecord,
    saved: Option<&AccountRecord>,
    allocate: bool,
) -> std::io::Result<()> {
    use crate::grok::binding;
    use std::io::{Error, ErrorKind::WouldBlock};

    let subject = binding(row);
    if saved.is_some_and(|prior| !same_login(prior, row) || binding(prior) != subject) {
        return Err(Error::new(
            WouldBlock,
            "Keep the original Grok subscription and folder. Run `vapor harness login grok` to add a login.",
        ));
    }
    if subject.is_none()
        || row
            .config_dir
            .as_deref()
            .is_none_or(|dir| !Path::new(dir).is_absolute())
    {
        return Err(Error::new(
            WouldBlock,
            "Run `vapor harness login grok` to verify this subscription in its own folder.",
        ));
    }
    for prior in ledger.accounts().filter(|prior| {
        prior.provider == ProviderKind::Grok
            && prior.host_id == row.host_id
            && prior.pinned_host == row.pinned_host
    }) {
        let same_folder = same_directory(prior, row);
        if binding(prior) == subject {
            if !same_folder || (!allocate && prior.id != row.id) {
                return Err(Error::new(
                    WouldBlock,
                    "Vapor already has this Grok subscription. Run `vapor harness ls` to find the login.",
                ));
            }
        } else if same_folder {
            return Err(Error::new(WouldBlock, GROK_FOLDER_TAKEN));
        }
    }
    Ok(())
}

fn same_login(live: &AccountRecord, edit: &AccountRecord) -> bool {
    live.provider == edit.provider
        && (live.config_dir.as_deref().is_none_or(str::is_empty)
            || live.config_dir == edit.config_dir)
}

// [usage.actions] A second folder doesn't turn one subscription into two.
#[test]
fn a_second_grok_profile_needs_its_own_subscription() {
    let login = |folder, key: &str| {
        crate::import::signed_in(
            ProviderKind::Grok,
            Some(Path::new(folder)),
            "dev@example.org",
            Some(key),
        )
    };
    let mut ledger = PoolLedger::new();
    let first = login("/one", &"a".repeat(64));
    ledger.upsert_account(first.clone());
    let mut copy = login("/two", &"a".repeat(64));
    let mut other = login("/one", &"b".repeat(64));
    for allocate in [true, false] {
        assert!(guard_login_edit(&ledger, &mut first.clone(), allocate).is_ok());
        if !allocate {
            copy.id = AccountId("second".into());
        }
        let duplicate = guard_login_edit(&ledger, &mut copy, allocate).unwrap_err();
        assert!(duplicate.to_string().contains("already"), "{duplicate}");
        let mismatch = guard_login_edit(&ledger, &mut other, allocate).unwrap_err();
        assert!(mismatch.to_string().contains("folder"), "{mismatch}");
    }
    let mut new_login = login("/two", &"b".repeat(64));
    assert!(guard_login_edit(&ledger, &mut new_login, true).is_ok());
}

#[test]
fn private_agy_login_leaves_the_shared_slot_free() {
    use vapor_proto::{ExclusiveSlotMeta, ExclusiveSlotState};
    let mut shared = AccountRecord {
        id: AccountId("agy:shared".into()),
        provider: ProviderKind::Antigravity,
        host_id: None,
        pinned_host: None,
        label: "Shared".into(),
        facets: Default::default(),
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: false,
    };
    ExclusiveSlotMeta {
        state: ExclusiveSlotState::Active,
        email: Some("shared@example.org".into()),
        browser_profile: None,
        last_active_at_secs: None,
        last_switch_error: None,
    }
    .apply_to_record(&mut shared);
    let mut private = shared.clone();
    private.id = AccountId("agy:private".into());
    private.config_dir = Some("/tmp/private/.gemini/antigravity-cli".into());
    private.facets.insert(
        vapor_proto::AGY_PROFILE.into(),
        serde_json::json!({"email":"private@example.org", "version":"1.6.7"}),
    );
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(private);
    prepare_add(&mut ledger, &mut shared, None, None, None).unwrap();
    assert_eq!(
        ExclusiveSlotMeta::from_record(&shared).unwrap().state,
        ExclusiveSlotState::Active
    );
}

/// [usage.actions] A sign-in that saw an old pause has no new status or
/// meter to report. Reconcile its details with the login under the write lock.
pub fn keep_login_status(ledger: &PoolLedger, edit: &mut AccountRecord) -> std::io::Result<()> {
    let live = ledger
        .get_account(&edit.id)
        .filter(|row| {
            same_login(row, edit)
                && row.host_id == edit.host_id
                && row.pinned_host == edit.pinned_host
        })
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "The login changed. Reopen Usage and try again.",
            )
        })?;
    // Keep the current login, including details the screen never receives.
    // A renewal can change its display name or supply a missing folder.
    // Antigravity also records which login owns the shared sign-in.
    let slot = vapor_proto::ExclusiveSlotMeta::from_record(edit);
    *edit = AccountRecord {
        label: std::mem::take(&mut edit.label),
        config_dir: edit.config_dir.take(),
        ..live.clone()
    };
    if edit.provider == ProviderKind::Antigravity
        && let Some(slot) = slot
    {
        slot.apply_to_record(edit);
    }
    Ok(())
}

/// The login's ID is also its Vapor Browser profile. Prefer a recorded folder.
/// Only Claude Code's own settings can tie a legacy login to its default folder.
fn folder_owner<'a>(
    rows: impl Iterator<Item = &'a AccountRecord>,
    provider: ProviderKind,
    folder: &Path,
    home: Option<&Path>,
    name: &str,
) -> Option<&'a AccountRecord> {
    use crate::claude_auth::{address_in_name, same_folder, unsaved_folder};
    let mut legacy = None;
    for row in rows.filter(|row| row.provider == provider) {
        if let Some(dir) = row.config_dir.as_deref().filter(|d| !d.is_empty()) {
            if same_folder(folder, Path::new(dir)) {
                return Some(row);
            }
        } else if provider == ProviderKind::Claude
            && let Some(address) = address_in_name(&row.label)
            && address_in_name(name).is_some_and(|other| address.eq_ignore_ascii_case(other))
        {
            legacy.get_or_insert(row);
        }
    }
    let (row, home) = (legacy?, home?);
    if !same_folder(folder, &home.join(".claude")) {
        return None;
    }
    unsaved_folder(row, home).map(|_| row)
}

/// Match a local folder or pick the first available ID under the same ledger write lock.
/// A new exclusive slot must not displace a live peer on its host.
pub fn prepare_add(
    ledger: &mut PoolLedger,
    record: &mut AccountRecord,
    installation: Option<&HostId>,
    home: Option<&Path>,
    claude: Option<&vapor_proto::ClaudeAdd>,
) -> std::io::Result<Addition> {
    use crate::claude_auth::{address_in_name, folder_address};
    use std::io::{Error, ErrorKind::WouldBlock};
    use vapor_proto::{ExclusiveSlotMeta, ExclusiveSlotState, ProviderConcurrency};
    let hostname = crate::host_identity::local_hostname();
    let local =
        |row: &AccountRecord| crate::host_identity::local_enrollment(row, installation, &hostname);
    let claude = claude.filter(|_| record.provider == ProviderKind::Claude && local(record));
    let name = claude.map_or(record.label.as_str(), |add| &add.address);
    let inferred = claude
        .filter(|_| record.config_dir.is_none())
        .and_then(|add| add.inferred_folder.as_deref());
    if let Some(folder) = inferred {
        if !home
            .and_then(|home| folder_address(Path::new(folder), home))
            .is_some_and(|address| address.eq_ignore_ascii_case(name))
        {
            return Err(Error::new(
                WouldBlock,
                "The Claude sign-in changed. Check the login and try again.",
            ));
        }
        record.config_dir = Some(folder.to_owned());
    }
    // Two screens may both have discovered the login before either one saved it.
    if local(record)
        && let Some(folder) = record.config_dir.as_deref().filter(|dir| !dir.is_empty())
        && let Some(saved) = folder_owner(
            ledger.accounts().filter(|row| local(row)),
            record.provider,
            Path::new(folder),
            home,
            name,
        )
    {
        if record.provider == ProviderKind::Grok
            && crate::grok::binding(saved) != crate::grok::binding(record)
        {
            return Err(Error::new(WouldBlock, GROK_FOLDER_TAKEN));
        }
        if let Some(folder) = inferred {
            // Claude Code can use two macOS logins for the default folder.
            // If both are enrolled, a name like “Work” cannot tell them apart.
            let conflict = match saved.last_email().or_else(|| address_in_name(&saved.label)) {
                Some(address) => !address.eq_ignore_ascii_case(name),
                None => home.is_some_and(|home| {
                    crate::claude_auth::same_folder(Path::new(folder), &home.join(".claude"))
                        && ledger.accounts().any(|row| {
                            row.provider == ProviderKind::Claude
                                && row.config_dir.as_deref().is_none_or(str::is_empty)
                                && local(row)
                        })
                }),
            };
            if conflict {
                return Err(Error::new(
                    WouldBlock,
                    "Another Claude login uses this folder. Check `vapor harness ls` and choose a login with --id.",
                ));
            }
        }
        return Ok(Addition::Existing(saved.clone()));
    }
    let used = ledger.accounts().map(|a| a.id.clone()).collect();
    record.id = crate::import::next_unique_account_id(record.id.clone(), &used);
    if record.provider.concurrency_mode() == ProviderConcurrency::ExclusiveHostSlot
        && let Some(mut slot) = ExclusiveSlotMeta::from_record(record)
    {
        let on_this_host = local(record);
        if ledger.accounts().any(|other| {
            other.provider == record.provider
                && !other.has_agy_profile()
                && (if on_this_host {
                    local(other)
                } else {
                    let target = record.pinned_host.as_ref().or(record.host_id.as_ref());
                    other.pinned_host.as_ref() == target || other.host_id.as_ref() == target
                })
                && ExclusiveSlotMeta::from_record(other)
                    .is_none_or(|m| m.state != ExclusiveSlotState::Parked)
        }) {
            slot.state = ExclusiveSlotState::Parked;
        }
        slot.browser_profile
            .get_or_insert_with(|| record.id.0.clone());
        slot.apply_to_record(record);
        // A lone legacy profile owns the slot implicitly. Make that ownership
        // explicit before a second row makes the local login ambiguous.
        if on_this_host
            && slot.state == ExclusiveSlotState::Parked
            && let Some(mut owner) =
                crate::antigravity::native_owner(ledger.accounts().filter(|a| local(a)))
                    .filter(|a| {
                        crate::import::is_local_antigravity_id(&a.id.0)
                            && !a.facets.contains_key(vapor_proto::EXCLUSIVE_SLOT_FACET)
                    })
                    .cloned()
        {
            ExclusiveSlotMeta {
                state: ExclusiveSlotState::Active,
                email: None,
                browser_profile: None,
                last_active_at_secs: None,
                last_switch_error: None,
            }
            .apply_to_record(&mut owner);
            ledger.upsert_account(owner.clone());
            return Ok(Addition::New {
                promoted: Some(owner),
            });
        }
    }
    Ok(Addition::New { promoted: None })
}

#[derive(Default)]
pub struct LocalAccountInventory {
    notices: Vec<ImportInventoryRow>,
    candidates: Vec<Candidate>,
    enrollment_revisions: Option<BTreeMap<AccountId, u64>>,
    native_displays: Vec<NativeCodexDisplay>,
    native_baseline: Vec<AccountRecord>,
    home_host: Option<HostId>,
}

struct Candidate {
    reason: Option<String>,
    record: AccountRecord,
    identity: Option<String>,
    source: ImportSource,
    login: Option<String>,
    /// The helper gave no answer while the credential file was in place, so an
    /// earlier ready reading stands.
    unanswered: bool,
}

#[derive(Clone, Default)]
enum LoginAnswer {
    SignedIn(crate::codex_rpc::OnboardingLogin),
    /// The helper reported no usable login, or the scan covers another user's home.
    #[default]
    Absent,
    /// The helper gave no answer in time, which says nothing about the login.
    Unanswered,
}

#[derive(Copy, Clone)]
pub enum Reconcile {
    Import,
    Enrolled,
    /// Compare enrolled Codex seats without querying other providers.
    CodexSeats,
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
            host_id: Some(host_id),
            ..Self::new(ledger)
        }
    }

    pub fn discover(self, home: &std::path::Path) -> LocalAccountInventory {
        self.discover_for(home, Reconcile::Import)
    }

    pub fn discover_for(self, home: &std::path::Path, scope: Reconcile) -> LocalAccountInventory {
        let loaded_host = self
            .host_id
            .or_else(|| crate::host_identity::load_host_id(home));
        let mut inventory =
            discover_local_inventory_for_host(home, &self.accounts, loaded_host.as_ref(), scope);
        inventory.enrollment_revisions = Some(self.revisions);
        inventory
    }
}

fn same_directory(a: &AccountRecord, b: &AccountRecord) -> bool {
    a.config_dir.as_deref().map(Path::new) == b.config_dir.as_deref().map(Path::new)
}

fn enrollment<'a>(rows: &'a [AccountRecord], record: &AccountRecord) -> Option<&'a AccountRecord> {
    rows.iter().find(|row| row.id == record.id).or_else(|| {
        record.config_dir.as_ref()?;
        rows.iter().find(|row| same_directory(row, record))
    })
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
        if let Some(matched) = enrollment(existing, candidate)
            && same_directory(matched, candidate)
        {
            matched_existing.insert(matched.id.clone());
        }
    }

    for row in existing {
        if row.provider != ProviderKind::Codex
            || is_retired_managed_codex(row)
            || row.readiness == AccountReadiness::SignedOut
            || !crate::host_identity::local_enrollment(row, host_id, hostname)
            || matched_existing.contains(&row.id)
        {
            continue;
        }
        let Some(raw_dir) = row.config_dir.as_deref() else {
            continue;
        };
        if clean_path(raw_dir).is_empty() {
            continue;
        }
        // A standard folder can claim this ID at a different path. Read the
        // enrolled directory as well, then reject the conflicting observation.
        matched_existing.insert(row.id.clone());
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
    bin: &str,
    same_user: bool,
    compare: bool,
) -> Vec<(Option<ProfileStamp>, LoginAnswer)> {
    let mut stamps: Vec<Option<ProfileStamp>> = vec![None; accounts.len()];
    let mut unique_paths: Vec<(&Path, Vec<usize>)> = Vec::new();
    // Import checks for conflicts more broadly. A native observation belongs
    // only to its directory, including Unix spaces and backslashes.
    let mut by_path: BTreeMap<&Path, usize> = BTreeMap::new();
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
            let slot = by_path.entry(path).or_insert_with(|| {
                unique_paths.push((path, Vec::new()));
                unique_paths.len() - 1
            });
            unique_paths[*slot].1.push(idx);
        }
    }

    let mut logins = vec![LoginAnswer::Absent; accounts.len()];
    if !unique_paths.is_empty() {
        let deadline = Instant::now() + Duration::from_secs(12);
        let next = AtomicUsize::new(0);
        let workers = unique_paths.len().min(4);
        let worker_results: Vec<Vec<(usize, LoginAnswer)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut local = Vec::new();
                        loop {
                            let pos = next.fetch_add(1, Ordering::Relaxed);
                            let Some((path, _)) = unique_paths.get(pos) else {
                                break;
                            };
                            let remaining = deadline
                                .saturating_duration_since(Instant::now())
                                .min(Duration::from_secs(5));
                            // A profile whose turn comes after the deadline was not asked.
                            let login = match (!remaining.is_zero()).then(|| {
                                crate::codex_rpc::onboarding_login(bin, path, compare, remaining)
                            }) {
                                Some(Ok(Some(login))) => LoginAnswer::SignedIn(login),
                                Some(Ok(None)) => LoginAnswer::Absent,
                                Some(Err(_)) | None => LoginAnswer::Unanswered,
                            };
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
                for &idx in &unique_paths[pos].1 {
                    logins[idx] = login.clone();
                }
            }
        }
    }

    stamps.into_iter().zip(logins).collect()
}

/// Refresh local displays in the same bounded batch as onboarding. Use
/// the effective credential store. The billing probe pins a different one.
pub fn codex_displays(
    rows: &[AccountRecord],
    bin: &str,
    now: u64,
    compare: bool,
) -> Vec<NativeCodexDisplay> {
    let results = probe_codex_logins(rows, bin, true, compare);
    rows.iter()
        .zip(results)
        .filter_map(|(row, (stamp, login))| {
            let LoginAnswer::SignedIn(login) = login else {
                return None;
            };
            NativeCodexDisplay::capture(row, stamp?, &login, now, compare)
        })
        .collect()
}

/// Read the declared local profile sources. Other machines' directories and
/// credential stores are never scanned. Import callers own the ledger mutation.
pub fn discover_local_inventory(
    home: &std::path::Path,
    existing: &[AccountRecord],
) -> LocalAccountInventory {
    let loaded_host = crate::host_identity::load_host_id(home);
    discover_local_inventory_for_host(home, existing, loaded_host.as_ref(), Reconcile::Import)
}

fn discover_local_inventory_for_host(
    home: &Path,
    existing: &[AccountRecord],
    host_id: Option<&HostId>,
    scope: Reconcile,
) -> LocalAccountInventory {
    let mut out = LocalAccountInventory {
        home_host: host_id.cloned(),
        ..Default::default()
    };
    let hostname = crate::host_identity::local_hostname();
    let mut accounts = crate::import::discover(home, matches!(scope, Reconcile::Import));
    if matches!(scope, Reconcile::CodexSeats) {
        accounts.retain(|row| row.provider == ProviderKind::Codex);
    }
    include_enrolled_local_codex(&mut accounts, existing, host_id, &hostname);
    let bin = crate::program(ProviderKind::Codex);
    let claude = crate::claude_auth::bin();
    out.native_baseline = existing
        .iter()
        .filter(|row| {
            row.provider.concurrency_mode() == vapor_proto::ProviderConcurrency::ConcurrentProfiles
        })
        .cloned()
        .collect();
    let same_user = std::env::var_os("HOME").is_some_and(|value| Path::new(&value) == home);
    let mut codex = accounts
        .iter()
        .filter(|r| r.provider == ProviderKind::Codex);
    let first = codex.next();
    let retired_active = existing.iter().any(|row| {
        crate::host_identity::local_enrollment(row, host_id, &hostname) && retired_in_use(row)
    });

    // A former alias can be the last profile on disk. Its email alone
    // cannot clear the block, even when there is no peer left to scan.
    let compare = codex.next().is_some()
        || (!retired_active
            && first.is_some_and(|candidate| {
                existing.iter().any(|row| {
                    row.provider == ProviderKind::Codex
                        && same_directory(row, candidate)
                        && needs_verified_seat(&provider_readiness(row))
                })
            }));
    let mut codex_results = probe_codex_logins(&accounts, &bin, same_user, compare);
    // Slow Codex profiles cannot spend Claude's sign-in budget.
    let claude_deadline = Instant::now() + Duration::from_secs(6);
    let root = home.join(".config/vapor/profiles");
    let mut used_ids: BTreeSet<AccountId> = existing
        .iter()
        .map(|row| row.id.clone())
        .chain(accounts.iter().map(|row| row.id.clone()))
        .collect();
    for (idx, mut record) in accounts.into_iter().enumerate() {
        // Claude can supply an email label even when the status command is
        // unavailable. Its provisional slug can name a different directory.
        if matches!(record.provider, ProviderKind::Claude | ProviderKind::Grok)
            && let Some(base) = crate::import::default_harness_id(record.provider, &record.label)
            && existing.iter().any(|row| row.id == record.id)
        {
            record.id = existing
                .iter()
                .find(|row| row.provider == record.provider && same_directory(row, &record))
                .map(|row| row.id.clone())
                .unwrap_or_else(|| crate::import::next_unique_account_id(base, &used_ids));
            used_ids.insert(record.id.clone());
        }
        let path = record.config_dir.as_deref().map(Path::new);
        let managed_by_vapor = path.is_some_and(|p| p.starts_with(&root));
        let mut use_address = |record: &mut AccountRecord, email: &str| {
            // Keep an enrolled directory's ID across sign-outs and account changes.
            if enrollment(existing, record).is_none()
                && let Some(base) = crate::import::default_harness_id(record.provider, email)
            {
                used_ids.remove(&record.id);
                record.id = crate::import::next_unique_account_id(base, &used_ids);
                used_ids.insert(record.id.clone());
            }
        };
        let mut key = None;
        let mut login_hint = None;
        let mut unanswered = false;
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
            let login = crate::claude_auth::status_login(status.as_ref());
            let name = match &login {
                crate::claude_auth::StatusLogin::SignedIn(email) => email,
                _ => &record.label,
            };
            if let Some(saved) = folder_owner(
                existing
                    .iter()
                    .filter(|row| crate::host_identity::local_enrollment(row, host_id, &hostname)),
                record.provider,
                path,
                Some(home),
                name,
            ) {
                // Keep the old shape so the revision and removal checks at commit
                // apply to the original enrollment, even for a symlink or a missing path.
                record.id.clone_from(&saved.id);
                record.config_dir.clone_from(&saved.config_dir);
            } else if let crate::claude_auth::StatusLogin::SignedIn(email) = login {
                use_address(&mut record, &email);
            }
        }
        if record.provider == ProviderKind::Codex && record.config_dir.is_some() {
            // Native helpers consult the OS user's keychain. When inspecting another home,
            // report the candidate without attributing the current user's login to it.
            let (stamp, login) = std::mem::take(&mut codex_results[idx]);
            // Signing out removes the credential file. A slow helper cannot hide that.
            unanswered = matches!(login, LoginAnswer::Unanswered) && stamp.is_some();
            if let LoginAnswer::SignedIn(login) = login {
                key = login.identity.clone();
                login_hint = Some(login.email.to_lowercase());
                use_address(&mut record, &login.email);
                if let Some(stamp) = stamp
                    && let Ok(time) =
                        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    && let Some(display) = NativeCodexDisplay::capture(
                        enrollment(existing, &record)
                            .filter(|old| same_directory(old, &record))
                            .unwrap_or(&record),
                        stamp,
                        &login,
                        time.as_secs(),
                        compare,
                    )
                {
                    out.native_displays.push(display);
                }
            } else {
                record.readiness = signed_out_of_codex();
            }
        }
        out.add_candidate(record, key, managed_by_vapor, login_hint, unanswered);
    }
    out
}

use crate::trail::valid_account_key as digest;

const DUPLICATE_SEAT: &str = "Duplicate provider seat";
const UNVERIFIED_SEAT: &str = "Local seat identity unavailable";
const RECHECK_SEAT: &str = "Checking local login";
const UNAVAILABLE: &str = "Local login unavailable";

/// A Codex profile that nobody is signed in to.
pub fn signed_out_of_codex() -> AccountReadiness {
    AccountReadiness::Limited {
        reason: UNAVAILABLE.into(),
        resets_at_secs: None,
    }
}

pub fn duplicate_readiness(state: &AccountReadiness) -> bool {
    matches!(state, AccountReadiness::Limited { reason, .. } if reason == DUPLICATE_SEAT)
}

/// Keep a restored profile out of routing until its seat has been compared.
pub fn checking_codex_seat() -> AccountReadiness {
    AccountReadiness::Limited {
        reason: RECHECK_SEAT.into(),
        resets_at_secs: None,
    }
}

pub fn rechecking_seat(state: &AccountReadiness) -> bool {
    matches!(state, AccountReadiness::Limited { reason, .. } if reason == RECHECK_SEAT)
}

fn needs_verified_seat(state: &AccountReadiness) -> bool {
    duplicate_readiness(state)
        || matches!(state, AccountReadiness::Limited { reason, .. } if reason == UNVERIFIED_SEAT)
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
    ledger.observe_account_readiness(id, checking_codex_seat());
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
        self.add_candidate(record, identity, vapor_profile, login, false);
    }

    fn add_candidate(
        &mut self,
        record: AccountRecord,
        identity: Option<String>,
        vapor_profile: bool,
        login: Option<String>,
        unanswered: bool,
    ) {
        let reason = match &record.readiness {
            AccountReadiness::SignedOut if record.provider == ProviderKind::Claude => {
                Some("signed_out".into())
            }
            AccountReadiness::Limited { reason, .. }
                if reason == UNAVAILABLE || reason == crate::claude_auth::UNVERIFIED =>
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
            unanswered,
        });
    }

    pub fn apply(self, ledger: &mut PoolLedger, now_secs: u64) -> AppliedImport {
        self.apply_for(ledger, Reconcile::Import, now_secs)
    }

    /// Use the same host for discovery and matching, from both the CLI and the daemon.
    pub fn apply_for(
        self,
        ledger: &mut PoolLedger,
        scope: Reconcile,
        now_secs: u64,
    ) -> AppliedImport {
        let host = self.home_host.clone();
        let hostname = crate::host_identity::local_hostname();
        self.reconcile(ledger, scope, now_secs, move |row| {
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
        let mut skipped = Vec::new();
        // Native commands ran outside the ledger lock. Discard a conflicting or
        // stale observation before it can vouch for another seat, change an
        // enrollment, or bring back a profile removed during an import.
        let mut rejected = BTreeSet::new();
        let conflicts = |row: &AccountRecord, record: &AccountRecord| {
            !local(row)
                || row.provider != record.provider
                || (record.provider == ProviderKind::Grok
                    && crate::grok::binding(row) != crate::grok::binding(record))
                || (record.provider.concurrency_mode()
                    == vapor_proto::ProviderConcurrency::ConcurrentProfiles
                    && !same_directory(row, record))
        };
        let mut conflict_notice = |candidate: &Candidate| {
            if candidate.record.provider == ProviderKind::Codex {
                rejected.insert(candidate.record.id.clone());
            }
            ImportInventoryRow {
                provider: candidate.record.provider,
                source: candidate.source,
                status: ImportStatus::Unavailable,
                account_id: None,
                reason: Some("conflict".into()),
            }
        };
        self.candidates.retain(|candidate| {
            let record = &candidate.record;
            if matches!(scope, Reconcile::CodexSeats) && record.provider != ProviderKind::Codex {
                return false;
            }
            let known = existing(ledger, record).and_then(|id| ledger.get_account(&id));
            let other_folder = record.provider == ProviderKind::Grok
                && ledger.accounts().any(|row| {
                    local(row)
                        && row.provider == ProviderKind::Grok
                        && !same_directory(row, record)
                        && crate::grok::binding(row) == crate::grok::binding(record)
                });
            let stale = matches!(record.provider, ProviderKind::Codex | ProviderKind::Grok) && {
                let original = enrollment(&self.native_baseline, record);
                original.is_some_and(|old| known.is_none_or(|row| row.id != old.id))
                    || self.enrollment_revisions.as_ref().is_some_and(|versions| {
                        known.is_some_and(|row| {
                            versions.get(&row.id).copied() != ledger.account_revision(&row.id)
                        })
                    })
            };
            if !other_folder && !stale && !known.is_some_and(|row| conflicts(row, record)) {
                return known.is_some() || matches!(scope, Reconcile::Import);
            }
            skipped.push(record.id.clone());
            self.notices.push(conflict_notice(candidate));
            false
        });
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
                                        if reason == UNAVAILABLE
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
                prior.is_none_or(|p| {
                    !matches!(p.readiness, AccountReadiness::Held { .. })
                        && !crate::interrupted::account_held(p)
                }),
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
        let mut changed = Vec::new();
        for candidate in self.candidates {
            // An earlier import in this pass may have claimed the ID or path.
            // Check again before assigning a login or restricting a duplicate.
            let known = existing(ledger, &candidate.record);
            if known
                .as_ref()
                .and_then(|id| ledger.get_account(id))
                .is_some_and(|row| conflicts(row, &candidate.record))
            {
                self.notices.push(conflict_notice(&candidate));
                skipped.push(candidate.record.id);
                continue;
            }
            let Candidate {
                mut record,
                source,
                identity,
                mut reason,
                login,
                unanswered,
            } = candidate;
            let provider = record.provider;
            let mut id = known.clone().unwrap_or_else(|| record.id.clone());
            // An explicit removal during discovery wins over the old native reading.
            if provider == ProviderKind::Claude
                && known.is_none()
                && enrollment(&self.native_baseline, &record).is_some()
            {
                skipped.push(record.id);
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
                    && !crate::interrupted::account_held(prior)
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
                        let unchanged = self.native_baseline.iter().any(|old| {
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
                        let rechecking = rechecking_seat(&readiness);
                        let needs_identity = rechecking || needs_verified_seat(&readiness);
                        // Only a previously eligible login can reuse the initial
                        // distinct-email check. Duplicate seats need a verified key.
                        let distinct_native = rechecking
                            && login.is_some()
                            && record.readiness == AccountReadiness::Ready;
                        let recovered = needs_identity
                            && (rechecking || !retired_lease_active)
                            && complete_comparison
                            && (identity.is_some() || distinct_native);
                        if reason.is_none() && needs_identity && !recovered {
                            reason = Some("unavailable".into());
                        }
                        let refresh_native = same_directory(prior, &record)
                            && (recovered
                                || *readiness == AccountReadiness::Ready
                                || matches!(readiness.as_ref(), AccountReadiness::Limited { reason, .. } if reason == UNAVAILABLE));
                        // An unanswered check is no evidence that a ready login left.
                        // The next check that the helper answers decides.
                        let kept = unanswered && *readiness == AccountReadiness::Ready;
                        if kept {
                            reason = None;
                        }
                        if refresh_native
                            && !kept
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
            self.notices.push(ImportInventoryRow {
                provider,
                account_id: Some(id),
                source,
                status,
                reason,
            });
        }
        self.native_displays.retain(|d| !rejected.contains(d.id()));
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

fn existing(ledger: &PoolLedger, record: &AccountRecord) -> Option<AccountId> {
    ledger
        .get_account(&record.id)
        .map(|a| a.id.clone())
        .or_else(|| {
            if record.provider == ProviderKind::Antigravity
                && crate::import::is_local_antigravity_id(&record.id.0)
            {
                ledger
                    .accounts()
                    .find(|a| {
                        a.provider == ProviderKind::Antigravity
                            && !a.has_agy_profile()
                            && crate::import::is_local_antigravity_id(&a.id.0)
                    })
                    .map(|a| a.id.clone())
            } else {
                None
            }
        })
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
