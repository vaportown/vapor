// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use vapor_core::PoolLedger;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};
use vapor_providers::onboarding::LocalAccountInventory;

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

fn profile(name: &str) -> AccountRecord {
    AccountRecord {
        id: AccountId(format!("codex:{name}")),
        label: name.into(),
        config_dir: Some(format!("/home/owner/.config/vapor/profiles/codex/{name}")),
        ..local()
    }
}

#[test]
fn an_observation_from_a_different_directory_cannot_refresh_the_enrollment() {
    let row = profile("office");
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(row.clone());
    let mut different = row.clone();
    different.config_dir.as_mut().unwrap().push(' ');
    let mut inventory = LocalAccountInventory::default();
    inventory.add_native(different, Some("1".repeat(64)), true);
    let result = inventory.apply(&mut ledger, 0);
    assert_eq!(
        result.response.inventory[0].reason.as_deref(),
        Some("conflict")
    );
    assert_eq!(ledger.get_account(&row.id), Some(&row));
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
        inventory.add_native(profile("dup"), Some("a".repeat(64)), true);
        inventory.add_native(profile("other"), Some("b".repeat(64)), true);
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
fn a_shared_email_is_not_a_seat_identity() {
    let mut inventory = LocalAccountInventory::default();
    let mut first = local();
    first.label = "a@example.test".into();
    inventory.add_native_with_login(
        first,
        Some("1".repeat(64)),
        false,
        Some("a@example.test".into()),
    );
    let mut second = profile("work");
    second.label = "a@example.test".into();
    inventory.add_native_with_login(
        second,
        Some("2".repeat(64)),
        true,
        Some("a@example.test".into()),
    );
    let mut ledger = PoolLedger::new();
    let result = inventory.apply(&mut ledger, 0);
    assert_eq!(ledger.accounts().count(), 2);
    assert_eq!(result.response.imported.len(), 2);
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
fn a_foreign_provider_with_same_path_cannot_consume_a_verified_alias() {
    let mut ledger = PoolLedger::new();
    let mut other = local();
    other.provider = ProviderKind::Claude;
    other.id = AccountId("claude:old".into());
    ledger.upsert_account(other);
    let mut inv = LocalAccountInventory::default();
    inv.add_native(local(), Some("a".repeat(64)), false);
    inv.add_native(profile("work"), Some("a".repeat(64)), true);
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
fn a_conflicting_directory_added_in_the_same_import_cannot_claim_a_codex_login() {
    for work_first in [false, true] {
        let mut ledger = PoolLedger::new();
        let mut other = local();
        other.provider = ProviderKind::Claude;
        other.id = AccountId("claude:new".into());
        let mut inv = LocalAccountInventory::default();
        inv.add_native(other.clone(), None, false);
        let mut rows = [(local(), false), (profile("work"), true)];
        if work_first {
            rows.reverse();
        }
        for (account, managed) in rows {
            inv.add_native(account, Some("a".repeat(64)), managed);
        }
        let result = inv.apply(&mut ledger, 0);
        assert_eq!(result.response.imported.len(), 2);
        assert_eq!(ledger.get_account(&other.id), Some(&other));
        assert!(ledger.get_account(&profile("work").id).is_some());
        assert!(
            result
                .response
                .inventory
                .iter()
                .any(|row| row.reason.as_deref() == Some("conflict"))
        );
    }
}

#[test]
fn a_duplicate_profile_cannot_bypass_a_codex_account_hold() {
    let mut ledger = PoolLedger::new();
    let other = profile("other");
    let held = AccountRecord {
        readiness: AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "Your account has been deactivated.".into(),
        },
        ..local()
    };
    ledger.upsert_account(other.clone());
    ledger.upsert_account(held.clone());
    let compare = |ledger: &mut PoolLedger, key: &str| {
        let mut inventory = LocalAccountInventory::default();
        inventory.add_native(other.clone(), Some("a".repeat(64)), true);
        inventory.add_native(local(), Some(key.repeat(64)), false);
        inventory.apply(ledger, 0);
    };
    compare(&mut ledger, "a");
    assert_eq!(ledger.get_account(&held.id), Some(&held));
    assert!(vapor_providers::onboarding::duplicate_readiness(
        &ledger.get_account(&other.id).unwrap().readiness
    ));

    // Identity alone cannot clear the hold. A successful request can
    // put the login back through the normal seat check.
    compare(&mut ledger, "b");
    assert_eq!(ledger.get_account(&held.id), Some(&held));
    assert_eq!(ledger.get_account(&other.id), Some(&other));
    ledger
        .observe_account_readiness(&held.id, vapor_providers::onboarding::checking_codex_seat())
        .unwrap();
    compare(&mut ledger, "b");
    assert_eq!(ledger.get_account(&held.id), Some(&local()));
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
fn missing_native_payer_id_holds_only_the_ambiguous_login() {
    let mut inv = LocalAccountInventory::default();
    let first = local();
    inv.add_native_with_login(
        first.clone(),
        None,
        false,
        Some("independent@example.test".into()),
    );
    let second = profile("second");
    inv.add_native_with_login(second.clone(), None, true, Some("a@example.test".into()));
    let verified = profile("verified");
    inv.add_native_with_login(
        verified.clone(),
        Some("a".repeat(64)),
        true,
        Some("a@example.test".into()),
    );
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
    let held = AccountReadiness::Held {
        reason: "pause".into(),
    };
    ledger.set_account_readiness(&verified.id, held.clone());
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
            inv.add_native_with_login(
                verified.clone(),
                Some("a".repeat(64)),
                true,
                Some("a@example.test".into()),
            );
        }
        inv.add_native_with_login(first.clone(), None, false, email.map(str::to_owned));
        inv.add_native_with_login(second.clone(), None, true, Some("a@example.test".into()));
        inv.apply(&mut checked, 4);
        assert_eq!(
            checked.get_account(&first.id).unwrap().readiness == AccountReadiness::Ready,
            available,
            "{known} {email:?}"
        );
        assert_eq!(checked.get_account(&verified.id).unwrap().readiness, held);
        assert_ne!(
            checked.get_account(&second.id).unwrap().readiness,
            AccountReadiness::Ready
        );
    }
}

// [usage.actions] A login without a folder can predate the first import by years.
#[test]
fn importing_the_default_claude_login_keeps_its_browser_profile() {
    use vapor_providers::onboarding::{EnrollmentScan, Reconcile};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let own = home.join(".claude");
    std::fs::create_dir(&own).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"Dev@example.org"}}"#,
    )
    .unwrap();
    let saved = AccountRecord {
        id: AccountId("claude:dev-example".into()),
        label: "dev@example.org (local)".into(),
        provider: ProviderKind::Claude,
        config_dir: None,
        readiness: AccountReadiness::Held {
            reason: "Review".into(),
        },
        ..local()
    };
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(saved.clone());
    let scan = |ledger: &PoolLedger| EnrollmentScan::new(ledger).discover(home);
    for _ in 0..2 {
        let applied = scan(&ledger).apply(&mut ledger, 0);
        assert!(
            applied.response.imported.is_empty(),
            "{:?}",
            applied.response
        );
        assert_eq!(
            applied.response.inventory[0].account_id.as_ref(),
            Some(&saved.id)
        );
        assert_eq!(ledger.accounts().count(), 1);
        assert_eq!(ledger.get_account(&saved.id), Some(&saved));
    }
    let pending = scan(&ledger);
    ledger.remove_account(&saved.id, false).unwrap();
    assert!(pending.apply(&mut ledger, 0).changed.is_empty());
    assert_eq!(ledger.accounts().count(), 0);

    // A refresh on a particular computer must use the host that did the scan.
    let host = vapor_providers::host_identity::load_or_create_host_id(home).unwrap();
    let pinned = AccountRecord {
        pinned_host: Some(host.clone()),
        ..saved.clone()
    };
    let mut paired = PoolLedger::new();
    paired.upsert_account(pinned.clone());
    for (computer, here) in [(host, true), (vapor_proto::HostId("laptop".into()), false)] {
        let scope = Reconcile::Enrolled;
        let inventory = EnrollmentScan::for_host(&paired, computer).discover_for(home, scope);
        let result = inventory.apply_for(&mut paired, scope, 0).response;
        assert!(result.imported.is_empty());
        assert_eq!(
            result
                .inventory
                .iter()
                .any(|r| r.account_id.as_ref() == Some(&pinned.id)),
            here
        );
        assert_eq!(paired.get_account(&pinned.id), Some(&pinned));
    }

    // Two addresses can produce the same slug. A different login still needs its own ID.
    ledger.upsert_account(AccountRecord {
        label: "dev@example.net (local)".into(),
        ..saved
    });
    let added = scan(&ledger).apply(&mut ledger, 0).response.imported;
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].id.0, "claude:dev-example-2");
    assert_eq!(added[0].config_dir.as_deref(), own.to_str());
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
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
[ "$*" = "auth status --json" ] || exit 19
[ -z "${CLAUDE_CODE_OAUTH_TOKEN+set}" ] || exit 20
mode=
IFS= read -r mode < "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/mode" || :
case "$mode" in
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
    // An enrolled directory owns its ID even if another login produces the same slug.
    fs::write(home.join(".claude.json"), r#"{"email":"dev@example.com"}"#).unwrap();
    fs::write(&mode, "in").unwrap();
    let base = AccountId("claude:dev-example".into());
    let peer = AccountRecord {
        id: base.clone(),
        label: "dev@example.net".into(),
        provider: ProviderKind::Claude,
        config_dir: Some(home.join("other").to_string_lossy().into_owned()),
        ..local()
    };
    let mut collisions = PoolLedger::new();
    collisions.upsert_account(peer.clone());
    let receipt = sync(&mut collisions);
    assert_eq!(receipt.imported.len(), 1);
    let added = receipt.imported[0].clone();
    assert_eq!(added.id.0, "claude:dev-example-2");
    assert!(sync(&mut collisions).imported.is_empty());
    assert_eq!(collisions.get_account(&base), Some(&peer));
    collisions.remove_account(&added.id, false).unwrap();
    let old = AccountRecord {
        id: AccountId("claude:legacy".into()),
        ..added
    };
    collisions.upsert_account(old.clone());
    let repeated = sync(&mut collisions);
    assert!(repeated.imported.is_empty());
    assert!(
        repeated
            .inventory
            .iter()
            .any(|row| row.account_id.as_ref() == Some(&old.id))
    );
    assert_eq!(collisions.get_account(&old.id), Some(&old));
    assert_eq!(collisions.get_account(&base), Some(&peer));
    fs::remove_file(home.join(".claude.json")).unwrap();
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
fn early_native_recovery_preserves_hold_on_shared_seat_and_releases_distinct_seat() {
    let mut ledger = PoolLedger::new();
    let first = local();
    let second = profile("work");
    ledger.upsert_account(first.clone());
    ledger.upsert_account(second.clone());

    let hold = vapor_core::ranking::hold_readiness("pause".into(), Some(600));
    ledger.set_account_readiness(&second.id, hold);
    ledger.note_account_limit(&first.id, 7_200, 10).unwrap();
    let previous =
        vapor_core::lease::account_quota_deadline(ledger.get_account(&first.id).unwrap(), 14);
    ledger.confirm_account_quota_reset(&first.id).unwrap();
    assert!(vapor_providers::onboarding::defer_early_recovery(
        &mut ledger,
        &first.id,
        previous,
        14
    ));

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
    assert!(ledger.acquire(&request("pending"), 15, &policy).is_none());

    // Sharing the held profile's seat keeps both out of rotation until the hold lifts.
    let mut shared = ledger.clone();
    let mut inv_shared = LocalAccountInventory::default();
    inv_shared.add_native(first.clone(), Some("a".repeat(64)), false);
    inv_shared.add_native(second.clone(), Some("a".repeat(64)), true);
    inv_shared.reconcile(
        &mut shared,
        vapor_providers::onboarding::Reconcile::Enrolled,
        16,
        |_| true,
    );
    assert!(shared.acquire(&request("held"), 17, &policy).is_none());

    // A distinct seat recovers immediately while the other profile remains held.
    let mut distinct = ledger;
    let mut inv_distinct = LocalAccountInventory::default();
    inv_distinct.add_native(first.clone(), Some("b".repeat(64)), false);
    inv_distinct.add_native(second.clone(), Some("a".repeat(64)), true);
    inv_distinct.reconcile(
        &mut distinct,
        vapor_providers::onboarding::Reconcile::Enrolled,
        16,
        |_| true,
    );
    assert_eq!(
        distinct
            .acquire(&request("separate"), 17, &policy)
            .unwrap()
            .account_id,
        first.id
    );
}

fn restore_retired_leases(ledger: &mut PoolLedger) -> AccountRecord {
    use vapor_proto::{HostId, Lease, LeaseToken, ModelTier, SessionId};

    let retired = AccountRecord {
        id: AccountId(format!("codex:managed:{}", "a".repeat(64))),
        config_dir: None,
        readiness: AccountReadiness::SignedOut,
        ..local()
    };
    ledger.upsert_account(retired.clone());
    let lease = |i| Lease {
        token: LeaseToken(i),
        session_id: SessionId(format!("running-{i}")),
        host_id: HostId("local".into()),
        account_id: retired.id.clone(),
        provider: ProviderKind::Codex,
        tier: ModelTier::Standard,
        acquired_at_secs: 1,
        expires_at_secs: 300,
    };
    ledger.restore_leases(vec![lease(1), lease(2)], 2);
    retired
}

#[test]
fn codex_recovery_waits_for_the_last_retired_lease() {
    use vapor_proto::LeaseToken;

    let mut ledger = PoolLedger::new();
    let blocked = AccountRecord {
        readiness: AccountReadiness::Limited {
            reason: "Duplicate provider seat".into(),
            resets_at_secs: None,
        },
        ..local()
    };
    ledger.upsert_account(blocked.clone());
    let scan = || {
        let mut inventory = LocalAccountInventory::default();
        inventory.add_native(local(), Some("b".repeat(64)), false);
        inventory
    };
    // Even a comparison started before lease restoration must check the current ledger.
    let delayed = scan();
    let retired = restore_retired_leases(&mut ledger);
    assert!(delayed.apply(&mut ledger, 3).changed.is_empty());
    ledger.release(LeaseToken(1)).unwrap();
    assert!(ledger.renew(LeaseToken(2), 4, 300));
    assert!(scan().apply(&mut ledger, 5).changed.is_empty());
    assert_eq!(ledger.get_account(&blocked.id), Some(&blocked));
    ledger.release(LeaseToken(2)).unwrap();
    assert_eq!(scan().apply(&mut ledger, 6).changed, [local()]);
    assert_eq!(ledger.get_account(&retired.id), Some(&retired));
}

#[cfg(unix)]
#[test]
fn codex_recovery_proves_a_single_blocked_profile_only_when_needed() {
    use std::{env, fs, path::PathBuf, process::Command};
    use vapor_providers::onboarding::EnrollmentScan;

    const CHILD: &str = "VAPOR_FIXTURE_CODEX_RECOVERY";
    let Some(home) = env::var_os(CHILD).map(PathBuf::from) else {
        let home = env::temp_dir().join(format!(
            "vapor-codex-recovery-{:032x}",
            rand::random::<u128>()
        ));
        let dir = home.join(".codex");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), "").unwrap();
        let bin = home.join("mock-codex");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *'"method":"account/read","params":{"refreshToken":false}}')
        printf 'read ' >> calls
        out='{"account":{"type":"chatgpt","email":"test@example.test","accountId":"seat"}}' ;;
    *'"method":"account/rateLimits/read"'*)
        printf 'meter ' >> calls
        out='{}'
        [ -f verified ] && out='{"accountId":"seat"}' ;;
    *) exit 1 ;;
    esac
    echo "{\"id\":$id,\"result\":$out}"
