// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Differential property-based parity suite between `vapor-core` (`ranking.rs`
//! and `lease.rs`) and the compiled Lean 4 reference oracle (`vapor-proofs-oracle`).
//!
//! When `VAPOR_LEAN_ORACLE` is set (as in `bash proofs/check.sh` and the
//! `formal-lean` CI job), missing or failing oracle binaries fail the suite
//! unconditionally. When unset, `cargo test --workspace` exercises wire
//! formatting without spawning stale or cross-architecture binaries.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use proptest::prelude::*;
use vapor_core::contracts::RoutingPolicy;
use vapor_core::lease::PoolLedger;
use vapor_core::ranking::{QuotaBucket, RankKey, rank_accounts, rank_key};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, BasisPoints, HostId,
    LeaseToken, ModelTier, ProviderKind, QuotaWindow, SessionId, UsageSnapshot,
};

struct OracleClient {
    _child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl OracleClient {
    fn spawn(path: &Path) -> Self {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|err| {
                panic!("failed to spawn Lean oracle at {}: {err}", path.display())
            });
        let stdin = BufWriter::new(child.stdin.take().expect("child stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("child stdout"));
        Self {
            _child: child,
            stdin,
            stdout,
        }
    }

    fn request(&mut self, line: &str) -> String {
        writeln!(self.stdin, "{line}").expect("write command to Lean oracle");
        self.stdin.flush().expect("flush Lean oracle stdin");
        let mut reply = String::new();
        let read = self
            .stdout
            .read_line(&mut reply)
            .expect("read reply from Lean oracle");
        assert!(
            read > 0,
            "Lean oracle closed stdout unexpectedly on command: {line}"
        );
        while reply.ends_with(['\n', '\r']) {
            reply.pop();
        }
        reply
    }
}

fn resolve_oracle_path() -> Option<PathBuf> {
    let raw = std::env::var_os("VAPOR_LEAN_ORACLE")?;
    let path = PathBuf::from(raw);
    assert!(
        path.is_file(),
        "VAPOR_LEAN_ORACLE points to missing file: {}",
        path.display()
    );
    Some(path)
}

fn shared_oracle() -> Option<&'static Mutex<OracleClient>> {
    static CLIENT: OnceLock<Option<Mutex<OracleClient>>> = OnceLock::new();
    CLIENT
        .get_or_init(|| resolve_oracle_path().map(|p| Mutex::new(OracleClient::spawn(&p))))
        .as_ref()
}

fn encode_bool(b: bool) -> &'static str {
    if b { "1" } else { "0" }
}

fn encode_provider(p: ProviderKind) -> &'static str {
    match p {
        ProviderKind::Claude => "claude",
        ProviderKind::Codex => "codex",
        ProviderKind::Antigravity => "agy",
    }
}

fn encode_tier(t: ModelTier) -> &'static str {
    match t {
        ModelTier::Frontier => "frontier",
        ModelTier::Standard => "standard",
        ModelTier::Hydrogen => "hydrogen",
    }
}

fn encode_bucket(b: QuotaBucket) -> &'static str {
    match b {
        QuotaBucket::Spare => "Spare",
        QuotaBucket::Unknown => "Unknown",
        QuotaBucket::Even => "Even",
        QuotaBucket::Short => "Short",
    }
}

fn encode_window(w: Option<&QuotaWindow>) -> String {
    match w {
        None => "-".to_string(),
        Some(win) => {
            let reset = win
                .resets_at_secs
                .map_or_else(|| "-".to_string(), |r| r.to_string());
            format!("{},{},{}", win.used.0, win.window_secs, reset)
        }
    }
}

fn format_rank_key_cmd(acc: &AccountRecord, now_secs: u64) -> String {
    let five = acc.usage.as_ref().and_then(|u| u.five_hour.as_ref());
    let week = acc.usage.as_ref().and_then(|u| u.weekly.as_ref());
    format!(
        "RANK_KEY\t{}\t{}\t{}\t{}\t{}",
        now_secs,
        acc.active_sessions,
        acc.id.0,
        encode_window(five),
        encode_window(week),
    )
}

fn expected_rank_key_reply(rk: &RankKey) -> String {
    format!(
        "OK\tRANK_KEY\t{}\t{}\t{}\t{}\t{}\t{}",
        encode_bool(rk.demoted_5h),
        encode_bucket(rk.bucket),
        rk.spare_score.0,
        rk.active_sessions,
        rk.remaining_bps.0,
        rk.account_id.0,
    )
}

