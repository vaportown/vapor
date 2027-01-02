// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The native status line identifies the Google account behind this host's shared login.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, process::Stdio};
use tokio::process::Command;
use vapor_core::PoolLedger;
use vapor_os::host::NETWORK_ENV;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ExclusiveSlotMeta, ExclusiveSlotState, HostId,
    ProviderKind,
};

const MAX_AGE_SECS: u64 = 900;
// Leave time for a normal three-minute probe tick and for that native read to finish.
const REFRESH_AFTER_SECS: u64 = 11 * 60;
use vapor_proto::NATIVE_LOGIN as FACET;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct NativeLogin {
    email: String,
    plan: Option<String>,
}

impl NativeLogin {
    pub(crate) fn email(&self) -> &str {
        &self.email
    }
}

/// A scan can invalidate an observation while the preceding native probe is finishing.
#[derive(Default)]
pub(crate) struct LoginCache {
    pub generation: u64,
    pub reading: Option<CachedLogin>,
}

impl LoginCache {
    pub fn clear(&mut self) -> Self {
        let previous = std::mem::take(self);
        self.generation = previous.generation.wrapping_add(1);
        previous
    }
}

/// Metadata can invalidate an address, but only the client can supply one.
/// A replacement can keep both the length and the modification time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SignInStamp {
    modified: std::time::SystemTime,
    length: u64,
    #[cfg(unix)]
    file: (u64, u64),
}

impl SignInStamp {
    pub fn read(home: &Path) -> Option<Self> {
        let meta = home
            .join(".gemini/antigravity-cli/antigravity-oauth-token-unified")
            .symlink_metadata()
            .ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            modified: meta.modified().ok()?,
            length: meta.len(),
            #[cfg(unix)]
            file: (meta.dev(), meta.ino()),
        })
    }
}

#[derive(Clone)]
pub(crate) struct CachedLogin {
    pub stamp: Option<SignInStamp>,
    account_id: vapor_proto::AccountId,
    login: Option<NativeLogin>,
    pin: Option<HostId>,
    observed_at: u64,
    directory: Option<String>,
    host: Option<HostId>,
}

impl CachedLogin {
    pub(crate) fn subscription(&self) -> Option<String> {
        let login = self.login.as_ref()?;
        Some(crate::home::usage::plans::fingerprint(
            ProviderKind::Antigravity,
            &login.email.to_ascii_lowercase(),
            login.plan.as_deref(),
        ))
    }

    pub fn new(
        row: &AccountRecord,
        login: Option<NativeLogin>,
        stamp: Option<SignInStamp>,
    ) -> Self {
        Self {
            stamp,
            account_id: row.id.clone(),
            observed_at: crate::DaemonState::now_secs(),
            directory: row.config_dir.clone(),
            host: row.host_id.clone(),
            pin: row.pinned_host.clone(),
            login,
        }
    }

    fn matches(&self, row: &AccountRecord) -> bool {
        row.provider == ProviderKind::Antigravity
            && !row.has_agy_profile()
            && row.id == self.account_id
            && registered(row).is_none_or(|address| {
                self.login
                    .as_ref()
                    .is_some_and(|login| address.eq_ignore_ascii_case(login.email().trim()))
            })
            && row.config_dir == self.directory
            && row.host_id == self.host
            && row.pinned_host == self.pin
    }

    fn recent_for(&self, row: &AccountRecord, seconds: u64) -> bool {
        self.matches(row)
            && crate::DaemonState::now_secs().saturating_sub(self.observed_at) < seconds
    }

    pub fn fresh_for_probe(&self, row: &AccountRecord) -> bool {
        let retry_after = if self.login.is_some() {
            REFRESH_AFTER_SECS
        } else {
            60
        };
        self.recent_for(row, retry_after)
    }

    pub fn present(&self, row: &mut AccountRecord) {
        if let Some(login) = &self.login
            && self.recent_for(row, MAX_AGE_SECS)
        {
            if row.label == "Antigravity (local)" {
                row.label = format!("{} (local)", login.email);
            }
            row.facets.insert(
                FACET.into(),
                serde_json::json!({
                    "email": login.email, "plan": login.plan, "observed_at_secs": self.observed_at,
                }),
            );
        }
    }
}

