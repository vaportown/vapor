// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One local watch, off until the person chooses a folder and thresholds.
//! The saved watch and Needs you change in one transaction. Only a fresh
//! reading from the same directory can count towards recovery.

use super::{No, Reply};
use crate::notifications_v2::{note_written, now};
use crate::state::DaemonState;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify, oneshot, watch};
use vapor_core::capacity::{Change, observe};
use vapor_events::Trust;
use vapor_notify::{AnswerPath, Content, How, Need, Origin, Refs, Request, RequestAction, Urgency};
use vapor_os::disk::{self, Space};
use vapor_proto::home::{DiskAction, DiskReport, HomeReply, Refusal};
use vapor_store::disk_watch::Watch;
use vapor_store::notifications::{Write, fresh_id};

const PERIOD: Duration = Duration::from_secs(60);
const MAX_AGE_MS: u64 = 90_000;

#[derive(Debug, Default)]
pub(super) struct Monitor {
    wake: Notify,
    settings: Arc<Mutex<()>>,
    probe: Arc<Mutex<()>>,
    last: watch::Sender<Option<Sample>>,
}

#[derive(Debug)]
struct Sample {
    generation: String,
    at: u64,
    available: Option<u64>,
    retry_after: Option<u64>,
}

impl Sample {
    fn fresh(&self, watch: &Watch, at: u64) -> bool {
        self.generation == watch.generation
            && at.checked_sub(self.at).is_some_and(|age| age <= MAX_AGE_MS)
    }
}

fn failed(_: impl std::fmt::Display) -> No {
    No::new(
        Refusal::Failed,
        "Vapor couldn't read or save the disk watch. Run `vapor shepherd status` to check it.",
    )
}

async fn load(state: &DaemonState) -> Result<Option<Watch>, No> {
    let state = state.clone();
    crate::blocking::run(move || {
        state
            .vapor_store()
            .map_err(failed)?
            .disk_watch()
            .map_err(failed)
    })
    .await
    .map_err(failed)?
}

fn report(state: &DaemonState, w: Option<Watch>) -> HomeReply {
    let watch = w.map(|w| {
        let last = state.home_signal().disk.last.borrow();
        let sample = last.as_ref().filter(|s| s.fresh(&w, now().millis()));
        DiskReport {
            directory: w.directory,
            reserve_bytes: w.reserve,
            recover_bytes: w.recover,
            low_since_ms: w.low_since_ms,
            sampled_at_ms: sample.map(|s| s.at),
            update_pending: sample.is_some_and(|s| s.retry_after.is_some()),
            available_bytes: sample.and_then(|s| s.available),
        }
    });
    HomeReply::DiskWatch { watch }
}

// A stalled mount must never pin a runtime worker or hold up shutdown. One
// detached call at most, even through repeated attempts to enable a watch.
async fn probe(state: &DaemonState, directory: String) -> Option<Space> {
    let guard = state
        .home_signal()
        .disk
        .probe
        .clone()
        .try_lock_owned()
        .ok()?;
    let (send, receive) = oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let reading = disk::space(Path::new(&directory)).filter(|s| !s.ancestor);
            drop(guard);
            let _ = send.send(reading);
        })
        .ok()?;
    tokio::time::timeout(Duration::from_secs(2), receive)
        .await
        .ok()?
        .ok()?
}

fn change(state: &DaemonState, old: Option<&Watch>, next: Option<&Watch>) -> Result<(), No> {
    let db = state.vapor_store().map_err(failed)?;
    let write = Write {
        host: &state.host_id().0,
        request_id: None,
        writer: "",
        trust: Trust::Internal,
        now: now(),
    };
    let content = next.filter(|w| w.low_since_ms.is_some()).map(|_| warning());
    if !db
        .set_disk_watch(write, old, next, content)
        .map_err(failed)?
    {
        return Err(No::new(
            Refusal::Changed,
            "The watch changed. Run `vapor shepherd status`.",
        ));
    }
    note_written(state, &db);
    Ok(())
}