done
"#,
            0o700,
        );
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "codex_recovery_proves_a_single_blocked_profile_only_when_needed",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env(CHILD, &home)
            .env("VAPOR_CODEX_BIN", bin)
            .status()
            .unwrap();
        let ran = dir.join("calls").is_file();
        fs::remove_dir_all(home).unwrap();
        assert!(result.success() && ran);
        return;
    };
    let dir = home.join(".codex");
    let mut ledger = PoolLedger::new();
    let scan = |ledger: &mut PoolLedger, expected: &str| {
        let calls = dir.join("calls");
        fs::write(&calls, "").unwrap();
        let result = EnrollmentScan::new(ledger).discover(&home).apply(ledger, 0);
        assert_eq!(fs::read_to_string(calls).unwrap().trim(), expected);
        result
    };
    let row = scan(&mut ledger, "read").response.imported.pop().unwrap();
    assert_eq!(row.id.0, "codex:test-example");
    assert_eq!(row.label, "Codex (default)");
    assert_eq!(row.readiness, AccountReadiness::Ready);
    for reason in ["Duplicate provider seat", "Local seat identity unavailable"] {
        let blocked = AccountReadiness::Limited {
            reason: reason.into(),
            resets_at_secs: None,
        };
        ledger.set_account_readiness(&row.id, blocked.clone());
        let mut active = ledger.clone();
        restore_retired_leases(&mut active);
        assert!(scan(&mut active, "read").changed.is_empty());
        assert!(scan(&mut ledger, "read meter read").changed.is_empty());
        assert_eq!(ledger.get_account(&row.id).unwrap().readiness, blocked);
        fs::write(dir.join("verified"), "").unwrap();
        assert_eq!(
            scan(&mut ledger, "read meter read").changed,
            std::slice::from_ref(&row)
        );
        assert!(scan(&mut ledger, "read").changed.is_empty());
        fs::remove_file(dir.join("verified")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_login_check_without_an_answer_keeps_a_ready_harness_and_an_answer_decides() {
    use std::{env, fs, path::PathBuf, process::Command};
    use vapor_providers::onboarding::EnrollmentScan;

    const CHILD: &str = "VAPOR_FIXTURE_CODEX_UNANSWERED";
    let Some(home) = env::var_os(CHILD).map(PathBuf::from) else {
        let home = env::temp_dir().join(format!(
            "vapor-codex-unanswered-{:032x}",
            rand::random::<u128>()
        ));
        let dir = home.join(".codex");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), "").unwrap();
        fs::write(dir.join("auth.json"), "{}").unwrap();
        // The helper starts in its profile. It leaves before reading when
        // `unanswered` is there, and reports a missing login for `signed-out`.
        let bin = home.join("mock-codex");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
[ -f unanswered ] && exit 0
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *'"method":"account/read","params":{"refreshToken":false}}')
        out='{"account":{"type":"chatgpt","email":"test@example.test","accountId":"seat"}}'
        [ -f signed-out ] && out='{"account":null,"requiresOpenaiAuth":true}' ;;
    *) exit 1 ;;
    esac
    echo "{\"id\":$id,\"result\":$out}"
