// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A new sign-in or freed slot can make a switch possible before the next
//! reset. Only a parked session samples availability. A sample is a reason
//! to run the normal selection again, never permission to launch or type.

use super::*;

type Ready = BTreeMap<AccountId, (u32, u32)>;

pub(super) struct Watch {
    ready: Ready,
    next: Instant,
    pending: Option<mpsc::Receiver<Vec<AccountRecord>>>,
    images: bool,
}

impl Watch {
    pub(super) fn new<T: PoolTransport + 'static>(
        runner: &PtySessionRunner<T>,
        current: &AccountRecord,
        images: bool,
        accounts: &[AccountRecord],
    ) -> Self {
        Self {
            ready: eligible(runner, current, images, accounts),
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
            return result.is_ok_and(|accounts| {
                self.update(eligible(runner, current, self.images, &accounts))
            });
        }
        if now >= self.next {
            self.next = now + interval(runner.config.pace);
            let transport = Arc::clone(&runner.transport);
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("vapor-availability".into())
                .spawn(move || {
                    if let Ok(accounts) = transport.list_accounts() {
                        let _ = tx.send(accounts);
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
    accounts: &[AccountRecord],
) -> Ready {
    let now = now_secs();
    let excluded = runner.still_limited(now);
    accounts
        .iter()
        .filter(|a| {
            a.id != current.id
                && (a.provider == current.provider || runner.config.allow_cross_provider)
                && vapor_core::ranking::is_account_eligible(
                    a,
                    &runner.config.host_id,
                    &excluded,
                    images,
                    now,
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
    use crate::swap::tests::codex_account;

    fn account(id: &str) -> AccountRecord {
        codex_account(id, id, std::path::Path::new("/tmp"), false)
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
        let pool = [
            current.clone(),
            other,
            pinned,
            text_only,
            signed_out,
            refused,
        ];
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
    fn unchanged_or_busier_accounts_do_not_cause_repeated_launches() {
        let runner = runner();
        let a = account("a");
        let mut watch = Watch::new(&runner, &a, false, &[]);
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
    fn a_slow_or_failed_probe_keeps_the_last_snapshot_and_reset_timer() {
        let runner = runner();
        let a = account("a");
        let b = account("b");
        runner.transport.upsert_account(b.clone()).unwrap();
        let (mut park, wait) = runner.park_at_limit(&a, false, 7);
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
        tx.send(vec![b]).unwrap();
        assert!(!park.watch.changed(now, &runner, &a));
        assert_eq!(park.rewalk_at, deadline);
    }
}
