// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Coordinate the opt-in account sync process. The daemon owns its in-memory task
//! cache and applies pulled pages under the same lock as local edits.
use crate::{DaemonState, relay::RelayConfig};
use serde::{Deserialize, Serialize};
use std::time::Duration;
pub use vapor_store::replication::ExchangePage as Reply;
use vapor_store::replication::{UPLOADS_CHANGED, UPLOADS_MOVED, UploadPreview};

#[cfg(test)]
mod loop_tests;
mod management;
pub(crate) use management::{Activity, management};

const IDLE: Duration = Duration::from_millis(1500);
const COALESCE: Duration = Duration::from_millis(500);
/// A preview reads every queued edit, so the loop asks for one at most this often.
const HELD_CHECK: Duration = Duration::from_secs(30);

fn quiet_interval(host: &str) -> Duration {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    host.hash(&mut hash);
    Duration::from_secs(300 + hash.finish() % 61)
}

fn retry_delay(previous: Duration, problem: &str) -> Duration {
    let base = (previous * 2).min(Duration::from_secs(120));
    let seconds = [
        "relay returned HTTP 429 retryAfter=",
        "relay returned HTTP 503 retryAfter=",
    ]
    .iter()
    .find_map(|prefix| problem.strip_prefix(prefix)?.parse::<u64>().ok())
    .unwrap_or_default();
    base.max(Duration::from_secs(seconds.min(3600)))
}

/// The sync worker's refusal when the relay names another device than the one
/// this daemon verified, or an identity that Vapor cannot use.
pub const DEVICE_MISMATCH: &str = "Check the linked device and sync account.";

// Surface only fixed descriptions. A driver error can include private data.
// A refusal that waits for the person must not read as one Vapor will retry.
fn problem(error: &str) -> &'static str {
    if error.contains(DEVICE_MISMATCH) {
        DEVICE_MISMATCH
    } else if error.contains(UPLOADS_MOVED) {
        UPLOADS_MOVED
    } else if error.contains(vapor_store::OTHER_SYNC_ACCOUNT) {
        "This database belongs to a different sync account or relay. Sync is off for this relay."
    } else if error.contains("HTTP 401") || error.contains("HTTP 403") {
        "Check the linked device."
    } else if error.contains("HTTP 402") {
        "Check the subscription."
    } else if error.contains("quota") || error.contains("HTTP 429") {
        "The relay limited sync. Vapor will retry."
    } else if error.contains("account ID that Vapor cannot use") {
        "The relay returned an account ID that Vapor cannot use. Sync is off for this relay."
    } else if error.contains("blob") || error.contains("HTTP 404") {
        "A required object is missing or could not be verified."
    } else {
        "Sync was interrupted. Vapor will retry."
    }
}

/// The wait before the next push, and whether the last push was withdrawn.
struct Pushes {
    delay: Duration,
    withdrawn: bool,
}

