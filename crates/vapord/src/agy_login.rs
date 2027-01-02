// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The native status line identifies the Google account behind this host's shared login.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, process::Stdio};
use tokio::process::Command;
use vapor_core::PoolLedger;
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
    #[serde(default, skip_serializing)]
    quota: Option<Box<serde_json::Value>>,
}

impl NativeLogin {
    pub(crate) fn email(&self) -> &str {
        &self.email
    }

    // A display name cannot authorize a charge. Match both readings on
    // every group's used fraction and absolute resets. Never supplement
    // a partial receipt with a plan or an account from another source.
    pub(crate) fn meter_identity(
        &self,
        usage: &vapor_proto::UsageSnapshot,
    ) -> Option<crate::trail::Identity> {
        use vapor_providers::antigravity::{
            is_gemini_group, is_third_party_group, parse_agy_usage_json,
        };
        let plan = match self.plan.as_deref()? {
            "Pro" | "Google AI Pro" => "Google AI Pro",
            "Ultra" | "Google AI Ultra" => "Google AI Ultra",
            _ => return None,
        };
        let at = usage.observed_at_secs;
        let quota = self.quota.as_deref()?;
        let frame = parse_agy_usage_json(&quota.to_string(), at).ok()?;
        if usage.groups.len() != frame.groups.len()
            || usage.groups.iter().filter(|g| is_gemini_group(g)).count() != 1
            || usage.five_hour != frame.five_hour
            || usage.weekly != frame.weekly
        {
            return None;
        }
        for group in &usage.groups {
            let key = if is_gemini_group(group) {
                "gemini"
            } else if is_third_party_group(group) {
                "3p"
            } else {
                return None;
            };
            let other = frame.groups.iter().find(|g| g.name == key)?;
            if group.five_hour != other.five_hour
                || group.weekly != other.weekly
                || [other.five_hour.as_ref()?, other.weekly.as_ref()?]
                    .iter()
                    .any(|w| w.resets_at_secs.is_none_or(|when| when <= at))
            {
                return None;
            }
        }
        let address = self.email.trim().to_ascii_lowercase();
        crate::trail::Identity::new(ProviderKind::Antigravity, &address, Some(plan))
    }
}

