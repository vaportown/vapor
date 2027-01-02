// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! When Vapor reads what is left on every login. It starts each client for that, so it takes
//! its time. But a session that waits for a login goes on only once a reading shows room.

use super::*;
use vapor_core::ranking::{account_limit_until, left_at, lifts_at};
use vapor_proto::{ModelUsage, RefreshedLogin, UsageSnapshot};

/// Only native meters accepted by this pass. Two passes can share a
/// timestamp, and a failed read can leave the previous meter on screen.
pub(super) type Fresh = BTreeMap<AccountId, (u64, UsageSnapshot, Option<ModelUsage>)>;

/// A refresh selects current logins after expired limits have lifted.
/// A rotation must stick to the registrations it chose before waiting.
pub(super) enum Request<'a> {
    All,
    Rotation(&'a rotation_probe::Candidates),
    Refresh {
        provider: ProviderKind,
        selected: &'a mut rotation_probe::Candidates,
        fresh: &'a mut Fresh,
    },
}

/// [usage.actions] A sign-out or a hold can arrive without a meter.
/// An empty meter cannot answer a refresh or reopen a full login.
/// An automatic read can identify a per-token login by its lack of
/// limits when there is no active limit to protect.
pub(super) fn incomplete(
    current: &AccountRecord,
    next: &AccountRecord,
    now: u64,
    refresh: bool,
) -> bool {
    let Some(read) = &next.usage else {
        return false;
    };
    if left_at(next, now).is_none() {
        return refresh || vapor_core::ranking::account_limit(current, now);
    }
    // A Codex short window with room says nothing about a full week,
    // and vice versa. Claude keeps missing limits with their payer in
    // retain_claude_limits. Antigravity has groups and Grok a single limit.
    if current.provider != ProviderKind::Codex {
        return false;
    }
    let Some(old) = &current.usage else {
        return false;
    };
    [
        (&old.five_hour, &read.five_hour),
        (&old.weekly, &read.weekly),
    ]
    .into_iter()
    .any(|(prior, reported)| {
        prior.as_ref().is_some_and(|window| {
            vapor_core::ranking::window_limited(window, old.observed_at_secs, now)
        }) && reported
            .as_ref()
            .is_none_or(|window| window.resets_at_secs.is_some_and(|reset| reset <= now))
    })
}

/// So long after the time that a provider names, its meter has started anew.
const AFTER_RESET: Duration = Duration::from_secs(5);

/// How long until the first login at its limit has had its reset, by what is known now.
fn until_a_reset<'a>(logins: impl Iterator<Item = &'a AccountRecord>, now: u64) -> Duration {
    logins
        .flat_map(|login| [account_limit_until(login, now), lifts_at(&login.readiness)])
        .flatten()
        .filter(|&end| end > now)
        .min()
        .map_or(Duration::MAX, |end| {
            Duration::from_secs(end - now) + AFTER_RESET
        })
}

