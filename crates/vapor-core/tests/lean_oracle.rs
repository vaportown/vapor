// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Differential property-based parity suite between `vapor-core` (`ranking.rs`
//! and `lease.rs`) and the compiled Lean 4 reference oracle (`vapor-proofs-oracle`).
//!
//! When `VAPOR_LEAN_ORACLE` is set (as in `bash proofs/check.sh` and the
//! `formal-lean` CI job), missing or failing oracle binaries fail the suite
//! unconditionally. When unset, `cargo test --workspace` exercises wire
//! formatting and rejection of malformed state replies without spawning
//! stale or cross-architecture binaries.
//!
//! The base ledger is compared on bounded sequences from token 1, before
//! allocator exhaustion. Clock and TTL inputs include the full u64 boundary.
//! Restarts use unmodified snapshots of accounts with stable providers.
//! Daemon admission and the choice of authoritative handoff destination
//! are outside this comparison.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use proptest::prelude::*;
use vapor_core::contracts::RoutingPolicy;
use vapor_core::lease::{LeaseSelection, PoolLedger};
use vapor_core::ranking::{RankKey, rank_accounts, rank_key, reserve_holders};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, BasisPoints,
    ExclusiveSlotMeta, ExclusiveSlotState, HostId, Lease, LeaseToken, ModelTier, ProviderKind,
    QuotaWindow, SessionId, UsageSnapshot,
};

#[path = "lean_oracle/meter.rs"]
mod meter;
#[path = "lean_oracle/quota_history.rs"]
mod quota_history;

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

fn encode_slot(account: &AccountRecord) -> &'static str {
    if account.has_agy_profile() {
        return if account.agy_profile().is_some() {
            "profile"
        } else {
            "invalid"
        };
    }
    match ExclusiveSlotMeta::from_record(account).map(|slot| slot.state) {
        None => "-",
        Some(ExclusiveSlotState::Active) => "active",
        Some(ExclusiveSlotState::Parked) => "parked",
        Some(ExclusiveSlotState::Switching) => "switching",
    }
}

fn put_on_slot(account: &mut AccountRecord, state: ExclusiveSlotState) {
    let slot = ExclusiveSlotMeta {
        state,
        email: None,
        browser_profile: None,
        last_active_at_secs: None,
        last_switch_error: None,
    };
    slot.apply_to_record(account);
}

fn put_in_profile(account: &mut AccountRecord, host: Option<HostId>, valid: bool) {
    account.host_id = host;
    account.config_dir = valid.then(|| "/profiles/z".into());
    account.facets.insert(
        vapor_proto::AGY_PROFILE.into(),
        serde_json::json!({"email":"z@example.com","version":"1.6.7"}),
    );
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
        "RANK_KEY\t{}\t{}\t{}\t{}",
        now_secs,
        acc.id.0,
        encode_window(five),
        encode_window(week),
    )
}

fn expected_rank_key_reply(rk: &RankKey) -> String {
    format!(
        "OK\tRANK_KEY\t{}\t{}\t{}\t{}",
        encode_bool(rk.demoted_5h),
        encode_bool(rk.unscheduled),
        rk.resets_at_secs,
        rk.account_id.0,
    )
}

fn format_upsert_cmd(acc: &AccountRecord) -> String {
    let ready = acc.readiness == AccountReadiness::Ready;
    let pinned = acc.pinned_host.as_ref().map_or("-", |h| h.0.as_str());
    let observed = acc.usage.as_ref().map_or(0, |u| u.observed_at_secs);
    let five = acc.usage.as_ref().and_then(|u| u.five_hour.as_ref());
    let week = acc.usage.as_ref().and_then(|u| u.weekly.as_ref());
    let mut cmd = format!(
        "UPSERT\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        acc.id.0,
        encode_provider(acc.provider),
        encode_bool(ready),
        encode_slot(acc),
        pinned,
        acc.host_id.as_ref().map_or("-", |h| h.0.as_str()),
        encode_bool(acc.agy_default()),
        encode_bool(acc.supports_images),
        observed,
        encode_window(five),
        encode_window(week),
    );
    if let Some(usage) = &acc.usage
        && !usage.groups.is_empty()
    {
        use std::fmt::Write as _;
        write!(cmd, "\t{}", usage.groups.len()).unwrap();
        for group in &usage.groups {
            write!(
                cmd,
                "\t{}\t{}",
                encode_window(group.five_hour.as_ref()),
                encode_window(group.weekly.as_ref())
            )
            .unwrap();
        }
    }
    cmd
}