// Submit immediately. The HTTP caller can disconnect while the transaction is
// queued. Keep the next pause behind it even when the caller drops the reply.
fn submit<T: Send + 'static>(
    guard: tokio::sync::OwnedMutexGuard<()>,
    write: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, tokio::task::JoinError>> {
    crate::blocking::run(move || {
        let _guard = guard;
        write()
    })
}

pub(super) async fn act(state: &DaemonState, action: DiskAction) -> Reply {
    let settings = state.home_signal().disk.settings.clone().lock_owned().await;
    let old = load(state).await?;
    let next = match action {
        DiskAction::Status => return Ok(report(state, old)),
        DiskAction::Pause if old.is_none() => return Ok(report(state, None)),
        DiskAction::Pause => None,
        DiskAction::Watch {
            directory,
            reserve_bytes,
            recover_bytes,
        } => {
            if reserve_bytes == 0 || recover_bytes <= reserve_bytes {
                return Err(No::new(
                    Refusal::Failed,
                    "Choose a positive reserve and a larger recovery threshold.",
                ));
            }
            if let Some(w) = old.as_ref() {
                if (w.directory.as_str(), w.reserve, w.recover)
                    == (directory.as_str(), reserve_bytes, recover_bytes)
                {
                    return Ok(report(state, old));
                }
                return Err(No::new(
                    Refusal::InUse,
                    "Run `vapor shepherd pause` before changing the watch.",
                ));
            }
            if !Path::new(&directory).is_absolute() || directory.chars().any(char::is_control) {
                return Err(No::new(
                    Refusal::Failed,
                    "Choose an absolute folder path without control characters.",
                ));
            }
            let space = probe(state, directory.clone()).await.ok_or_else(|| {
                No::new(
                    Refusal::Failed,
                    "Choose a writable folder on a mounted volume.",
                )
            })?;
            Some(Watch {
                generation: fresh_id().map_err(failed)?,
                directory,
                identity: space.identity,
                reserve: reserve_bytes,
                recover: recover_bytes,
                low_since_ms: None,
            })
        }
    };
    let state = state.clone();
    submit(settings, move || {
        change(&state, old.as_ref(), next.as_ref())?;
        let monitor = &state.home_signal().disk;
        monitor.last.send_replace(None);
        monitor.wake.notify_one();
        Ok(report(&state, next))
    })
    .await
    .map_err(failed)?
}

fn warning() -> Content {
    Content {
        // No session waits on this decision. Present it as a review.
        need: Need::Review,
        origin: Origin { how: How::Declared, signal: "daemon".into() },
        urgency: Urgency::Active,
        title: "Disk space fell below your reserve.".into(),
        body: Some("Run `vapor shepherd status` to check the folder and space left. Dismiss hides this warning until the disk recovers and runs low again.".into()),
        detail: None,
        request: Some(Request {
            answer: None,
            actions: vec![RequestAction { id: "dismiss".into(), label: "Dismiss".into(), surfaces: Vec::new() }],
            answer_path: AnswerPath::Mailbox,
            expires: None,
        }),
        group: None,
        refs: Refs::default(),
    }
}

fn record(state: &DaemonState, w: &Watch, at: u64, available: Option<u64>) -> Result<(), No> {
    let last = &state.home_signal().disk.last;
    let (prev, retry) = last
        .borrow()
        .as_ref()
        .filter(|s| s.fresh(w, at) && s.at < at)
        .map(|s| (s.available, s.retry_after))
        .unwrap_or_default();
    let low = w.low_since_ms.is_some();
    let mut next = w.clone();
    next.low_since_ms = match observe(low, w.reserve, w.recover, prev, available) {
        Change::Open => Some(at),
        Change::Recover => None,
        Change::Keep => w.low_since_ms,
    };
    // A full disk can prevent writing the warning itself. Keep reporting
    // readings, but space out writes until either recovery or a successful save.
    let mut result = Ok(());
    let retry_after = if next == *w {
        None
    } else if retry.is_some_and(|deadline| at < deadline) {
        retry
    } else {
        result = change(state, Some(w), Some(&next));
        result.is_err().then(|| at.saturating_add(300_000))
    };
    last.send_replace(Some(Sample {
        generation: w.generation.clone(),
        at,
        available,
        retry_after,
    }));
    result
}