fn format_upsert_cmd(acc: &AccountRecord) -> String {
    let ready = acc.readiness == AccountReadiness::Ready;
    let pinned = acc.pinned_host.as_ref().map_or("-", |h| h.0.as_str());
    let observed = acc.usage.as_ref().map_or(0, |u| u.observed_at_secs);
    let five = acc.usage.as_ref().and_then(|u| u.five_hour.as_ref());
    let week = acc.usage.as_ref().and_then(|u| u.weekly.as_ref());
    format!(
        "UPSERT\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        acc.id.0,
        encode_provider(acc.provider),
        encode_bool(ready),
        pinned,
        encode_bool(acc.supports_images),
        observed,
        encode_window(five),
        encode_window(week),
    )
}

fn format_acquire_cmd(now_secs: u64, req: &AcquireLeaseRequest, policy: &RoutingPolicy) -> String {
    let excl = if req.exclude_accounts.is_empty() {
        "-".to_string()
    } else {
        req.exclude_accounts
            .iter()
            .map(|a| a.0.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "ACQUIRE\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        now_secs,
        req.session_id.0,
        req.host_id.0,
        encode_provider(req.provider),
        encode_tier(req.tier),
        req.ttl_secs,
        encode_bool(req.has_queued_images),
        excl,
        encode_bool(req.allow_model_fallback),
        encode_bool(req.allow_cross_provider),
        encode_bool(policy.allow_model_fallback),
        encode_bool(policy.allow_cross_provider),
        policy.frontier_sessions_per_account,
    )
}

// Proptest strategies covering boundary basis points (0, 7999, 8000, 8999, 9000, 10000),
// zero-length windows, missing resets, and multi-provider routing policies.

fn bps_strategy() -> impl Strategy<Value = BasisPoints> {
    prop_oneof![
        Just(BasisPoints(0)),
        Just(BasisPoints(5_000)),
        Just(BasisPoints(7_999)),
        Just(BasisPoints(8_000)),
        Just(BasisPoints(8_999)),
        Just(BasisPoints(9_000)),
        Just(BasisPoints(10_000)),
        (0u16..=10_000u16).prop_map(BasisPoints),
    ]
}

fn window_strategy() -> impl Strategy<Value = QuotaWindow> {
    (
        bps_strategy(),
        prop::option::of(0u64..=2_000_000u64),
        prop_oneof![
            Just(0u64),
            Just(18_000u64),
            Just(604_800u64),
            1u64..=1_000_000u64,
        ],
    )
        .prop_map(|(used, resets_at_secs, window_secs)| QuotaWindow {
            used,
            resets_at_secs,
            window_secs,
        })
}

fn provider_strategy() -> impl Strategy<Value = ProviderKind> {
    prop_oneof![
        Just(ProviderKind::Claude),
        Just(ProviderKind::Codex),
        Just(ProviderKind::Antigravity),
    ]
}

fn tier_strategy() -> impl Strategy<Value = ModelTier> {
    prop_oneof![
        Just(ModelTier::Frontier),
        Just(ModelTier::Standard),
        Just(ModelTier::Hydrogen),
    ]
}

fn account_id_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("acc-a".to_string()),
        Just("acc-b".to_string()),
        Just("acc-c".to_string()),
        Just("acc-d".to_string()),
        Just("acc-e".to_string()),
        Just("acc-f".to_string()),
    ]
}

fn host_id_strategy() -> impl Strategy<Value = String> {
    prop_oneof![Just("host-1".to_string()), Just("host-2".to_string())]
}

fn account_record_strategy() -> impl Strategy<Value = AccountRecord> {
    (
        account_id_strategy(),
        provider_strategy(),
        any::<bool>(),
        prop::option::of(host_id_strategy()),
        any::<bool>(),
        0u32..=6u32,
        prop::option::of((
            0u64..=1_500_000u64,
            prop::option::of(window_strategy()),
            prop::option::of(window_strategy()),
        )),
    )
        .prop_map(
            |(id, provider, ready, pinned, supports_images, active_sessions, usage_opt)| {
                let readiness = if ready {
                    AccountReadiness::Ready
                } else {
                    AccountReadiness::Held {
                        reason: "operator hold".to_string(),
                    }
                };
                let usage = usage_opt.map(|(observed_at_secs, five_hour, weekly)| UsageSnapshot {
                    observed_at_secs,
                    five_hour,
                    weekly,
                    groups: Vec::new(),
                    earned_reset_available: false,
                });
                AccountRecord {
                    facets: Default::default(),
                    id: AccountId(id.clone()),
                    label: id,
                    provider,
                    host_id: None,
                    pinned_host: pinned.map(HostId),
                    config_dir: None,
                    readiness,
                    usage,
                    active_sessions,
                    active_frontier_sessions: 0,
                    supports_images,
                }
            },
        )
}