done
"#,
            0o700,
        );
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "a_login_check_without_an_answer_keeps_a_ready_harness_and_an_answer_decides",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env(CHILD, &home)
            .env("VAPOR_CODEX_BIN", bin)
            .status()
            .unwrap();
        fs::remove_dir_all(home).unwrap();
        assert!(result.success());
        return;
    };
    let dir = home.join(".codex");
    let scan =
        |ledger: &mut PoolLedger| EnrollmentScan::new(ledger).discover(&home).apply(ledger, 0);
    let unavailable = AccountReadiness::Limited {
        reason: "Local login unavailable".into(),
        resets_at_secs: None,
    };
    let mut ledger = PoolLedger::new();
    let row = scan(&mut ledger).response.imported.pop().unwrap();
    assert_eq!(row.readiness, AccountReadiness::Ready);

    fs::write(dir.join("unanswered"), "").unwrap();
    let kept = scan(&mut ledger);
    assert!(kept.changed.is_empty());
    assert_eq!(ledger.get_account(&row.id), Some(&row));
    assert_eq!(kept.response.inventory[0].reason, None);

    // No earlier answer vouches for a harness first seen this way.
    let mut first = PoolLedger::new();
    let unseen = scan(&mut first).response.imported.pop().unwrap();
    assert_eq!(unseen.readiness, unavailable);

    // Signing out removes the credential file, which needs no helper to see.
    fs::rename(dir.join("auth.json"), dir.join("auth.away")).unwrap();
    assert_eq!(scan(&mut ledger).changed.len(), 1);
    assert_eq!(ledger.get_account(&row.id).unwrap().readiness, unavailable);
    fs::rename(dir.join("auth.away"), dir.join("auth.json")).unwrap();
    assert!(scan(&mut ledger).changed.is_empty());

    fs::remove_file(dir.join("unanswered")).unwrap();
    assert_eq!(scan(&mut ledger).changed, std::slice::from_ref(&row));
    fs::write(dir.join("signed-out"), "").unwrap();
    assert_eq!(scan(&mut ledger).changed.len(), 1);
    assert_eq!(ledger.get_account(&row.id).unwrap().readiness, unavailable);
}