impl DaemonState {
    /// [usage.actions] Use the scoped pass so a read can't claim a reset,
    /// renew a login, or start clients belonging to another subscription.
    pub(crate) async fn refresh_usage(
        &self,
        provider: ProviderKind,
        programs: crate::probe::Programs,
    ) -> io::Result<Vec<RefreshedLogin>> {
        self.subscription_access()?;
        // Wait for the lock in the request. Only a pass that has started
        // should survive the caller leaving.
        let mut guard =
            tokio::time::timeout(PROBE_REPLY_WAIT, self.inner.probe_lock.clone().lock_owned())
                .await
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Another usage read is in progress.",
                    )
                })?;
        let state = self.clone();
        spawn_background(async move {
            let mut fresh = Fresh::new();
            let selected = guard.insert(rotation_probe::Candidates::new());
            state
                .probe_locked(
                    &state.effective_home_dir(),
                    &programs,
                    Request::Refresh {
                        provider,
                        selected,
                        fresh: &mut fresh,
                    },
                )
                .await?;
            let ledger = state.inner.ledger.read().await;
            let now = Self::now_secs();
            let mut result = Vec::with_capacity(selected.len());
            for id in selected.keys() {
                let Some(mut account) = ledger
                    .get_account(id)
                    .cloned()
                    .filter(|row| row.provider == provider && state.local_login(row))
                else {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "The login changed during the read.",
                    ));
                };
                only_shown(&mut account);
                let details = match fresh.remove(id) {
                    Some((version, usage, details))
                        if ledger.account_revision(id) == Some(version)
                            && account.usage.as_ref() == Some(&usage)
                            // Zero left is a reading. An empty reply or a
                            // window that reset during the pass is not.
                            && left_at(&account, now).is_some() =>
                    {
                        details
                    }
                    _ => {
                        account.usage = None;
                        None
                    }
                };
                result.push(RefreshedLogin { account, details });
            }
            Ok(result)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Reads every login once per `interval`, and once more right after a reset.
    pub fn spawn_prober(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        spawn_background(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate first tick at t=0.
            ticker.tick().await;
            loop {
                let reset = {
                    let ledger = state.inner.ledger.read().await;
                    until_a_reset(ledger.accounts(), Self::now_secs())
                };
                let _ = tokio::time::timeout(reset, ticker.tick()).await;
                if state.allow_subscriptions().is_ok()
                    && let Err(err) = state.probe_local_usage().await
                {
                    eprintln!("vapord: background usage probe failed: {err}");
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::ranking::LIMIT_SEEN;
    use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};

    const NOW: u64 = 1_800_000_000;

    fn login(id: &str, used: u16, reset: u64) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: NOW - 5,
                five_hour: Some(QuotaWindow {
                    used: BasisPoints(used),
                    resets_at_secs: Some(reset),
                    window_secs: 18_000,
                }),
                ..Default::default()
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    // [usage.actions] A client with only retired or remote logins has
    // no usage to read on this host.
    #[tokio::test]
    async fn refresh_skips_retired_and_remote_logins() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut retired = login(&format!("codex:managed:{}", "4".repeat(64)), 10, NOW);
        retired.provider = ProviderKind::Codex;
        let mut remote = login("codex:elsewhere", 20, NOW);
        remote.provider = ProviderKind::Codex;
        remote.pinned_host = Some(vapor_proto::HostId("elsewhere".into()));
        for row in [retired, remote] {
            state.ledger().write().await.upsert_account(row);
        }
        let never = "/missing/unused";
        let result = state
            .refresh_usage(
                ProviderKind::Codex,
                crate::probe::programs(never, never, never),
            )
            .await
            .unwrap();
        assert!(result.is_empty());
    }

    // [usage.actions] A queued refresh that cannot get the probe lock leaves
    // no work behind and never answers with a saved reading.
    #[tokio::test(start_paused = true)]
    async fn a_busy_reader_refuses_a_refresh_without_returning_storage() {
        let state = DaemonState::new(Default::default(), None, None);
        let _reading = state.inner.probe_lock.lock().await;
        let result = state
            .refresh_usage(ProviderKind::Grok, crate::probe::Programs::installed())
            .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!state.has_read_logins());
    }

    /// The reading before this reset came five seconds too early. The next one was three
    /// minutes away, and every session that waited for this login stood still until then.
    #[test]
    fn a_full_login_is_read_again_right_after_its_reset() {
        let full = login("claude:a", 10_000, NOW + 5);
        let later = login("claude:b", 10_000, NOW + 7_200);
        let room = login("claude:c", 9_900, NOW + 1);
        let logins = [later, full, room];
        assert_eq!(until_a_reset(logins.iter(), NOW), Duration::from_secs(10));
        let next = Duration::from_secs(7_200);
        assert_eq!(until_a_reset(logins.iter(), NOW + 5), next);
        assert_eq!(until_a_reset(logins[2..].iter(), NOW), Duration::MAX);
    }

    /// The meter can lag behind the refusal that a session got.
    #[test]
    fn a_login_that_only_a_session_found_full_is_read_when_its_limit_ends() {
        let mut refused = login("claude:a", 9_900, NOW + 7_200);
        refused.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(NOW + 3_600),
            reason: LIMIT_SEEN.into(),
        };
        let wait = until_a_reset([&refused].into_iter(), NOW);
        assert_eq!(wait, Duration::from_secs(3_605));
    }
}
