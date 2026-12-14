// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use vapor_core::PoolLedger;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};
use vapor_providers::onboarding::{LocalAccountInventory, ManagedCandidate};

fn seat(digit: char, identity: char, ready: bool) -> ManagedCandidate {
    ManagedCandidate {
        profile_key: digit.to_string().repeat(64),
        label: format!("{digit}@example.test"),
        identity: Some(identity.to_string().repeat(64)),
        ready,
        reason: if ready { "ready" } else { "other_machine" }.into(),
    }
}

fn local() -> AccountRecord {
    AccountRecord {
        id: AccountId("codex:default".into()),
        label: "Codex (default)".into(),
        provider: ProviderKind::Codex,
        host_id: None,
        pinned_host: None,
        config_dir: Some("/home/owner/.codex".into()),
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
        facets: Default::default(),
    }
}

#[test]
fn verified_aliases_do_not_create_capacity_and_repeat_import_preserves_owner_hold() {
    let mut ledger = PoolLedger::new();
    let mut old = local();
    old.readiness = AccountReadiness::Held {
        reason: "my hold".into(),
    };
    ledger.upsert_account(old.clone());
    let discover = || {
        let mut inventory = LocalAccountInventory::default();
        inventory.add_native(local(), Some("a".repeat(64)), false);
        inventory.add_managed(seat('1', 'a', true));
        inventory.add_managed(seat('2', 'b', false));
        inventory
    };
    let result = discover().apply(&mut ledger, 0);
    assert_eq!(result.response.imported.len(), 1);
    assert_eq!(result.response.inventory.len(), 3);
    assert_eq!(
        serde_json::to_value(&result.response.inventory)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["status"] == "alias")
            .count(),
        1
    );
    assert_eq!(ledger.accounts().count(), 2);
    assert_eq!(ledger.get_account(&old.id).unwrap(), &old);
    let repeat = discover().apply(&mut ledger, 0);
    assert!(repeat.changed.is_empty());
    assert!(repeat.response.imported.is_empty());
    assert_eq!(ledger.accounts().count(), 2);
}

#[test]
fn managed_eligibility_recovers_without_overwriting_manual_holds() {
    let mut ledger = PoolLedger::new();
    let sync = |ledger: &mut PoolLedger, ready| {
        let mut inv = LocalAccountInventory::default();
        inv.add_managed(seat('c', 'd', ready));
        inv.apply(ledger, 0)
    };
    let first = sync(&mut ledger, false);
    let id = first.response.imported[0].id.clone();
    assert!(first.response.imported[0].config_dir.is_none());
    assert!(matches!(
        first.response.imported[0].readiness,
        AccountReadiness::Limited { .. }
    ));
    assert_eq!(sync(&mut ledger, true).changed.len(), 1);
    assert_eq!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::Ready
    );
    let held = AccountReadiness::Held {
        reason: "owner paused".into(),
    };
    ledger.set_account_readiness(&id, held.clone());
    assert!(sync(&mut ledger, false).changed.is_empty());
    assert_eq!(ledger.get_account(&id).unwrap().readiness, held);
}

#[test]
fn a_shared_email_is_not_a_seat_identity_and_opaque_keys_are_validated() {
    let mut inventory = LocalAccountInventory::default();
    let mut same_label = local();
    same_label.label = "a@example.test".into();
    inventory.add_native(same_label, Some("1".repeat(64)), false);
    let mut managed = seat('a', '2', true);
    managed.label = "a@example.test".into();
    inventory.add_managed(managed);
    let mut invalid = seat('c', 'd', true);
    invalid.profile_key = "../../bad".into();
    inventory.add_managed(invalid);
    let mut ledger = PoolLedger::new();
    let result = inventory.apply(&mut ledger, 0);
    assert_eq!(ledger.accounts().count(), 2);
    assert_eq!(result.response.imported.len(), 2);
    assert!(result.response.inventory.iter().any(
        |row| row.account_id.is_none() && row.status == vapor_proto::ImportStatus::Unavailable
    ));
}

