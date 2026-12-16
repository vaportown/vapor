// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A paired client's account-scoped, offline SQLite replica. The relay owns device authentication.
use crate::bindings::SurfaceError;
use std::path::Path;
use std::sync::Arc;
use vapor_store::VaporStore;

fn invalid(message: impl Into<String>) -> SurfaceError {
    SurfaceError::Invalid {
        message: message.into(),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(uniffi::Record)]
pub struct ReplicaStatus {
    pub last_sync_secs: u64,
    pub pending: u64,
}

#[derive(uniffi::Object)]
pub struct SurfaceReplica {
    db: VaporStore,
    #[cfg(any(test, feature = "native-session"))]
    syncing: std::sync::atomic::AtomicBool,
}

#[uniffi::export]
impl SurfaceReplica {
    /// Use a path scoped to the paired credential, separate from device-local plugin approvals.
    #[uniffi::constructor]
    pub fn open(device_id: String, path: String) -> Result<Arc<Self>, SurfaceError> {
        if device_id.is_empty() || device_id.len() > 256 || !Path::new(&path).is_absolute() {
            return Err(invalid(
                "Expected a scoped replica path and device identity",
            ));
        }
        let db = VaporStore::open(Path::new(&path), &device_id).map_err(invalid)?;
        // The dry run runs at each start; session facets arrive as rows once it has run.
        db.session_facets_dry_run().map_err(invalid)?;
        Ok(Arc::new(Self {
            #[cfg(any(test, feature = "native-session"))]
            syncing: false.into(),
            db,
        }))
    }

    pub fn status(&self) -> Result<ReplicaStatus, SurfaceError> {
        let (last_sync_secs, pending) = self.db.paired_replica_status().map_err(invalid)?;
        Ok(ReplicaStatus {
            last_sync_secs,
            pending: pending as u64,
        })
    }

    pub fn forum(&self, project: String) -> Result<String, SurfaceError> {
        self.confirmed()?;
        if project.len() > 2048 {
            return Err(invalid("Project name is too long"));
        }
        serde_json::to_string(&self.db.forum_snapshot(&project).map_err(invalid)?)
            .map_err(|e| invalid(e.to_string()))
    }

    pub fn post(
        &self,
        project: String,
        thread: Option<String>,
        title: String,
        body: String,
    ) -> Result<String, SurfaceError> {
        self.confirmed()?;
        if body.trim().is_empty()
            || body.len() > 65536
            || project.len() > 2048
            || title.len() > 1024
            || thread
                .as_ref()
                .is_some_and(|id| id.is_empty() || id.len() > 2048)
        {
            return Err(invalid("Invalid Forum post"));
        }
        let (_, post) = self
            .db
            .forum_post(
                &project,
                thread.as_deref(),
                &title,
                "owner",
                &body,
                now_secs(),
            )
            .map_err(invalid)?;
        Ok(post.id)
    }

    pub fn answer(&self, id: String, text: String, keep: bool) -> Result<(), SurfaceError> {
        self.confirmed()?;
        if id.is_empty() || id.len() > 2048 || text.trim().is_empty() || text.len() > 65536 {
            return Err(invalid("Invalid Forum answer"));
        }
        self.db
            .forum_answer_question(&id, "owner", &text, keep, now_secs())
            .map_err(invalid)?;
        Ok(())
    }

    /// Only explicitly host-stamped replicated rows are eligible on a paired client.
    pub fn history(
        &self,
        host: String,
        query: String,
        before_time: Option<String>,
        before_id: Option<String>,
        limit: u32,
    ) -> Result<String, SurfaceError> {
        self.confirmed()?;
        if host.is_empty()
            || host.len() > 256
            || host.chars().any(char::is_control)
            || query.len() > 256
        {
            return Err(invalid("Invalid host or history query"));
        }
        let before = match (before_time, before_id) {
            (None, None) => None,
            (Some(at), Some(id))
                if at
                    .parse::<i64>()
                    .is_ok_and(|v| v >= 0 && at == v.to_string())
                    && !id.is_empty()
                    && id.len() <= 2048
                    && !id.chars().any(char::is_control) =>
            {
                Some(vapor_store::HistoryCursor {
                    updated_at_secs: at,
                    id,
                })
            }
            _ => return Err(invalid("Invalid history cursor")),
        };
        let terms: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let page = self
            .db
            .task_history(
                &host,
                false,
                before.as_ref(),
                limit as usize,
                &terms,
                |row| crate::presenter::matches_query(row, &terms),
            )
            .map_err(invalid)?;
        serde_json::to_string(&page).map_err(|e| invalid(e.to_string()))
    }

    pub fn facet(
        &self,
        kind: String,
        id: String,
        namespace: String,
    ) -> Result<Option<String>, SurfaceError> {
        self.confirmed()?;
        self.db
            .record_facet(&kind, &id, &namespace)
            .map_err(invalid)?
            .map(|value| serde_json::to_string(&value))
            .transpose()
            .map_err(|e| invalid(e.to_string()))
    }

    pub fn suspend_access(&self) -> Result<(), SurfaceError> {
        self.db.suspend_paired_sync().map_err(invalid)
    }

    pub fn icon(&self, sha256: String) -> Result<Option<Vec<u8>>, SurfaceError> {
        self.confirmed()?;
        if sha256.len() != 64 || !sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(invalid("Invalid icon digest"));
        }
        let blob = self.db.get_blob(&sha256).map_err(invalid)?;
        Ok(blob
            .filter(|b| b.mime == "image/png" && b.bytes <= 128 * 1024)
            .map(|b| b.data))
    }
}