#[derive(Debug, Clone)]
enum LedgerOp {
    Upsert(Box<AccountRecord>),
    RankPool {
        now_secs: u64,
    },
    Acquire {
        now_secs: u64,
        session_num: u16,
        host_id: String,
        provider: ProviderKind,
        tier: ModelTier,
        ttl_secs: u64,
        has_queued_images: bool,
        exclude: Vec<String>,
        req_allow_model_fallback: bool,
        req_allow_cross_provider: bool,
        pol_allow_model_fallback: bool,
        pol_allow_cross_provider: bool,
        frontier_per_account: u32,
    },
    Renew {
        token: u64,
        now_secs: u64,
        ttl_secs: u64,
    },
    Release {
        token: u64,
    },
    ExpireStale {
        now_secs: u64,
    },
}

fn ledger_op_strategy() -> impl Strategy<Value = LedgerOp> {
    prop_oneof![
        3 => account_record_strategy().prop_map(|a| LedgerOp::Upsert(Box::new(a))),
        2 => (0u64..=2_000_000u64).prop_map(|now_secs| LedgerOp::RankPool { now_secs }),
        5 => (
            (
                0u64..=2_000_000u64,
                0u16..=500u16,
                host_id_strategy(),
                provider_strategy(),
                tier_strategy(),
                0u64..=50_000u64,
                any::<bool>(),
            ),
            (
                prop::collection::vec(account_id_strategy(), 0..=2),
                any::<bool>(),
                any::<bool>(),
                any::<bool>(),
                any::<bool>(),
                0u32..=3u32,
            ),
        )
            .prop_map(
                |(
                    (now_secs, session_num, host_id, provider, tier, ttl_secs, has_queued_images),
                    (
                        exclude,
                        req_allow_model_fallback,
                        req_allow_cross_provider,
                        pol_allow_model_fallback,
                        pol_allow_cross_provider,
                        frontier_per_account,
                    ),
                )| LedgerOp::Acquire {
                    now_secs,
                    session_num,
                    host_id,
                    provider,
                    tier,
                    ttl_secs,
                    has_queued_images,
                    exclude,
                    req_allow_model_fallback,
                    req_allow_cross_provider,
                    pol_allow_model_fallback,
                    pol_allow_cross_provider,
                    frontier_per_account,
                },
            ),
        2 => (1u64..=16u64, 0u64..=2_000_000u64, 1u64..=50_000u64)
            .prop_map(|(token, now_secs, ttl_secs)| LedgerOp::Renew {
                token,
                now_secs,
                ttl_secs,
            }),
        2 => (1u64..=16u64).prop_map(|token| LedgerOp::Release { token }),
        2 => (0u64..=2_100_000u64).prop_map(|now_secs| LedgerOp::ExpireStale { now_secs }),
    ]
}