/// A display facet can be the very reading we need to correct.
fn registration(row: &AccountRecord) -> Option<ExclusiveSlotMeta> {
    let slot = ExclusiveSlotMeta::from_record(row)?;
    (!slot.email.as_deref()?.trim().is_empty()).then_some(slot)
}

pub(crate) fn registered(row: &AccountRecord) -> Option<String> {
    registration(row)?
        .email
        .map(|email| email.trim().to_owned())
}

pub(crate) fn native_index(rows: &[AccountRecord], host: &HostId) -> Option<usize> {
    let owner = vapor_providers::antigravity::local_owner(
        rows.iter(),
        Some(host),
        &crate::state::local_hostname(),
    )?;
    crate::probe::antigravity_meter_owner(std::iter::once(owner))?;
    rows.iter().position(|row| row.id == owner.id)
}

fn matching_login<'a>(
    rows: impl Iterator<Item = &'a AccountRecord>,
    host: &HostId,
    active: &'a AccountRecord,
    login: Option<&NativeLogin>,
) -> Option<&'a AccountRecord> {
    // Older imports have no registered address to compare.
    let Some(address) = registered(active) else {
        return Some(active);
    };
    let email = login?.email().trim();
    if address.eq_ignore_ascii_case(email) {
        return Some(active);
    }
    let mut matches = registrations(rows, host, email);
    let only = matches.next()?;
    matches.next().is_none().then_some(only)
}

pub(crate) fn registrations<'a>(
    rows: impl Iterator<Item = &'a AccountRecord>,
    host: &HostId,
    email: &str,
) -> impl Iterator<Item = &'a AccountRecord> {
    rows.filter(move |row| {
        row.provider == ProviderKind::Antigravity
            && crate::trail::local_enrollment(row, host)
            && registered(row).is_some_and(|other| other.eq_ignore_ascii_case(email))
    })
}

/// The status line and the meter can finish in either order. Neither can
/// commit until we check both enrollments against the live ledger.
pub(crate) struct Check {
    pub generation: u64,
    pub previous: AccountId,
    pub owner: Option<AccountId>,
    pub reading: CachedLogin,
}

impl Check {
    pub fn new(
        rows: &[AccountRecord],
        host: &HostId,
        active: &AccountRecord,
        generation: u64,
        mut reading: CachedLogin,
    ) -> Option<Self> {
        if registered(active).is_some()
            && reading
                .login
                .as_ref()
                .is_none_or(|login| login.email().trim().is_empty())
        {
            return None;
        }
        let owner = matching_login(rows.iter(), host, active, reading.login.as_ref());
        if let Some(row) = owner {
            reading.account_id.clone_from(&row.id);
            reading.pin.clone_from(&row.pinned_host);
            reading.host.clone_from(&row.host_id);
        }
        Some(Self {
            generation,
            previous: active.id.clone(),
            owner: owner.map(|row| row.id.clone()),
            reading,
        })
    }

    /// A different or unregistered account can invalidate the old meter.
    pub fn changed(&self) -> bool {
        self.owner.as_ref() != Some(&self.previous)
    }

    pub fn unmatched_address(&self) -> Option<&str> {
        self.owner
            .is_none()
            .then_some(self.reading.login.as_ref()?.email())
    }

    pub fn current(
        &self,
        ledger: &PoolLedger,
        host: &HostId,
        revisions: &BTreeMap<AccountId, u64>,
        cache: &LoginCache,
    ) -> bool {
        self.generation == cache.generation
            && std::iter::once(&self.previous)
                .chain(&self.owner)
                .all(|id| revisions.get(id).copied() == ledger.account_revision(id))
            && vapor_providers::antigravity::local_owner(
                ledger.accounts(),
                Some(host),
                &crate::state::local_hostname(),
            )
            .filter(|active| active.id == self.previous)
            .is_some_and(|active| {
                matching_login(ledger.accounts(), host, active, self.reading.login.as_ref())
                    .map(|row| &row.id)
                    == self.owner.as_ref()
            })
    }

