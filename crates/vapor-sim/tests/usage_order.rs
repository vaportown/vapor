// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Three weeks of sessions on six logins, several times over. The rule by which a session
//! gets its login is written here a second time, and both must name the same one.

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use vapor_core::lease::LeaseSelection;
use vapor_core::ranking::reserve_holders;
use vapor_core::{PoolLedger, RoutingPolicy};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, BasisPoints, HostId, Lease,
    ModelTier, ProviderKind, QuotaWindow, SessionId, UsageSnapshot,
};

const TICK: u64 = 15 * 60;
const HOUR: u64 = 3_600;
const FIVE_HOURS: u64 = 5 * HOUR;
const WEEK: u64 = 7 * 24 * HOUR;
/// Limits count in hundredths of a percent.
const ALL: u16 = 10_000;
const TENTH: u16 = ALL / 10;

/// A limit of a login. It begins with the first use after its last reset.
#[derive(Clone, Copy, Default)]
struct Limit {
    used: u16,
    resets: Option<u64>,
}

impl Limit {
    fn take(&mut self, amount: u16, now: u64, length: u64) {
        self.used = self.used.saturating_add(amount).min(ALL);
        self.resets.get_or_insert(now + length);
    }

    fn start_over(&mut self, now: u64) {
        if self.resets.is_some_and(|at| at <= now) {
            *self = Self::default();
        }
    }

    fn reading(self, length: u64) -> QuotaWindow {
        QuotaWindow {
            used: BasisPoints(self.used),
            resets_at_secs: self.resets,
            window_secs: length,
        }
    }
}

struct Login {
    id: AccountId,
    client: ProviderKind,
    week: Limit,
    five_hours: Option<Limit>,
    held: bool,
}

impl Login {
    /// What is left of its tightest limit, without those that reset by `at`.
    fn left(&self, at: u64) -> u16 {
        [Some(self.week), self.five_hours]
            .into_iter()
            .flatten()
            .filter(|limit| limit.resets.is_none_or(|reset| reset > at))
            .map(|limit| ALL - limit.used)
            .min()
            .unwrap_or(ALL)
    }

    fn reading(&self, now: u64) -> UsageSnapshot {
        UsageSnapshot {
            observed_at_secs: now,
            five_hour: self.five_hours.map(|limit| limit.reading(FIVE_HOURS)),
            weekly: Some(self.week.reading(WEEK)),
            ..Default::default()
        }
    }
}

/// A part of the rule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The login whose week resets first goes first.
    SoonestReset,
    /// One without a scheduled reset comes after those with one.
    Unscheduled,
    /// One with at most a tenth of its five hours left comes last.
    FiveHours,
    /// While a mission is active, the last login with a tenth left keeps it for the
    /// manager, until an hour before its reset.
    Reserve,
}

const PARTS: [Part; 4] = [
    Part::SoonestReset,
    Part::Unscheduled,
    Part::FiveHours,
    Part::Reserve,
];

struct Pool {
    logins: Vec<Login>,
    ledger: PoolLedger,
    now: u64,
    mission: bool,
}

impl Pool {
    fn new(rng: &mut ChaCha8Rng) -> Self {
        let now = 1_800_000_000;
        let mut ledger = PoolLedger::new();
        let logins: Vec<_> = (0..6)
            .map(|n| {
                let client = if n < 4 {
                    ProviderKind::Claude
                } else {
                    ProviderKind::Codex
                };
                Login {
                    id: AccountId(format!("{}:{n}", client.as_str())),
                    client,
                    week: Limit {
                        used: rng.random_range(0..ALL),
                        resets: Some(now + rng.random_range(1..WEEK)),
                    },
                    five_hours: (n % 3 != 2).then(Limit::default),
                    held: false,
                }
            })
            .collect();
        for login in &logins {
            ledger.upsert_account(AccountRecord {
                facets: Default::default(),
                id: login.id.clone(),
                label: login.id.0.clone(),
                provider: login.client,
                host_id: None,
                pinned_host: None,
                config_dir: None,
                readiness: AccountReadiness::Ready,
                usage: Some(login.reading(now)),
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            });
        }
        Self {
            logins,
            ledger,
            now,
            mission: false,
        }
    }

    fn login(&mut self, id: &AccountId) -> &mut Login {
        self.logins.iter_mut().find(|l| &l.id == id).unwrap()
    }

    fn hold_or_release(&mut self, which: usize) {
        let login = &mut self.logins[which];
        login.held = !login.held;
        if login.held {
            let reason = "Put on hold".into();
            self.ledger
                .set_account_readiness(&login.id, AccountReadiness::Held { reason });
        } else {
            self.ledger
                .release_account_hold(&login.id, AccountReadiness::Ready, self.now);
        }
    }

