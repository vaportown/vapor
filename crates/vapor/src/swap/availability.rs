// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A new sign-in, freed slot, or policy change can make a switch possible before the next
//! reset. Only a parked session samples availability. A sample is a reason
//! to run the normal selection again, never permission to launch or type.

use super::*;

type Ready = BTreeMap<AccountId, (u32, u32)>;

/// The last list consulted before a lease request. The time matters if
/// a meter resets while a replacement is still starting.
#[derive(Default)]
pub(super) struct Snapshot {
    pub(super) accounts: Vec<AccountRecord>,
    at: u64,
    same_client: bool,
}

impl Snapshot {
    fn read(
        transport: &impl PoolTransport,
        pool: Option<&Path>,
        previous: bool,
    ) -> Result<Self, String> {
        let at = now_secs();
        let accounts = transport.list_accounts()?;
        let same_client = pool.and_then(saved_same_client).unwrap_or(previous);
        Ok(Self {
            accounts,
            at,
            same_client,
        })
    }

    fn allows(
        &self,
        config: &RunnerConfig,
        current: ProviderKind,
        candidate: ProviderKind,
    ) -> bool {
        current == candidate || (config.allow_cross_provider && !self.same_client)
    }
}

// The account list omits the policy. The local daemon saves its effective
// choice atomically with the pool. Only the daemon can grant a switch.
fn saved_same_client(path: &Path) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Pool {
        policy: vapor_core::contracts::RoutingPolicy,
    }
    let bytes = std::fs::read(path).ok()?;
    let pool: Pool = serde_json::from_slice(&bytes).ok()?;
    Some(!pool.policy.allow_cross_provider)
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    fn policy_file(&self) -> Option<PathBuf> {
        if !self.config.allow_cross_provider {
            return None;
        }
        if let Some((home, _)) = &self.config.started {
            return home
                .is_absolute()
                .then(|| crate::daemon::default_state_path(home));
        }
        (self.local_access.is_some() || self.rex_recovery)
            .then(crate::client::LocalPoolStore::default_path)
            .filter(|path| path.is_absolute())
    }

    pub(super) fn sample_for_lease(
        &self,
        req: &AcquireLeaseRequest,
        initial: bool,
        before: &mut Snapshot,
    ) -> Result<(), String> {
        // Sample before asking for a lease. An arrival between a failed
        // request and the wait notice must be new to the next check.
        // Even a pinned client can have logins with different models.
        let needs_list = (initial && self.initial_account().is_some())
            || self.config.started.is_some()
            || req.provider == ProviderKind::Claude
            || req.allow_cross_provider;
        if needs_list || !initial {
            let pool = if initial { None } else { self.policy_file() };
            match Snapshot::read(self.transport.as_ref(), pool.as_deref(), before.same_client) {
                Ok(sample) => *before = sample,
                Err(err) if needs_list => return Err(err),
                Err(_) => {} // Only the availability check needed this list.
            }
        }
        Ok(())
    }

    /// Keep the earliest known reset as a fallback while looking for newly
    /// available capacity. Use the same snapshot for both decisions.
    pub(super) fn park_at_limit(
        &self,
        active: &AccountRecord,
        images: bool,
        generation: u64,
        before: &Snapshot,
    ) -> (Park, Duration) {
        let current = &active.id;
        let now = now_secs();
        let pace = self.config.pace;
        let mut soonest: Option<u64> = None;
        let mut consider = |at: u64| {
            if at > now {
                soonest = Some(soonest.map_or(at, |s| s.min(at)));
            }
        };
        for (id, until) in self.limited.borrow().iter() {
            if id != current {
                consider(*until);
            }
        }
        for account in before.accounts.iter().filter(|a| &a.id != current) {
            if !before.allows(&self.config, active.provider, account.provider) {
                continue;
            }
            match &account.readiness {
                AccountReadiness::Limited {
                    resets_at_secs: Some(at),
                    ..
                } => consider(*at),
                AccountReadiness::Ready => {
                    if let Some(at) = limit_lifts_at(account, now) {
                        consider(at);
                    }
                }
                _ => {}
            }
        }
        let wait = rewalk_delay(soonest.map(|at| Duration::from_secs(at - now)), pace);
        let watch = Watch::new(self, active, images, before);
        (Park::new(Instant::now() + wait, generation, watch), wait)
    }
}

pub(super) struct Watch {
    ready: Ready,
    next: Instant,
    pending: Option<mpsc::Receiver<Snapshot>>,
    same_client: bool,
    images: bool,
}