#[test]
fn wire_formatting_covers_all_rank_buckets_and_commands() {
    let mut acc = AccountRecord {
        facets: Default::default(),
        id: AccountId("acc-a".into()),
        label: "acc-a".into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: Some(HostId("host-1".into())),
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: 900,
            five_hour: Some(QuotaWindow {
                used: BasisPoints(9_000),
                resets_at_secs: Some(2_000),
                window_secs: 18_000,
            }),
            weekly: Some(QuotaWindow {
                used: BasisPoints(2_000),
                resets_at_secs: Some(2_000),
                window_secs: 2_000,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    };
    let rk = rank_key(&acc, 1_000);
    assert!(rk.demoted_5h);
    assert_eq!(rk.bucket, QuotaBucket::Spare);
    let cmd = format_rank_key_cmd(&acc, 1_000);
    assert!(cmd.starts_with("RANK_KEY\t1000\t0\tacc-a\t"));
    let expected = expected_rank_key_reply(&rk);
    assert!(expected.starts_with("OK\tRANK_KEY\t1\tSpare\t"));

    acc.usage = None;
    let upsert = format_upsert_cmd(&acc);
    assert_eq!(upsert, "UPSERT\tacc-a\tclaude\t1\thost-1\t1\t0\t-\t-");
}

#[test]
fn oracle_catches_planted_rust_disagreements() {
    let Some(oracle_mutex) = shared_oracle() else {
        return;
    };
    let mut oracle = oracle_mutex.lock().expect("oracle mutex");
    assert_eq!(oracle.request("RESET"), "OK\tRESET");

    // 1. Unknown command returns ERR without breaking the persistent loop.
    assert_eq!(oracle.request("BOGUS_CMD"), "ERR\tUNKNOWN_COMMAND");

    // 2. Truncating (`Int.tdiv` / Rust `/`) vs Euclidean (`div_euclid`) integer division
    //    on a negative `Short` deficit score: verify the Lean oracle matches Rust `/`
    //    and disagrees with `div_euclid`.
    let short_acc = AccountRecord {
        facets: Default::default(),
        id: AccountId("short:1".into()),
        label: "short:1".into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(8_001),
                resets_at_secs: Some(1_007),
                window_secs: 19,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        }),
        active_sessions: 2,
        active_frontier_sessions: 0,
        supports_images: true,
    };
    let rust_rk = rank_key(&short_acc, 1_000);
    let lean_reply = oracle.request(&format_rank_key_cmd(&short_acc, 1_000));
    assert_eq!(lean_reply, expected_rank_key_reply(&rust_rk));

    // Compute what floor/Euclidean division would produce on the same negative dividend:
    let secs_left: i128 = 7;
    let window_secs: i128 = 19;
    let remaining_bps: i128 = 1_999;
    let scale: i128 = 1_000_000_000_000;
    let expected_rem = (10_000 * scale * secs_left).div_euclid(window_secs);
    let spare_scaled = remaining_bps * scale - expected_rem;
    let euclidean_score = (spare_scaled * 3_600).div_euclid(secs_left) * 3;
    assert_ne!(
        rust_rk.spare_score.0, euclidean_score,
        "witness inputs must distinguish truncating division from Euclidean division"
    );
    let wrong_floor_reply = format!("OK\tRANK_KEY\t0\tShort\t{euclidean_score}\t2\t1999\tshort:1");
    assert_ne!(lean_reply, wrong_floor_reply);

    // 3. 5-hour demotion boundary (`8999` healthy vs `9000` demoted).
    let boundary_8999 = oracle.request("RANK_KEY\t1000\t0\ta\t8999,18000,2000\t-");
    let boundary_9000 = oracle.request("RANK_KEY\t1000\t0\ta\t9000,18000,2000\t-");
    assert!(boundary_8999.starts_with("OK\tRANK_KEY\t0\t"));
    assert!(boundary_9000.starts_with("OK\tRANK_KEY\t1\t"));

    // 4. `window_limited` boundaries on full (`10_000` bps) windows:
    //    - resetless full window blocks for `now - observed <= 900`, unblocks at `901`,
    //      and unblocks when `now < observed`;
    //    - full window with `resets_at_secs = 2000` blocks at `1999`, unblocks at `2000`.
    assert_eq!(oracle.request("RESET"), "OK\tRESET");
    let mut ledger = PoolLedger::new();
    let full_resetless = AccountRecord {
        facets: Default::default(),
        id: AccountId("claude:resetless".into()),
        label: "claude:resetless".into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: 1_000,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: None,
                window_secs: 18_000,
            }),
            weekly: None,
            groups: Vec::new(),
            earned_reset_available: false,
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    };
    assert_eq!(
        oracle.request(&format_upsert_cmd(&full_resetless)),
        "OK\tUPSERT\t0\t0"
    );
    ledger.upsert_account(full_resetless);
    let policy = RoutingPolicy::default();
    for (now, should_acquire) in [
        (999u64, true),
        (1_000, false),
        (1_900, false),
        (1_901, true),
    ] {
        let req = AcquireLeaseRequest {
            session_id: SessionId(format!("s-{now}")),
            host_id: HostId("host-1".into()),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            ttl_secs: 60,
            has_queued_images: false,
            exclude_accounts: Vec::new(),
            allow_model_fallback: false,
            allow_cross_provider: false,
        };
        let rust_got = ledger.acquire(&req, now, &policy);
        let lean_got = oracle.request(&format_acquire_cmd(now, &req, &policy));
        assert_eq!(rust_got.is_some(), should_acquire, "now={now}");
        if let Some(lease) = rust_got {
            assert!(lean_got.starts_with(&format!("OK\tLEASE\t{}\t", lease.token.0)));
            assert!(ledger.release(lease.token).is_some());
            assert_eq!(
                oracle.request(&format!("RELEASE\t{}", lease.token.0)),
                "OK\tRELEASE\t1"
            );
        } else {
            assert_eq!(lean_got, "OK\tNONE");
        }
    }

    assert_eq!(oracle.request("RESET"), "OK\tRESET");
    let mut ledger2 = PoolLedger::new();
    let full_timed = AccountRecord {
        facets: Default::default(),
        id: AccountId("claude:timed".into()),
        label: "claude:timed".into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: 1_000,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(2_000),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    };
    assert_eq!(
        oracle.request(&format_upsert_cmd(&full_timed)),
        "OK\tUPSERT\t0\t0"
    );
    ledger2.upsert_account(full_timed);
    for (now, should_acquire) in [(1_999u64, false), (2_000, true)] {
        let req = AcquireLeaseRequest {
            session_id: SessionId(format!("st-{now}")),
            host_id: HostId("host-1".into()),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            ttl_secs: 60,
            has_queued_images: false,
            exclude_accounts: Vec::new(),
            allow_model_fallback: false,
            allow_cross_provider: false,
        };
        let rust_got = ledger2.acquire(&req, now, &policy);
        let lean_got = oracle.request(&format_acquire_cmd(now, &req, &policy));
        assert_eq!(rust_got.is_some(), should_acquire, "now={now}");
        assert_eq!(lean_got == "OK\tNONE", !should_acquire);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 160,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn differential_rank_key_and_pool_order_match_lean_oracle(
        accounts in prop::collection::vec(account_record_strategy(), 1..=8),
        now_secs in 0u64..=2_000_000u64,
    ) {
        let Some(oracle_mutex) = shared_oracle() else {
            return Ok(());
        };
        let mut oracle = oracle_mutex.lock().expect("oracle mutex");
        prop_assert_eq!(oracle.request("RESET"), "OK\tRESET");

        // Deduplicate by AccountId the same way PoolLedger's BTreeMap does,
        // while also checking individual `rank_key` parity on every generated record.
        for acc in &accounts {
            let rk = rank_key(acc, now_secs);
            let got = oracle.request(&format_rank_key_cmd(acc, now_secs));
            prop_assert_eq!(got, expected_rank_key_reply(&rk));
        }

        let mut ledger = PoolLedger::new();
        for acc in accounts {
            let mut zeroed = acc.clone();
            zeroed.active_sessions = 0;
            zeroed.active_frontier_sessions = 0;
            ledger.upsert_account(zeroed.clone());
            let reply = oracle.request(&format_upsert_cmd(&zeroed));
            prop_assert_eq!(reply, "OK\tUPSERT\t0\t0");
        }

        let snapshot_accounts: Vec<AccountRecord> = ledger.accounts().cloned().collect();
        let rust_ranked = rank_accounts(&snapshot_accounts, now_secs);
        let rust_ids = rust_ranked
            .iter()
            .map(|a| a.id.0.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let lean_ranked = oracle.request(&format!("RANK_POOL\t{now_secs}"));
        prop_assert_eq!(lean_ranked, format!("OK\tRANK_POOL\t{rust_ids}"));
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 100,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn differential_pool_ledger_state_machine_matches_lean_oracle(
        ops in prop::collection::vec(ledger_op_strategy(), 1..=25),
    ) {
        let Some(oracle_mutex) = shared_oracle() else {
            return Ok(());
        };
        let mut oracle = oracle_mutex.lock().expect("oracle mutex");
        prop_assert_eq!(oracle.request("RESET"), "OK\tRESET");

        let mut ledger = PoolLedger::new();
        for op in ops {
            match op {
                LedgerOp::Upsert(acc) => {
                    let acc = *acc;
                    let id = acc.id.clone();
                    let cmd = format_upsert_cmd(&acc);
                    ledger.upsert_account(acc);
                    let stored = ledger.get_account(&id).expect("upserted account present");
                    let reply = oracle.request(&cmd);
                    prop_assert_eq!(
                        reply,
                        format!(
                            "OK\tUPSERT\t{}\t{}",
                            stored.active_sessions, stored.active_frontier_sessions
                        )
                    );
                }
                LedgerOp::RankPool { now_secs } => {
                    let all: Vec<AccountRecord> = ledger.accounts().cloned().collect();
                    let rust_ranked = rank_accounts(&all, now_secs);
                    let rust_ids = rust_ranked
                        .iter()
                        .map(|a| a.id.0.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    let reply = oracle.request(&format!("RANK_POOL\t{now_secs}"));
                    prop_assert_eq!(reply, format!("OK\tRANK_POOL\t{rust_ids}"));
                }
                LedgerOp::Acquire {
                    now_secs,
                    session_num,
                    host_id,
                    provider,
                    tier,
                    ttl_secs,
                    has_queued_images,
                    exclude,
                    req_allow_model_fallback,
                    req_allow_cross_provider,
                    pol_allow_model_fallback,
                    pol_allow_cross_provider,
                    frontier_per_account,
                } => {
                    let req = AcquireLeaseRequest {
                        session_id: SessionId(format!("sess-{session_num}")),
                        host_id: HostId(host_id),
                        provider,
                        tier,
                        ttl_secs,
                        has_queued_images,
                        exclude_accounts: exclude.into_iter().map(AccountId).collect(),
                        allow_model_fallback: req_allow_model_fallback,
                        allow_cross_provider: req_allow_cross_provider,
                    };
                    let policy = RoutingPolicy {
                        allow_model_fallback: pol_allow_model_fallback,
                        allow_cross_provider: pol_allow_cross_provider,
                        frontier_sessions_per_account: frontier_per_account,
                        preferred_host: None,
                    };
                    let cmd = format_acquire_cmd(now_secs, &req, &policy);
                    let rust_res = ledger.acquire(&req, now_secs, &policy);
                    let lean_res = oracle.request(&cmd);
                    match rust_res {
                        None => prop_assert_eq!(lean_res, "OK\tNONE"),
                        Some(lease) => {
                            let expected = format!(
                                "OK\tLEASE\t{}\t{}\t{}\t{}\t{}\t{}",
                                lease.token.0,
                                lease.account_id.0,
                                encode_provider(lease.provider),
                                encode_tier(lease.tier),
                                lease.acquired_at_secs,
                                lease.expires_at_secs,
                            );
                            prop_assert_eq!(lean_res, expected);
                        }
                    }
                }
                LedgerOp::Renew {
                    token,
                    now_secs,
                    ttl_secs,
                } => {
                    let rust_ok = ledger.renew(LeaseToken(token), now_secs, ttl_secs);
                    let lean_res =
                        oracle.request(&format!("RENEW\t{token}\t{now_secs}\t{ttl_secs}"));
                    prop_assert_eq!(lean_res, format!("OK\tRENEW\t{}", encode_bool(rust_ok)));
                }
                LedgerOp::Release { token } => {
                    let rust_removed = ledger.release(LeaseToken(token)).is_some();
                    let lean_res = oracle.request(&format!("RELEASE\t{token}"));
                    prop_assert_eq!(
                        lean_res,
                        format!("OK\tRELEASE\t{}", encode_bool(rust_removed))
                    );
                }
                LedgerOp::ExpireStale { now_secs } => {
                    let expired = ledger.expire_stale(now_secs);
                    let remaining = ledger.leases().count();
                    let lean_res = oracle.request(&format!("EXPIRE\t{now_secs}"));
                    prop_assert_eq!(
                        lean_res,
                        format!("OK\tEXPIRE\t{}\t{remaining}", expired.len())
                    );
                }
            }

            ledger
                .verify_invariants()
                .expect("PoolLedger invariants must hold after every step");

            for acc in ledger.accounts() {
                let counts = oracle.request(&format!("COUNTS\t{}", acc.id.0));
                let prefix = format!(
                    "OK\tCOUNTS\t{}\t{}\t",
                    acc.active_sessions, acc.active_frontier_sessions
                );
                prop_assert!(
                    counts.starts_with(&prefix),
                    "account {} count mismatch: got {counts}, expected prefix {prefix}",
                    acc.id.0
                );
            }
        }
    }
}
