// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Several sessions can meet one Codex limit together. Only callers waiting on
//! the same enrollment revision can share the result of an automatic check.

use super::*;

type Key = (AccountId, u64);
type Reply = Result<ClaimResetResponse, (io::ErrorKind, String)>;

#[derive(Default)]
pub(super) struct Checks(StdMutex<BTreeMap<Key, broadcast::Sender<Reply>>>);

/// The worker owns the entry even if every wrapper stops waiting.
struct Entry {
    checks: Arc<Checks>,
    key: Key,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.checks
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

impl Checks {
    fn subscribe(
        self: &Arc<Self>,
        key: Key,
        check: impl Future<Output = io::Result<ClaimResetResponse>> + Send + 'static,
    ) -> broadcast::Receiver<Reply> {
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = pending.get(&key) {
            return sender.subscribe();
        }
        let (sender, receiver) = broadcast::channel(1);
        pending.insert(key.clone(), sender.clone());
        drop(pending);
        let entry = Entry {
            checks: self.clone(),
            key,
        };
        spawn_background(async move {
            let reply = check.await.map_err(|e| (e.kind(), e.to_string()));
            // Close admission before publishing. A later limit needs a new check.
            drop(entry);
            let _ = sender.send(reply);
        });
        receiver
    }

    pub(super) async fn join(
        self: &Arc<Self>,
        key: Key,
        check: impl Future<Output = io::Result<ClaimResetResponse>> + Send + 'static,
    ) -> io::Result<ClaimResetResponse> {
        self.subscribe(key, check)
            .recv()
            .await
            .map_err(|_| io::Error::other("The Codex reset check stopped before replying."))?
            .map_err(|(kind, error)| io::Error::new(kind, error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    // spec[verify harness.identity.not-fungible]
    #[tokio::test]
    async fn a_disconnected_first_caller_cannot_restart_or_redirect_a_check() {
        let checks = Arc::new(Checks::default());
        let key = (AccountId("codex:a".into()), 7);
        let (finish, wait) = oneshot::channel();
        let first = checks.subscribe(key.clone(), async {
            wait.await.unwrap();
            Err(io::ErrorKind::Interrupted.into())
        });
        drop(first);
        let mut peer = checks.subscribe(key.clone(), async { panic!("duplicate check") });
        for separate in [(key.0.clone(), 8), (AccountId("codex:b".into()), 7)] {
            let error = checks
                .join(separate, async { Err(io::ErrorKind::TimedOut.into()) })
                .await
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        }
        finish.send(()).unwrap();
        assert_eq!(
            peer.recv().await.unwrap().unwrap_err().0,
            io::ErrorKind::Interrupted
        );
        assert!(checks.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_worker_releases_every_waiter_and_allows_a_retry() {
        let checks = Arc::new(Checks::default());
        let key = (AccountId("codex:a".into()), 1);
        let mut first = checks.subscribe(key.clone(), async { panic!("simulated interruption") });
        let mut peer = checks.subscribe(key.clone(), async { panic!("duplicate check") });
        assert!(first.recv().await.is_err());
        assert!(peer.recv().await.is_err());
        let error = checks
            .join(key, async { Err(io::ErrorKind::InvalidData.into()) })
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(checks.0.lock().unwrap().is_empty());
    }
}
