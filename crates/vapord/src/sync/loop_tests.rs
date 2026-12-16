// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run the daemon's sync loop in virtual time. The sync worker is replaced by
//! the store's own exchange against a relay that counts what it receives.
use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use vapor_store::VaporStore;
use vapor_store::replication::{ReplicaTransport, UploadKind, exchange_reviewed};

#[derive(Default)]
struct Relay {
    pushes: AtomicUsize,
}

impl ReplicaTransport for Relay {
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        _mime: &str,
    ) -> Result<Vec<u8>, String> {
        let reply = if path.starts_with("/api/relay/v1/sync/pull") {
            serde_json::json!({"headSeq":0,"watermarkSeq":0,"changes":[]})
        } else {
            assert_eq!((method, path), ("POST", "/api/relay/v1/sync/push"));
            self.pushes.fetch_add(1, Ordering::SeqCst);
            let sent: vapor_proto::SyncPushRequest = serde_json::from_slice(&body).unwrap();
            serde_json::json!({"accepted":sent.ops.len(),"serverSeq":0})
        };
        Ok(reply.to_string().into_bytes())
    }
}

/// What the loop asked the worker for: pull, push, and the cached device.
type Asked = (bool, bool, Option<String>);

struct Fixture {
    _dir: tempfile::TempDir,
    state: DaemonState,
    db: VaporStore,
    relay: Arc<Relay>,
    asked: watch::Receiver<Vec<Asked>>,
    record: watch::Sender<Vec<Asked>>,
    refusals: Arc<Mutex<VecDeque<String>>>,
    said: Arc<Mutex<Vec<String>>>,
    stop: watch::Sender<bool>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        Default::default(),
        Some(dir.path().join("state.json")),
        None,
    );
    let db = state.vapor_store().unwrap();
    db.bind_sync_account("https://relay.invalid/", "owner")
        .unwrap();
    let (record, asked) = watch::channel(Vec::new());
    Fixture {
        _dir: dir,
        state,
        db,
        relay: Arc::default(),
        asked,
        record,
        refusals: Arc::default(),
        said: Arc::default(),
        stop: watch::channel(false).0,
    }
}

impl Fixture {
    /// The loop under test. It ends when the test sends `stop`.
    fn sync(&self) -> impl Future<Output = ()> + use<> {
        let config = RelayConfig {
            relay_url: "https://relay.invalid".into(),
            token: "synthetic".into(),
            host_id: "fixture".into(),
            host_name: "fixture".into(),
        };
        let (db, relay) = (self.db.clone(), self.relay.clone());
        let (record, refusals) = (self.record.clone(), self.refusals.clone());
        let worker = move |input: String| {
            let (db, relay) = (db.clone(), relay.clone());
            let (record, refusals) = (record.clone(), refusals.clone());
            async move {
                let job: Job = serde_json::from_str(&input).unwrap();
                let refusal = refusals.lock().unwrap().pop_front();
                let reply = match refusal {
                    Some(refusal) => Err(refusal),
                    None => exchange_reviewed(&*relay, &db, "device-1", job.pull, job.push).await,
                };
                record.send_modify(|asked| asked.push((job.pull, job.push, job.device)));
                Ok(serde_json::to_string(&reply).unwrap())
            }
        };
        let said = self.said.clone();
        let say = move |line: String| said.lock().unwrap().push(line);
        let stop = self.stop.subscribe();
        run_with(config, self.state.clone(), stop, worker, say)
    }

    async fn exchanges(&self, count: usize) -> Vec<Asked> {
        let mut asked = self.asked.clone();
        let seen = asked.wait_for(|seen| seen.len() >= count).await.unwrap();
        seen.clone()
    }

    fn post(&self) {
        self.db
            .forum_post("project", None, "topic", "author", "body", 1)
            .unwrap();
    }

    fn approve_queued(&self) {
        let view = self.db.sync_upload_preview().unwrap();
        self.db
            .set_sync_uploads(&view.revision, &[UploadKind::Forum], &[])
            .unwrap();
    }

