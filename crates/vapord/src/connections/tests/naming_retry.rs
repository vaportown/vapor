// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct RecoverableStore {
    inner: Arc<dyn SecretStore>,
    unavailable: AtomicBool,
    attempts: AtomicUsize,
}

impl SecretStore for RecoverableStore {
    fn backend(&self) -> vapor_os::secrets::Backend {
        self.inner.backend()
    }
    fn keys(&self) -> std::io::Result<Vec<String>> {
        let unavailable = self.unavailable.load(Ordering::Acquire);
        self.attempts.fetch_add(1, Ordering::Release);
        if unavailable {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.inner.keys()
    }
    fn get(&self, key: &str) -> std::io::Result<Option<SecretBytes>> {
        self.inner.get(key)
    }
    fn put(&self, key: &str, item: &SecretBytes) -> std::io::Result<()> {
        self.inner.put(key, item)
    }
    fn delete(&self, key: &str) -> std::io::Result<bool> {
        self.inner.delete(key)
    }
}

fn fixture() -> (DaemonState, Arc<RecoverableStore>) {
    let store = Arc::new(RecoverableStore {
        inner: store_of(&daemon(true)),
        unavailable: true.into(),
        attempts: 0.into(),
    });
    let state = restarted(store.clone()).with_plugins(crate::plugins::PluginRegistry::default());
    let task = serde_json::from_value(json!({
        "id":"retry-name", "session_id":"local", "title":"fixture", "prompt":"",
        "provider":"codex","cwd":"/fixture","project":"fixture","rex_session":"",
        "state":"working","headline":"","created_at_secs":1,"updated_at_secs":1,
        "origin":"terminal","facets":{"session-art":{"source":"fixture"}}
    }))
    .unwrap();
    state.hold_tasks().upsert(task);
    (state, store)
}

fn report(state: &DaemonState, title: &str) {
    state.emit_event(vapor_proto::PoolEvent::SessionTitle {
        session_id: vapor_proto::SessionId("local".into()),
        title: title.into(),
    });
}

// Async name checks also use the blocking pool. Advance only Tokio's clock while
// letting that pool settle; the wall deadline detects a missing retry.
pub(super) async fn until(test: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(2);
    while !test() {
        assert!(
            Instant::now() < end,
            "the naming worker did not make progress"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_automatic_name_recovers_without_another_terminal_title() {
    let (state, store) = fixture();
    report(&state, "Latest task name");
    until(|| store.attempts.load(Ordering::Acquire) > 0).await;
    assert_eq!(state.get_task("retry-name").unwrap().title, "fixture");
    store.unavailable.store(false, Ordering::Release);
    until(|| state.get_task("retry-name").unwrap().title == "Latest task name").await;
}