impl SurfaceReplica {
    /// Open the file account on this paired workspace. The platform supplies
    /// the trusted group and retains its device keys outside the FFI.
    // spec[impl sync.sealed.companion-cutover]
    #[cfg(feature = "sealed-http")]
    pub fn install_file_account(
        &self,
        trusted: vapor_store::sealed::Pairing<'_>,
        previous: Option<&str>,
        packets: &[&[u8]],
    ) -> crate::sealed_files::Result<crate::sealed_files::http::FileAccount<'_>> {
        self.confirmed()
            .map_err(|_| crate::sealed_files::Error::Denied)?;
        crate::sealed_files::http::FileAccount::install(&self.db, trusted, previous, packets)
    }

    fn confirmed(&self) -> Result<(), SurfaceError> {
        if self.status()?.last_sync_secs == 0 {
            return Err(invalid("Connect once to open the paired workspace."));
        }
        Ok(())
    }
}

#[derive(uniffi::Record)]
pub struct ReplicaSyncResult {
    pub status: u16,
    pub more: bool,
    pub write_error: Option<String>,
}

// A completed request belongs to the sign-in that started it. Recheck on
// both sides of each network wait, including a retry after a partial push.
#[cfg(any(test, feature = "native-session"))]
struct Attempt<'a, T> {
    db: &'a VaporStore,
    generation: i64,
    transport: &'a T,
}

#[cfg(any(test, feature = "native-session"))]
impl<T: vapor_store::replication::ReplicaTransport> vapor_store::replication::ReplicaTransport
    for Attempt<'_, T>
{
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        mime: &str,
    ) -> Result<Vec<u8>, String> {
        let current = || {
            if self.db.paired_generation()? != self.generation {
                return Err("Paired access changed during sync".to_string());
            }
            Ok(())
        };
        current()?;
        let result = self.transport.call(method, path, body, mime).await;
        current()?;
        result
    }
}