#[cfg(unix)]
#[test]
fn early_recovery_clears_when_enrolled_codex_peer_lives_outside_profile_dir() {
    use std::{env, fs, path::PathBuf, process::Command};
    use vapor_providers::onboarding::{EnrollmentScan, Reconcile, defer_early_recovery};

    const CHILD: &str = "VAPOR_FIXTURE_CODEX_EXTERNAL_PEER";
    let Some(home) = env::var_os(CHILD).map(PathBuf::from) else {
        struct TempGuard(PathBuf);
        impl Drop for TempGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let guard = TempGuard(env::temp_dir().join(format!(
            "vapor-codex-external-{:032x}",
            rand::random::<u128>()
        )));
        let home = &guard.0;
        let upgraded_dir = home.join(".config/vapor/profiles/codex/codex-a");
        let peer_dir = home.join(".config/vapor/profiles/codex/codex-b");
        let external_dir = home.join(".local/state/custom/codex-ext/home");
        for dir in [&upgraded_dir, &peer_dir, &external_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        let bin = home.join("mock-codex");
        vapor_test_support::write_ready_script(
            &bin,
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"initialize"'*) out='{}' ;;
    *'"method":"account/read","params":{"refreshToken":false}}')
        # Fixture files have one line with no newline. Read again on every request.
        email=
        IFS= read -r email < "$CODEX_HOME/email" || :
        out="{\"account\":{\"type\":\"chatgpt\",\"email\":\"$email\",\"planType\":\"promax\"}}" ;;
    *'"method":"account/rateLimits/read"'*)
        seat=
        IFS= read -r seat 2>/dev/null < "$CODEX_HOME/seat" || :
        if [ -n "$seat" ]; then
            out="{\"accountId\":\"$seat\"}"
        else
            out='{"rateLimits":{}}'
        fi ;;
    *) exit 1 ;;
    esac
    echo "{\"id\":$id,\"result\":$out}"
done
"#,
            0o700,
        );
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "early_recovery_clears_when_enrolled_codex_peer_lives_outside_profile_dir",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home)
            .env(CHILD, home)
            .env("VAPOR_CODEX_BIN", bin)
            .status()
            .unwrap();
        drop(guard);
        assert!(result.success());
        return;
    };

    let upgraded_dir = home.join(".config/vapor/profiles/codex/codex-a");
    let peer_dir = home.join(".config/vapor/profiles/codex/codex-b");
    let external_dir = home.join(".local/state/custom/codex-ext/home");
    fs::write(upgraded_dir.join("email"), "upgraded@example.test").unwrap();
    fs::write(upgraded_dir.join("seat"), "seat-upgraded").unwrap();
    fs::write(peer_dir.join("email"), "peer@example.test").unwrap();
    fs::write(peer_dir.join("seat"), "seat-peer").unwrap();
    fs::write(external_dir.join("email"), "external@example.test").unwrap();
    fs::write(external_dir.join("seat"), "seat-external").unwrap();

    let make = |id: &str, dir: &std::path::Path| AccountRecord {
        id: AccountId(id.into()),
        label: id.into(),
        config_dir: Some(dir.to_string_lossy().into_owned()),
        ..local()
    };
    let upgraded = make("codex:codex-a", &upgraded_dir);
    let peer = make("codex:codex-b", &peer_dir);
    let external = make("codex:ext", &external_dir);

    // An explicitly enrolled directory is evidence for this enrollment only.
    // Removing it during a native lookup must win over an in-flight Import.
    let mut edited = PoolLedger::new();
    let mut held = external.clone();
    held.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    edited.upsert_account(held);
    let delayed = EnrollmentScan::new(&edited).discover(&home);
    edited.remove_account(&external.id, false).unwrap();
    let receipt = delayed.apply(&mut edited, 10);
    assert!(edited.get_account(&external.id).is_none());
    assert!(receipt.changed.iter().all(|row| row.id != external.id));
    assert!(
        receipt
            .native_displays
            .iter()
            .all(|d| d.id() != &external.id)
    );

    for scope in [Reconcile::Import, Reconcile::Enrolled] {
        let mut edited = PoolLedger::new();
        edited.upsert_account(external.clone());
        edited.upsert_account(peer.clone());
        edited.set_account_readiness(
            &peer.id,
            AccountReadiness::Held {
                reason: "pause".into(),
            },
        );
        edited.note_account_limit(&external.id, 7_200, 5).unwrap();
        edited.confirm_account_quota_reset(&external.id).unwrap();
        assert!(defer_early_recovery(
            &mut edited,
            &external.id,
            Some(7_200),
            10
        ));
        let saved = edited.get_account(&external.id).unwrap().clone();
        let delayed = EnrollmentScan::new(&edited).discover(&home);
        edited.remove_account(&external.id, false).unwrap();
        edited.upsert_account(saved.clone());
        delayed.reconcile(&mut edited, scope, 11, |_| true);
        assert_eq!(edited.get_account(&external.id), Some(&saved));
    }

    let mut ledger = PoolLedger::new();
    ledger.upsert_account(upgraded.clone());
    ledger.upsert_account(peer.clone());
    ledger.upsert_account(external.clone());
    ledger.note_account_limit(&peer.id, 7_200, 5).unwrap();
    ledger.note_account_limit(&external.id, 7_200, 5).unwrap();
    ledger.note_account_limit(&upgraded.id, 7_200, 5).unwrap();
    ledger.confirm_account_quota_reset(&upgraded.id).unwrap();
    assert!(defer_early_recovery(
        &mut ledger,
        &upgraded.id,
        Some(7_200),
        10
    ));

    EnrollmentScan::new(&ledger).discover(&home).reconcile(
        &mut ledger,
        Reconcile::Enrolled,
        11,
        |_| true,
    );
    assert_eq!(
        ledger.get_account(&upgraded.id).unwrap().readiness,
        AccountReadiness::Ready,
        "distinct enrolled peer outside ~/.config/vapor/profiles must still allow early recovery"
    );

    // Distinct emails still recover when the external peer omits accountId.
    fs::write(external_dir.join("seat"), "").unwrap();
    ledger.note_account_limit(&upgraded.id, 7_200, 12).unwrap();
    ledger.confirm_account_quota_reset(&upgraded.id).unwrap();
    assert!(defer_early_recovery(
        &mut ledger,
        &upgraded.id,
        Some(7_200),
        13
    ));
    EnrollmentScan::new(&ledger).discover(&home).reconcile(
        &mut ledger,
        Reconcile::Enrolled,
        14,
        |_| true,
    );
    assert_eq!(
        ledger.get_account(&upgraded.id).unwrap().readiness,
        AccountReadiness::Ready,
        "distinct email from external peer without accountId must still allow early recovery"
    );

    // A temporary failure to read the held profile cannot release its alias
    // even when the other profile has a verified payer and a fresh meter.
    let mut unreadable = PoolLedger::new();
    unreadable.upsert_account(upgraded.clone());
    let mut held_alias = external.clone();
    held_alias.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    unreadable.upsert_account(held_alias);
    unreadable
        .note_account_limit(&upgraded.id, 7_200, 12)
        .unwrap();
    unreadable
        .confirm_account_quota_reset(&upgraded.id)
        .unwrap();
    assert!(defer_early_recovery(
        &mut unreadable,
        &upgraded.id,
        Some(7_200),
        13
    ));
    fs::write(external_dir.join("seat"), "seat-upgraded").unwrap();
    fs::write(external_dir.join("email"), "").unwrap();
    EnrollmentScan::new(&unreadable).discover(&home).reconcile(
        &mut unreadable,
        Reconcile::Enrolled,
        500,
        |_| true,
    );
    assert_ne!(
        unreadable.get_account(&upgraded.id).unwrap().readiness,
        AccountReadiness::Ready
    );
    fs::write(external_dir.join("email"), "upgraded@example.test").unwrap();
    EnrollmentScan::new(&unreadable).discover(&home).reconcile(
        &mut unreadable,
        Reconcile::Enrolled,
        501,
        |_| true,
    );
    assert!(vapor_providers::onboarding::duplicate_readiness(
        &unreadable.get_account(&upgraded.id).unwrap().readiness
    ));

    // If the external peer actually shares the held seat, keep the alias out of routing.
    fs::write(external_dir.join("email"), "upgraded@example.test").unwrap();
    fs::write(external_dir.join("seat"), "seat-upgraded").unwrap();
    ledger
        .set_account_readiness(
            &external.id,
            AccountReadiness::Held {
                reason: "pause".into(),
            },
        )
        .unwrap();
    ledger.note_account_limit(&upgraded.id, 7_200, 15).unwrap();
    ledger.confirm_account_quota_reset(&upgraded.id).unwrap();
    assert!(defer_early_recovery(
        &mut ledger,
        &upgraded.id,
        Some(7_200),
        16
    ));
    EnrollmentScan::new(&ledger).discover(&home).reconcile(
        &mut ledger,
        Reconcile::Enrolled,
        17,
        |_| true,
    );
    assert!(vapor_providers::onboarding::duplicate_readiness(
        &ledger.get_account(&upgraded.id).unwrap().readiness
    ));
    // Host-pinned external enrollments discovered with host-id on disk must also apply cleanly.
    fs::create_dir_all(home.join(".config/vapor")).unwrap();
    fs::write(home.join(".config/vapor/host-id"), "host-1\n").unwrap();
    let mut host_pinned_ledger = PoolLedger::new();
    let mut host_ext = external.clone();
    host_ext.host_id = Some(vapor_proto::HostId("host-1".into()));
    host_ext.readiness = AccountReadiness::Ready;
    host_pinned_ledger.upsert_account(host_ext.clone());
    let applied = EnrollmentScan::new(&host_pinned_ledger)
        .discover(&home)
        .apply(&mut host_pinned_ledger, 18);
    assert!(
        !applied
            .response
            .inventory
            .iter()
            .any(|row| row.reason.as_deref() == Some("conflict")),
        "local host-pinned enrollment must not be treated as a host conflict during apply"
    );

    // A symlinked or duplicate-path Held enrollment pointing at the same CODEX_HOME must
    // block immediately as a duplicate seat rather than falling into uncertain.
    let symlink_dir = home.join(".local/state/custom/codex-link");
    std::os::unix::fs::symlink(&upgraded_dir, &symlink_dir).unwrap();
    let mut sym_ledger = PoolLedger::new();
    let mut sym_held = make("codex:sym-held", &symlink_dir);
    sym_held.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    let mut dup_same_path = make("codex:dup-same", &upgraded_dir);
    dup_same_path.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    sym_ledger.upsert_account(upgraded.clone());
    sym_ledger.upsert_account(sym_held);
    sym_ledger
        .note_account_limit(&upgraded.id, 7_200, 18)
        .unwrap();
    sym_ledger
        .confirm_account_quota_reset(&upgraded.id)
        .unwrap();
    assert!(defer_early_recovery(
        &mut sym_ledger,
        &upgraded.id,
        Some(7_200),
        19
    ));
    EnrollmentScan::new(&sym_ledger).discover(&home).reconcile(
        &mut sym_ledger,
        Reconcile::Enrolled,
        400,
        |_| true,
    );
    assert!(vapor_providers::onboarding::duplicate_readiness(
        &sym_ledger.get_account(&upgraded.id).unwrap().readiness
    ));

    let mut dup_ledger = PoolLedger::new();
    dup_ledger.upsert_account(upgraded.clone());
    dup_ledger.upsert_account(dup_same_path);
    dup_ledger
        .note_account_limit(&upgraded.id, 7_200, 18)
        .unwrap();
    dup_ledger
        .confirm_account_quota_reset(&upgraded.id)
        .unwrap();
    assert!(defer_early_recovery(
        &mut dup_ledger,
        &upgraded.id,
        Some(7_200),
        19
    ));
    EnrollmentScan::new(&dup_ledger).discover(&home).reconcile(
        &mut dup_ledger,
        Reconcile::Enrolled,
        400,
        |_| true,
    );
    assert!(vapor_providers::onboarding::duplicate_readiness(
        &dup_ledger.get_account(&upgraded.id).unwrap().readiness
    ));
}

