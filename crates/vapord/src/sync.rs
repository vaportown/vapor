// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Coordinate the opt-in account sync process. The daemon owns its in-memory task
//! cache and applies pulled pages under the same lock as local edits.
use crate::{DaemonState, relay::RelayConfig};
use serde::{Deserialize, Serialize};
use std::time::Duration;
pub use vapor_store::replication::ExchangePage as Reply;

mod management;
pub(crate) use management::{Activity, management};

const IDLE: Duration = Duration::from_millis(1500);
const COALESCE: Duration = Duration::from_millis(500);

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

// Surface only fixed descriptions. A driver error can include private data.
fn problem(error: &str) -> &'static str {
    if error.contains("HTTP 401") || error.contains("HTTP 403") {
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
/// error. Say so once at start, so sync that worked before does not go quiet.
fn held_notice(view: &vapor_store::replication::UploadPreview) -> Option<String> {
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

#[cfg(test)]
#[test]
fn queued_edits_without_a_choice_are_named_once_at_start() {
    // The store's refusal at binding must reach the person as its own line.
    let db = vapor_store::VaporStore::open_in_memory("other").unwrap();
    let refusal = db
        .bind_sync_account("https://relay.invalid/", "auth0|abc")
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
    let approved = vapor_store::replication::UploadPreview {
        legacy_off: true,
        ..view
    };
    assert_eq!(held_notice(&approved), None);
}

pub async fn run(
    config: RelayConfig,
    state: DaemonState,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let Some(path) = state.database_path() else {
        return;
    };
    let Ok(db) = state.vapor_store() else { return };
    state.sync_activity().enabled = true;
    // The local dry run comes first at each start; it turns session facet rows on by
    // default, and its counts follow a downgrade and upgrade.
    if let Err(err) = db.session_facets_dry_run() {
        eprintln!("vapord sync: session facets dry run: {err}");
    }
    if let Some(notice) = db.sync_upload_preview().ok().as_ref().and_then(held_notice) {
        eprintln!("vapord sync: {notice}");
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
    let mut write_backoff = IDLE;
    let mut backoff = IDLE;
    loop {
        job.pull = tokio::time::Instant::now() >= next_pull;
        job.push = tokio::time::Instant::now() >= next_push;
        let cycle = async {
            if !job.pull && (!job.push || !db.has_approved_ops()?) {
                return Ok(());
            }
            let input = serde_json::to_string(&job).map_err(|e| e.to_string())?;
            let stdout = crate::plugin_host::run_helper(
                Some("--sync-exchange"),
                &input,
                Duration::from_secs(120),
                crate::plugin_host::local_directory(),
            )
            .await?;
            let parsed: Result<Reply, String> =
                serde_json::from_str(&stdout).map_err(|_| "invalid reply from sync worker")?;
            let reply = parsed?;
            if let Some(error) = reply.write_error {
                state.sync_activity().push_problem = Some(problem(&error));
                eprintln!("vapord sync push: {}", problem(&error));
                write_backoff = retry_delay(write_backoff, &error);
                next_push = tokio::time::Instant::now() + write_backoff;
            } else if job.push {
                state.sync_activity().push_problem = None;
                write_backoff = IDLE;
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
        let failed = result.is_err();
        if let Err(error) = result {
            state.sync_activity().transfer_problem = Some(problem(&error));
            eprintln!("vapord sync: {}", problem(&error));
            backoff = retry_delay(backoff, &error);
        } else {
            backoff = IDLE;
        }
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