// An unacknowledged write remains in SQLite even if entitlement is revoked.
#[cfg(any(test, feature = "native-session"))]
impl SurfaceReplica {
    #[cfg(test)]
    pub(crate) async fn sync_read_only_fixture(
        &self,
        origin: &str,
        account: &str,
    ) -> ReplicaSyncResult {
        use vapor_store::replication::ReplicaTransport;
        struct ReadOnly<'a>(&'a str);
        impl ReplicaTransport for ReadOnly<'_> {
            async fn call(
                &self,
                method: &str,
                path: &str,
                body: Vec<u8>,
                _: &str,
            ) -> Result<Vec<u8>, String> {
                assert_eq!(method, "GET");
                assert!(body.is_empty());
                match path {
                    "/api/device/current" => Ok(serde_json::to_vec(
                        &serde_json::json!({"user":{"id":self.0},"device":{"id":"phone"}}),
                    )
                    .unwrap()),
                    "/api/relay/v1/sync/pull?sinceSeq=0&limit=40" => {
                        Ok(br#"{"headSeq":0,"watermarkSeq":0,"changes":[]}"#.to_vec())
                    }
                    _ => panic!("unexpected route"),
                }
            }
        }
        self.sync_with(origin, &ReadOnly(account)).await.unwrap()
    }

    #[cfg(test)]
    async fn sync_with(
        &self,
        origin: &str,
        client: &impl vapor_store::replication::ReplicaTransport,
    ) -> Result<ReplicaSyncResult, SurfaceError> {
        self.sync_at(
            origin,
            client,
            self.db.paired_generation().map_err(invalid)?,
        )
        .await
    }

    async fn sync_at(
        &self,
        origin: &str,
        transport: &impl vapor_store::replication::ReplicaTransport,
        start: i64,
    ) -> Result<ReplicaSyncResult, SurfaceError> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use vapor_store::replication::ReplicaTransport;
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        if self.syncing.swap(true, Ordering::AcqRel) {
            return Ok(ReplicaSyncResult {
                status: 409,
                more: false,
                write_error: None,
            });
        }
        let _reset = Reset(&self.syncing);
        let client = &Attempt {
            db: &self.db,
            generation: start,
            transport,
        };
        #[derive(serde::Deserialize)]
        struct Identity {
            device: Id,
            user: Id,
        }
        #[derive(serde::Deserialize)]
        struct Id {
            id: String,
        }
        let raw = client
            .call("GET", "/api/device/current", Vec::new(), "application/json")
            .await
            .map_err(invalid)?;
        let identity: Identity =
            serde_json::from_slice(&raw).map_err(|_| invalid("Invalid paired identity"))?;
        if [&identity.device.id, &identity.user.id]
            .iter()
            .any(|id| id.is_empty() || id.len() > 256)
        {
            return Err(invalid("Invalid paired identity"));
        }
        if let Err(error) = self.db.bind_sync_account(origin, &identity.user.id) {
            // Only another account withdraws the local copy. A busy store or
            // an identifier Vapor cannot pin says nothing about who signed in.
            if error == vapor_store::OTHER_SYNC_ACCOUNT {
                self.db
                    .suspend_paired_sync_if_current(start)
                    .map_err(invalid)?;
            }
            return Err(invalid(error));
        }
        // Keep the first activation read-only until the live subscription has admitted a pull.
        let can_send = self.status()?.last_sync_secs != 0;
        let page = vapor_store::replication::exchange(
            client,
            &self.db,
            &identity.device.id,
            true,
            can_send,
        )
        .await
        .map_err(invalid)?;
        if self.db.paired_generation().map_err(invalid)? != start {
            return Err(invalid("Paired access changed during sync"));
        }
        self.db
            .apply_remote_changes(&page.changes, now_secs().saturating_mul(1000))
            .map_err(invalid)?;
        self.db
            .confirm_paired_sync(start, now_secs())
            .map_err(invalid)?;
        let more = page.more
            || (page.write_error.is_none() && self.db.has_sendable_ops().map_err(invalid)?);
        Ok(ReplicaSyncResult {
            status: 200,
            more,
            write_error: page.write_error,
        })
    }
}

#[cfg(feature = "native-session")]
mod network {
    use super::*;
    use std::sync::atomic::{AtomicU16, Ordering};