impl Watch {
    pub(super) fn new<T: PoolTransport + 'static>(
        runner: &PtySessionRunner<T>,
        current: &AccountRecord,
        images: bool,
        before: &Snapshot,
    ) -> Self {
        Self {
            ready: eligible(runner, current, images, before),
            same_client: before.same_client,
            next: Instant::now() + interval(runner.config.pace),
            pending: None,
            images,
        }
    }

    // The PTY owner never waits for the host. One lookup at a time, with
    // the original reset timer still live even if the host stops responding.
    pub(super) fn changed<T: PoolTransport + 'static>(
        &mut self,
        now: Instant,
        runner: &PtySessionRunner<T>,
        current: &AccountRecord,
    ) -> bool {
        if let Some(rx) = &self.pending {
            let result = rx.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) {
                return false;
            }
            self.pending = None;
            self.next = now + interval(runner.config.pace);
            // A failed read must not manufacture an empty pool followed by
            // a recovery. Keep the last successful snapshot until the next one.
            return result.is_ok_and(|sample| {
                self.same_client = sample.same_client;
                let own = runner.own_login_returned(current, &sample.accounts, sample.at);
                self.update(eligible(runner, current, self.images, &sample)) || own
            });
        }
        if now >= self.next {
            self.next = now + interval(runner.config.pace);
            let transport = Arc::clone(&runner.transport);
            let pool = runner.policy_file();
            let previous = self.same_client;
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("vapor-availability".into())
                .spawn(move || {
                    if let Ok(sample) =
                        Snapshot::read(transport.as_ref(), pool.as_deref(), previous)
                    {
                        let _ = tx.send(sample);
                    }
                })
                .is_ok()
            {
                self.pending = Some(rx);
            }
        }
        false
    }

    fn update(&mut self, ready: Ready) -> bool {
        let improved = ready.iter().any(|(id, (total, frontier))| {
            self.ready
                .get(id)
                .is_none_or(|(prev, prior_frontier)| total < prev || frontier < prior_frontier)
        });
        self.ready = ready;
        improved
    }
}

fn interval(pace: Pace) -> Duration {
    pace.idle_recheck.max(Duration::from_secs(1))
}