fn format_acquire_cmd(
    now_secs: u64,
    req: &AcquireLeaseRequest,
    policy: &RoutingPolicy,
    reserve: bool,
) -> String {
    let excl = if req.exclude_accounts.is_empty() {
        "-".to_string()
    } else {
        req.exclude_accounts
            .iter()
            .map(|a| a.0.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    // The reference knows no model fallback and no cap on sessions, so an answer that
    // depends on either one disagrees with it.
    format!(
        "ACQUIRE\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        now_secs,
        req.session_id.0,
        req.host_id.0,
        encode_provider(req.provider),
        encode_tier(req.tier),
        req.ttl_secs,
        encode_bool(req.has_queued_images),
        excl,
        encode_bool(req.allow_cross_provider),
        encode_bool(policy.allow_cross_provider),
        encode_bool(reserve),
    )
}

// Exact canonical replies check every field and reject extra or missing data.
fn lease_fields(lease: &Lease) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        lease.token.0,
        lease.session_id.0,
        lease.host_id.0,
        lease.account_id.0,
        encode_provider(lease.provider),
        encode_tier(lease.tier),
        lease.acquired_at_secs,
        lease.expires_at_secs,
    )
}

fn check_lease_state(
    ledger: &PoolLedger,
    mut query: impl FnMut(&str) -> String,
) -> Result<(), TestCaseError> {
    ledger.verify_invariants().map_err(TestCaseError::fail)?;
    // Time only affects readiness in snapshot(), never the watermark.
    let snapshot = ledger.snapshot(0);
    let watermark: u64 = snapshot.metadata["lease_token_watermark"].parse().unwrap();
    let next = watermark.checked_add(1).expect("bounded token domain");
    let mut expected = format!("OK\tLEASES\t{next}\t{}", snapshot.leases.len());
    for lease in ledger.leases() {
        expected.push('\t');
        expected.push_str(&lease_fields(lease));
    }
    prop_assert_eq!(query("LEASES"), expected);
    for acc in ledger.accounts() {
        let actual = query(&format!("COUNTS\t{}", acc.id.0));
        let expected = format!(
            "OK\tCOUNTS\t{}\t{}\t{next}",
            acc.active_sessions, acc.active_frontier_sessions
        );
        prop_assert_eq!(actual, expected, "account {}", acc.id.0);
    }
    Ok(())
}

struct LedgerComparison<'a> {
    ledger: PoolLedger,
    oracle: &'a mut OracleClient,
    meter_checks: usize,
}

impl<'a> LedgerComparison<'a> {
    fn new(oracle: &'a mut OracleClient) -> Result<Self, TestCaseError> {
        prop_assert_eq!(oracle.request("RESET"), "OK\tRESET");
        let mut pair = Self {
            ledger: PoolLedger::new(),
            oracle,
            meter_checks: 0,
        };
        pair.check_state()?;
        Ok(pair)
    }

    fn check_state(&mut self) -> Result<(), TestCaseError> {
        check_lease_state(&self.ledger, |command| self.oracle.request(command))
    }

    fn upsert(&mut self, account: AccountRecord) -> Result<(), TestCaseError> {
        let id = account.id.clone();
        let reply = self.oracle.request(&format_upsert_cmd(&account));
        self.ledger.upsert_account(account);
        let stored = self
            .ledger
            .get_account(&id)
            .expect("upserted account present");
        prop_assert_eq!(
            reply,
            format!(
                "OK\tUPSERT\t{}\t{}",
                stored.active_sessions, stored.active_frontier_sessions
            )
        );
        meter::compare(self.oracle, stored, &mut self.meter_checks)?;
        self.check_state()
    }