    struct Paired<'a> {
        endpoint: &'a str,
        bearer: &'a str,
        denied: AtomicU16,
    }
    impl vapor_store::replication::ReplicaTransport for Paired<'_> {
        async fn call(
            &self,
            method: &str,
            path: &str,
            body: Vec<u8>,
            mime: &str,
        ) -> Result<Vec<u8>, String> {
            if self.denied.load(Ordering::Relaxed) != 0 {
                return Err("Paired access changed during sync".into());
            }
            let limit = if method == "GET" && path.starts_with("/api/relay/v1/blobs/") {
                vapor_store::sync_blobs::MAX_BLOB
            } else if path.starts_with("/api/relay/v1/sync/pull?") {
                1_048_576
            } else {
                65_536
            };
            let response = crate::network_session::paired_request(
                self.endpoint,
                self.bearer,
                method,
                path,
                body,
                mime,
                limit as u32,
            )
            .await
            .map_err(|e| {
                if e.to_string() == "HTTP response exceeds byte limit" {
                    "sync response exceeded limit".to_string()
                } else {
                    e.to_string()
                }
            })?;
            if matches!(response.status, 401..=403) {
                self.denied.store(response.status, Ordering::Relaxed);
            }
            if !(200..300).contains(&response.status) {
                return Err(vapor_proto::sync_http_error(
                    response.status,
                    &response.body,
                ));
            }
            Ok(response.body)
        }
    }

    #[uniffi::export]
    impl SurfaceReplica {
        /// One bounded push and pull. A returning caller can continue while the server has more pages.
        pub async fn synchronize(
            &self,
            endpoint: String,
            bearer: String,
        ) -> Result<ReplicaSyncResult, SurfaceError> {
            let origin = endpoint
                .trim_end_matches('/')
                .trim_end_matches("/api/relay");
            let client = Paired {
                endpoint: origin,
                bearer: &bearer,
                denied: 0.into(),
            };
            let start = self.db.paired_generation().map_err(invalid)?;
            let result = self.sync_at(origin, &client, start).await;
            let status = client.denied.load(Ordering::Relaxed);
            if status != 0 {
                self.db
                    .suspend_paired_sync_if_current(start)
                    .map_err(invalid)?;
                return Ok(ReplicaSyncResult {
                    status,
                    more: false,
                    write_error: None,
                });
            }
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn offline_edit_survives_reopen_without_changing_operation_identity() {
        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vapor-mobile-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("replica.db").to_str().unwrap().to_owned();
        let replica = SurfaceReplica::open("phone".into(), path.clone()).unwrap();
        assert!(
            replica
                .post("p".into(), None, "Discussion".into(), "first".into())
                .is_err()
        );
        replica
            .db
            .bind_sync_account("https://vapor.town", "owner")
            .unwrap();
        replica.db.confirm_paired_sync(0, 1).unwrap();
        let id = replica
            .post("p".into(), None, "Discussion".into(), "first".into())
            .unwrap();
        let first = replica.db.pending_outbox_ops(40).unwrap();
        assert_eq!(first.len(), 2);
        // A replica follows no search index, so it keeps no change log for one.
        assert!(!replica.db.search_log_enabled());
        drop(replica);
        let reopened = SurfaceReplica::open("phone".into(), path.clone()).unwrap();
        assert_eq!(first, reopened.db.pending_outbox_ops(40).unwrap());
        let forum: vapor_proto::ForumSnapshot =
            serde_json::from_str(&reopened.forum("p".into()).unwrap()).unwrap();
        assert_eq!(forum.posts[0].id, id);
        assert!(
            reopened
                .db
                .bind_sync_account("https://vapor.town", "other")
                .is_err()
        );
        assert!(
            reopened
                .post(
                    "p".into(),
                    Some("missing".into()),
                    String::new(),
                    "reply".into()
                )
                .is_err()
        );
        assert_eq!(reopened.status().unwrap().pending, 2);
        let other = SurfaceReplica::open("phone".into(), path).unwrap();
        let generation = reopened.db.paired_generation().unwrap();
        other.suspend_access().unwrap();
        assert!(reopened.db.confirm_paired_sync(generation, 2).is_err());
        assert!(reopened.forum("p".into()).is_err());
        assert_eq!(reopened.status().unwrap().pending, 2);
        drop(other);
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn pause_survives_reopen_without_retrying_private_mobile_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("paired.db").to_str().unwrap().to_owned();
        let origin = "https://relay.invalid";
        let replica = SurfaceReplica::open("phone".into(), path.clone()).unwrap();
        replica.sync_read_only_fixture(origin, "owner").await;
        replica
            .post("p".into(), None, "Discussion".into(), "offline".into())
            .unwrap();
        let queued = replica.db.pending_outbox_ops(40).unwrap();
        assert_eq!(queued.len(), 2);
        replica.db.pause_sync_uploads().unwrap();
        drop(replica);
        let phone = SurfaceReplica::open("phone".into(), path).unwrap();
        let page = phone.sync_read_only_fixture(origin, "owner").await;
        assert_eq!(page.status, 200);
        assert!(page.write_error.is_none());
        assert!(!page.more);
        assert_eq!(phone.status().unwrap().pending, 2);
        assert_eq!(phone.db.pending_outbox_ops(40).unwrap(), queued);
    }

    // A self-hosted relay can name people with characters outside the hosted
    // shape. Such a pairing keeps its local copy, and an identifier Vapor
    // cannot pin on a first connection says nothing about who signed in.
    #[tokio::test]
    async fn a_self_hosted_identifier_keeps_the_paired_copy_open() {
        use vapor_store::replication::ReplicaTransport;
        struct Relay(&'static str);
        impl ReplicaTransport for Relay {
            async fn call(
                &self,
                method: &str,
                path: &str,
                _: Vec<u8>,
                _: &str,
            ) -> Result<Vec<u8>, String> {
                let response = match (method, path) {
                    ("GET", "/api/device/current") => {
                        serde_json::json!({"user":{"id":self.0},"device":{"id":"paired-phone"}})
                    }
                    ("POST", "/api/relay/v1/sync/push") => {
                        serde_json::json!({"accepted":0,"serverSeq":2})
                    }
                    ("GET", _) => serde_json::json!({"changes":[],"watermarkSeq":0,"headSeq":0}),
                    _ => return Err("unexpected route".into()),
                };
                Ok(serde_json::to_vec(&response).unwrap())
            }
        }
        let replica = SurfaceReplica {
            db: VaporStore::open_in_memory("phone").unwrap(),
            syncing: false.into(),
        };
        let origin = "https://relay.invalid";
        let unusable = Relay("two words");
        let generation = replica.db.paired_generation().unwrap();
        assert!(replica.sync_with(origin, &unusable).await.is_err());
        assert_eq!(replica.db.paired_generation().unwrap(), generation);

        let owner = Relay("auth0|abc");
        for _ in 0..2 {
            assert_eq!(replica.sync_with(origin, &owner).await.unwrap().status, 200);
            replica
                .post("p".into(), None, "new".into(), "keep this".into())
                .unwrap();
        }
        assert!(replica.forum("p".into()).is_ok());
        // Another person at the same relay withdraws the copy.
        assert!(replica.sync_with(origin, &unusable).await.is_err());
        assert!(replica.forum("p".into()).is_err());
    }

    #[tokio::test]
    async fn lost_commit_ack_retries_the_same_sqlite_mutations_and_keeps_other_accounts_out() {
        use std::sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        };
        use vapor_store::replication::ReplicaTransport;
        struct Relay {
            account: String,
            lose_ack: AtomicBool,
            sent: Mutex<Vec<Vec<u8>>>,
        }
        impl ReplicaTransport for Relay {
            async fn call(
                &self,
                method: &str,
                path: &str,
                body: Vec<u8>,
                _: &str,
            ) -> Result<Vec<u8>, String> {
                let response = match (method, path) {
                    ("GET", "/api/device/current") => {
                        serde_json::json!({"user":{"id":self.account},"device":{"id":"paired-phone"}})
                    }
                    ("POST", "/api/relay/v1/sync/push") => {
                        self.sent.lock().unwrap().push(body);
                        if self.lose_ack.swap(false, Ordering::Relaxed) {
                            return Err("connection dropped after commit".into());
                        }
                        // The relay has already applied this exact HLC and acknowledges the duplicate.
                        serde_json::json!({"accepted":0,"serverSeq":2})
                    }
                    ("GET", "/api/relay/v1/sync/pull?sinceSeq=0&limit=40") => {
                        serde_json::json!({"changes":[],"watermarkSeq":0,"headSeq":0})
                    }
                    _ => return Err("unexpected route".into()),
                };
                Ok(serde_json::to_vec(&response).unwrap())
            }
        }
        let client = Relay {
            account: "a".into(),
            lose_ack: true.into(),
            sent: Mutex::default(),
        };
        let replica = SurfaceReplica {
            db: VaporStore::open_in_memory("phone").unwrap(),
            syncing: false.into(),
        };
        let origin = "https://vapor.town";
        assert_eq!(
            replica.sync_with(origin, &client).await.unwrap().status,
            200
        );
        let id = replica
            .post("p".into(), None, "new".into(), "keep this".into())
            .unwrap();
        assert!(
            replica
                .sync_with(origin, &client)
                .await
                .unwrap()
                .write_error
                .is_some()
        );
        assert_eq!(replica.status().unwrap().pending, 2);
        assert!(
            replica
                .sync_with(origin, &client)
                .await
                .unwrap()
                .write_error
                .is_none()
        );
        assert_eq!(replica.status().unwrap().pending, 0);
        let sent = client.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
        let snapshot: vapor_proto::ForumSnapshot =
            serde_json::from_str(&replica.forum("p".into()).unwrap()).unwrap();
        assert_eq!(snapshot.posts.len(), 1);
        assert_eq!(snapshot.posts[0].id, id);
        let unauthorized = Relay {
            account: "b".into(),
            lose_ack: false.into(),
            sent: Mutex::default(),
        };
        assert!(replica.sync_with(origin, &unauthorized).await.is_err());
        assert!(unauthorized.sent.lock().unwrap().is_empty());
        assert!(replica.forum("p".into()).is_err());
        assert!(
            replica
                .history("host".into(), String::new(), None, None, 10)
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_late_response_cannot_send_or_drop_edits_or_suspend_a_new_sign_in() {
        use std::sync::Mutex;
        use vapor_store::replication::ReplicaTransport;
        struct Returning<'a> {
            other: &'a SurfaceReplica,
            identity: &'a str,
            during_push: bool,
            after: Mutex<Vec<String>>,
        }
        impl ReplicaTransport for Returning<'_> {
            async fn call(
                &self,
                method: &str,
                path: &str,
                _: Vec<u8>,
                _: &str,
            ) -> Result<Vec<u8>, String> {
                if self.during_push && path == "/api/device/current" {
                    return Ok(br#"{"user":{"id":"owner"},"device":{"id":"old-phone"}}"#.to_vec());
                }
                let interrupt = if self.during_push {
                    "/api/relay/v1/sync/push"
                } else {
                    "/api/device/current"
                };
                if path != interrupt {
                    self.after.lock().unwrap().push(format!("{method} {path}"));
                    return Err("stale request".into());
                }
                self.other.suspend_access().unwrap();
                let db = &self.other.db;
                db.confirm_paired_sync(db.paired_generation().unwrap(), 200)?;
                self.other
                    .post("p".into(), None, "New".into(), "Keep this local".into())
                    .unwrap();
                if self.during_push {
                    return Ok(br#"{"accepted":2,"serverSeq":2}"#.to_vec());
                }
                Ok(serde_json::to_vec(&serde_json::json!({
                    "user": {"id": self.identity}, "device": {"id": "old-phone"}
                }))
                .unwrap())
            }
        }
        let origin = "https://relay.invalid";
        for (identity, during_push) in [("owner", false), ("different", false), ("owner", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("paired.db").to_str().unwrap().to_owned();
            let running = SurfaceReplica::open("phone".into(), path.clone()).unwrap();
            let second = SurfaceReplica::open("phone".into(), path).unwrap();
            running.db.bind_sync_account(origin, "owner").unwrap();
            running.db.confirm_paired_sync(0, 100).unwrap();
            if during_push {
                running
                    .post("p".into(), None, "Previous".into(), "In flight".into())
                    .unwrap();
            }
            let transport = Returning {
                other: &second,
                identity,
                during_push,
                after: Mutex::default(),
            };
            assert!(running.sync_with(origin, &transport).await.is_err());
            assert_eq!(transport.after.into_inner().unwrap(), Vec::<String>::new());
            assert_eq!(second.status().unwrap().last_sync_secs, 200);
            assert_eq!(
                second.status().unwrap().pending,
                if during_push { 4 } else { 2 }
            );
        }
    }

    #[tokio::test]
    async fn a_delayed_pull_cannot_reopen_a_scope_suspended_by_another_handle() {
        use vapor_store::replication::ReplicaTransport;
        struct Slow {
            started: tokio::sync::Notify,
            resume: tokio::sync::Notify,
        }
        impl ReplicaTransport for Slow {
            async fn call(
                &self,
                _: &str,
                path: &str,
                _: Vec<u8>,
                _: &str,
            ) -> Result<Vec<u8>, String> {
                if path == "/api/device/current" {
                    return Ok(br#"{"user":{"id":"owner"},"device":{"id":"phone"}}"#.to_vec());
                }
                assert!(path.starts_with("/api/relay/v1/sync/pull?"));
                self.started.notify_one();
                self.resume.notified().await;
                Ok(br#"{"headSeq":0,"watermarkSeq":0,"changes":[]}"#.to_vec())
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("paired.db").to_str().unwrap().to_owned();
        let running = SurfaceReplica::open("phone".into(), path.clone()).unwrap();
        let second = SurfaceReplica::open("phone".into(), path).unwrap();
        let transport = Arc::new(Slow {
            started: Default::default(),
            resume: Default::default(),
        });
        let job = tokio::spawn({
            let transport = transport.clone();
            async move { running.sync_with("https://vapor.town", &*transport).await }
        });
        transport.started.notified().await;
        second.suspend_access().unwrap();
        transport.resume.notify_one();
        assert!(job.await.unwrap().is_err());
        assert_eq!(second.status().unwrap().last_sync_secs, 0);
    }
}