#[test]
fn recheck_retries_restricted_peers_and_ignores_unavailable_unblocked_peers() {
    use vapor_providers::onboarding::{Reconcile, defer_early_recovery};

    let primary = local();
    let held_peer = profile("held");
    let unavailable_peer = AccountRecord {
        id: AccountId("codex:dead".into()),
        label: "dead".into(),
        config_dir: Some("/home/owner/.local/state/missing".into()),
        readiness: AccountReadiness::Limited {
            reason: "Local login unavailable".into(),
            resets_at_secs: None,
        },
        ..local()
    };

    // An unheld, unlimited peer whose login is already unavailable cannot block recovery.
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(primary.clone());
    ledger.upsert_account(held_peer.clone());
    ledger.upsert_account(unavailable_peer.clone());
    ledger.set_account_readiness(
        &held_peer.id,
        AccountReadiness::Held {
            reason: "pause".into(),
        },
    );
    ledger.note_account_limit(&primary.id, 7_200, 5).unwrap();
    ledger.confirm_account_quota_reset(&primary.id).unwrap();
    assert!(defer_early_recovery(
        &mut ledger,
        &primary.id,
        Some(7_200),
        10
    ));

    let mut inv = LocalAccountInventory::default();
    inv.add_native_with_login(
        primary.clone(),
        Some("a".repeat(64)),
        false,
        Some("primary@example.test".into()),
    );
    inv.add_native_with_login(
        held_peer.clone(),
        Some("b".repeat(64)),
        true,
        Some("held@example.test".into()),
    );
    inv.add_native_with_login(unavailable_peer.clone(), None, false, None);
    inv.reconcile(&mut ledger, Reconcile::Enrolled, 11, |_| true);
    assert_eq!(
        ledger.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );

    // An unreadable held peer cannot be assumed distinct on a later pass.
    let mut waiting = PoolLedger::new();
    waiting.upsert_account(primary.clone());
    waiting.upsert_account(held_peer.clone());
    waiting.set_account_readiness(
        &held_peer.id,
        AccountReadiness::Held {
            reason: "pause".into(),
        },
    );
    waiting.note_account_limit(&primary.id, 7_200, 5).unwrap();
    waiting.confirm_account_quota_reset(&primary.id).unwrap();
    assert!(defer_early_recovery(
        &mut waiting,
        &primary.id,
        Some(7_200),
        10
    ));

    let scan_missing_held = || {
        let mut inv = LocalAccountInventory::default();
        inv.add_native_with_login(
            primary.clone(),
            Some("a".repeat(64)),
            false,
            Some("primary@example.test".into()),
        );
        inv
    };
    scan_missing_held().reconcile(&mut waiting, Reconcile::Enrolled, 309, |_| true);
    assert_ne!(
        waiting.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );

    // Time alone cannot distinguish an unverified login from an unreadable held peer.
    let mut missing_key = waiting.clone();
    let mut no_payer = LocalAccountInventory::default();
    no_payer.add_native_with_login(
        primary.clone(),
        None,
        false,
        Some("primary@example.test".into()),
    );
    no_payer.reconcile(&mut missing_key, Reconcile::Enrolled, 310, |_| true);
    assert_ne!(
        missing_key.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );

    // Matching email on an unkeyed peer keeps the seat out of routing.
    let mut same_email = waiting.clone();
    let mut inv_same = LocalAccountInventory::default();
    inv_same.add_native_with_login(
        primary.clone(),
        Some("a".repeat(64)),
        false,
        Some("primary@example.test".into()),
    );
    inv_same.add_native_with_login(
        held_peer.clone(),
        None,
        true,
        Some("primary@example.test".into()),
    );
    inv_same.reconcile(&mut same_email, Reconcile::Enrolled, 310, |_| true);
    assert_ne!(
        same_email.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );

    // A held peer at the same path also prevents early recovery.
    let mut same_dir = waiting.clone();
    let mut inv_dir = LocalAccountInventory::default();
    inv_dir.add_native_with_login(
        primary.clone(),
        Some("a".repeat(64)),
        false,
        Some("primary@example.test".into()),
    );
    same_dir.remove_account(&held_peer.id, false).unwrap();
    let mut held_same_dir = profile("held-same-dir");
    held_same_dir.config_dir = Some(format!("{}/", primary.config_dir.as_deref().unwrap()));
    held_same_dir.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    same_dir.upsert_account(held_same_dir);
    inv_dir.reconcile(&mut same_dir, Reconcile::Enrolled, 310, |_| true);
    assert_ne!(
        same_dir.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );

    // A login that cannot be read can have an independent hold.
    let mut held_unavail = PoolLedger::new();
    held_unavail.upsert_account(primary.clone());
    let mut held_dead = unavailable_peer.clone();
    held_dead.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    held_unavail.upsert_account(held_dead.clone());
    held_unavail
        .note_account_limit(&primary.id, 7_200, 5)
        .unwrap();
    held_unavail
        .confirm_account_quota_reset(&primary.id)
        .unwrap();
    assert!(defer_early_recovery(
        &mut held_unavail,
        &primary.id,
        Some(7_200),
        10
    ));
    let mut inv_held_dead = LocalAccountInventory::default();
    inv_held_dead.add_native_with_login(
        primary.clone(),
        Some("a".repeat(64)),
        false,
        Some("primary@example.test".into()),
    );
    inv_held_dead.add_native_with_login(held_dead, None, false, None);
    inv_held_dead.reconcile(&mut held_unavail, Reconcile::Enrolled, 11, |_| true);
    assert_ne!(
        held_unavail.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );

    scan_missing_held().reconcile(&mut waiting, Reconcile::Enrolled, 3_600, |_| true);
    assert_ne!(
        waiting.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );
    let mut verified = scan_missing_held();
    verified.add_native_with_login(
        held_peer,
        Some("b".repeat(64)),
        true,
        Some("held@example.test".into()),
    );
    verified.reconcile(&mut waiting, Reconcile::Enrolled, 3_601, |_| true);
    assert_eq!(
        waiting.get_account(&primary.id).unwrap().readiness,
        AccountReadiness::Ready
    );
}

