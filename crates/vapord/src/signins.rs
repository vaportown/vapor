// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only a direct local snapshot can name the subscription seen during a usage probe.
//! Neither a label nor an email address proves that two enrollments share a seat.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, HostId, NATIVE_LOGIN, ProviderKind};
use vapor_providers::native_codex_display::NativeCodexDisplay;

#[derive(PartialEq, Eq)]
pub(crate) struct Profile(ProviderKind, String);

impl Profile {
    pub(crate) fn read(account: &AccountRecord) -> Option<Self> {
        if !matches!(account.provider, ProviderKind::Claude | ProviderKind::Grok) {
            return None;
        }
        let path = Path::new(account.config_dir.as_deref()?);
        if !path.is_absolute() {
            return None;
        }
        vapor_providers::trail::profile_key(path).map(|key| Self(account.provider, key))
    }
}

pub(crate) struct Login {
    profile: Profile,
    email: String,
    plan: Option<String>,
    subject: String,
    observed: u64,
}

impl Login {
    pub(crate) fn confirmed(
        profile: Option<Profile>,
        email: Option<&str>,
        identity: &crate::trail::Identity,
        observed: u64,
    ) -> Option<Self> {
        Some(Self {
            profile: profile?,
            email: vapor_proto::login_address(email?)?.to_owned(),
            plan: identity
                .plan
                .as_deref()
                .and_then(vapor_proto::login_plan_code)
                .map(str::to_owned),
            subject: identity.key.clone(),
            observed,
        })
    }

    fn current(&self, row: &AccountRecord, now: u64) -> bool {
        row.readiness != AccountReadiness::SignedOut
            && self.observed <= now
            && now - self.observed < 900
            && row
                .usage
                .as_ref()
                .is_some_and(|meter| meter.observed_at_secs == self.observed)
            && (row.provider != ProviderKind::Grok
                || vapor_providers::grok::binding(row) == Some(self.subject.as_str()))
            && Profile::read(row).as_ref() == Some(&self.profile)
    }
}

pub(crate) type Logins = BTreeMap<AccountId, (u64, Login)>;

/// A rotation checks a subset of the local profiles. Drop any stale names
/// in that subset, even when none of its probes could verify a login.
pub(crate) fn replace(
    current: &mut Logins,
    observed: Logins,
    rotation: Option<&BTreeSet<AccountId>>,
) {
    if let Some(selected) = rotation {
        current.retain(|id, _| !selected.contains(id));
        current.extend(observed);
    } else {
        *current = observed;
    }
}

pub(crate) fn present(
    logins: &Logins,
    codex: &[NativeCodexDisplay],
    rows: &mut [AccountRecord],
    revisions: &BTreeMap<AccountId, u64>,
    host: &HostId,
    now: u64,
) {
    let mut seats = BTreeMap::<_, Vec<usize>>::new();
    for (index, row) in rows.iter_mut().enumerate() {
        if !crate::trail::local_enrollment(row, host) {
            continue;
        }
        if row.provider == ProviderKind::Codex {
            if let Some(subject) = codex
                .iter()
                .find(|d| d.id() == &row.id)
                .and_then(|d| d.present(row, now))
            {
                seats
                    .entry((row.provider, subject))
                    .or_default()
                    .push(index);
            }
            continue;
        }
        let Some((revision, login)) = logins.get(&row.id) else {
            continue;
        };
        if revisions.get(&row.id) != Some(revision) || !login.current(row, now) {
            continue;
        }
        row.facets.insert(
            NATIVE_LOGIN.into(),
            serde_json::json!({
                "email": login.email, "plan": login.plan, "observed_at_secs": login.observed,
            }),
        );
        seats
            .entry((row.provider, login.subject.as_str()))
            .or_default()
            .push(index);
    }
    for peers in seats.values().filter(|peers| peers.len() > 1) {
        for &index in peers {
            let others: Vec<_> = peers
                .iter()
                .filter(|&&i| i != index)
                .map(|&i| rows[i].id.clone())
                .collect();
            if let Some(facet) = rows[index].facets.get_mut(NATIVE_LOGIN) {
                facet["same_login_as"] = serde_json::json!(others);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::UsageSnapshot;

    #[test]
    fn only_current_local_seats_share_a_login() {
        let root = tempfile::tempdir().unwrap();
        let host = HostId("here".into());
        let mut logins = Logins::new();
        let mut revisions = BTreeMap::new();
        let mut accounts = Vec::new();
        for (id, org) in [("a", "one"), ("b", "one"), ("c", "two")] {
            let profile = root.path().join(id);
            std::fs::create_dir(&profile).unwrap();
            let row = AccountRecord {
                id: AccountId(id.into()),
                provider: ProviderKind::Claude,
                label: id.into(),
                config_dir: Some(profile.to_string_lossy().into_owned()),
                pinned_host: None,
                host_id: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                readiness: AccountReadiness::Ready,
                supports_images: true,
                facets: Default::default(),
                usage: Some(UsageSnapshot {
                    observed_at_secs: 100,
                    ..Default::default()
                }),
            };
            let seat = crate::trail::claude_identity(
                &serde_json::json!({
                    "loggedIn":true,"authMethod":"claude.ai","email":"work@example.test",
                    "orgId":org,"accountId":"one","subscriptionType":"max","planTier":"max_5x"
                }),
                &profile,
            )
            .unwrap();
            let login =
                Login::confirmed(Profile::read(&row), Some("work@example.test"), &seat, 100)
                    .unwrap();
            revisions.insert(row.id.clone(), 4);
            logins.insert(row.id.clone(), (4, login));
            accounts.push(row);
        }
        let mut current = accounts.clone();
        present(&logins, &[], &mut current, &revisions, &host, 101);
        assert_eq!(current[0].same_login_as().collect::<Vec<_>>(), ["b"]);
        assert_eq!(current[1].same_login_as().collect::<Vec<_>>(), ["a"]);
        assert_eq!(current[2].same_login_as().next(), None);
        assert_eq!(current[0].login_plan(), Some("Max 5x"));
        assert_eq!(current[0].label, "a");
        for now in [99, 1000] {
            let mut copy = accounts.clone();
            present(&logins, &[], &mut copy, &revisions, &host, now);
            assert_eq!(copy, accounts);
        }
        revisions.insert(accounts[0].id.clone(), 5);
        accounts[2].pinned_host = Some(HostId("away".into()));
        let mut copy = accounts.clone();
        present(&logins, &[], &mut copy, &revisions, &host, 101);
        assert_eq!(copy[0].login_email(), None);
        assert_eq!(copy[1].same_login_as().next(), None);
        assert_eq!(copy[2].login_email(), None);
        std::fs::rename(root.path().join("b"), root.path().join("previous")).unwrap();
        std::fs::create_dir(root.path().join("b")).unwrap();
        let mut copy = accounts.clone();
        present(&logins, &[], &mut copy, &revisions, &host, 101);
        assert_eq!(copy, accounts);
        let selected = BTreeSet::from([accounts[0].id.clone()]);
        replace(&mut logins, Logins::new(), Some(&selected));
        assert!(!logins.contains_key(&accounts[0].id));
        assert_eq!(logins.len(), 2);
        replace(&mut logins, Logins::new(), None);
        assert!(logins.is_empty());
    }
}
