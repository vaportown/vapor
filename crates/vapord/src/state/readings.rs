// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! When Vapor reads what is left on every login. It starts each client for that, so it takes
//! its time. But a session that waits for a login goes on only once a reading shows room.

use super::*;
use vapor_core::ranking::{account_limit_until, lifts_at};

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