#[test]
fn conflicting_codex_directory_cannot_supply_identity_for_a_held_login() {
    use vapor_providers::onboarding::{Reconcile, defer_early_recovery};
    let primary = local();
    let peer = profile("held");
    let mut held = peer.clone();
    held.config_dir = Some("/home/owner/external".into());
    held.readiness = AccountReadiness::Held {
        reason: "pause".into(),
    };
    for scope in [Reconcile::Import, Reconcile::Enrolled] {
        let mut ledger = PoolLedger::new();
        ledger.upsert_account(primary.clone());
        ledger.upsert_account(held.clone());
        ledger.note_account_limit(&primary.id, 7_200, 5).unwrap();
        ledger.confirm_account_quota_reset(&primary.id).unwrap();
        assert!(defer_early_recovery(
            &mut ledger,
            &primary.id,
            Some(7_200),
            10
        ));
        let mut inventory = LocalAccountInventory::default();
        inventory.add_native_with_login(
            primary.clone(),
            Some("a".repeat(64)),
            false,
            Some("one@example.test".into()),
        );
        inventory.add_native_with_login(
            peer.clone(),
            Some("b".repeat(64)),
            true,
            Some("two@example.test".into()),
        );
        let result = inventory.reconcile(&mut ledger, scope, 11, |_| true);
        assert!(
            result
                .response
                .inventory
                .iter()
                .any(|r| r.reason.as_deref() == Some("conflict"))
        );
        assert_ne!(
            ledger.get_account(&primary.id).unwrap().readiness,
            AccountReadiness::Ready
        );
        assert_eq!(ledger.get_account(&peer.id), Some(&held));
    }
}