    fn acquire(
        &mut self,
        req: &AcquireLeaseRequest,
        now: u64,
        policy: &RoutingPolicy,
    ) -> Result<Option<Lease>, TestCaseError> {
        self.acquire_beside_managers(req, now, policy, false)
    }

    /// With `reserve`, the session has to leave a tenth for a mission manager.
    fn acquire_beside_managers(
        &mut self,
        req: &AcquireLeaseRequest,
        now: u64,
        policy: &RoutingPolicy,
        reserve: bool,
    ) -> Result<Option<Lease>, TestCaseError> {
        let holders = reserve.then(|| reserve_holders(self.ledger.accounts(), now));
        let selection = LeaseSelection {
            reserve: holders.as_deref(),
            ..LeaseSelection::default()
        };
        let lease = self
            .ledger
            .acquire_with_selection(req, now, policy, selection);
        let reply = self
            .oracle
            .request(&format_acquire_cmd(now, req, policy, reserve));
        let expected = match &lease {
            None => "OK\tNONE".to_string(),
            Some(l) => format!("OK\tLEASE\t{}", lease_fields(l)),
        };
        prop_assert_eq!(reply, expected);
        self.check_state()?;
        Ok(lease)
    }

    fn renew(&mut self, token: LeaseToken, now: u64, ttl: u64) -> Result<bool, TestCaseError> {
        let renewed = self.ledger.renew(token, now, ttl);
        let reply = self
            .oracle
            .request(&format!("RENEW\t{}\t{now}\t{ttl}", token.0));
        prop_assert_eq!(reply, format!("OK\tRENEW\t{}", encode_bool(renewed)));
        self.check_state()?;
        Ok(renewed)
    }

    fn release(&mut self, token: LeaseToken) -> Result<bool, TestCaseError> {
        let removed = self.ledger.release(token).is_some();
        let reply = self.oracle.request(&format!("RELEASE\t{}", token.0));
        prop_assert_eq!(reply, format!("OK\tRELEASE\t{}", encode_bool(removed)));
        self.check_state()?;
        Ok(removed)
    }

    fn expire(&mut self, now: u64) -> Result<usize, TestCaseError> {
        let expired = self.ledger.expire_stale(now).len();
        self.check_expiry(now, expired)?;
        Ok(expired)
    }

    // For valid, provider-stable snapshots the model should simply discard
    // expired rows and keep its token frontier across a Rust restart.
    fn restart(&mut self, now: u64) -> Result<(), TestCaseError> {
        let snapshot = self.ledger.snapshot(now);
        let before = snapshot.leases.len();
        let mut restored = PoolLedger::new();
        for account in snapshot.accounts {
            restored.upsert_account(account);
        }
        restored
            .restore_token_watermark(snapshot.metadata["lease_token_watermark"].parse().unwrap());
        restored.restore_leases(snapshot.leases, now);
        self.ledger = restored;
        self.check_expiry(now, before - self.ledger.leases().count())
    }

    fn check_expiry(&mut self, now: u64, expired: usize) -> Result<(), TestCaseError> {
        let reply = self.oracle.request(&format!("EXPIRE\t{now}"));
        prop_assert_eq!(
            reply,
            format!("OK\tEXPIRE\t{expired}\t{}", self.ledger.leases().count())
        );
        self.check_state()
    }
}

// Strategies that meet the boundaries often: a tenth left (9000 used), a full window, a
// reset at one common time, and the last hour before it.

const RESET: u64 = 1_000_000;

fn bps_strategy() -> impl Strategy<Value = BasisPoints> {
    prop_oneof![
        Just(BasisPoints(0)),
        Just(BasisPoints(5_000)),
        Just(BasisPoints(8_999)),
        Just(BasisPoints(9_000)),
        Just(BasisPoints(9_001)),
        Just(BasisPoints(10_000)),
        (0u16..=10_000u16).prop_map(BasisPoints),
    ]
}