async fn read_space(state: &DaemonState, w: &Watch) -> Option<u64> {
    probe(state, w.directory.clone())
        .await
        .filter(|s| s.identity == w.identity)
        .map(|s| s.available_bytes)
}

/// A single reader takes one sample at a time. A pause can overtake a slow
/// probe. The generation check in the store discards its late result.
pub(crate) async fn run(state: DaemonState) {
    let monitor = &state.home_signal().disk;
    loop {
        match load(&state).await {
            Ok(None) => {
                monitor.wake.notified().await;
                continue;
            }
            Ok(Some(w)) => {
                let available = read_space(&state, &w).await;
                let at = now().millis();
                let host = state.clone();
                let settings = monitor.settings.clone().lock_owned().await;
                if submit(settings, move || record(&host, &w, at, available))
                    .await
                    .is_err()
                {
                    monitor.last.send_replace(None);
                }
            }
            Err(_) => {
                monitor.last.send_replace(None);
            }
        }
        tokio::select! {
            _ = monitor.wake.notified() => (),
            _ = tokio::time::sleep(PERIOD) => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::needs;
    use vapor_proto::home::Given;

    fn enable(folder: &Path) -> DiskAction {
        DiskAction::Watch {
            directory: folder.to_str().unwrap().into(),
            reserve_bytes: 30,
            recover_bytes: 40,
        }
    }

    async fn sample(state: &DaemonState, time: u64, free: Option<u64>) {
        let w = load(state).await.unwrap().unwrap();
        record(state, &w, time, free).unwrap();
    }

    // [shepherd.disk]
    #[tokio::test]
    async fn one_item_through_restart_dismiss_recovery_and_pause() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("pool.json");
        let new = || {
            DaemonState::new(Default::default(), Some(path.clone()), None)
                .with_home_dir(root.path().into())
        };
        let first = new();
        assert_eq!(
            act(&first, DiskAction::Status).await,
            Ok(HomeReply::DiskWatch { watch: None })
        );
        act(&first, enable(root.path())).await.unwrap();
        sample(&first, 1, Some(30)).await;
        assert!(needs::read(&first).is_empty());
        sample(&first, 2, Some(29)).await;
        let one = needs::read(&first);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].kind, vapor_proto::home::NeedKind::Review);
        assert!(one[0].session.is_none() && one[0].mission.is_none());
        assert!(
            !serde_json::to_string(&one)
                .unwrap()
                .contains(root.path().to_str().unwrap())
        );
        sample(&first, 3, Some(28)).await;
        assert_eq!(needs::read(&first), one);
        sample(&first, 4, Some(40)).await;
        drop(first);

        let second = new();
        sample(&second, 5, Some(42)).await;
        assert_eq!(needs::read(&second), one);
        let dismiss = || Given::One("dismiss".into());
        needs::answer(&second, one[0].id.clone(), one[0].seen.clone(), dismiss())
            .await
            .unwrap();
        assert!(needs::read(&second).is_empty());
        drop(second);

        let state = new();
        sample(&state, 6, Some(1)).await;
        assert!(needs::read(&state).is_empty());
        assert_eq!(load(&state).await.unwrap().unwrap().low_since_ms, Some(2));
        sample(&state, 7, Some(40)).await;
        sample(&state, 8, None).await;
        sample(&state, 9, Some(43)).await;
        sample(&state, 9, Some(43)).await;
        assert_eq!(load(&state).await.unwrap().unwrap().low_since_ms, Some(2));
        sample(&state, 10, Some(40)).await;
        assert_eq!(load(&state).await.unwrap().unwrap().low_since_ms, None);
        sample(&state, 11, Some(29)).await;
        assert_ne!(needs::read(&state)[0].id, one[0].id);
        assert!(
            needs::answer(&state, one[0].id.clone(), one[0].seen.clone(), dismiss())
                .await
                .is_err()
        );
        sample(&state, 12, Some(40)).await;
        sample(&state, 13 + MAX_AGE_MS, Some(41)).await;
        assert_eq!(needs::read(&state).len(), 1);
        sample(&state, 14 + MAX_AGE_MS, Some(41)).await;
        assert!(needs::read(&state).is_empty());
        sample(&state, 15 + MAX_AGE_MS, Some(0)).await;
        assert_eq!(needs::read(&state).len(), 1);
        act(&state, DiskAction::Pause).await.unwrap();
        assert!(needs::read(&state).is_empty());
        assert_eq!(load(&state).await.unwrap(), None);
    }

    #[tokio::test]
    async fn failed_warning_preserves_the_reading_and_spaces_out_writes() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
        act(&state, enable(dir.path())).await.unwrap();
        let watch = load(&state).await.unwrap().unwrap();
        let raw =
            vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
        raw.execute_batch(
            "CREATE TRIGGER refuse_open BEFORE INSERT ON notifications
             BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END",
        )
        .unwrap();
        assert!(record(&state, &watch, 1, Some(1)).is_err());
        assert_eq!(load(&state).await.unwrap().unwrap(), watch);
        raw.execute_batch("DROP TRIGGER refuse_open").unwrap();
        for tick in 1..5 {
            sample(&state, 1 + tick * 60_000, Some(2)).await;
            assert!(needs::read(&state).is_empty());
            let last = state.home_signal().disk.last.borrow();
            let sample = last.as_ref().unwrap();
            assert_eq!(sample.available, Some(2));
            assert_eq!(sample.retry_after, Some(300_001));
        }
        sample(&state, 300_001, Some(3)).await;
        assert_eq!(needs::read(&state).len(), 1);
    }

    #[tokio::test]
    async fn losing_the_reply_cannot_let_pause_pass_a_queued_write() {
        let settings = Arc::new(Mutex::new(()));
        let guard = settings.clone().lock_owned().await;
        let (resume, hold) = std::sync::mpsc::channel();
        let (saved, done) = oneshot::channel();
        let reply = submit(guard, move || {
            hold.recv().unwrap();
            saved.send(()).unwrap();
        });
        drop(reply);
        let pending = settings.try_lock().is_err();
        resume.send(()).unwrap();
        let _pause = settings.lock().await;
        assert!(pending);
        done.await.unwrap();
    }

    #[tokio::test]
    async fn refuse_bad_watches_and_never_follow_a_replacement() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("output");
        let state = DaemonState::new(Default::default(), None, None);
        for invalid in [
            enable(&folder),
            enable(Path::new("relative")),
            DiskAction::Watch {
                directory: "/".into(),
                reserve_bytes: 1,
                recover_bytes: 1,
            },
        ] {
            assert!(act(&state, invalid).await.is_err());
            assert!(load(&state).await.unwrap().is_none());
        }
        std::fs::create_dir(&folder).unwrap();
        let busy = state.home_signal().disk.probe.lock().await;
        assert!(act(&state, enable(&folder)).await.is_err());
        drop(busy);
        act(&state, enable(&folder)).await.unwrap();
        let old = load(&state).await.unwrap().unwrap();
        act(&state, enable(&folder)).await.unwrap();
        assert_eq!(load(&state).await.unwrap().unwrap(), old);
        assert!(act(&state, enable(root.path())).await.is_err());
        std::fs::rename(&folder, root.path().join("moved")).unwrap();
        assert!(probe(&state, old.directory.clone()).await.is_none());
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(read_space(&state, &old).await, None);
        act(&state, DiskAction::Pause).await.unwrap();
        act(&state, enable(&folder)).await.unwrap();
        assert!(record(&state, &old, 1, Some(0)).is_err());
        assert!(needs::read(&state).is_empty());
    }
}