#[test]
fn manual_enrollment_keeps_its_name_meter_and_hold() {
    let mut ledger = PoolLedger::new();
    let mut prior = local();
    prior.id = AccountId("custom-id".into());
    prior.usage = Some(vapor_proto::UsageSnapshot {
        observed_at_secs: 123,
        ..Default::default()
    });
    prior.readiness = AccountReadiness::Held {
        reason: "paused".into(),
    };
    ledger.upsert_account(prior.clone());
    let mut native = local();
    native.label = "user@example.test".into();
    let mut inv = LocalAccountInventory::default();
    inv.add_native(native, None, false);
    let res = inv.apply(&mut ledger, 0);
    assert!(res.response.imported.is_empty());
    assert!(res.changed.is_empty());
    assert_eq!(ledger.get_account(&prior.id), Some(&prior));
}

#[test]
fn legacy_work_and_personal_aliases_keep_history_and_cannot_double_the_pool() {
    use std::path::Path;
    let mut ledger = PoolLedger::new();
    let key = "a".repeat(64);
    let mut legacy = local();
    legacy.id = AccountId("old".into());
    legacy.config_dir = Some(format!("/test/codex-profiles/{key}/home"));
    let mut personal = legacy.clone();
    personal.id = AccountId("old-personal".into());
    personal.config_dir = Some(format!("/test/codex-personal/{key}/home"));
    let mut held = personal.clone();
    held.id = AccountId("old-hold".into());
    held.readiness = AccountReadiness::Held {
        reason: "owner paused".into(),
    };
    let rows = vec![legacy.clone(), personal.clone(), held.clone()];
    for row in &rows {
        ledger.upsert_account(row.clone());
    }
    let mut inv = LocalAccountInventory::default();
    inv.collect_managed_aliases(Path::new("/test"), &rows);
    inv.add_managed(seat('a', 'b', true));
    let res = inv.apply(&mut ledger, 0);
    assert_eq!(res.response.imported.len(), 1);
    assert_eq!(
        ledger
            .accounts()
            .filter(|a| a.readiness == AccountReadiness::Ready)
            .count(),
        1
    );
    assert_eq!(ledger.get_account(&held.id), Some(&held));
    assert_eq!(
        res.response
            .inventory
            .iter()
            .filter(|r| r.status == vapor_proto::ImportStatus::Alias)
            .count(),
        3
    );
}

#[test]
fn a_foreign_provider_with_same_path_cannot_consume_a_verified_alias() {
    let mut ledger = PoolLedger::new();
    let mut other = local();
    other.provider = ProviderKind::Claude;
    other.id = AccountId("claude:old".into());
    ledger.upsert_account(other);
    let mut inv = LocalAccountInventory::default();
    inv.add_native(local(), Some("a".repeat(64)), false);
    inv.add_managed(seat('b', 'a', true));
    let result = inv.apply(&mut ledger, 0);
    assert_eq!(result.response.imported.len(), 1);
    assert!(
        result
            .response
            .inventory
            .iter()
            .any(|r| r.reason.as_deref() == Some("conflict"))
    );
    assert_eq!(
        ledger
            .accounts()
            .filter(|a| a.provider == ProviderKind::Codex)
            .count(),
        1
    );
}

#[test]
fn previously_enrolled_native_alias_stays_unroutable_until_new_identity_proof() {
    let mut original = local();
    original.id = AccountId("primary".into());
    let mut extra = local();
    extra.id = AccountId("second".into());
    extra.config_dir = Some("/fixture/second".into());
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(original.clone());
    ledger.upsert_account(extra.clone());
    let scan = |second_key: Option<char>| {
        let mut inv = LocalAccountInventory::default();
        inv.add_native(original.clone(), Some("a".repeat(64)), false);
        inv.add_native(
            extra.clone(),
            second_key.map(|k| k.to_string().repeat(64)),
            true,
        );
        inv
    };
    assert_eq!(scan(Some('a')).apply(&mut ledger, 0).changed.len(), 1);
    assert_eq!(ledger.get_account(&original.id), Some(&original));
    assert!(matches!(
        ledger.get_account(&extra.id).unwrap().readiness,
        AccountReadiness::Limited { .. }
    ));
    assert!(scan(Some('a')).apply(&mut ledger, 0).changed.is_empty());
    assert!(scan(None).apply(&mut ledger, 0).changed.is_empty());
    assert_eq!(scan(Some('b')).apply(&mut ledger, 0).changed.len(), 1);
    assert_eq!(ledger.get_account(&extra.id), Some(&extra));
}