impl Pushes {
    /// The problem to show after a push. A choice paused or replaced while a
    /// batch was out stops that batch. The person asked for that, so it is
    /// neither a problem nor a reason to wait. A pause ends the pushes that
    /// follow it, so a second stop in a row has another cause and is reported.
    fn finished(&mut self, error: Option<&str>) -> Option<&'static str> {
        let withdrawn = error == Some(UPLOADS_CHANGED);
        let repeated = std::mem::replace(&mut self.withdrawn, withdrawn);
        let quiet = withdrawn && !repeated;
        match error.filter(|_| !quiet) {
            Some(error) => {
                self.delay = retry_delay(self.delay, error);
                Some(problem(error))
            }
            None => {
                self.delay = IDLE;
                None
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub origin: String,
    pub token: String,
    pub host: String,
    pub path: std::path::PathBuf,
    pub device: Option<String>,
    pub pull: bool,
    // Both the daemon and helper must understand reviewed uploads. An
    // older helper requires "push" and must refuse this job before network I/O.
    #[serde(rename = "reviewed_push")]
    pub push: bool,
}
/// Edits that wait for the person's choice stay on this computer without an
/// error. Say so when they appear, so sync that worked before does not go quiet.
fn held_notice(view: &UploadPreview) -> Option<String> {
    let held: u64 = view
        .categories
        .iter()
        .map(|c| c.queued.saturating_sub(c.approved))
        .sum::<u64>()
        + view.unclassified;
    (!view.legacy_off && held > 0).then(|| {
        format!(
            "Queued edits waiting for your choice: {held}. They stay on this computer. Run 'vapor sync preview' to review them."
        )
    })
}

/// Names held edits once each time some appear after none were waiting.
struct Held {
    seen: Option<(usize, usize, Option<u64>, bool)>,
    waiting: bool,
    next: tokio::time::Instant,
}

impl Held {
    fn new() -> Self {
        Self {
            seen: None,
            waiting: false,
            next: tokio::time::Instant::now(),
        }
    }

    fn appeared(&mut self, view: &UploadPreview) -> Option<String> {
        let notice = held_notice(view);
        let first = !std::mem::replace(&mut self.waiting, notice.is_some());
        notice.filter(|_| first)
    }

    /// An emptied queue ends the wait, so edits held after it are named
    /// again even inside the pause between previews. A deferred edit is
    /// in the queue too.
    fn drained(&mut self, queue: &vapor_store::replication::SyncQueueStatus) {
        if queue.pending + queue.deferred == 0 {
            self.waiting = false;
        }
    }

    /// Runs on every poll. A preview takes the write lock, so ask for one
    /// only after the queue or the approval changed, and never in a burst.
    fn poll(&mut self, db: &vapor_store::VaporStore) -> Option<String> {
        let queue = db.sync_queue_status().ok()?;
        self.drained(&queue);
        let now = tokio::time::Instant::now();
        if now < self.next {
            return None;
        }
        let approved = db.has_approved_ops().ok()?;
        let seen = Some((
            queue.pending,
            queue.deferred,
            queue.oldest_pending_ms,
            approved,
        ));
        if self.seen == seen {
            return None;
        }
        self.next = now + HELD_CHECK;
        let view = db.sync_upload_preview().ok()?;
        self.seen = seen;
        self.appeared(&view)
    }
}

#[cfg(test)]
#[test]
fn queued_edits_without_a_choice_are_named_once_each_time_they_appear() {
    // The store's refusal at binding must reach the person as its own line.
    let db = vapor_store::VaporStore::open_in_memory("other").unwrap();
    let refusal = db
        .bind_sync_account("https://relay.invalid/", "auth0 abc")
        .unwrap_err();
    assert!(problem(&refusal).contains("account ID"));

    let db = vapor_store::VaporStore::open_in_memory("host").unwrap();
    assert_eq!(held_notice(&db.sync_upload_preview().unwrap()), None);
    db.forum_post("project", None, "title", "author", "body", 1)
        .unwrap();
    let view = db.sync_upload_preview().unwrap();
    let notice = held_notice(&view).unwrap();
    assert!(notice.contains("vapor sync preview"));
    assert!(!notice.contains("body") && !notice.contains("title"));
    let cutover = UploadPreview {
        legacy_off: true,
        ..view.clone()
    };
    assert_eq!(held_notice(&cutover), None);

    // Every poll sees the same held edits. Only their arrival is news.
    let mut held = Held::new();
    assert_eq!(held.appeared(&cutover), None);
    assert_eq!(held.appeared(&view), Some(notice));
    assert_eq!(held.appeared(&view), None);
    assert_eq!(held.appeared(&cutover), None);
    assert!(held.appeared(&view).is_some());

    // Held edits that are deferred keep the wait, so no line repeats.
    let queue = |pending, deferred| vapor_store::replication::SyncQueueStatus {
        pending,
        deferred,
        conflicts: 0,
        pending_icons: 0,
        oldest_pending_ms: None,
        cursor: 0,
    };
    held.drained(&queue(0, 1));
    assert!(held.waiting);
    held.drained(&queue(0, 0));
    assert!(!held.waiting);
}

pub async fn run(
    config: RelayConfig,
    state: DaemonState,
    shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let worker = |input: String| async move {
        crate::plugin_host::run_helper(
            Some("--sync-exchange"),
            &input,
            Duration::from_secs(120),
            crate::plugin_host::local_directory(),
        )
        .await
    };
    run_with(config, state, shutdown, worker, |line| eprintln!("{line}")).await
}

/// The loop behind [`run`]. `exchange` hands one serialized [`Job`] to the
/// sync worker and returns what it printed, and `say` takes each log line.
async fn run_with<Work: Future<Output = Result<String, String>>>(
    config: RelayConfig,
    state: DaemonState,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    exchange: impl Fn(String) -> Work,
    mut say: impl FnMut(String),
) {
    let Some(path) = state.database_path() else {
        return;
    };
    let Ok(db) = state.vapor_store() else { return };
    state.sync_activity().enabled = true;
    // The local dry run comes first at each start; it turns session facet rows on by
    // default, and its counts follow a downgrade and upgrade.
    if let Err(err) = db.session_facets_dry_run() {
        say(format!("vapord sync: session facets dry run: {err}"));
    }
    let mut job = Job {
        origin: config.relay_url,
        token: config.token,
        host: config.host_id,
        path,
        device: None,
        pull: true,
        push: true,
    };
    let mut next_pull = tokio::time::Instant::now();
    let mut next_push = tokio::time::Instant::now();
    let quiet = quiet_interval(&job.host);
    let mut pushes = Pushes {
        delay: IDLE,
        withdrawn: false,
    };
    let mut backoff = IDLE;
    let mut held = Held::new();
    loop {
        if let Some(notice) = held.poll(&db) {
            say(format!("vapord sync: {notice}"));
        }
        job.pull = tokio::time::Instant::now() >= next_pull;
        job.push = tokio::time::Instant::now() >= next_push;
        let cycle = async {
            if !job.pull && (!job.push || !db.has_approved_ops()?) {
                return Ok(());
            }
            let input = serde_json::to_string(&job).map_err(|e| e.to_string())?;
            let stdout = exchange(input).await?;
            let parsed: Result<Reply, String> =
                serde_json::from_str(&stdout).map_err(|_| "invalid reply from sync worker")?;
            let reply = parsed?;
            if reply.write_error.is_some() || job.push {
                let problem = pushes.finished(reply.write_error.as_deref());
                state.sync_activity().push_problem = problem;
                if let Some(problem) = problem {
                    say(format!("vapord sync push: {problem}"));
                    next_push = tokio::time::Instant::now() + pushes.delay;
                }
            }
            job.device = Some(reply.device);
            if !reply.changes.is_empty() {
                let receiver = state.clone();
                let db = db.clone();
                crate::blocking::run(move || receiver.merge_remote_tasks(&db, &reply.changes))
                    .await
                    .map_err(|e| e.to_string())??;
                state.mission_wake().notify_one();
            }
            if job.pull {
                let mut activity = state.sync_activity();
                activity.last_pull_secs = Some(DaemonState::now_secs());
                activity.transfer_problem = None;
                if !reply.more {
                    next_pull = tokio::time::Instant::now() + quiet;
                }
            }
            Ok::<_, String>(())
        };
        let result = tokio::select! {
            _ = shutdown.changed() => return,
            result = cycle => result,
        };
        let failed = match result {
            Err(error) => {
                // The cached device is a consistency check for one link. After a
                // mismatch, the next cycle asks the relay which device this is
                // and binds the account again before anything is sent.
                if error.contains(DEVICE_MISMATCH) {
                    job.device = None;
                }
                state.sync_activity().transfer_problem = Some(problem(&error));
                say(format!("vapord sync: {}", problem(&error)));
                backoff = retry_delay(backoff, &error);
                true
            }
            Ok(()) => {
                backoff = IDLE;
                false
            }
        };
        // A wake may advance an idle poll. It cannot cancel server backoff.
        // Notify retains one permit while requests or the cooldown are in progress.
        let now = tokio::time::Instant::now();
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = state.sync_wake().notified(), if !failed => {
                next_pull = now;
                tokio::select! {
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep_until(now + COALESCE) => {}
                }
            },
            _ = tokio::time::sleep(backoff) => {}
        }
    }
}

#[test]
fn a_mismatched_helper_cannot_resume_plaintext_desktop_uploads() {
    let legacy = serde_json::json!({
        "origin":"https://relay.invalid","token":"synthetic","host":"fixture",
        "path":"vapor.db", "device":"cached", "pull":false,"push":true
    });
    assert!(serde_json::from_value::<Job>(legacy).is_err());
    let new_job = Job {
        origin: "https://relay.invalid".into(),
        token: "synthetic".into(),
        host: "fixture".into(),
        path: "vapor.db".into(),
        device: None,
        pull: false,
        push: true,
    };
    let wire = serde_json::to_value(&new_job).unwrap();
    assert!(wire.get("push").is_none());
    assert!(serde_json::from_value::<Job>(wire).unwrap().push);
}

#[test]
fn sync_staggers_quiet_hosts_and_observes_bounded_retries() {
    let intervals: std::collections::BTreeSet<_> = (0..200)
        .map(|n| quiet_interval(&format!("host-{n}")))
        .collect();
    assert!(intervals.len() > 35);
    assert!(intervals.iter().all(|d| (300..=360).contains(&d.as_secs())));
    assert_eq!(
        retry_delay(IDLE, "relay returned HTTP 429 retryAfter=300").as_secs(),
        300
    );
    assert_eq!(
        retry_delay(IDLE, "relay returned HTTP 503 retryAfter=4000").as_secs(),
        3600
    );
    assert_eq!(
        retry_delay(IDLE, "relay returned HTTP 409 retryAfter=90").as_secs(),
        3
    );
    assert_eq!(
        retry_delay(Duration::from_secs(90), "unavailable").as_secs(),
        120
    );
    assert!(!problem("private content").contains("private content"));
}

#[test]
fn a_paused_choice_stops_a_batch_without_a_problem_or_a_longer_wait() {
    let waited = Duration::from_secs(48);
    let mut pushes = Pushes {
        delay: waited,
        withdrawn: false,
    };
    assert_eq!(pushes.finished(Some(UPLOADS_CHANGED)), None);
    assert_eq!(pushes.delay, IDLE);

    // A stop that repeats is not a pause. It is shown and it waits.
    let interrupted = Some(problem("unavailable"));
    assert_eq!(pushes.finished(Some(UPLOADS_CHANGED)), interrupted);
    assert_eq!(pushes.finished(Some(UPLOADS_CHANGED)), interrupted);
    assert_eq!(pushes.delay, IDLE * 4);
    assert_eq!(pushes.finished(None), None);
    assert_eq!(pushes.delay, IDLE);
    assert_eq!(pushes.finished(Some(UPLOADS_CHANGED)), None);

    pushes.delay = waited;
    assert_eq!(
        pushes.finished(Some("relay returned HTTP 503")),
        interrupted
    );
    assert_eq!(pushes.delay, waited * 2);
}

#[test]
fn a_refusal_that_needs_the_person_is_not_reported_as_an_interruption() {
    let interrupted = problem("unavailable");
    let db = vapor_store::VaporStore::open_in_memory("host").unwrap();
    db.bind_sync_account("https://relay.invalid/", "owner")
        .unwrap();
    let other_account = db
        .bind_sync_account("https://relay.invalid/", "other")
        .unwrap_err();
    assert_eq!(other_account, vapor_store::OTHER_SYNC_ACCOUNT);
    let named = [DEVICE_MISMATCH, other_account.as_str(), UPLOADS_MOVED].map(problem);
    assert!(named.iter().all(|text| *text != interrupted));
    assert!(named[0].contains("linked device and sync account"));
    assert!(named[1].contains("different sync account or relay"));
    assert_eq!(named[2], UPLOADS_MOVED);
}