    fn notices(&self) -> usize {
        let said = self.said.lock().unwrap();
        said.iter()
            .filter(|line| line.contains("waiting for your choice"))
            .count()
    }
}

#[tokio::test(start_paused = true)]
async fn held_edits_make_no_push_call_until_a_choice_wakes_the_loop() {
    let fx = fixture();
    fx.post();
    let drive = async {
        // The first cycle pulls. Nothing is approved, so nothing is sent.
        assert_eq!(fx.exchanges(1).await, [(true, true, None)]);
        tokio::time::sleep(IDLE * 6 + Duration::from_millis(100)).await;
        assert_eq!(fx.exchanges(1).await.len(), 1);
        assert_eq!(fx.relay.pushes.load(Ordering::SeqCst), 0);
        assert_eq!(fx.db.outbox_len().unwrap(), 2);

        fx.approve_queued();
        fx.state.sync_wake().notify_one();
        let chosen = tokio::time::Instant::now();
        // A wake also pulls. An idle poll alone would send without pulling.
        let asked = fx.exchanges(2).await;
        assert_eq!(asked[1], (true, true, Some("device-1".into())));
        assert!(chosen.elapsed() <= COALESCE);
        assert_eq!(fx.relay.pushes.load(Ordering::SeqCst), 1);
        assert_eq!(fx.db.outbox_len().unwrap(), 0);
        assert_eq!(fx.state.sync_activity().push_problem, None);
        fx.stop.send(true).unwrap();
    };
    tokio::join!(fx.sync(), drive);
}

#[tokio::test(start_paused = true)]
async fn held_edits_that_appear_later_are_named_once_each_time() {
    let fx = fixture();
    let check = HELD_CHECK + IDLE * 2;
    let drive = async {
        fx.exchanges(1).await;
        tokio::time::sleep(check).await;
        assert_eq!(fx.notices(), 0);

        fx.post();
        tokio::time::sleep(check).await;
        assert_eq!(fx.notices(), 1);
        // More held edits, and every poll in between, add no line.
        fx.post();
        tokio::time::sleep(check * 3).await;
        assert_eq!(fx.notices(), 1);

        fx.approve_queued();
        fx.state.sync_wake().notify_one();
        fx.exchanges(2).await;
        tokio::time::sleep(check).await;
        assert_eq!(fx.db.outbox_len().unwrap(), 0);
        assert_eq!(fx.notices(), 1);

        fx.post();
        tokio::time::sleep(check).await;
        assert_eq!(fx.notices(), 2);
        fx.stop.send(true).unwrap();
    };
    tokio::join!(fx.sync(), drive);
}

// A queue that empties and fills again between two previews still names
// the edits held after it.
#[tokio::test(start_paused = true)]
async fn held_edits_after_a_quick_upload_are_named_when_the_pause_ends() {
    let fx = fixture();
    let drive = async {
        fx.exchanges(1).await;
        fx.post();
        tokio::time::sleep(HELD_CHECK + IDLE * 2).await;
        assert_eq!(fx.notices(), 1);

        fx.approve_queued();
        fx.state.sync_wake().notify_one();
        fx.exchanges(2).await;
        tokio::time::sleep(IDLE * 2).await;
        assert_eq!(fx.db.outbox_len().unwrap(), 0);
        fx.post();
        tokio::time::sleep(HELD_CHECK + IDLE * 2).await;
        assert_eq!(fx.notices(), 2);
        fx.stop.send(true).unwrap();
    };
    tokio::join!(fx.sync(), drive);
}

#[tokio::test(start_paused = true)]
async fn a_device_mismatch_forgets_the_cached_device() {
    let fx = fixture();
    let drive = async {
        fx.exchanges(1).await;
        fx.refusals
            .lock()
            .unwrap()
            .push_back(DEVICE_MISMATCH.into());
        fx.state.sync_wake().notify_one();
        let devices: Vec<_> = fx
            .exchanges(3)
            .await
            .into_iter()
            .map(|asked| asked.2)
            .collect();
        assert_eq!(devices, [None, Some("device-1".into()), None]);
        fx.stop.send(true).unwrap();
    };
    tokio::join!(fx.sync(), drive);
}