    pub fn apply(&self, ledger: &mut PoolLedger, cache: &LoginCache, now: u64) {
        let Some(owner) = &self.owner else {
            if discard_unconfirmed(ledger, &self.previous, cache, now) {
                // Clearing a meter alone does not bump the enrollment revision.
                ledger.upsert_account(ledger.get_account(&self.previous).unwrap().clone());
            }
            return;
        };
        if self.changed() {
            activate(
                ledger,
                owner,
                std::slice::from_ref(&self.previous),
                cache,
                self.reading.observed_at,
                now,
            );
        } else if let Some(mut row) = ledger.get_account(owner).cloned()
            && let Some(mut active) = registration(&row)
        {
            // Remember confirmation with the meter so it survives a restart.
            active.last_active_at_secs = Some(self.reading.observed_at);
            active.apply_to_record(&mut row);
            ledger.upsert_account(row);
        }
    }
}

/// The client is already signed in. Change the local registrations together
/// without moving leases, changing holds, or starting another sign-in.
pub(crate) fn activate(
    ledger: &mut PoolLedger,
    target: &AccountId,
    previous: &[AccountId],
    cache: &LoginCache,
    observed_at: u64,
    now: u64,
) {
    let mut owner = ledger.get_account(target).unwrap().clone();
    for id in previous {
        if let Some(dir) = park_previous(ledger, id, cache, now) {
            owner.config_dir = Some(dir);
        }
    }
    let mut active = registration(&owner).expect("the address matched this registration");
    active.last_active_at_secs = Some(observed_at);
    active.state = ExclusiveSlotState::Active;
    active.last_switch_error = None;
    active.apply_to_record(&mut owner);
    let update = crate::slot_switch::sign_in_changes_readiness(&owner);
    ledger.upsert_account(owner);
    if update {
        ledger.observe_account_readiness(target, AccountReadiness::Ready);
    }
}

fn park_previous(
    ledger: &mut PoolLedger,
    id: &AccountId,
    cache: &LoginCache,
    now: u64,
) -> Option<String> {
    discard_unconfirmed(ledger, id, cache, now);
    let mut previous = ledger.get_account(id).unwrap().clone();
    let mut parked = crate::slot_switch::slot_meta(&previous);
    let directory = previous.config_dir.take();
    parked.state = ExclusiveSlotState::Parked;
    parked.apply_to_record(&mut previous);
    ledger.upsert_account(previous);
    directory
}

fn discard_unconfirmed(
    ledger: &mut PoolLedger,
    id: &AccountId,
    cache: &LoginCache,
    now: u64,
) -> bool {
    let old = ledger.get_account(id).unwrap();
    let slot = crate::slot_switch::slot_meta(old);
    let confirmed = cache
        .reading
        .as_ref()
        .filter(|c| c.login.is_some() && c.matches(old))
        .map(|c| c.observed_at)
        .or(slot.last_active_at_secs.filter(|at| *at <= now));
    let discard_usage = old
        .usage
        .as_ref()
        .is_some_and(|u| confirmed.is_none_or(|at| at < u.observed_at_secs));
    let discard_limit = vapor_core::lease::session_limit_noted_at(old, now)
        .is_some_and(|noted| !matches!((noted, confirmed), (Some(start), Some(at)) if start <= at));
    if !discard_usage && !discard_limit {
        return false;
    }
    if discard_limit {
        ledger.confirm_account_quota_reset(id);
    }
    if discard_usage {
        ledger.clear_account_usage(id);
    }
    ledger.sync_meter_readiness(id, now);
    true
}

