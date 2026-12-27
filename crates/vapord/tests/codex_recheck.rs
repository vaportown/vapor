// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[cfg(unix)]
#[test]
fn probe_recovers_upgraded_codex_harness_with_external_peer_and_retries_stuck_recheck() {
    use std::{env, fs, path::PathBuf, process::Command};
    use vapor_core::PoolLedger;
    use vapor_core::contracts::RoutingPolicy;
    use vapor_core::lease::provider_readiness;
    use vapor_proto::{
        AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, BasisPoints, HostId,
        ModelTier, PoolSnapshot, ProviderKind, QuotaWindow, SessionId, UsageSnapshot,
    };
    use vapord::state::DaemonState;

    const CHILD: &str = "VAPOR_FIXTURE_DAEMON_RECHECK";
    let Some(home) = env::var_os(CHILD).map(PathBuf::from) else {
        let tempdir = tempfile::Builder::new()
            .prefix("vapor-daemon-recheck-")
            .tempdir()
            .unwrap();
        let home = tempdir.path().to_path_buf();
        for rel in [
            ".codex",
            ".config/vapor/profiles/claude/other",
            ".config/vapor/profiles/codex/codex-5",
            ".config/vapor/profiles/codex/codex-5-2",
            ".local/state/custom/codex-ext/home",
        ] {
            fs::create_dir_all(home.join(rel)).unwrap();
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
        IFS= read -r out < "$CODEX_HOME/account.json" || exit 1 ;;
    *'"method":"account/rateLimits/read"'*)
        echo read >> "$CODEX_HOME/reads"
        if [ -f "$CODEX_HOME/claimed" ] && [ -f "$CODEX_HOME/limits-after.json" ]; then
            IFS= read -r out < "$CODEX_HOME/limits-after.json" || exit 1
        else
            IFS= read -r out < "$CODEX_HOME/limits.json" || exit 1
        fi ;;
    *'"method":"account/rateLimitResetCredit/consume"'*)
        : > "$CODEX_HOME/claimed"
        out='{"outcome":"reset"}' ;;
    *) exit 1 ;;
    esac
    printf '{"id":%s,"result":%s}\n' "$id" "$out"