    /// The login that a session of `client` must get, once `empty` has nothing left for it.
    fn named(
        &self,
        client: ProviderKind,
        empty: Option<&AccountId>,
        without: Option<Part>,
    ) -> Option<&AccountId> {
        let keep = |part| without != Some(part);
        let reserved = self.mission && keep(Part::Reserve);
        let holds_a_tenth = |l: &Login| !l.held && l.left(self.now) >= TENTH;
        let leaves_the_reserve = |login: &Login| {
            login.left(self.now + HOUR) > TENTH
                || self
                    .logins
                    .iter()
                    .any(|other| other.id != login.id && holds_a_tenth(other))
        };
        self.logins
            .iter()
            .filter(|l| l.client == client && Some(&l.id) != empty)
            .filter(|l| !l.held && l.left(self.now) > 0)
            .filter(|l| !reserved || leaves_the_reserve(l))
            .min_by_key(|l| {
                let nearly_full = l.five_hours.is_some_and(|five| ALL - five.used <= TENTH);
                (
                    nearly_full && keep(Part::FiveHours),
                    l.week.resets.is_none() && keep(Part::Unscheduled),
                    l.week.resets.filter(|_| keep(Part::SoonestReset)),
                    &l.id,
                )
            })
            .map(|l| &l.id)
    }

    /// The login that Vapor gives it.
    fn give(&mut self, client: ProviderKind, empty: Option<&AccountId>) -> Option<Lease> {
        let holders = self
            .mission
            .then(|| reserve_holders(self.ledger.accounts(), self.now));
        let request = AcquireLeaseRequest {
            session_id: SessionId("session".into()),
            host_id: HostId("here".into()),
            provider: client,
            tier: ModelTier::Standard,
            exclude_accounts: empty.into_iter().cloned().collect(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 4 * WEEK,
        };
        self.ledger.acquire_with_selection(
            &request,
            self.now,
            &RoutingPolicy::default(),
            LeaseSelection {
                reserve: holders.as_deref(),
                ..Default::default()
            },
        )
    }
}

/// Counts how often each part of the rule decided which login a session got.
fn simulate(seed: u64, decided: &mut [usize; PARTS.len()]) {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut pool = Pool::new(&mut rng);
    let mut sessions: Vec<(Lease, u64)> = Vec::new();
    for tick in 1..=3 * WEEK / TICK {
        pool.now += TICK;
        let now = pool.now;
        if rng.random_bool(0.004) {
            pool.mission = !pool.mission;
        }
        if rng.random_bool(0.01) {
            let which = rng.random_range(0..pool.logins.len());
            pool.hold_or_release(which);
        }
        for login in &mut pool.logins {
            login.week.start_over(now);
            login.five_hours.iter_mut().for_each(|l| l.start_over(now));
        }
        for (lease, _) in &sessions {
            let amount = rng.random_range(10..50);
            let login = pool.login(&lease.account_id);
            login.week.take(amount, now, WEEK);
            if let Some(five_hours) = &mut login.five_hours {
                five_hours.take(12 * amount, now, FIVE_HOURS);
            }
        }
        for login in &pool.logins {
            pool.ledger
                .update_account_usage(&login.id, login.reading(now));
            pool.ledger.sync_meter_readiness(&login.id, now);
        }

        // A session goes on with another login once its own is empty.
        let mut asking = Vec::new();
        for (lease, ends) in std::mem::take(&mut sessions) {
            if ends > now && pool.login(&lease.account_id).left(now) > 0 {
                sessions.push((lease, ends));
                continue;
            }
            pool.ledger.release(lease.token);
            if ends > now {
                asking.push((lease.provider, Some(lease.account_id), ends));
            }
        }
        if rng.random_bool(0.45) {
            let client = if rng.random_bool(0.7) {
                ProviderKind::Claude
            } else {
                ProviderKind::Codex
            };
            asking.push((client, None, now + rng.random_range(TICK..16 * TICK)));
        }
        for (client, empty, ends) in asking {
            let named = pool.named(client, empty.as_ref(), None).cloned();
            for (times, part) in decided.iter_mut().zip(PARTS) {
                let other = pool.named(client, empty.as_ref(), Some(part));
                *times += usize::from(other != named.as_ref());
            }
            let lease = pool.give(client, empty.as_ref());
            let given = lease.as_ref().map(|lease| lease.account_id.clone());
            assert_eq!(given, named, "seed {seed}, tick {tick}");
            sessions.extend(lease.map(|lease| (lease, ends)));
        }
    }
    pool.ledger.verify_invariants().unwrap();
}

// [usage.order]
#[test]
fn every_session_gets_the_login_that_the_rule_names() {
    let mut decided = [0; PARTS.len()];
    for seed in 0..6 {
        simulate(seed, &mut decided);
    }
    // A part that never decides could go missing without anybody noticing.
    assert!(decided.iter().all(|times| *times > 0), "{decided:?}");
}