#[test]
fn absent_declarations_are_disabled_without_touching_held_or_remote_enrollments() {
    let home = std::env::temp_dir().join(format!("vapor-absent-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&home).unwrap();
    let mut ledger = PoolLedger::new();
    let mut inventory = LocalAccountInventory::default();
    for c in ['a', 'b', 'c'] {
        inventory.add_managed(seat(c, c, true));
    }
    inventory.apply(&mut ledger, 0);
    let key = |digit: char| AccountId(format!("codex:managed:{}", digit.to_string().repeat(64)));
    let a = key('a');
    let b = key('b');
    let c = key('c');
    let hold = AccountReadiness::Held {
        reason: "owner".into(),
    };
    ledger.set_account_readiness(&b, hold.clone());
    let mut remote = ledger.get_account(&c).unwrap().clone();
    remote.host_id = Some(vapor_proto::HostId("different machine".into()));
    ledger.upsert_account(remote.clone());
    let rows = ledger.accounts().cloned().collect::<Vec<_>>();
    let missing = vapor_providers::onboarding::discover_local_inventory(&home, &rows);
    let refreshed = missing.apply(&mut ledger, 0);
    assert_eq!(refreshed.changed.len(), 1);
    assert!(
        matches!(&ledger.get_account(&a).unwrap().readiness,AccountReadiness::Limited{reason,..} if reason=="Managed profile: unavailable")
    );
    assert_eq!(ledger.get_account(&b).unwrap().readiness, hold);
    assert_eq!(ledger.get_account(&c), Some(&remote));
    assert!(
        refreshed
            .response
            .inventory
            .iter()
            .all(|r| r.account_id.as_ref() != Some(&c))
    );
    std::fs::remove_dir(home).unwrap();
}

#[test]
fn missing_native_payer_id_holds_only_the_ambiguous_login() {
    let mut inv = LocalAccountInventory::default();
    let first = local();
    inv.add_native_with_login(
        first.clone(),
        None,
        false,
        Some("independent@example.test".into()),
    );
    let mut second = first.clone();
    second.id = AccountId("codex:second".into());
    second.config_dir = Some("/fixture/second".into());
    inv.add_native_with_login(second.clone(), None, true, Some("a@example.test".into()));
    inv.add_managed(seat('a', 'a', true));
    let mut ledger = PoolLedger::new();
    let result = inv.apply(&mut ledger, 0);
    assert_eq!(
        ledger.get_account(&first.id).unwrap().readiness,
        AccountReadiness::Ready
    );
    assert!(matches!(
        ledger.get_account(&second.id).unwrap().readiness,
        AccountReadiness::Limited { .. }
    ));
    assert!(
        result
            .response
            .inventory
            .iter()
            .any(|r| r.account_id.as_ref() == Some(&second.id)
                && r.reason.as_deref() == Some("identity_unverified"))
    );
    assert_eq!(
        ledger
            .accounts()
            .filter(|r| r.readiness == AccountReadiness::Ready)
            .count(),
        2
    );

    // An eligible native login can lack a payer ID. After a reset it needs
    // the same complete, distinct login evidence that admitted it.
    let managed_id = AccountId(format!("codex:managed:{}", "a".repeat(64)));
    let held = AccountReadiness::Held {
        reason: "pause".into(),
    };
    ledger.set_account_readiness(&managed_id, held.clone());
    ledger.note_account_limit(&first.id, 7_200, 2).unwrap();
    ledger.confirm_account_quota_reset(&first.id).unwrap();
    assert!(vapor_providers::onboarding::defer_early_recovery(
        &mut ledger,
        &first.id,
        Some(7_200),
        3
    ));
    for (known, email, available) in [
        (false, Some("independent@example.test"), false),
        (true, None, false),
        (true, Some("a@example.test"), false),
        (true, Some("independent@example.test"), true),
    ] {
        let mut checked = ledger.clone();
        let mut inv = LocalAccountInventory::default();
        if known {
            inv.add_managed(seat('a', 'a', true));
        }
        inv.add_native_with_login(first.clone(), None, false, email.map(str::to_owned));
        inv.add_native_with_login(second.clone(), None, true, Some("a@example.test".into()));
        inv.apply(&mut checked, 4);
        assert_eq!(
            checked.get_account(&first.id).unwrap().readiness == AccountReadiness::Ready,
            available,
            "{known} {email:?}"
        );
        assert_eq!(checked.get_account(&managed_id).unwrap().readiness, held);
        assert_ne!(
            checked.get_account(&second.id).unwrap().readiness,
            AccountReadiness::Ready
        );
    }
}

#[cfg(unix)]
#[test]
fn native_claude_discovery_distinguishes_signed_out_from_unavailable() {
    use std::{env, fs, path::PathBuf, process::Command};

    const CHILD: &str = "VAPOR_FIXTURE_CLAUDE_DISCOVERY";
    if env::var_os(CHILD).is_none() {
        let home = env::temp_dir().join(format!(
            "vapor-claude-onboarding-{:032x}",
            rand::random::<u128>()
        ));
        let dir = home.join(".claude");
        fs::create_dir_all(&dir).unwrap();
        let bin = home.join("mock-claude");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
[ "$*" = "auth status --json" ] || exit 19
[ "$CLAUDE_CODE_OAUTH_TOKEN" = "fixture-only" ] || exit 20
case "$(cat "$CLAUDE_CONFIG_DIR/mode")" in
  out) echo '{"loggedIn":false}'; exit 1;;
  in) echo '{"loggedIn":true,"authMethod":"oauth_token"}'; exit 0;;
  *) echo 'temporarily unavailable'; exit 2;;
esac
"#,
            0o700,
        );
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "native_claude_discovery_distinguishes_signed_out_from_unavailable",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env(CHILD, "1")
            .env("VAPOR_CLAUDE_BIN", bin)
            .env("CLAUDE_CODE_OAUTH_TOKEN", "fixture-only")
            .status()
            .unwrap();
        fs::remove_dir_all(home).unwrap();
        assert!(result.success());
        return;
    }
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    let mode = home.join(".claude/mode");
    let mut ledger = PoolLedger::new();
    let sync = |ledger: &mut PoolLedger| {
        let existing = ledger.accounts().cloned().collect::<Vec<_>>();
        vapor_providers::onboarding::discover_local_inventory(&home, &existing)
            .apply(ledger, 0)
            .response
    };
    fs::write(&mode, "out").unwrap();
    let id = AccountId("claude:default".into());
    let receipt = sync(&mut ledger);
    let entry = receipt
        .inventory
        .iter()
        .find(|r| r.account_id.as_ref() == Some(&id))
        .unwrap();
    assert_eq!(entry.reason.as_deref(), Some("signed_out"));
    assert_ne!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::Ready
    );
    fs::write(&mode, "broken").unwrap();
    sync(&mut ledger);
    assert_ne!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::Ready
    );
    fs::write(&mode, "in").unwrap();
    sync(&mut ledger);
    assert_eq!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::Ready
    );
    fs::write(&mode, "broken").unwrap();
    sync(&mut ledger);
    assert_eq!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::Ready
    );
    // A newer proof can be committed while discovery finishes the other providers.
    fs::write(&mode, "in").unwrap();
    let baseline = ledger.accounts().cloned().collect::<Vec<_>>();
    let delayed = vapor_providers::onboarding::discover_local_inventory(&home, &baseline);
    ledger.set_account_readiness(&id, AccountReadiness::SignedOut);
    let receipt = delayed.apply(&mut ledger, 0).response;
    assert_eq!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::SignedOut
    );
    assert_eq!(
        receipt
            .inventory
            .iter()
            .find(|r| r.account_id.as_ref() == Some(&id))
            .unwrap()
            .reason
            .as_deref(),
        Some("signed_out")
    );
    // On a second scan even an identical replacement must keep its own sign-in.
    let delayed = vapor_providers::onboarding::EnrollmentScan::new(&ledger).discover(&home);
    let replacement = ledger.get_account(&id).unwrap().clone();
    ledger.remove_account(&id, false).unwrap();
    ledger.upsert_account(replacement);
    let receipt = delayed.apply(&mut ledger, 0);
    assert!(receipt.changed.is_empty());
    assert_eq!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::SignedOut
    );
    fs::write(&mode, "out").unwrap();
    sync(&mut ledger);
    assert_ne!(
        ledger.get_account(&id).unwrap().readiness,
        AccountReadiness::Ready
    );
    let hold = AccountReadiness::Held {
        reason: "owner pause".into(),
    };
    let meter = vapor_proto::UsageSnapshot {
        observed_at_secs: 1,
        five_hour: None,
        weekly: None,
        groups: Vec::new(),
        earned_reset_available: true,
    };
    ledger.update_account_usage(&id, meter.clone());
    sync(&mut ledger);
    assert!(ledger.get_account(&id).unwrap().usage.is_none());
    ledger.update_account_usage(&id, meter);
    ledger.set_account_readiness(&id, hold.clone());
    sync(&mut ledger);
    assert_eq!(ledger.get_account(&id).unwrap().readiness, hold);
    assert!(ledger.get_account(&id).unwrap().usage.is_none());
    ledger.set_account_readiness(&id, hold.clone());
    fs::write(&mode, "in").unwrap();
    sync(&mut ledger);
    assert_eq!(ledger.get_account(&id).unwrap().readiness, hold);
}