// Only the native, explicitly anonymous usage format may obtain identity
// from the other native frame. Unknown fields may carry conflicting data.
pub(crate) fn anonymous_usage(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    fn only(value: &Value, allowed: &[&str]) -> bool {
        value
            .as_object()
            .is_some_and(|obj| obj.keys().all(|k| allowed.contains(&k.as_str())))
    }
    let command = &value["command"];
    let data = &command["data"];
    let Some(groups) = data["groups"].as_array() else {
        return false;
    };
    let mut seen = std::collections::BTreeSet::new();
    only(value, &["conversation_id", "status", "command"])
        && value.get("status").is_none_or(|s| s == "SUCCESS")
        && only(command, &["name", "data"])
        && command.get("name").is_none_or(|s| s == "usage")
        && only(data, &["description", "groups", "earned_reset_available"])
        && (1..=2).contains(&groups.len())
        && groups.iter().all(|group| {
            only(group, &["name", "models", "buckets", "description"])
                && group["buckets"].as_array().is_some_and(|buckets| {
                    buckets.len() == 2
                        && buckets.iter().all(|bucket| {
                            let Some(id) = bucket["id"].as_str() else {
                                return false;
                            };
                            matches!(id, "gemini-5h" | "gemini-weekly" | "3p-5h" | "3p-weekly")
                                && seen.insert(id)
                                && only(
                                    bucket,
                                    &[
                                        "id",
                                        "window",
                                        "remaining_fraction",
                                        "reset_time",
                                        "disabled",
                                    ],
                                )
                                && bucket.get("disabled").is_none_or(|b| b == false)
                                && bucket.get("window").is_none_or(|w| {
                                    id.rsplit_once('-').is_some_and(|(_, name)| w == name)
                                })
                                && bucket["remaining_fraction"]
                                    .as_f64()
                                    .is_some_and(|n| (0.0..=1.0).contains(&n))
                        })
                })
        })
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
    refresh_meter: bool,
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
            refresh_meter: login.as_ref().is_some_and(|login| login.quota.is_some()),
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

    /// Never replay a status-line quota. A self-identifying native meter
    /// can keep using the usual display cache between sign-in checks.
    pub fn for_display(mut self, anonymous: bool) -> Self {
        if let Some(login) = self.login.as_mut() {
            login.quota = None;
        }
        self.refresh_meter = anonymous;
        self
    }

    pub fn fresh_for_probe(&self, row: &AccountRecord) -> bool {
        // A receipt cannot be re-dated to a later anonymous usage probe.
        // A partial reading must have a chance to recover at the next probe.
        if self.refresh_meter {
            return false;
        }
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
        if reading.anonymous_agy
            && reading.identity.is_none()
            && let Some(check) = check
            && !check.changed()
            && check.reading.stamp.is_some()
            && let Some(login) = &check.reading.login
            && let Some(usage) = &reading.account.usage
        {
            reading.identity = login.meter_identity(usage);
            if reading.identity.is_some() {
                reading.subscription = check.reading.subscription();
            }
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
    collect(binary, home, false).await
}

pub(crate) async fn observe_meter(binary: &str, home: &Path) -> Option<NativeLogin> {
    collect(binary, home, true).await
}

async fn collect(binary: &str, home: &Path, wait_for_meter: bool) -> Option<NativeLogin> {
    let script = crate::embedded_scripts::AGY_LOGIN.text().ok()?;
    // The helper owns and reaps its isolated PTY process, including on its internal deadline.
    let output = Command::new("python3")
        .args(["-I", "-c", script, binary])
        .args(wait_for_meter.then_some("--meter"))
        .envs(vapor_providers::proxy::client().ok()?)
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

    #[test]
    fn anonymous_quota_needs_one_identified_frame_with_both_matching_windows() {
        use serde_json::json;
        use vapor_providers::antigravity::parse_agy_usage_json;
        let when = 1_800_000_000;
        let mut data = json!({"command":{"name":"usage","data":{
        "description":"Current usage", "groups":[{"name":"Gemini Models","models":["Gemini Helium"],
        "buckets":[
            {"id":"gemini-5h","remaining_fraction":0.65,"reset_time":when+16000},
            {"id":"gemini-weekly","remaining_fraction":0.8,"reset_time":when+600000}
        ]}]}}});
        let usage = parse_agy_usage_json(&data.to_string(), when).unwrap();
        assert!(anonymous_usage(&data));
        for key in ["account", "accountId", "plan", "email", "unknown"] {
            data["command"]["data"][key] = json!("other");
            assert!(!anonymous_usage(&data));
            data["command"]["data"].as_object_mut().unwrap().remove(key);
        }
        for path in [
            "",
            "/command",
            "/command/data/groups/0",
            "/command/data/groups/0/buckets/0",
        ] {
            let mut mixed = data.clone();
            mixed.pointer_mut(path).unwrap()["plan"] = json!("Pro");
            assert!(!anonymous_usage(&mixed));
        }
        for (key, val) in [
            ("disabled", json!(true)),
            ("window", json!("weekly")),
            ("remaining_fraction", json!(1.1)),
            ("id", json!("gemini-weekly")),
        ] {
            let mut mixed = data.clone();
            mixed["command"]["data"]["groups"][0]["buckets"][0][key] = val;
            assert!(!anonymous_usage(&mixed));
        }
        data["status"] = json!("ERROR");
        assert!(!anonymous_usage(&data));
        let mut frame = json!({"email":"Builder@example.org","plan":"Pro","quota":{
            "gemini-5h":{"remaining_fraction":0.65,"reset_time":when+16000},
            "gemini-weekly":{"remaining_fraction":0.8,"reset_time":when+600000}
        }});
        let login = |value: &serde_json::Value| {
            serde_json::from_value::<NativeLogin>(value.clone()).unwrap()
        };
        let identity = login(&frame).meter_identity(&usage).unwrap();
        assert_eq!(identity.plan.as_deref(), Some("Google AI Pro"));
        assert!(!identity.key.contains("example.org"));
        let mut different = frame.clone();
        different["email"] = json!("other@example.org");
        assert_ne!(
            identity.key,
            login(&different).meter_identity(&usage).unwrap().key
        );
        assert!(
            serde_json::to_value(login(&frame))
                .unwrap()
                .get("quota")
                .is_none()
        );
        let row = native();
        let reading = CachedLogin::new(&row, Some(login(&frame)), None);
        assert!(!reading.fresh_for_probe(&row));
        let cached = reading.clone().for_display(true);
        assert!(!cached.fresh_for_probe(&row));
        assert!(cached.login.unwrap().quota.is_none());
        let partial = reading.clone().for_display(false).for_display(true);
        assert!(!partial.fresh_for_probe(&row));
        let cached = reading.for_display(false);
        assert!(cached.fresh_for_probe(&row));
        assert!(cached.login.unwrap().quota.is_none());
        for plan in ["Pro", "Ultra", "Google AI Pro", "Google AI Ultra"] {
            frame["plan"] = json!(plan);
            assert!(login(&frame).meter_identity(&usage).is_some());
        }
        for plan in [
            "pro",
            "ultra",
            "Free",
            "Workspace",
            "Google AI Ultra for Business",
            "",
        ] {
            frame["plan"] = json!(plan);
            assert!(login(&frame).meter_identity(&usage).is_none());
        }
        frame["plan"] = json!("Pro");
        for bucket in ["gemini-5h", "gemini-weekly"] {
            for (key, value) in [
                ("reset_time", json!(when)),
                ("remaining_fraction", json!(0.64)),
            ] {
                let mut conflict = frame.clone();
                conflict["quota"][bucket][key] = value;
                assert!(login(&conflict).meter_identity(&usage).is_none());
            }
            let mut partial = frame.clone();
            partial["quota"].as_object_mut().unwrap().remove(bucket);
            assert!(login(&partial).meter_identity(&usage).is_none());
        }
        frame["quota"]["3p-weekly"] = json!({"remaining_fraction":1.0,"reset_time":when+500000});
        assert!(login(&frame).meter_identity(&usage).is_none());
    }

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
                quota: None,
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
                quota: None,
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
                quota: None,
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
                quota: None,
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