fn eligible<T: PoolTransport + 'static>(
    runner: &PtySessionRunner<T>,
    current: &AccountRecord,
    images: bool,
    sample: &Snapshot,
) -> Ready {
    let excluded = runner.still_limited(sample.at);
    sample
        .accounts
        .iter()
        .filter(|a| {
            a.id != current.id
                && sample.allows(&runner.config, current.provider, a.provider)
                && vapor_core::ranking::is_account_eligible(
                    a,
                    &runner.config.host_id,
                    &excluded,
                    images,
                    sample.at,
                )
        })
        .map(|a| {
            (
                a.id.clone(),
                (a.active_sessions, a.active_frontier_sessions),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::LocalPoolStore;

    fn account(id: &str) -> AccountRecord {
        AccountRecord {
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            facets: Default::default(),
        }
    }

    fn runner() -> PtySessionRunner<LocalPoolStore> {
        let mut config = RunnerConfig::new(ProviderKind::Codex, "/work");
        config.allow_cross_provider = false;
        PtySessionRunner::new(config, LocalPoolStore::in_memory())
    }

    #[test]
    fn only_a_usable_alternative_can_wake_a_parked_session() {
        let mut runner = runner();
        let current = account("a");
        let mut other = account("b");
        other.provider = ProviderKind::Claude;
        let mut pinned = account("c");
        pinned.pinned_host = Some(vapor_proto::HostId("other-host".into()));
        let mut text_only = account("d");
        text_only.supports_images = false;
        let mut signed_out = account("e");
        signed_out.readiness = AccountReadiness::SignedOut;
        let refused = account("f");
        runner
            .limited
            .borrow_mut()
            .insert(refused.id.clone(), u64::MAX);
        let pool = Snapshot {
            accounts: vec![
                current.clone(),
                other,
                pinned,
                text_only,
                signed_out,
                refused,
            ],
            at: now_secs(),
            same_client: false,
        };
        assert!(eligible(&runner, &current, true, &pool).is_empty());
        assert_eq!(
            eligible(&runner, &current, false, &pool),
            Ready::from([(AccountId("d".into()), (0, 0))])
        );
        runner.config.allow_cross_provider = true;
        assert_eq!(
            eligible(&runner, &current, true, &pool),
            Ready::from([(AccountId("b".into()), (0, 0))])
        );
    }

    #[test]
    fn allowing_another_client_wakes_a_parked_session_without_a_login_change() {
        let home = tempfile::tempdir().unwrap();
        let path = crate::daemon::default_state_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let save = |allow| {
            let policy = vapor_core::contracts::RoutingPolicy {
                allow_cross_provider: allow,
                ..Default::default()
            };
            std::fs::write(&path, serde_json::json!({"policy": policy}).to_string()).unwrap();
        };
        let mut runner = runner();
        runner.config.provider = ProviderKind::Claude;
        runner.config.allow_cross_provider = true;
        runner.config.started = Some((
            home.path().into(),
            vapor_proto::dispatch::Started {
                family: vapor_proto::home::Family::Opus,
                effort: None,
            },
        ));
        let mut current = account("claude:a");
        current.provider = ProviderKind::Claude;
        runner.transport.upsert_account(current.clone()).unwrap();
        runner.transport.upsert_account(account("codex:b")).unwrap();
        save(false);
        let mut before = Snapshot::default();
        let request = AcquireLeaseRequest {
            session_id: runner.config.session_id.clone(),
            host_id: runner.config.host_id.clone(),
            provider: current.provider,
            tier: runner.config.tier,
            exclude_accounts: vec![current.id.clone()],
            allow_cross_provider: true,
            allow_model_fallback: false,
            has_queued_images: false,
            ttl_secs: 300,
        };
        runner
            .sample_for_lease(&request, false, &mut before)
            .unwrap();
        let (park, _) = runner.park_at_limit(&current, false, 1, &before);
        let mut watch = park.watch;
        assert!(watch.ready.is_empty());
        let poll = |watch: &mut Watch| {
            // Wait for the worker's answer without sleeping or racing the next tick.
            let now = watch.next;
            assert!(!watch.changed(now, &runner, &current));
            let sample = watch.pending.take().unwrap().recv().unwrap();
            let (tx, rx) = mpsc::channel();
            tx.send(sample).unwrap();
            watch.pending = Some(rx);
            watch.changed(now, &runner, &current)
        };
        assert!(!poll(&mut watch));
        std::fs::write(&path, b"{").unwrap();
        assert!(!poll(&mut watch), "a failed read preserves the last policy");
        save(true);
        assert!(poll(&mut watch));
        assert!(!poll(&mut watch), "the same change cannot wake it twice");
        save(false);
        assert!(!poll(&mut watch));
        assert!(watch.ready.is_empty());
        assert!(runner.transport.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn unchanged_or_busier_accounts_do_not_cause_repeated_launches() {
        let runner = runner();
        let a = account("a");
        let mut watch = Watch::new(&runner, &a, false, &Snapshot::default());
        let ready = |n, f| Ready::from([(AccountId("b".into()), (n, f))]);
        assert!(watch.update(ready(1, 0)));
        assert!(!watch.update(ready(1, 0)));
        assert!(!watch.update(ready(2, 1)));
        assert!(watch.update(ready(2, 0)));
        assert!(watch.update(ready(1, 0)));
        assert!(!watch.update(Ready::new()));
        assert!(watch.update(ready(1, 0)));
    }

    #[test]
    fn retry_only_a_failed_start_once_without_replacing_the_reset_wait() {
        use SwitchMiss::{DidNotStart, Limited, ModelChange, StartupFailed};
        let runner = runner();
        let a = account("a");
        let (mut park, _) = runner.park_at_limit(&a, false, 7, &Snapshot::default());
        let normal = park.rewalk_at;
        let mut launch = StartupRetry::default();
        let misses = |kinds: &[SwitchMiss]| {
            kinds
                .iter()
                .map(|&kind| ("b".into(), kind))
                .collect::<Vec<_>>()
        };
        for ineligible in [
            vec![],
            vec![Limited],
            vec![DidNotStart],
            vec![ModelChange],
            vec![StartupFailed, DidNotStart],
            vec![ModelChange, StartupFailed],
        ] {
            assert!(!launch.schedule(&mut park, &misses(&ineligible)));
            assert_eq!(park.rewalk_at, normal);
            assert!(!launch.take());
        }
        let transient = misses(&[Limited, StartupFailed]);
        let now = Instant::now();
        assert!(launch.schedule(&mut park, &transient));
        assert!(park.rewalk_at >= now + Duration::from_secs(3));
        assert!(park.rewalk_at < normal);
        assert!(!launch.schedule(&mut park, &transient));
        assert!(launch.take());
        assert!(!launch.take());
        park.rewalk_at = normal;
        assert!(!launch.schedule(&mut park, &transient));
        assert_eq!(park.rewalk_at, normal);

        let earlier = Instant::now() + Duration::from_secs(1);
        park.rewalk_at = earlier;
        assert!(StartupRetry::default().schedule(&mut park, &transient));
        assert_eq!(park.rewalk_at, earlier);
    }

    #[test]
    fn a_slow_or_failed_probe_keeps_the_last_snapshot_and_reset_timer() {
        let runner = runner();
        let a = account("a");
        let b = account("b");
        let before = Snapshot {
            accounts: vec![b],
            at: now_secs(),
            same_client: false,
        };
        let (mut park, wait) = runner.park_at_limit(&a, false, 7, &before);
        assert_eq!(wait, runner.config.pace.rewalk_unknown);
        let deadline = park.rewalk_at;
        let now = park.watch.next;
        let (tx, rx) = mpsc::channel();
        park.watch.pending = Some(rx);
        assert!(!park.watch.changed(now, &runner, &a));
        assert!(park.watch.pending.is_some());
        drop(tx);
        assert!(!park.watch.changed(now, &runner, &a));
        assert!(park.watch.pending.is_none());
        assert!(park.watch.next > now);
        let (tx, rx) = mpsc::channel();
        park.watch.pending = Some(rx);
        tx.send(before).unwrap();
        assert!(!park.watch.changed(now, &runner, &a));
        assert_eq!(park.rewalk_at, deadline);
    }
}