#[test]
fn healthy_native_alias_recovers_when_managed_seat_needs_reconciliation() {
    let mut ledger = PoolLedger::new();
    let native = local();
    let managed_id = AccountId(format!("codex:managed:{}", "1".repeat(64)));

    // Initially, the managed seat is enrolled and ready; native is also enrolled
    // and marked as a duplicate alias for the same OpenAI login.
    let mut seed_managed = LocalAccountInventory::default();
    seed_managed.add_managed(seat('1', 'a', true));
    seed_managed.apply(&mut ledger, 0);
    ledger.upsert_account(native.clone());

    let mut initial = LocalAccountInventory::default();
    initial.add_managed(seat('1', 'a', true));
    initial.add_native(native.clone(), Some("a".repeat(64)), false);
    initial.apply(&mut ledger, 0);
    assert_eq!(
        ledger.get_account(&managed_id).unwrap().readiness,
        AccountReadiness::Ready
    );
    assert!(vapor_providers::onboarding::duplicate_readiness(
        &ledger.get_account(&native.id).unwrap().readiness
    ));

    let before_failure = ledger.clone();
    // When the managed seat needs reconciliation while native is healthy, native recovers
    // to Ready and the pool still has only one routable harness for that login.
    let mut broken = seat('1', 'a', false);
    broken.reason = "needs_reconciliation".into();
    let mut failover = LocalAccountInventory::default();
    failover.add_managed(broken);
    failover.add_native(native.clone(), Some("a".repeat(64)), false);
    failover.apply(&mut ledger, 0);
    assert_eq!(
        ledger.get_account(&native.id).unwrap().readiness,
        AccountReadiness::Ready
    );
    assert_ne!(
        ledger.get_account(&managed_id).unwrap().readiness,
        AccountReadiness::Ready
    );
    assert_eq!(
        ledger
            .accounts()
            .filter(|a| a.readiness == AccountReadiness::Ready)
            .count(),
        1
    );

    // A later managed restriction must stop new launches, even if a native session is live.
    let request = |id: &str| vapor_proto::AcquireLeaseRequest {
        session_id: vapor_proto::SessionId(id.into()),
        host_id: vapor_proto::HostId("host".into()),
        provider: ProviderKind::Codex,
        tier: vapor_proto::ModelTier::Hydrogen,
        exclude_accounts: vec![],
        allow_model_fallback: false,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 60,
    };
    let policy = vapor_core::contracts::RoutingPolicy::default();
    // A folder failure is local. A measured or reported limit belongs to
    // the login even if another profile can open it.
    for metered in [false, true] {
        let mut limited = before_failure.clone();
        if metered {
            limited
                .update_account_usage(
                    &managed_id,
                    vapor_proto::UsageSnapshot {
                        observed_at_secs: 10,
                        earned_reset_available: true,
                        five_hour: Some(vapor_proto::QuotaWindow {
                            used: vapor_proto::BasisPoints(10_000),
                            resets_at_secs: Some(7_200),
                            window_secs: 18_000,
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(limited.sync_meter_readiness(&managed_id, 10));
        } else {
            limited.note_account_limit(&managed_id, 7_200, 10).unwrap();
        }
        let scan = |ledger: &mut PoolLedger, reason: &str, login: char, now| {
            let mut managed = seat('1', 'a', reason == "ready");
            managed.reason = reason.into();
            let mut inventory = LocalAccountInventory::default();
            inventory.add_managed(managed);
            inventory.add_native(native.clone(), Some(login.to_string().repeat(64)), false);
            inventory.apply(ledger, now)
        };
        let broken = "needs_reconciliation";
        for pause in [false, true] {
            let mut paused = limited.clone();
            if pause {
                for (id, end) in [(&managed_id, 500), (&native.id, 600)] {
                    paused.set_account_readiness(
                        id,
                        vapor_core::ranking::hold_readiness("pause".into(), Some(end)),
                    );
                }
            }
            let changes = scan(&mut paused, broken, 'a', 11);
            assert!(
                changes
                    .changed
                    .iter()
                    .all(|row| row.readiness != AccountReadiness::Ready)
            );
            assert!(scan(&mut paused, broken, 'a', 11).changed.is_empty());
            assert!(paused.get_account(&native.id).unwrap().usage.is_none());
            paused.expire_limits(600);
            assert!(paused.acquire(&request("early"), 601, &policy).is_none());
            let mut repaired = paused.clone();
            scan(&mut repaired, "busy", 'a', 601);
            scan(&mut repaired, "ready", 'a', 602);
            assert!(
                repaired
                    .acquire(&request("repaired"), 7_199, &policy)
                    .is_none()
            );
            assert!(
                repaired
                    .acquire(&request("repaired"), 7_200, &policy)
                    .is_some()
            );
            paused.expire_limits(7_200);
            scan(&mut paused, broken, 'a', 7_200);
            assert_eq!(
                paused
                    .acquire(&request("after"), 7_200, &policy)
                    .unwrap()
                    .account_id,
                native.id
            );
        }

        // Recovery can arrive before an operator hold on the other profile expires.
        for end in [600, 9_500] {
            let mut resumed = limited.clone();
            resumed.set_account_readiness(
                &native.id,
                vapor_core::ranking::hold_readiness("pause".into(), Some(end)),
            );
            scan(&mut resumed, broken, 'a', 11);
            scan(&mut resumed, "ready", 'a', 12);
            if end == 600 {
                let mut reopened = resumed.clone();
                let previous = vapor_core::lease::account_quota_deadline(
                    reopened.get_account(&managed_id).unwrap(),
                    14,
                );
                reopened.clear_account_usage(&managed_id);
                reopened.confirm_account_quota_reset(&managed_id);
                assert!(vapor_providers::onboarding::defer_early_recovery(
                    &mut reopened,
                    &managed_id,
                    previous,
                    14
                ));
                assert!(reopened.acquire(&request("pending"), 15, &policy).is_none());
                let mut distinct = reopened.clone();
                scan(&mut distinct, "ready", 'b', 16);
                assert_eq!(
                    distinct
                        .acquire(&request("separate"), 17, &policy)
                        .unwrap()
                        .account_id,
                    managed_id
                );
                scan(&mut reopened, "ready", 'a', 16);
                assert!(reopened.acquire(&request("held"), 17, &policy).is_none());
                assert!(
                    reopened
                        .acquire(&request("resumed"), 600, &policy)
                        .is_some()
                );
            }
            assert!(
                resumed
                    .acquire(&request("early"), end.min(7_200) + 1, &policy)
                    .is_none()
            );
            assert!(
                resumed
                    .acquire(&request("after"), end.max(7_200), &policy)
                    .is_some()
            );
        }

        let mut both = limited.clone();
        both.update_account_usage(
            &native.id,
            vapor_proto::UsageSnapshot {
                observed_at_secs: 9,
                weekly: Some(vapor_proto::QuotaWindow {
                    used: vapor_proto::BasisPoints(10_000),
                    resets_at_secs: Some(9_500),
                    window_secs: 604_800,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        scan(&mut both, broken, 'a', 11);
        scan(&mut both, "ready", 'a', 601);
        assert!(both.acquire(&request("longer"), 7_200, &policy).is_none());
        assert!(both.acquire(&request("restored"), 9_500, &policy).is_some());

        let mut interrupted = limited.clone();
        let mut absent = local();
        absent.id = AccountId("codex:absent".into());
        absent.config_dir = Some("/home/owner/.codex-absent".into());
        interrupted.upsert_account(absent.clone());
        scan(&mut interrupted, broken, 'a', 11);
        interrupted.remove_account(&absent.id, false).unwrap();
        scan(&mut interrupted, broken, 'a', 11);
        assert!(
            interrupted
                .acquire(&request("interrupted"), 11, &policy)
                .is_none()
        );

        // If the alternate profile changes login or disappears, the original
        // seat keeps its own deadline. Neither its credits nor its limit move.
        let mut separate = interrupted.clone();
        scan(&mut separate, "ready", 'b', 12);
        assert_eq!(
            separate
                .acquire(&request("other"), 12, &policy)
                .unwrap()
                .account_id,
            native.id
        );
        interrupted.remove_account(&native.id, false).unwrap();
        let mut repaired = LocalAccountInventory::default();
        repaired.add_managed(seat('1', 'a', true));
        repaired.apply(&mut interrupted, 12);
        assert!(
            interrupted
                .acquire(&request("removed"), 12, &policy)
                .is_none()
        );

        let mut reset = limited;
        scan(&mut reset, broken, 'a', 12);
        reset.clear_account_usage(&managed_id);
        reset.confirm_account_quota_reset(&managed_id).unwrap();
        scan(&mut reset, "reserve_held", 'a', 12);
        scan(&mut reset, broken, 'a', 12);
        assert_eq!(
            reset
                .acquire(&request("reset"), 12, &policy)
                .unwrap()
                .account_id,
            native.id
        );
    }

    for reason in ["reserve_held", "quota_limited", "busy"] {
        for active in [false, true] {
            let mut ledger = ledger.clone();
            let lease = active.then(|| ledger.acquire(&request("active"), 1, &policy).unwrap());
            let mut blocked = seat('1', 'a', false);
            blocked.reason = reason.into();
            let mut scan = LocalAccountInventory::default();
            scan.add_managed(blocked);
            scan.add_native(native.clone(), Some("a".repeat(64)), false);
            scan.reconcile(
                &mut ledger,
                vapor_providers::onboarding::Reconcile::Enrolled,
                1,
                |_| true,
            );
            assert!(
                ledger.acquire(&request("new"), 2, &policy).is_none(),
                "{reason}, active={active}"
            );
            if let Some(lease) = lease {
                assert_eq!(ledger.get_lease(lease.token), Some(&lease));
            }
        }
    }
}

#[test]
fn policy_or_quota_managed_blocks_do_not_promote_duplicate_native_alias() {
    for reason in [
        "reserve_held",
        "quota_limited",
        "busy",
        "other_machine",
        "unavailable",
    ] {
        let mut ledger = PoolLedger::new();
        let native = local();
        let managed_id = AccountId(format!("codex:managed:{}", "1".repeat(64)));

        let mut seed_managed = LocalAccountInventory::default();
        seed_managed.add_managed(seat('1', 'a', true));
        seed_managed.apply(&mut ledger, 0);
        ledger.upsert_account(native.clone());

        let mut initial = LocalAccountInventory::default();
        initial.add_managed(seat('1', 'a', true));
        initial.add_native(native.clone(), Some("a".repeat(64)), false);
        initial.apply(&mut ledger, 0);
        assert_eq!(
            ledger.get_account(&managed_id).unwrap().readiness,
            AccountReadiness::Ready
        );
        assert!(vapor_providers::onboarding::duplicate_readiness(
            &ledger.get_account(&native.id).unwrap().readiness
        ));

        let mut blocked = seat('1', 'a', false);
        blocked.reason = reason.into();
        if reason == "other_machine" {
            blocked.identity = None;
        }
        let mut next = LocalAccountInventory::default();
        next.add_managed(blocked);
        next.add_native(native.clone(), Some("a".repeat(64)), false);
        next.apply(&mut ledger, 0);

        assert_eq!(
            ledger.get_account(&managed_id).unwrap().readiness,
            vapor_providers::onboarding::managed_readiness(false, reason),
            "managed seat must keep {reason}"
        );
        assert!(
            vapor_providers::onboarding::duplicate_readiness(
                &ledger.get_account(&native.id).unwrap().readiness
            ),
            "duplicate native alias must not bypass {reason}"
        );
    }
}

#[test]
fn repeated_managed_blocks_preserve_the_hold_and_record_each_policy_once() {
    let mut seed = PoolLedger::new();
    for digit in ['1', '2'] {
        let mut inventory = LocalAccountInventory::default();
        inventory.add_managed(seat(digit, 'a', true));
        inventory.apply(&mut seed, 0);
    }
    let native = local();
    seed.upsert_account(native.clone());
    let scan = |ledger: &mut PoolLedger| {
        let mut inventory = LocalAccountInventory::default();
        for digit in ['1', '2'] {
            let mut blocked = seat(digit, 'a', false);
            blocked.reason = "reserve_held".into();
            inventory.add_managed(blocked);
        }
        inventory.add_native(native.clone(), Some("a".repeat(64)), false);
        inventory.apply(ledger, 0)
    };
    for until in [None, Some(10)] {
        let mut ledger = seed.clone();
        let hold = vapor_core::ranking::hold_readiness("paused".into(), until);
        ledger.set_account_readiness(&native.id, hold.clone());
        scan(&mut ledger);
        assert_eq!(ledger.get_account(&native.id).unwrap().readiness, hold);
        for digit in ['1', '2'] {
            let managed = AccountId(format!("codex:managed:{}", digit.to_string().repeat(64)));
            assert_eq!(
                ledger.get_account(&managed).unwrap().readiness,
                vapor_providers::onboarding::managed_readiness(false, "reserve_held")
            );
        }
        assert!(scan(&mut ledger).changed.is_empty());
        ledger.expire_limits(10);
        assert!(
            ledger
                .accounts()
                .all(|a| a.readiness != AccountReadiness::Ready)
        );
    }
}

#[test]
fn keyless_managed_restrictions_require_a_distinct_native_login() {
    let native = local();
    let mut seed = PoolLedger::new();
    let mut managed = LocalAccountInventory::default();
    managed.add_managed(seat('1', 'a', true));
    managed.apply(&mut seed, 0);
    seed.upsert_account(native.clone());
    let scan = |ledger: &mut PoolLedger, reason: &str, key: char, email: &str| {
        let mut inv = LocalAccountInventory::default();
        let mut managed = seat('1', 'a', reason == "ready");
        managed.reason = reason.into();
        if !matches!(reason, "ready" | "needs_reconciliation") {
            managed.identity = None;
        }
        inv.add_managed(managed);
        inv.add_native_with_login(
            native.clone(),
            Some(key.to_string().repeat(64)),
            false,
            Some(email.into()),
        );
        inv.reconcile(
            ledger,
            vapor_providers::onboarding::Reconcile::Enrolled,
            1,
            |_| true,
        );
        ledger.get_account(&native.id).unwrap().readiness == AccountReadiness::Ready
    };
    let same = "1@example.test";
    assert!(!scan(&mut seed, "ready", 'a', same));
    let mut fallback = seed.clone();
    assert!(scan(&mut fallback, "needs_reconciliation", 'a', same));
    for reason in ["other_machine", "busy", "reserve_held", "quota_limited"] {
        for initial in [&seed, &fallback] {
            let mut ledger = initial.clone();
            for _ in 0..2 {
                assert!(
                    !scan(&mut ledger, reason, 'a', same),
                    "a native alias bypassed {reason}"
                );
            }
            let profile = ledger.accounts().find(|row| row.id != native.id).unwrap();
            assert!(
                vapor_providers::onboarding::managed_blocks_alias(&profile.readiness),
                "lost {reason} during import: {:?}",
                profile.readiness
            );
            let mut unknown = ledger.clone();
            assert!(!scan(&mut unknown, "unavailable", 'a', same));
            let mut recovered = ledger.clone();
            assert!(scan(&mut recovered, "needs_reconciliation", 'a', same));
            assert!(scan(&mut ledger, reason, 'b', "other@example.test"));
        }
    }
}
