//! The approval requests each session's wrapper reported, kept for timelines, and their
//! copy in the session's trail.
//!
//! The daemon keeps the newest copy of each request in memory, a bounded number per
//! session and a bounded number of sessions, and serves them at
//! `GET /v1/tasks/{id}/approvals`, to local callers only: the cloud relay does not serve the
//! route. Each change is also handed to the bundled `trail` binary's `record-approvals`,
//! which keeps one row per request and state. The Trail release Vapor pins (0.2.0) predates
//! that command, so the daemon asks the binary once whether it has it, says so once if it
//! does not, and keeps the history in memory only. A failure there never holds up a session.

use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use tokio::process::Command;
use vapor_proto::ApprovalRecord;

/// Requests kept per session.
const PER_SESSION: usize = 200;
/// Sessions kept; the one changed longest ago is dropped first.
const SESSIONS: usize = 256;

#[derive(Default)]
pub(crate) struct ApprovalHistory {
    inner: Mutex<History>,
}

#[derive(Default)]
struct History {
    sessions: BTreeMap<String, VecDeque<ApprovalRecord>>,
    /// Session ids, the one changed longest ago first.
    order: VecDeque<String>,
}

impl ApprovalHistory {
    /// Keeps `record` as the newest copy of its request.
    pub(crate) fn record(&self, record: &ApprovalRecord) {
        let Ok(mut history) = self.inner.lock() else {
            return;
        };
        let session = record.session_id.0.clone();
        history.order.retain(|id| *id != session);
        history.order.push_back(session.clone());
        while history.order.len() > SESSIONS {
            if let Some(oldest) = history.order.pop_front() {
                history.sessions.remove(&oldest);
            }
        }
        let list = history.sessions.entry(session).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| r.approval_id == record.approval_id)
        {
            *existing = record.clone();
        } else {
            list.push_back(record.clone());
            while list.len() > PER_SESSION {
                list.pop_front();
            }
        }
    }

    /// The requests of the session a wrapper ran as `session_id`, oldest first.
    pub(crate) fn for_session(&self, session_id: &str) -> Vec<ApprovalRecord> {
        self.inner
            .lock()
            .ok()
            .and_then(|history| history.sessions.get(session_id).cloned())
            .map(Vec::from)
            .unwrap_or_default()
    }
}

/// Whether the `trail` binary at `path` has `record-approvals`, asked once per daemon.
async fn records_approvals(path: &std::path::Path) -> bool {
    static ANSWER: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *ANSWER
        .get_or_init(|| async {
            let has = has_record_approvals(path).await;
            if !has {
                eprintln!(
                    "vapord: the bundled Trail has no record-approvals; approvals are kept in memory only"
                );
            }
            has
        })
        .await
}

/// Whether `trail record-approvals --help` succeeds at `path`.
async fn has_record_approvals(path: &std::path::Path) -> bool {
    let probe = Command::new(path)
        .args(["record-approvals", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    matches!(
        tokio::time::timeout(Duration::from_secs(5), probe).await,
        Ok(Ok(status)) if status.success()
    )
}

/// Hands `record` to Trail. Best effort: a missing binary or command, a refusal or a
/// timeout is logged and otherwise ignored.
pub(crate) async fn append_to_trail(record: ApprovalRecord) {
    let Some(path) = crate::trail::executable() else {
        return;
    };
    if !records_approvals(&path).await {
        return;
    }
    let write = async {
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new(path)
            .args(["record-approvals", "--include-text"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let data = serde_json::to_vec(&[record])?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("missing Trail stdin"))?;
        input.write_all(&data).await?;
        drop(input);
        child.wait().await
    };
    match tokio::time::timeout(Duration::from_secs(5), write).await {
        Ok(Ok(status)) if status.success() => {}
        _ => eprintln!("vapord: Trail could not record an approval"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AccountId, ApprovalActionKind, ApprovalState, ProviderKind, SessionId};

    fn record(session: &str, n: u64, state: ApprovalState) -> ApprovalRecord {
        ApprovalRecord {
            approval_id: format!("{session}/{n}"),
            session_id: SessionId(session.into()),
            provider: ProviderKind::Claude,
            account_id: AccountId("claude:a".into()),
            kind: ApprovalActionKind::Command,
            summary: "cargo test".into(),
            client_reason: None,
            cwd: "/w".into(),
            state,
            judge: None,
            rationale: None,
            requested_at_secs: n,
            decided_at_secs: None,
        }
    }

    #[test]
    fn the_newest_copy_of_each_request_is_kept_in_order() {
        let history = ApprovalHistory::default();
        history.record(&record("s", 1, ApprovalState::Reviewing));
        history.record(&record("s", 2, ApprovalState::Reviewing));
        history.record(&record("s", 1, ApprovalState::Approved));
        let list = history.for_session("s");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].state, ApprovalState::Approved);
        assert_eq!(list[1].approval_id, "s/2");
        assert!(history.for_session("other").is_empty());
    }

    // Regression: every approval was handed to a Trail without the command, which refused
    // each one.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_trail_without_record_approvals_is_detected() {
        let dir = std::env::temp_dir().join(format!("vapord-trail-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old-trail");
        let new = dir.join("new-trail");
        std::fs::write(&old, "#!/bin/sh\nexit 2\n").unwrap();
        std::fs::write(
            &new,
            "#!/bin/sh\n[ \"$1\" = record-approvals ] && exit 0\nexit 2\n",
        )
        .unwrap();
        for path in [&old, &new] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(!has_record_approvals(&old).await);
        assert!(has_record_approvals(&new).await);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_is_bounded_per_session_and_in_sessions() {
        let history = ApprovalHistory::default();
        for n in 0..(PER_SESSION as u64 + 5) {
            history.record(&record("s", n, ApprovalState::Reviewing));
        }
        let list = history.for_session("s");
        assert_eq!(list.len(), PER_SESSION);
        assert_eq!(list[0].approval_id, "s/5");
        for n in 0..=SESSIONS {
            history.record(&record(&format!("x{n}"), 1, ApprovalState::Reviewing));
        }
        // `s` was changed longest ago and is gone.
        assert!(history.for_session("s").is_empty());
        assert_eq!(history.for_session(&format!("x{SESSIONS}")).len(), 1);
    }
}