/// Only the shared meter can follow a change of the host's login. A private
/// meter carries its own sign-in check and never uses a cached reading.
pub(crate) fn assign_meter(
    check: Option<&Check>,
    ledger: &PoolLedger,
    readings: &mut Vec<crate::probe::Observation>,
) {
    readings.retain_mut(|reading| {
        if reading.account.provider != ProviderKind::Antigravity {
            return true;
        }
        if reading.account.has_agy_profile() {
            return reading.account.usage.is_none()
                || (reading.native && reading.account.agy_profile().is_some());
        }
        let Some(owner) = check.and_then(|c| c.owner.as_ref()) else {
            return false;
        };
        if !reading.native {
            return registered(&reading.account).is_none();
        }
        if *owner != reading.account.id {
            let usage = reading.account.usage.take();
            reading.account = ledger.get_account(owner).unwrap().clone();
            reading.account.usage = usage;
        }
        true
    });
}

pub(crate) async fn observe(binary: &str, home: &Path) -> Option<NativeLogin> {
    let script = crate::embedded_scripts::AGY_LOGIN.text().ok()?;
    // The helper owns and reaps its isolated PTY process, including on its internal deadline.
    let output = Command::new("python3")
        .args(["-I", "-c", script, binary])
        .args(NETWORK_ENV)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if output.status.code() == Some(3) {
        eprintln!("vapord: Antigravity status process exceeded its shutdown deadline");
    }
    if !output.status.success() || output.stdout.len() > 2048 {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AccountId, AccountReadiness, HostId};

    fn native() -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId("antigravity:local".into()),
            label: "Antigravity (local)".into(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: Some(HostId("local".into())),
            config_dir: Some("/example/native".into()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        }
    }

    #[tokio::test]
    async fn the_sign_in_check_passes_the_proxy_settings_and_no_secret() {
        const CHILD: &str = "VAPOR_SIGN_IN_CHECK_FIXTURE";
        const TEST: &str =
            "agy_login::tests::the_sign_in_check_passes_the_proxy_settings_and_no_secret";
        if let Some(home) = std::env::var_os(CHILD).map(std::path::PathBuf::from) {
            assert!(
                observe(home.join("agy").to_str().unwrap(), &home)
                    .await
                    .is_none()
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        vapor_test_support::write_executable(
            dir.path().join("agy"),
            "#!/bin/sh\nenv > \"$HOME/env\"\n",
            0o700,
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .envs(NETWORK_ENV.iter().map(|name| (name, name)))
            .env("ANTHROPIC_API_KEY", "secret")
            .env(CHILD, dir.path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        let failed = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}\n{failed}"
        );
        let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
        for name in NETWORK_ENV {
            assert!(env.lines().any(|l| l == format!("{name}={name}")), "{name}");
        }
        assert!(!env.contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn only_one_local_registration_can_replace_the_active_login() {
        let host = HostId("installation".into());
        let mut first = native();
        first.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active","email":"alex@example.com"}),
        );
        first
            .facets
            .insert(FACET.into(), serde_json::json!({"email":"sam@example.com"}));
        let mut second = native();
        second.id = AccountId("agy:second".into());
        second.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"parked","email":" Sam@example.com "}),
        );
        let mut duplicate = second.clone();
        duplicate.id = AccountId("agy:third".into());
        let pick = |rows: &[AccountRecord], email: &str| {
            let login = NativeLogin {
                email: email.into(),
                plan: None,
            };
            matching_login(rows.iter(), &host, &first, Some(&login)).map(|row| row.id.clone())
        };
        assert_eq!(
            pick(&[second.clone(), duplicate.clone()], "sam@example.com"),
            None
        );
        duplicate.host_id = Some(HostId("elsewhere".into()));
        let rows = [duplicate, second];
        assert_eq!(pick(&rows, "SAM@example.com"), Some(rows[1].id.clone()));
        assert_eq!(pick(&rows, "s.am@example.com"), None);
        assert_eq!(pick(&rows, "alex@example.com"), Some(first.id.clone()));
        assert!(matching_login(rows.iter(), &host, &first, None).is_none());
    }

    #[test]
    fn parking_checks_the_meter_and_the_session_limit_separately() {
        use vapor_core::lease::session_limit_noted_at;
        use vapor_core::ranking::hold_readiness;
        use vapor_proto::UsageSnapshot;

        let host = HostId("local".into());
        let mut first = native();
        first.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active","email":"alex@example.com"}),
        );
        let mut second = native();
        second.id = AccountId("agy:second".into());
        second.config_dir = None;
        second.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"parked","email":"sam@example.com"}),
        );
        let rows = [first, second];
        let observed = |email: &str, at| {
            let login = NativeLogin {
                email: email.into(),
                plan: None,
            };
            let mut reading = CachedLogin::new(&rows[0], Some(login), None);
            reading.observed_at = at;
            Check::new(&rows, &host, &rows[0], 0, reading).unwrap()
        };
        let id = &rows[0].id;
        let hold = hold_readiness("pause".into(), Some(200));
        for meter in [99, 100, 101] {
            for refusal in [99, 100, 101] {
                let mut ledger = PoolLedger::new();
                for row in &rows {
                    ledger.upsert_account(row.clone());
                }
                ledger.update_account_usage(
                    id,
                    UsageSnapshot {
                        observed_at_secs: meter,
                        ..Default::default()
                    },
                );
                ledger.note_account_limit(id, 300, refusal).unwrap();
                ledger.set_account_readiness(id, hold.clone()).unwrap();
                let mut cache = LoginCache::default();
                let same = observed("alex@example.com", 100);
                same.apply(&mut ledger, &cache, 100);
                cache.reading = Some(same.reading);
                for restart in [false, true] {
                    let mut changed = ledger.clone();
                    if restart {
                        cache.clear();
                    }
                    observed("sam@example.com", 120).apply(&mut changed, &cache, 120);
                    let old = changed.get_account(id).unwrap();
                    assert_eq!(old.readiness, hold);
                    assert_eq!(old.usage.is_some(), meter <= 100);
                    assert_eq!(session_limit_noted_at(old, 120).is_some(), refusal <= 100);
                    assert_eq!(changed.expire_limits(200).len(), 1);
                    let released = changed.get_account(id).unwrap();
                    assert_eq!(released.readiness == AccountReadiness::Ready, refusal > 100);
                }
            }
        }
    }

    #[test]
    fn native_name_refines_only_the_matching_generic_enrollment() {
        let row = native();
        let observation = CachedLogin::new(
            &row,
            Some(NativeLogin {
                email: "builder@example.org".into(),
                plan: Some("Google AI Ultra".into()),
            }),
            None,
        );
        let mut shown = row.clone();
        observation.present(&mut shown);
        assert_eq!(shown.label, "builder@example.org (local)");
        assert_eq!(
            shown.facets["vapor-native-login"]["plan"],
            "Google AI Ultra"
        );
        shown.label = "Studio".into();
        observation.present(&mut shown);
        assert_eq!(shown.label, "Studio");
        let mut moved = row;
        moved.config_dir = Some("/another/native".into());
        observation.present(&mut moved);
        assert!(!moved.facets.contains_key("vapor-native-login"));
    }

    #[test]
    fn periodic_probe_refreshes_while_verified_login_is_still_visible() {
        let row = native();
        let mut reading = CachedLogin::new(
            &row,
            Some(NativeLogin {
                email: "builder@example.org".into(),
                plan: None,
            }),
            None,
        );
        assert!(reading.fresh_for_probe(&row));
        reading.observed_at -= 12 * 60;
        let mut shown = row.clone();
        reading.present(&mut shown);
        assert_eq!(
            shown.facets[FACET]["observed_at_secs"].as_u64(),
            Some(reading.observed_at)
        );
        assert!(
            !reading.fresh_for_probe(&row),
            "refresh before the hard display expiry"
        );

        reading.observed_at -= 3 * 60;
        let mut expired = row.clone();
        reading.present(&mut expired);
        assert!(!expired.facets.contains_key(FACET));

        let mut missing = CachedLogin::new(&row, None, None);
        assert!(missing.fresh_for_probe(&row));
        missing.observed_at -= 60;
        assert!(!missing.fresh_for_probe(&row));
        missing.present(&mut expired);
        assert!(!expired.facets.contains_key(FACET));
    }
}