#[test]
fn agy_local_import_matches_legacy_antigravity_local_without_duplicating() {
    let legacy = AccountRecord {
        id: AccountId("antigravity:local".into()),
        label: "Antigravity (local)".into(),
        provider: ProviderKind::Antigravity,
        host_id: None,
        pinned_host: Some(vapor_proto::HostId("local".into())),
        config_dir: None,
        supports_images: false,
        ..local()
    };
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(legacy.clone());

    let discovered = AccountRecord {
        id: AccountId("agy:local".into()),
        ..legacy.clone()
    };
    let mut inventory = LocalAccountInventory::default();
    inventory.add_native(discovered, None, false);
    let result = inventory.reconcile(
        &mut ledger,
        vapor_providers::onboarding::Reconcile::Import,
        10,
        |_| true,
    );
    assert_eq!(ledger.accounts().count(), 1);
    assert_eq!(ledger.get_account(&legacy.id), Some(&legacy));
    assert!(result.response.imported.is_empty());
}

#[test]
fn a_second_automatic_slot_gets_its_own_profile_and_waits_for_activation() {
    use vapor_proto::{ExclusiveSlotMeta, ExclusiveSlotState};
    let mut ledger = PoolLedger::new();
    let mut account = AccountRecord {
        id: AccountId("agy:dev-example".into()),
        provider: ProviderKind::Antigravity,
        config_dir: None,
        ..local()
    };
    ExclusiveSlotMeta {
        state: ExclusiveSlotState::Active,
        browser_profile: None,
        email: Some("dev@example.org".into()),
        last_active_at_secs: None,
        last_switch_error: None,
    }
    .apply_to_record(&mut account);
    let mut second = account.clone();
    let installation = vapor_proto::HostId("this-installation".into());
    second.pinned_host = Some(installation.clone());
    vapor_providers::onboarding::prepare_add(&mut ledger, &mut account, None, None, None).unwrap();
    ledger.upsert_account(account.clone());
    vapor_providers::onboarding::prepare_add(
        &mut ledger,
        &mut second,
        Some(&installation),
        None,
        None,
    )
    .unwrap();
    assert_eq!(second.id.0, "agy:dev-example-2");
    let slot = ExclusiveSlotMeta::from_record(&second).unwrap();
    assert_eq!(slot.state, ExclusiveSlotState::Parked);
    assert_eq!(slot.browser_profile, Some(second.id.0));
    assert_eq!(ledger.get_account(&account.id), Some(&account));
}