done
"#,
            0o700,
        );
        let claude = home.join("mock-claude");
        vapor_test_support::write_ready_script(
            &claude,
            r#"#!/bin/sh
: > "$HOME/claude-status-read"
echo '{"loggedIn":false}'
"#,
            0o700,
        );
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "probe_recovers_upgraded_codex_harness_with_external_peer_and_retries_stuck_recheck",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env(CHILD, &home)
            .env("VAPOR_CODEX_BIN", bin)
            .env("VAPOR_AGY_BIN", "/nonexistent/agy")
            .env("VAPOR_CLAUDE_BIN", claude)
            .status()
            .unwrap();
        drop(tempdir);
        assert!(result.success());
        return;
    };

    let now = DaemonState::now_secs();
    let default_dir = home.join(".codex");
    let codex_5_dir = home.join(".config/vapor/profiles/codex/codex-5");
    let codex_5_2_dir = home.join(".config/vapor/profiles/codex/codex-5-2");
    let ext_dir = home.join(".local/state/custom/codex-ext/home");

    let write_spec =
        |dir: &PathBuf, email: &str, seat: &str, used: u64, resets_at: u64, allowed: bool| {
            let account = serde_json::json!({
                "account": {
                    "type": "chatgpt",
                    "email": email,
                    "planType": "promax",
                    "workspaceName": null
                }
            });
            let limits = serde_json::json!({
                "accountId": seat,
                "ordinaryUsageAllowed": allowed,
                "rateLimits": {
                    "planType": "promax",
                    "primary": {
                        "usedPercent": used,
                        "windowDurationMins": 10080,
                        "resetsAt": resets_at
                    }
                }
            });
            // One line per reply lets the helper read it without another process.
            fs::write(dir.join("account.json"), format!("{account}\n")).unwrap();
            fs::write(dir.join("limits.json"), format!("{limits}\n")).unwrap();
        };

    fs::write(default_dir.join("config.toml"), "").unwrap();
    write_spec(
        &default_dir,
        "default@example.test",
        "seat-default",
        97,
        now + 450_000,
        true,
    );
    write_spec(
        &codex_5_dir,
        "peer5@example.test",
        "seat-5",
        100,
        now + 400_000,
        false,
    );
    write_spec(
        &codex_5_2_dir,
        "upgraded@example.test",
        "seat-5-2",
        0,
        now + 604_800,
        true,
    );
    write_spec(
        &ext_dir,
        "ext@example.test",
        "seat-ext",
        100,
        now + 420_000,
        false,
    );

    let make_row =
        |id: &str, dir: &PathBuf, readiness: AccountReadiness, used_bps: u16, resets_at: u64| {
            AccountRecord {
                facets: Default::default(),
                id: AccountId(id.into()),
                label: id.into(),
                provider: ProviderKind::Codex,
                host_id: None,
                pinned_host: None,
                config_dir: Some(dir.to_string_lossy().into_owned()),
                readiness,
                usage: Some(UsageSnapshot {
                    observed_at_secs: now.saturating_sub(60),
                    five_hour: None,
                    weekly: Some(QuotaWindow {
                        used: BasisPoints(used_bps),
                        resets_at_secs: Some(resets_at),
                        window_secs: 604_800,
                    }),
                    groups: Vec::new(),
                    earned_reset_available: false,
                }),
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            }
        };

    // Case 1: Upgrade resets codex-5-2 early while codex:ext lives outside ~/.config/vapor/profiles.
    let state_path = home.join(".config/vapor/pool.json");
    let mut seed = PoolLedger::new();
    seed.upsert_account(make_row(
        "codex:default",
        &default_dir,
        AccountReadiness::Ready,
        9_700,
        now + 450_000,
    ));
    seed.upsert_account(make_row(
        "codex:codex-5",
        &codex_5_dir,
        AccountReadiness::Ready,
        10_000,
        now + 400_000,
    ));
    seed.note_account_limit(&AccountId("codex:codex-5".into()), now + 400_000, now - 60)
        .unwrap();
    seed.upsert_account(make_row(
        "codex:codex-5-2",
        &codex_5_2_dir,
        AccountReadiness::Ready,
        10_000,
        now + 500_000,
    ));
    seed.note_account_limit(
        &AccountId("codex:codex-5-2".into()),
        now + 500_000,
        now - 60,
    )
    .unwrap();
    seed.upsert_account(make_row(
        "codex:ext",
        &ext_dir,
        AccountReadiness::Ready,
        10_000,
        now + 420_000,
    ));
    seed.note_account_limit(&AccountId("codex:ext".into()), now + 420_000, now - 60)
        .unwrap();
    let initial = serde_json::to_vec(&seed.snapshot(now)).unwrap();
    fs::write(&state_path, &initial).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // The wrapper still holds the original lease. Only Claude appears
        // ready, but another Codex profile has already regained capacity.
        let rotation_path = home.join(".config/vapor/rotation.json");
        fs::write(&rotation_path, &initial).unwrap();
        let rotating = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(rotation_path),
            None,
            HostId("local".into()),
        )
        .unwrap()
        .with_home_dir(home.clone());
        let other_dir = home.join(".config/vapor/profiles/claude/other");
        let mut other = make_row(
            "claude:other",
            &other_dir,
            AccountReadiness::Ready,
            10,
            now + 600,
        );
        other.provider = ProviderKind::Claude;
        rotating
            .ledger()
            .write()
            .await
            .upsert_account(other.clone());
        let mut request = AcquireLeaseRequest {
            session_id: SessionId("rotating".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 300,
        };
        let source = rotating
            .acquire_lease(request.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(source.account_id.0, "codex:default");
        assert!(!codex_5_2_dir.join("reads").exists());
        rotating
            .ledger()
            .write()
            .await
            .note_account_limit(&source.account_id, now + 450_000, now)
            .unwrap();
        request.exclude_accounts.push(source.account_id);
        // The rotation clock stays put during the blocking client probes.
        // The rotation_probe tests advance it to exercise the timeout.
        tokio::time::pause();
        let next = rotating.acquire_lease(request).await.unwrap().unwrap();
        tokio::time::resume();
        assert_eq!(next.account_id.0, "codex:codex-5-2");
        assert!(!home.join("claude-status-read").exists());
        let pool = rotating.ledger().read().await;
        let retained = pool.get_account(&other.id).unwrap();
        assert_eq!(retained.readiness, other.readiness);
        assert_eq!(retained.usage, other.usage);
        drop(pool);
        assert!(codex_5_2_dir.join("reads").exists());
        assert!(!codex_5_2_dir.join("claimed").exists());
        assert_eq!(rotating.snapshot().await.leases.len(), 2);
        rotating.ledger().read().await.verify_invariants().unwrap();

        let state = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(state_path.clone()),
            None,
            HostId("local".into()),
        )
        .unwrap()
        .with_home_dir(home.clone());

        let snap = state.probe_local_usage_with_home(&home).await.unwrap();
        assert!(home.join("claude-status-read").exists());
        fs::rename(other_dir, home.join("claude-tested")).unwrap();
        let upgraded = snap
            .accounts
            .iter()
            .find(|a| a.id.0 == "codex:codex-5-2")
            .unwrap();
        assert_eq!(
            upgraded.readiness,
            AccountReadiness::Ready,
            "upgraded Codex harness must return to Ready on the same probe pass"
        );

        // Case 2: Harnesses already stuck in "Checking local login" (both directly and beneath
        // temporary_readiness) must recover automatically on a subsequent probe pass.
        let mut stuck_seed = PoolLedger::new();
        stuck_seed.upsert_account(make_row(
            "codex:default",
            &default_dir,
            AccountReadiness::Ready,
            9_700,
            now + 450_000,
        ));
        let stuck_5 = make_row(
            "codex:codex-5",
            &codex_5_dir,
            AccountReadiness::Ready,
            10_000,
            now + 400_000,
        );
        stuck_seed.upsert_account(stuck_5);
        stuck_seed
            .note_account_limit(&AccountId("codex:codex-5".into()), now + 400_000, now - 60)
            .unwrap();
        stuck_seed
            .observe_account_readiness(
                &AccountId("codex:codex-5".into()),
                AccountReadiness::Limited {
                    resets_at_secs: None,
                    reason: "Checking local login".into(),
                },
            )
            .unwrap();
        stuck_seed.upsert_account(make_row(
            "codex:codex-5-2",
            &codex_5_2_dir,
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: "Checking local login".into(),
            },
            0,
            now + 604_800,
        ));
        stuck_seed.upsert_account(make_row(
            "codex:ext",
            &ext_dir,
            AccountReadiness::Ready,
            10_000,
            now + 420_000,
        ));
        stuck_seed
            .note_account_limit(&AccountId("codex:ext".into()), now + 420_000, now - 60)
            .unwrap();

        let stuck_path = home.join(".config/vapor/pool-stuck.json");
        let snap_stuck: PoolSnapshot = stuck_seed.snapshot(now);
        fs::write(&stuck_path, serde_json::to_vec(&snap_stuck).unwrap()).unwrap();

        let state2 = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(stuck_path.clone()),
            None,
            HostId("local".into()),
        )
        .unwrap()
        .with_home_dir(home.clone());
        {
            let ledger = state2.ledger().read().await;
            let pre_5 = ledger
                .get_account(&AccountId("codex:codex-5".into()))
                .unwrap();
            assert_eq!(
                provider_readiness(pre_5).as_ref(),
                &AccountReadiness::Limited {
                    resets_at_secs: None,
                    reason: "Checking local login".into(),
                }
            );
        }
        let after = state2.probe_local_usage_with_home(&home).await.unwrap();
        let row_5_2 = after
            .accounts
            .iter()
            .find(|a| a.id.0 == "codex:codex-5-2")
            .unwrap();
        assert_eq!(row_5_2.readiness, AccountReadiness::Ready);
        let persisted: PoolSnapshot =
            serde_json::from_slice(&fs::read(&stuck_path).unwrap()).unwrap();
        let persisted_5 = persisted
            .accounts
            .iter()
            .find(|a| a.id.0 == "codex:codex-5")
            .unwrap();
        assert_eq!(
            provider_readiness(persisted_5).as_ref(),
            &AccountReadiness::Ready,
            "recheck trapped beneath temporary_readiness must recover in persisted pool.json"
        );
        assert!(
            matches!(
                persisted_5.readiness,
                AccountReadiness::Limited {
                    resets_at_secs: Some(_),
                    ..
                }
            ),
            "underlying quota limit on codex-5 must remain in effect"
        );

        // Case 3: A transient peer failure on pass 1 defers into "Checking local login", and
        // pass 2 retries the seat comparison automatically without requiring a fresh quota change.
        let mut retry_seed = PoolLedger::new();
        retry_seed.upsert_account(make_row(
            "codex:default",
            &default_dir,
            AccountReadiness::Ready,
            9_700,
            now + 450_000,
        ));
        retry_seed.upsert_account(make_row(
            "codex:codex-5",
            &codex_5_dir,
            AccountReadiness::Ready,
            10_000,
            now + 400_000,
        ));
        retry_seed
            .note_account_limit(&AccountId("codex:codex-5".into()), now + 400_000, now - 60)
            .unwrap();
        retry_seed.upsert_account(make_row(
            "codex:codex-5-2",
            &codex_5_2_dir,
            AccountReadiness::Ready,
            10_000,
            now + 500_000,
        ));
        retry_seed
            .note_account_limit(
                &AccountId("codex:codex-5-2".into()),
                now + 500_000,
                now - 60,
            )
            .unwrap();
        retry_seed.upsert_account(make_row(
            "codex:ext",
            &ext_dir,
            AccountReadiness::Held {
                reason: "pause".into(),
            },
            10_000,
            now + 420_000,
        ));
        let retry_path = home.join(".config/vapor/pool-retry.json");
        fs::write(
            &retry_path,
            serde_json::to_vec(&retry_seed.snapshot(now)).unwrap(),
        )
        .unwrap();

        fs::rename(
            ext_dir.join("account.json"),
            ext_dir.join("account.json.bak"),
        )
        .unwrap();
        let state3 = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(retry_path),
            None,
            HostId("local".into()),
        )
        .unwrap()
        .with_home_dir(home.clone());
        let pass1 = state3.probe_local_usage_with_home(&home).await.unwrap();
        let row_pass1 = pass1
            .accounts
            .iter()
            .find(|a| a.id.0 == "codex:codex-5-2")
            .unwrap();
        assert_eq!(
            row_pass1.readiness,
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: "Checking local login".into(),
            }
        );

        fs::rename(
            ext_dir.join("account.json.bak"),
            ext_dir.join("account.json"),
        )
        .unwrap();
        let pass2 = state3.probe_local_usage_with_home(&home).await.unwrap();
        let row_pass2 = pass2
            .accounts
            .iter()
            .find(|a| a.id.0 == "codex:codex-5-2")
            .unwrap();
        assert_eq!(
            row_pass2.readiness,
            AccountReadiness::Ready,
            "second probe pass must retry seat comparison and recover Ready"
        );

        // Case 4: claim_reset -> finish_codex_reset reconciles via effective_home_dir against
        // external peers and returns the harness to Ready.
        let limits_before = serde_json::json!({
            "accountId": "seat-5-2",
            "ordinaryUsageAllowed": false,
            "rateLimitReachedType": "rate_limit_reached",
            "rateLimits": {
                "planType": "promax",
                "primary": {
                    "usedPercent": 100,
                    "windowDurationMins": 10080,
                    "resetsAt": now + 500_000
                }
            },
            "rateLimitResetCredits": {
                "credits": [{
                    "creditId": "credit-1",
                    "status": "available",
                    "resetType": "codexRateLimits",
                    "expiresAt": now + 86_400
                }]
            }
        });
        let limits_after = serde_json::json!({
            "accountId": "seat-5-2",
            "ordinaryUsageAllowed": true,
            "rateLimits": {
                "planType": "promax",
                "primary": {
                    "usedPercent": 0,
                    "windowDurationMins": 10080,
                    "resetsAt": now + 604_800
                }
            }
        });
        fs::write(
            codex_5_2_dir.join("limits.json"),
            format!("{limits_before}\n"),
        )
        .unwrap();
        fs::write(
            codex_5_2_dir.join("limits-after.json"),
            format!("{limits_after}\n"),
        )
        .unwrap();
        let mut reset_seed = PoolLedger::new();
        reset_seed.upsert_account(make_row(
            "codex:default",
            &default_dir,
            AccountReadiness::Ready,
            9_700,
            now + 450_000,
        ));
        reset_seed.upsert_account(make_row(
            "codex:codex-5",
            &codex_5_dir,
            AccountReadiness::Ready,
            10_000,
            now + 400_000,
        ));
        reset_seed
            .note_account_limit(&AccountId("codex:codex-5".into()), now + 400_000, now - 60)
            .unwrap();
        reset_seed.upsert_account(make_row(
            "codex:codex-5-2",
            &codex_5_2_dir,
            AccountReadiness::Ready,
            10_000,
            now + 500_000,
        ));
        reset_seed
            .note_account_limit(
                &AccountId("codex:codex-5-2".into()),
                now + 500_000,
                now - 60,
            )
            .unwrap();
        reset_seed.upsert_account(make_row(
            "codex:ext",
            &ext_dir,
            AccountReadiness::Ready,
            10_000,
            now + 420_000,
        ));
        reset_seed
            .note_account_limit(&AccountId("codex:ext".into()), now + 420_000, now - 60)
            .unwrap();

        let reset_path = home.join(".config/vapor/pool-reset.json");
        fs::write(
            &reset_path,
            serde_json::to_vec(&reset_seed.snapshot(now)).unwrap(),
        )
        .unwrap();
        let state4 = DaemonState::load_for_host(
            RoutingPolicy::default(),
            Some(reset_path),
            None,
            HostId("local".into()),
        )
        .unwrap()
        .with_home_dir(home.clone());
        let claim = state4
            .claim_reset(
                &AccountId("codex:codex-5-2".into()),
                vapor_providers::codex_rpc::ClaimRequester::Person,
            )
            .await
            .unwrap();
        assert_eq!(claim.status, vapor_proto::ClaimResetStatus::Restored);
        let after_claim = state4
            .ledger()
            .read()
            .await
            .get_account(&AccountId("codex:codex-5-2".into()))
            .unwrap()
            .clone();
        assert_eq!(
            after_claim.readiness,
            AccountReadiness::Ready,
            "claim_reset must reconcile via effective_home_dir and return Ready"
        );
    });
}
