// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An older Vapor listed the Antigravity login of this host without a name. Beside the named
//! login that is in use, the old entry must never get a lease.

use super::*;
use serde_json::json;
use vapor_proto::{EXCLUSIVE_SLOT_FACET, ModelTier, SessionId};
const OWNER: &str = "antigravity:work";
const ALIAS: &str = "antigravity:local";

fn login(id: &str, home: &Path) -> AccountRecord {
    let mut a = AccountRecord {
        facets: Default::default(),
        id: AccountId(id.into()),
        label: id.into(),
        provider: ProviderKind::Antigravity,
        host_id: None,
        pinned_host: None,
        config_dir: Some(
            home.join(".gemini/antigravity-cli")
                .to_string_lossy()
                .into_owned(),
        ),
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    };
    if id == OWNER {
        a.facets
            .insert(EXCLUSIVE_SLOT_FACET.into(), json!({"state":"active"}));
    }
    a
}

/// The login that gets a lease, with the login in use excluded or not.
async fn leased(s: &DaemonState, exclude: bool) -> Option<String> {
    let owner = AccountId(OWNER.into());
    let req = AcquireLeaseRequest {
        session_id: SessionId("route-test".into()),
        host_id: s.host_id().clone(),
        provider: ProviderKind::Antigravity,
        tier: ModelTier::Standard,
        exclude_accounts: exclude.then_some(owner).into_iter().collect(),
        allow_model_fallback: false,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 60,
    };
    let lease = s.acquire_lease(req).await.unwrap();
    if let Some(lease) = &lease {
        assert!(s.release_lease(lease.token).await.unwrap());
    }
    s.ledger().read().await.verify_invariants().unwrap();
    lease.map(|lease| lease.account_id.0)
}

async fn probe(s: &DaemonState, home: &Path, agy: &Path) {
    let agy = agy.to_str().unwrap();
    s.probe_local_usage_with_home_and_bins(home, agy, "missing", "missing")
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "after the timed run: its meter runs as a child (scripts/long-tests.sh)"]
async fn only_the_named_login_gets_a_lease_across_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
    let now = DaemonState::now_secs();
    let agy = home.join("agy");
    let named = Some(OWNER.to_owned());
    for reverse in [false, true] {
        for fail in [
            "third-party full",
            "both full",
            "malformed meter",
            "signed out",
        ] {
            let label = format!("{fail}, reverse: {reverse}");
            let gemini = if fail == "both full" { 0.0 } else { 0.65 };
            let buckets = json!({"buckets":[
                {"id":"gemini-5h","remaining_fraction":gemini,"reset_time":now+3600},
                {"id":"gemini-weekly","remaining_fraction":0.8,"reset_time":now+4600},
                {"id":"3p-weekly","remaining_fraction":0.0,"reset_time":now+86400}
            ]})
            .to_string();
            let raw = if fail == "malformed meter" {
                "{"
            } else {
                &buckets
            };
            let src = format!(
                r#"#!/bin/sh
[ "$1" = usage ] || exit 2
printf '%s\n' '{raw}'
"#
            );
            vapor_test_support::write_executable(&agy, &src, 0o700);
            let path = home.join(format!("pool-{reverse}-{fail}.json"));
            let mount = |s: DaemonState| s.with_home_dir(home.into());
            let s = mount(DaemonState::new(
                Default::default(),
                Some(path.clone()),
                None,
            ));
            let owner = AccountId(OWNER.into());
            let host = s.host_id().clone();
            let mut logins = [OWNER, ALIAS];
            if reverse {
                logins.reverse();
            }
            for id in logins {
                s.upsert_account(login(id, home)).await.unwrap();
            }
            assert_eq!(leased(&s, false).await, named, "{label}");
            assert_eq!(leased(&s, true).await, None, "{label}");
            if fail == "third-party full" {
                let mut misplaced = login(OWNER, home);
                misplaced.host_id = Some(host.clone());
                misplaced.pinned_host = Some(HostId("another-installation".into()));
                s.upsert_account(misplaced).await.unwrap();
                assert_eq!(leased(&s, false).await, None, "{label}");
                probe(&s, home, &agy).await;
                let ledger = s.ledger().read().await;
                let alias = ledger.get_account(&AccountId(ALIAS.into())).unwrap();
                assert!(alias.usage.is_none());
                drop(ledger);
                s.upsert_account(login(OWNER, home)).await.unwrap();
            }
            s.ledger()
                .write()
                .await
                .note_account_limit(&owner, now + 7600, now - 60)
                .unwrap();
            s.hold_account_until(&owner, "maintenance".into(), Some(now + 700))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(leased(&s, false).await, None, "{label}, held");
            probe(&s, home, &agy).await;
            if fail == "signed out" {
                s.ledger()
                    .write()
                    .await
                    .observe_account_readiness(&owner, AccountReadiness::SignedOut)
                    .unwrap();
            }
            assert_eq!(leased(&s, false).await, None, "{label}, metered");
            s.persist().await.unwrap();
            drop(s);
            let s = mount(
                DaemonState::load_for_host(Default::default(), Some(path), None, host).unwrap(),
            );
            assert_eq!(leased(&s, false).await, None, "{label}, restarted");
            s.unhold_account(&owner).await.unwrap().unwrap();
            // Only the first case leaves the login room.
            let free = named.clone().filter(|_| fail == "third-party full");
            assert_eq!(leased(&s, false).await, free, "{label}, released");
        }
    }
}
