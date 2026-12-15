// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
        vapor_test_support::write_executable(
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