fn now_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(RESET - 3_601),
        Just(RESET - 3_600),
        Just(RESET - 1),
        Just(RESET),
        0u64..=2_000_000u64,
    ]
}

fn window_strategy() -> impl Strategy<Value = QuotaWindow> {
    (
        bps_strategy(),
        prop::option::of(prop_oneof![Just(RESET), 0u64..=2_000_000u64]),
        prop_oneof![Just(18_000u64), Just(604_800u64)],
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

fn slot_strategy() -> impl Strategy<Value = Option<ExclusiveSlotState>> {
    prop_oneof![
        3 => Just(None),
        1 => Just(Some(ExclusiveSlotState::Active)),
        1 => Just(Some(ExclusiveSlotState::Parked)),
        1 => Just(Some(ExclusiveSlotState::Switching)),
    ]
}

fn account_record_strategy() -> impl Strategy<Value = AccountRecord> {
    (
        account_id_strategy(),
        provider_strategy(),
        any::<bool>(),
        slot_strategy(),
        prop::option::of(host_id_strategy()),
        prop::option::of((prop::option::of(host_id_strategy()), any::<bool>())),
        any::<bool>(),
        any::<bool>(),
        prop::option::of((
            0u64..=1_500_000u64,
            prop::option::of(window_strategy()),
            prop::option::of(window_strategy()),
            prop::collection::vec(
                (
                    prop::option::of(window_strategy()),
                    prop::option::of(window_strategy()),
                ),
                0..=4,
            ),
        )),
    )
        .prop_map(
            |(
                id,
                provider,
                ready,
                slot,
                pinned,
                profile,
                preferred,
                supports_images,
                usage_opt,
            )| {
                let readiness = if ready {
                    AccountReadiness::Ready
                } else {
                    AccountReadiness::Held {
                        reason: "operator hold".to_string(),
                    }
                };
                let usage =
                    usage_opt.map(
                        |(observed_at_secs, five_hour, weekly, groups)| UsageSnapshot {
                            observed_at_secs,
                            five_hour,
                            weekly,
                            groups: groups
                                .into_iter()
                                .map(|(five, week)| meter::group(five, week))
                                .collect(),
                            earned_reset_available: false,
                        },
                    );
                let mut account = AccountRecord {
                    facets: Default::default(),
                    id: AccountId(id.clone()),
                    label: id,
                    provider,
                    host_id: None,
                    pinned_host: pinned.map(HostId),
                    config_dir: None,
                    readiness,
                    usage,
                    active_sessions: 0,
                    active_frontier_sessions: 0,
                    supports_images,
                };
                if let Some(state) = slot {
                    put_on_slot(&mut account, state);
                }
                if provider == ProviderKind::Antigravity {
                    if let Some((host, valid)) = profile {
                        put_in_profile(&mut account, host.map(HostId), valid);
                    }
                    if preferred {
                        account
                            .facets
                            .insert(vapor_proto::AGY_DEFAULT.into(), true.into());
                    }
                }
                account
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
        reserve: bool,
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
        2 => now_strategy().prop_map(|now_secs| LedgerOp::RankPool { now_secs }),
        5 => (
            (
                now_strategy(),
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
                any::<bool>(),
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
                        reserve,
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
                    reserve,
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

fn ready_account(id: &str, provider: ProviderKind) -> AccountRecord {
    AccountRecord {
        facets: Default::default(),
        id: AccountId(id.into()),
        label: id.into(),
        provider,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

fn request_for(provider: ProviderKind, tier: ModelTier, ttl_secs: u64) -> AcquireLeaseRequest {
    AcquireLeaseRequest {
        session_id: SessionId("handoff".into()),
        host_id: HostId("host-1".into()),
        provider,
        tier,
        ttl_secs,
        has_queued_images: false,
        exclude_accounts: Vec::new(),
        allow_model_fallback: false,
        allow_cross_provider: false,
    }
}

#[test]
fn ledger_comparison_rejects_corrupt_fields() {
    let mut ledger = PoolLedger::new();
    ledger.upsert_account(ready_account("account", ProviderKind::Claude));
    let req = request_for(ProviderKind::Claude, ModelTier::Frontier, 20);
    ledger
        .acquire(&req, 100, &RoutingPolicy::default())
        .unwrap();
    let replies = [
        (
            "LEASES",
            "OK\tLEASES\t2\t1\t1\thandoff\thost-1\taccount\tclaude\tfrontier\t100\t120",
        ),
        ("COUNTS\taccount", "OK\tCOUNTS\t1\t1\t2"),
    ];
    let check = |target: &str, index: usize| {
        check_lease_state(&ledger, |cmd| {
            let (_, reply) = replies.iter().find(|(query, _)| *query == cmd).unwrap();
            let mut fields: Vec<_> = reply.split('\t').collect();
            if cmd == target {
                if index == fields.len() {
                    fields.push("EXTRA");
                } else {
                    fields[index] = "INVALID";
                }
            }
            fields.join("\t")
        })
    };
    check("", 0).unwrap();
    for (cmd, reply) in replies {
        for index in 0..=reply.split('\t').count() {
            assert!(check(cmd, index).is_err(), "accepted {cmd} field {index}");
        }
    }
}

// Every generated case must actually extend a lease, stage two distinct
// tokens for one session and keep a later holder safe from stale commands.
fn exercise_handoff(
    oracle: &mut OracleClient,
    start: u64,
    elapsed: u64,
    remaining: u64,
    provider: ProviderKind,
    tier: ModelTier,
    commit: bool,
) -> Result<(), TestCaseError> {
    let mut pair = LedgerComparison::new(oracle)?;
    pair.upsert(ready_account("source", provider))?;
    pair.upsert(ready_account("target", provider))?;
    let policy = RoutingPolicy::default();
    let ttl = elapsed + remaining;
    let mut req = request_for(provider, tier, ttl);
    let original = pair
        .acquire(&req, start, &policy)?
        .ok_or_else(|| TestCaseError::fail("expected initial lease"))?;
    let now = start + elapsed;
    prop_assert!(pair.renew(original.token, now, ttl)?);
    let deadline = now + ttl;
    prop_assert!(deadline > original.expires_at_secs);
    prop_assert_eq!(
        pair.ledger
            .get_lease(original.token)
            .unwrap()
            .expires_at_secs,
        deadline
    );

    req.exclude_accounts.push(original.account_id.clone());
    let staged = pair
        .acquire(&req, now, &policy)?
        .ok_or_else(|| TestCaseError::fail("expected staged lease"))?;
    prop_assert_eq!(&original.session_id, &staged.session_id);
    prop_assert_ne!(&original.account_id, &staged.account_id);
    prop_assert!(staged.token.0 > original.token.0);
    pair.restart(now)?;
    prop_assert_eq!(pair.ledger.leases().count(), 2);

    let (retired, retained) = if commit {
        (original.token, staged.token)
    } else {
        (staged.token, original.token)
    };
    prop_assert!(pair.release(retired)?);
    prop_assert!(!pair.release(retired)?);
    prop_assert!(!pair.renew(retired, now, ttl)?);
    prop_assert_eq!(pair.expire(deadline - 1)?, 0);
    // The ledger may keep a row until cleanup. Authority ends at equality.
    prop_assert!(!pair.renew(retained, deadline, ttl)?);
    prop_assert!(!pair.renew(retained, deadline + 1, ttl)?);
    pair.restart(deadline + 1)?;
    prop_assert_eq!(pair.ledger.leases().count(), 0);
    pair.restart(deadline + 1)?; // Only the watermark survives.
    req.exclude_accounts.clear();
    let fresh = pair
        .acquire(&req, deadline + 1, &policy)?
        .ok_or_else(|| TestCaseError::fail("expected post-restart lease"))?;
    prop_assert!(fresh.token.0 > staged.token.0);
    for stale in [retired, retained] {
        prop_assert!(!pair.release(stale)?);
        prop_assert!(!pair.renew(stale, deadline + 1, ttl)?);
    }
    prop_assert_eq!(pair.ledger.get_lease(fresh.token), Some(&fresh));
    prop_assert_eq!(pair.expire(fresh.expires_at_secs)?, 1);
    Ok(())
}

#[test]
fn oracle_lease_handoff_and_deadline_boundaries() {
    let Some(oracle_mutex) = shared_oracle() else {
        return;
    };
    let mut oracle = oracle_mutex.lock().expect("oracle mutex");
    for commit in [true, false] {
        exercise_handoff(
            &mut oracle,
            100,
            1,
            1,
            ProviderKind::Claude,
            ModelTier::Frontier,
            commit,
        )
        .unwrap();
    }

    let mut pair = LedgerComparison::new(&mut oracle).unwrap();
    pair.upsert(ready_account("boundary", ProviderKind::Codex))
        .unwrap();
    let req = request_for(ProviderKind::Codex, ModelTier::Standard, 2);
    let lease = pair
        .acquire(&req, u64::MAX - 1, &RoutingPolicy::default())
        .unwrap()
        .unwrap();
    assert_eq!(lease.expires_at_secs, u64::MAX);
    assert!(pair.renew(lease.token, u64::MAX - 1, u64::MAX).unwrap());
    assert_eq!(
        pair.ledger.get_lease(lease.token).unwrap().expires_at_secs,
        u64::MAX
    );
    assert!(!pair.renew(lease.token, u64::MAX, 1).unwrap());
    assert_eq!(pair.expire(u64::MAX).unwrap(), 1);
}

#[test]
fn wire_formatting_covers_rank_keys_and_commands() {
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
    assert_eq!(
        format_rank_key_cmd(&acc, 1_000),
        "RANK_KEY\t1000\tacc-a\t9000,18000,2000\t2000,2000,2000"
    );
    assert_eq!(
        expected_rank_key_reply(&rk),
        "OK\tRANK_KEY\t1\t0\t2000\tacc-a"
    );

    acc.usage = None;
    let upsert = format_upsert_cmd(&acc);
    assert_eq!(
        upsert,
        "UPSERT\tacc-a\tclaude\t1\t-\thost-1\t-\t0\t1\t0\t-\t-"
    );
    for (state, word) in [
        (ExclusiveSlotState::Active, "active"),
        (ExclusiveSlotState::Parked, "parked"),
        (ExclusiveSlotState::Switching, "switching"),
    ] {
        put_on_slot(&mut acc, state);
        assert_eq!(
            format_upsert_cmd(&acc),
            format!("UPSERT\tacc-a\tclaude\t1\t{word}\thost-1\t-\t0\t1\t0\t-\t-")
        );
    }
    acc.provider = ProviderKind::Antigravity;
    acc.facets
        .insert(vapor_proto::AGY_DEFAULT.into(), true.into());
    put_in_profile(&mut acc, Some(HostId("host-1".into())), true);
    assert_eq!(
        format_upsert_cmd(&acc),
        "UPSERT\tacc-a\tagy\t1\tprofile\thost-1\thost-1\t1\t1\t0\t-\t-"
    );
    acc.config_dir = None;
    assert_eq!(encode_slot(&acc), "invalid");
}

// [usage.actions]
#[test]
fn private_profiles_and_the_default_match_lean_at_lease_expiry() {
    let Some(oracle_mutex) = shared_oracle() else {
        return;
    };
    let mut oracle = oracle_mutex.lock().expect("oracle mutex");
    let mut pair = LedgerComparison::new(&mut oracle).unwrap();
    let policy = RoutingPolicy::default();
    let req = request_for(ProviderKind::Antigravity, ModelTier::Frontier, 60);
    pair.upsert(ready_account("a", req.provider)).unwrap();
    let mut private = ready_account("z", req.provider);
    put_on_slot(&mut private, ExclusiveSlotState::Parked);
    put_in_profile(&mut private, Some(req.host_id.clone()), true);
    private.pinned_host = private.host_id.clone();
    private
        .facets
        .insert(vapor_proto::AGY_DEFAULT.into(), true.into());
    pair.upsert(private.clone()).unwrap();
    for (now, expected) in [(1_000, "z"), (1_001, "a"), (1_061, "z")] {
        let lease = pair.acquire(&req, now, &policy).unwrap().unwrap();
        assert_eq!(lease.account_id.0, expected);
    }
    let fallback = AcquireLeaseRequest {
        session_id: SessionId("cross".into()),
        provider: ProviderKind::Claude,
        allow_cross_provider: true,
        ..req.clone()
    };
    let lease = pair.acquire(&fallback, 1_062, &policy).unwrap().unwrap();
    assert_eq!(lease.account_id.0, "a");
    for (origin, pin, valid) in [
        (None, Some("host-1"), true),
        (Some("host-2"), Some("host-1"), true),
        (Some("host-1"), None, true),
        (Some("host-1"), Some("host-2"), true),
        (Some("host-1"), Some("host-1"), false),
    ] {
        let host = |s: &str| HostId(s.into());
        put_in_profile(&mut private, origin.map(host), valid);
        private.pinned_host = pin.map(host);
        pair.upsert(private.clone()).unwrap();
        let lease = pair.acquire(&req, 1_121, &policy).unwrap().unwrap();
        assert_eq!(lease.account_id.0, "a");
        assert!(pair.release(lease.token).unwrap());
    }
    println!("Antigravity profile lease choices matched Lean");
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

    // 2. Every boundary of the order: a nearly full five-hour limit until its reset, a reset
    //    that is due, a window without a reset, and a login without a week.
    let window = |used, resets_at_secs| {
        Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs,
            window_secs: 604_800,
        })
    };
    let metered = |id: &str, five_hour, weekly| {
        let mut account = ready_account(id, ProviderKind::Claude);
        account.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour,
            weekly,
            ..UsageSnapshot::default()
        });
        account
    };
    let week = window(5_000, Some(2_000));
    for (five_hour, weekly, key) in [
        (window(8_999, Some(1_500)), week.clone(), "0\t0\t2000"),
        (window(9_000, Some(1_001)), week.clone(), "1\t0\t2000"),
        (window(10_000, Some(1_000)), week.clone(), "0\t0\t2000"),
        (window(9_000, None), week, "1\t0\t2000"),
        (window(5_000, Some(1_001)), None, "0\t0\t1001"),
        (window(5_000, Some(1_000)), None, "0\t1\t0"),
        (window(5_000, Some(1_500)), window(5_000, None), "0\t1\t0"),
        (None, None, "0\t1\t0"),
    ] {
        let account = metered("order:1", five_hour, weekly);
        let reply = oracle.request(&format_rank_key_cmd(&account, 1_000));
        assert_eq!(reply, expected_rank_key_reply(&rank_key(&account, 1_000)));
        assert_eq!(reply, format!("OK\tRANK_KEY\t{key}\torder:1"));
    }

    // 3. The reserve: more than a tenth left, exactly a tenth, the last hour, and a second
    //    login that holds a tenth or misses it by one basis point.
    let policy = RoutingPolicy::default();
    let work = request_for(ProviderKind::Claude, ModelTier::Frontier, 60);
    for (first, second, now, account) in [
        (8_999, None, 1_000, Some("a")),
        (9_000, None, 1_000, None),
        (9_000, None, RESET - 3_601, None),
        (9_000, None, RESET - 3_600, Some("a")),
        (9_500, Some(9_000), 1_000, Some("a")),
        (9_500, Some(9_001), 1_000, None),
    ] {
        let mut pair = LedgerComparison::new(&mut oracle).unwrap();
        pair.upsert(metered("a", None, window(first, Some(RESET))))
            .unwrap();
        if let Some(second) = second {
            pair.upsert(metered("b", None, window(second, Some(RESET + 1))))
                .unwrap();
        }
        let lease = pair
            .acquire_beside_managers(&work, now, &policy, true)
            .unwrap();
        let chosen = lease.as_ref().map(|lease| lease.account_id.0.as_str());
        assert_eq!(chosen, account, "{first} {second:?} {now}");
    }

    // 4. Of the logins that share a host's slot, only the one that is signed in to it. The
    //    others still hold the reserve.
    for (state, account) in [
        (ExclusiveSlotState::Active, "a"),
        (ExclusiveSlotState::Parked, "b"),
        (ExclusiveSlotState::Switching, "b"),
    ] {
        let mut pair = LedgerComparison::new(&mut oracle).unwrap();
        let mut sooner = metered("a", None, window(5_000, Some(RESET)));
        put_on_slot(&mut sooner, state);
        pair.upsert(sooner).unwrap();
        pair.upsert(metered("b", None, window(9_500, Some(RESET + 1))))
            .unwrap();
        let lease = pair
            .acquire_beside_managers(&work, 1_000, &policy, true)
            .unwrap();
        assert_eq!(lease.unwrap().account_id.0, account, "{state:?}");
    }

    // 5. `window_limited` boundaries on full (`10_000` bps) windows:
    //    - resetless full window blocks for `now - observed <= 900`, unblocks at `901`,
    //      and unblocks when `now < observed`;
    //    - full window with `resets_at_secs = 2000` blocks at `1999`, unblocks at `2000`.
    let mut pair = LedgerComparison::new(&mut oracle).unwrap();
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
    pair.upsert(full_resetless).unwrap();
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
        let lease = pair.acquire(&req, now, &policy).unwrap();
        assert_eq!(lease.is_some(), should_acquire, "now={now}");
        if let Some(lease) = lease {
            assert!(pair.release(lease.token).unwrap());
        }
    }

    let mut pair = LedgerComparison::new(&mut oracle).unwrap();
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
    pair.upsert(full_timed).unwrap();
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
        let lease = pair.acquire(&req, now, &policy).unwrap();
        assert_eq!(lease.is_some(), should_acquire, "now={now}");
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
        now_secs in now_strategy(),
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
            let reply = oracle.request(&format_upsert_cmd(&acc));
            ledger.upsert_account(acc);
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
    fn differential_issued_lease_handoffs_match_lean_oracle(
        start in 0u64..=2_000_000,
        elapsed in 1u64..=25_000,
        remaining in 1u64..=25_000,
        provider in provider_strategy(),
        tier in tier_strategy(),
        commit in any::<bool>(),
    ) {
        let Some(oracle_mutex) = shared_oracle() else { return Ok(()) };
        let mut oracle = oracle_mutex.lock().expect("oracle mutex");
        exercise_handoff(&mut oracle, start, elapsed, remaining, provider, tier, commit)?;
    }

    #[test]
    fn differential_pool_ledger_state_machine_matches_lean_oracle(
        ops in prop::collection::vec(ledger_op_strategy(), 1..=25),
    ) {
        let Some(oracle_mutex) = shared_oracle() else {
            return Ok(());
        };
        let mut oracle = oracle_mutex.lock().expect("oracle mutex");
        let mut pair = LedgerComparison::new(&mut oracle)?;
        for op in ops {
            match op {
                LedgerOp::Upsert(acc) => pair.upsert(*acc)?,
                LedgerOp::RankPool { now_secs } => {
                    let all: Vec<AccountRecord> = pair.ledger.accounts().cloned().collect();
                    let rust_ranked = rank_accounts(&all, now_secs);
                    let rust_ids = rust_ranked
                        .iter()
                        .map(|a| a.id.0.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    let reply = pair.oracle.request(&format!("RANK_POOL\t{now_secs}"));
                    prop_assert_eq!(reply, format!("OK\tRANK_POOL\t{rust_ids}"));
                    pair.check_state()?;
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
                    reserve,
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
                    pair.acquire_beside_managers(&req, now_secs, &policy, reserve)?;
                }
                LedgerOp::Renew { token, now_secs, ttl_secs } => {
                    pair.renew(LeaseToken(token), now_secs, ttl_secs)?;
                }
                LedgerOp::Release { token } => {
                    pair.release(LeaseToken(token))?;
                }
                LedgerOp::ExpireStale { now_secs } => {
                    pair.expire(now_secs)?;
                }
            }
        }
    }
}