#[test]
fn adding_a_parked_slot_preserves_the_single_local_legacy_owner() {
    use vapor_proto::{ExclusiveSlotMeta, ExclusiveSlotState};
    let installation = vapor_proto::HostId("this-installation".into());
    for id in ["antigravity:local", "agy:local"] {
        let mut ledger = PoolLedger::new();
        let legacy = AccountRecord {
            id: AccountId(id.into()),
            label: "Antigravity (local)".into(),
            provider: ProviderKind::Antigravity,
            config_dir: None,
            ..local()
        };
        ledger.upsert_account(legacy.clone());
        let mut named = AccountRecord {
            id: AccountId("agy:dev-example".into()),
            label: "Second".into(),
            pinned_host: Some(installation.clone()),
            ..legacy.clone()
        };
        ExclusiveSlotMeta {
            state: ExclusiveSlotState::Active,
            browser_profile: None,
            email: Some("dev@example.org".into()),
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut named);
        vapor_providers::onboarding::prepare_add(
            &mut ledger,
            &mut named,
            Some(&installation),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            ExclusiveSlotMeta::from_record(&named).unwrap().state,
            ExclusiveSlotState::Parked
        );
        ledger.upsert_account(named);
        let owner = vapor_providers::antigravity::native_owner(ledger.accounts()).unwrap();
        assert_eq!(owner.id, legacy.id);
        assert_eq!(owner.label, legacy.label);
        assert_eq!(owner.readiness, legacy.readiness);
    }
}
