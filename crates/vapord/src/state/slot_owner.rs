// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compare both model routes with the login that actually receives the lease.

use super::*;
use vapor_proto::{EXCLUSIVE_SLOT_FACET, ModelTier, SessionId, missions::WorkClass};
use vapor_providers::mission_routing::{load_preferences, resolve_for_admission};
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
        a.facets.insert(
            EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state":"active"}),
        );
    }
    a
}

async fn sample(s: &DaemonState, home: &Path, label: &str, ready: bool, exclude: bool) {
    let eligible = s.ready_catalog_accounts().await;
    let prefs = load_preferences(home).unwrap();
    let routes = resolve_for_admission(home, home, WorkClass::Taste, &eligible, &prefs).unwrap();
    let preview = s
        .model_preview(home.to_path_buf(), WorkClass::Taste)
        .await
        .unwrap();
    let ids = |r: &[vapor_providers::mission_routing::ModelRoute]| {
        r.iter().map(|r| r.account_id.0.clone()).collect::<Vec<_>>()
    };
    let req = AcquireLeaseRequest {
        session_id: SessionId("route-test".into()),
        host_id: s.host_id().clone(),
        provider: ProviderKind::Antigravity,
        tier: ModelTier::Standard,
        exclude_accounts: if exclude {
            vec![AccountId(OWNER.into())]
        } else {
            vec![]
        },
        allow_model_fallback: false,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 60,
    };
    let obtained = s.acquire_lease(req).await.unwrap();
    let actual = obtained.as_ref().map(|l| l.account_id.0.as_str());
    let expected = if ready {
        vec![OWNER.to_string()]
    } else {
        vec![]
    };
    assert_eq!(ids(&preview.routes), expected, "preview at {label}");
    assert_eq!(ids(&routes), expected, "admission at {label}");
    assert_eq!(
        actual,
        (ready && !exclude).then_some(OWNER),
        "lease at {label}"
    );
    if let Some(lease) = obtained {
        assert!(s.release_lease(lease.token).await.unwrap());
    }
    s.ledger().read().await.verify_invariants().unwrap();
}

// spec[verify harness.slot.exclusive-switching]
// spec[ref routing.router.single]
#[tokio::test]
#[ignore = "after the timed run: catalog, meter, and test binary run as children (scripts/long-tests.sh)"]
async fn preview_admission_and_lease_agree_across_a_restart() {
    // Isolate model discovery in a child without changing another test's environment.
    const CHILD: &str = "VAPOR_TEST_SLOT_OWNER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("agy");
        vapor_test_support::write_executable(
            &models,
            r#"#!/bin/sh
[ "$1" = models ] || exit 2
printf 'gemini-9-neon-high\tNeon\n'
"#,
            0o700,
        );
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "state::slot_owner::preview_admission_and_lease_agree_across_a_restart",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("PATH", dir.path())
            .env("VAPOR_AGY_BIN", models)
            .env(CHILD, "1")
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(90), child.output())
            .await
            .unwrap()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
    let now = DaemonState::now_secs();
    let agy = home.join("agy");
    for reverse in [false, true] {
        for fail in ["third", "both", "malformed", "signed"] {
            let gemini = if fail == "both" { 0.0 } else { 0.65 };
            let buckets = serde_json::json!({"buckets":[
                {"id":"gemini-5h","remaining_fraction":gemini,"reset_time":now+3600},
                {"id":"gemini-weekly","remaining_fraction":0.8,"reset_time":now+4600},
                {"id":"3p-weekly","remaining_fraction":0.0,"reset_time":now+86400}
            ]})
            .to_string();
            let raw = if fail == "malformed" { "{" } else { &buckets };
            let src = format!(
                r#"#!/bin/sh
[ "$1" = usage ] || exit 2
printf '%s\n' '{raw}'
"#
            );
            vapor_test_support::write_executable(&agy, &src, 0o700);
            let path = home.join(format!("pool-{reverse}-{fail}.json"));
            let mount = |s: DaemonState| {
                s.with_home_dir(home.into())
                    .with_plugins(PluginRegistry::from_manifests(Vec::new()))
            };
            let s = mount(DaemonState::new(
                Default::default(),
                Some(path.clone()),
                None,
            ));
            let owner = AccountId(OWNER.into());
            let host = s.host_id().clone();
            let tag = |s: &str| format!("{fail}/{reverse}/{s}");
            for id in if reverse {
                [ALIAS, OWNER]
            } else {
                [OWNER, ALIAS]
            } {
                s.upsert_account(login(id, home)).await.unwrap();
            }
            sample(&s, home, &tag("ready"), true, false).await;
            sample(&s, home, &tag("skipped"), true, true).await;
            if fail == "third" {
                let mut misplaced = login(OWNER, home);
                misplaced.host_id = Some(host.clone());
                misplaced.pinned_host = Some(HostId("another-installation".into()));
                s.upsert_account(misplaced).await.unwrap();
                sample(&s, home, &tag("different pin"), false, false).await;
                s.probe_local_usage_with_home_and_bins(
                    home,
                    agy.to_str().unwrap(),
                    "missing",
                    "missing",
                )
                .await
                .unwrap();
                let ledger = s.ledger().read().await;
                assert!(
                    ledger
                        .get_account(&AccountId(ALIAS.into()))
                        .unwrap()
                        .usage
                        .is_none()
                );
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
            sample(&s, home, &tag("held"), false, false).await;
            s.probe_local_usage_with_home_and_bins(
                home,
                agy.to_str().unwrap(),
                "missing",
                "missing",
            )
            .await
            .unwrap();
            if fail == "signed" {
                s.ledger()
                    .write()
                    .await
                    .observe_account_readiness(&owner, AccountReadiness::SignedOut)
                    .unwrap();
            }
            sample(&s, home, &tag("meter"), false, false).await;
            s.persist().await.unwrap();
            drop(s);
            let s = mount(
                DaemonState::load_for_host(Default::default(), Some(path), None, host).unwrap(),
            );
            sample(&s, home, &tag("restart"), false, false).await;
            s.unhold_account(&owner).await.unwrap().unwrap();
            sample(&s, home, &tag("released"), fail == "third", false).await;
        }
    }
}
