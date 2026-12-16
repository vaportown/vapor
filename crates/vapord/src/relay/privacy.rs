// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The live relay can discover routing state. Only a local launch option
//! authorizes the v1 content routes. A separately reviewed paired view uses
//! its own audience, grant, and reply type in `paired`.

use super::{DaemonState, RelayConfig, VERSION, execute_rpc, relayed};
use axum::Router;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use vapor_proto::{
    AccountReadiness, AccountRecord, ClaimResetResponse, HandoffReceipt, HostId, Lease, PoolEvent,
    PoolSnapshot, RemoveAccountResponse, TaskAttention, TaskRecord, UsageSnapshot,
};
use vapor_store::scrub::{UNKNOWN_HOST_TITLE, scrub_text_secrets};

#[cfg(test)]
mod tests;

/// A connection's maximum access. Incoming frames cannot opt in. A signed
/// cutover closes a content connection before the next v1 delivery.
#[derive(Clone, Copy)]
pub(super) struct Access<'a> {
    pub(super) host: &'a str,
    pub(super) content: bool,
}

// The relay uses these exact keys for selection. Never replace a rejected
// key with a placeholder that could address a different record.
fn routing_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        && !holds_token(id)
}

// A token starts the ID or follows a separator. The same letters inside a
// word, such as the "sk-" in "task-" or "desk-", are part of a name. The
// scrubber leaves the first byte in place unless a token starts there: its
// replacement text opens with a byte no routing ID can hold.
fn holds_token(id: &str) -> bool {
    let bytes = id.as_bytes();
    (0..bytes.len())
        .filter(|&at| at == 0 || !bytes[at - 1].is_ascii_alphanumeric())
        .any(|at| {
            let (clean, hits) = scrub_text_secrets(&id[at..]);
            hits > 0 && clean.as_bytes().first() != Some(&bytes[at])
        })
}

// The relay percent-encodes the colon in a harness ID. Accept that spelling
// and the literal ID. Never rewrite the path delivered to the local router.
fn account_segment(id: &str) -> bool {
    id.len() <= 3 * 256 && routing_id(&id.replace("%3A", ":").replace("%3a", ":"))
}

/// Provider group names and model lists come from free text. The aggregate
/// quota windows and their observation time have a fixed numeric schema.
fn usage(source: UsageSnapshot) -> UsageSnapshot {
    UsageSnapshot {
        observed_at_secs: source.observed_at_secs,
        five_hour: source.five_hour,
        weekly: source.weekly,
        groups: Vec::new(),
        earned_reset_available: source.earned_reset_available,
    }
}

impl Access<'_> {
    // spec[impl sync.sealed.companion-cutover]
    pub(super) async fn check(self, state: &DaemonState) -> Result<(), &'static str> {
        if !self.content {
            return Ok(());
        }
        // Another client can update the signed head in the same database.
        // Recheck the durable decision after waits, including blocked writes.
        let reader = state.clone();
        let allowed = crate::blocking::run(move || {
            reader
                .vapor_store()
                .is_ok_and(|store| matches!(store.legacy_content_allowed(), Ok(true)))
        })
        .await
        .unwrap_or(false);
        let mut activity = state.sync_activity();
        activity.relay_content &= allowed;
        if activity.relay_content {
            Ok(())
        } else {
            Err("The host stopped sharing live content.")
        }
    }

    pub(super) fn host_name(self, cfg: &RelayConfig) -> String {
        if self.content {
            return cfg.host_name.clone();
        }
        let hash = Sha256::digest(self.host);
        format!(
            "Host {:02x}{:02x}{:02x}{:02x}",
            hash[0], hash[1], hash[2], hash[3]
        )
    }

    fn account(self, source: AccountRecord) -> Option<AccountRecord> {
        if !routing_id(&source.id.0) || source.host_id.as_ref().is_some_and(|id| id.0 != self.host)
        {
            return None;
        }
        let readiness = match source.readiness {
            AccountReadiness::Held { .. } => AccountReadiness::Held {
                reason: String::new(),
            },
            AccountReadiness::Limited { resets_at_secs, .. } => AccountReadiness::Limited {
                resets_at_secs,
                reason: String::new(),
            },
            state @ (AccountReadiness::Ready | AccountReadiness::SignedOut) => state,
        };
        Some(AccountRecord {
            label: source.id.0.clone(),
            id: source.id,
            provider: source.provider,
            host_id: source.host_id,
            pinned_host: source
                .pinned_host
                .filter(|id| id.0 == self.host || id.0 == "local"),
            config_dir: None,
            readiness,
            usage: source.usage.map(usage),
            active_sessions: source.active_sessions,
            active_frontier_sessions: source.active_frontier_sessions,
            supports_images: source.supports_images,
            facets: Default::default(),
        })
    }

    // A wrapper on this computer records the machine's hostname, or "local",
    // in place of the relay host ID. Publish its lease under the connection's
    // host ID and keep that name on the host. A wrapper on another computer
    // can lease from this daemon too. Its session runs there, so a lease
    // that names another host stays out. A remote wrapper with no hostname
    // also records "local", and release, limit, and handoff events carry no
    // host, so those cannot be told apart here.
    fn lease(self, row: Lease, hostname: &str) -> Option<Lease> {
        let here = [self.host, hostname, "local"].contains(&row.host_id.0.as_str());
        if !here || !routing_id(&row.account_id.0) || !routing_id(&row.session_id.0) {
            return None;
        }
        Some(Lease {
            token: row.token,
            session_id: row.session_id,
            host_id: HostId(self.host.to_owned()),
            account_id: row.account_id,
            provider: row.provider,
            tier: row.tier,
            acquired_at_secs: row.acquired_at_secs,
            expires_at_secs: row.expires_at_secs,
        })
    }

    pub(super) fn pool(self, pool: PoolSnapshot) -> PoolSnapshot {
        if self.content {
            return pool;
        }
        let hostname = crate::state::local_hostname();
        PoolSnapshot {
            generated_at_secs: pool.generated_at_secs,
            accounts: pool
                .accounts
                .into_iter()
                .filter_map(|row| self.account(row))
                .collect(),
            leases: pool
                .leases
                .into_iter()
                .filter_map(|row| self.lease(row, &hostname))
                .collect(),
            metadata: Default::default(),
        }
    }

    // Build a new record so adding a field forces a privacy decision. Older
    // clients require the prompt, title, folder, project, and terminal keys.
    // spec[impl naming.compat.relay-content]
    fn task(self, row: TaskRecord) -> Option<TaskRecord> {
        if !routing_id(&row.id) || row.host_id.as_ref().is_some_and(|id| id.0 != self.host) {
            return None;
        }
        Some(TaskRecord {
            id: row.id,
            prompt: String::new(),
            title: UNKNOWN_HOST_TITLE.to_owned(),
            provider: row.provider,
            cwd: String::new(),
            project: String::new(),
            rex_session: String::new(),
            rex_window: None,
            rex_block: None,
            account_id: row.account_id.filter(|id| routing_id(&id.0)),
            session_id: row.session_id.filter(|id| routing_id(&id.0)),
            pid: None,
            state: row.state,
            headline: String::new(),
            created_at_secs: row.created_at_secs,
            updated_at_secs: row.updated_at_secs,
            host_id: row.host_id,
            tier: row.tier,
            model: None,
            attention: row.attention.map(|a| TaskAttention {
                kind: a.kind,
                since_secs: a.since_secs,
                message: String::new(),
            }),
            origin: row.origin,
            facets: Default::default(),
        })
    }

    pub(super) fn tasks(self, rows: Vec<TaskRecord>) -> Vec<TaskRecord> {
        if self.content {
            return rows;
        }
        rows.into_iter().filter_map(|row| self.task(row)).collect()
    }

    // Only events needed for discovery and notification delivery. A new
    // variant must declare whether it can travel on this channel.
    pub(super) fn event(self, event: PoolEvent) -> Option<PoolEvent> {
        use PoolEvent::*;
        if self.content {
            return relayed(event);
        }
        Some(match event {
            Snapshot(pool) => Snapshot(self.pool(pool)),
            AccountUpdated(row) => AccountUpdated(self.account(row)?),
            TaskUpdated(row) => TaskUpdated(self.task(row)?),
            TaskRemoved { task_id } => {
                return routing_id(&task_id).then_some(TaskRemoved { task_id });
            }
            LeaseAcquired(row) => LeaseAcquired(self.lease(row, &crate::state::local_hostname())?),
            LeaseReleased { token, session_id } => {
                return routing_id(&session_id.0).then_some(LeaseReleased { token, session_id });
            }
            UsageObserved {
                account_id,
                provider,
                usage: source,
            } => {
                return routing_id(&account_id.0).then(|| UsageObserved {
                    account_id,
                    provider,
                    usage: usage(source),
                });
            }
            ResetEligible {
                account_id,
                provider,
                ..
            } => {
                return routing_id(&account_id.0).then_some(ResetEligible {
                    account_id,
                    provider,
                    claim_url: None,
                });
            }
            LimitHit {
                session_id,
                account_id,
                provider,
                resolved_by_reset,
                ..
            } => {
                if !routing_id(&session_id.0) || !routing_id(&account_id.0) {
                    return None;
                }
                LimitHit {
                    session_id,
                    account_id,
                    provider,
                    reason: String::new(),
                    resolved_by_reset,
                }
            }
            HandoffCommitted(receipt) => {
                if !routing_id(&receipt.session_id.0)
                    || !routing_id(&receipt.from_account.0)
                    || !routing_id(&receipt.to_account.0)
                {
                    return None;
                }
                HandoffCommitted(HandoffReceipt {
                    session_id: receipt.session_id,
                    swap_epoch: receipt.swap_epoch,
                    from_account: receipt.from_account,
                    to_account: receipt.to_account,
                    to_provider: receipt.to_provider,
                    committed_at_secs: receipt.committed_at_secs,
                    reason: None,
                })
            }
            SessionStatus { .. }
            | SessionTitle { .. }
            | NativeSessionCopied(_)
            | ApprovalUpdated(_)
            | SessionStarted { .. }
            | SessionEnded { .. } => return None,
        })
    }

    /// Authorize before dispatch so a refused write has no effect. Only a
    /// successful, typed reply can cross the connection. Local errors can
    /// include command output, quoted input, and private paths.
    // spec[impl ui.relay.typed]
    pub(super) async fn rpc(
        self,
        router: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        if self.content {
            return execute_rpc(router, method, path, body).await;
        }
        let Some(reply) = Reply::for_request(method, path) else {
            return (
                403,
                json!({"error":"This host shares status only. This action needs a host started with --relay-content, and sync that has not switched to encrypted."}),
            );
        };
        let (status, body) = execute_rpc(router, method, path, body).await;
        if status != 200 {
            if !(400..=599).contains(&status) {
                return (502, json!({"error":"Invalid host response"}));
            }
            if status == 409
                && matches!(reply, Reply::Removed)
                && let Some(count) = body["active_sessions"].as_u64()
            {
                return (
                    status,
                    json!({"error":"This harness has active sessions.", "active_sessions":count}),
                );
            }
            return (
                status,
                json!({"error":"The host could not complete the request. Check the host for details."}),
            );
        }
        match reply.project(self, body) {
            Some(projected) => (status, projected),
            None => (502, json!({"error":"Invalid host response"})),
        }
    }
}

enum Reply {
    Health,
    Features,
    Pool,
    Tasks,
    Account,
    Removed,
    Reset,
    FuelPool,
}

impl Reply {
    fn for_request(method: &str, path: &str) -> Option<Self> {
        let endpoint = path.split('?').next()?;
        let segments: Vec<_> = endpoint.split('/').collect();
        Some(match (method, segments.as_slice()) {
            ("GET", ["", "v1", "health"]) => Self::Health,
            ("GET", ["", "v2", "meta"]) => Self::Features,
            ("GET", ["", "v1", "snapshot"]) | ("POST", ["", "v1", "probe"]) => Self::Pool,
            ("GET", ["", "v1", "tasks"]) => Self::Tasks,
            ("POST", ["", "v1", "accounts", id, "hold" | "unhold"]) if account_segment(id) => {
                Self::Account
            }
            ("POST", ["", "v1", "accounts", id, "claim-reset"]) if account_segment(id) => {
                Self::Reset
            }
            ("DELETE", ["", "v1", "accounts", id]) if account_segment(id) => Self::Removed,
            ("GET", ["", "v1", "fuel-pools", _])
            | ("POST", ["", "v1", "fuel-pools", "commands"]) => Self::FuelPool,
            _ => return None,
        })
    }

    fn project(self, access: Access<'_>, body: Value) -> Option<Value> {
        use serde_json::{from_value, to_value};
        match self {
            Self::Health => (body["status"] == "ok" && body["version"] == VERSION)
                .then(|| json!({"status":"ok","version": VERSION})),
            // Discovery cannot offer model dispatch or file import while
            // the corresponding command is unavailable.
            Self::Features => {
                from_value::<Vec<vapor_events::Feature>>(body["features"].clone()).ok()?;
                (body["host"] == access.host)
                    .then(|| json!({"host": access.host, "version": VERSION, "features": []}))
            }
            Self::Pool => to_value(access.pool(from_value(body).ok()?)).ok(),
            Self::Tasks => to_value(access.tasks(from_value(body).ok()?)).ok(),
            Self::Account => to_value(access.account(from_value(body).ok()?)?).ok(),
            Self::Removed => to_value(from_value::<RemoveAccountResponse>(body).ok()?).ok(),
            Self::Reset => {
                let reset: ClaimResetResponse = from_value(body).ok()?;
                if !routing_id(&reset.account_id.0) {
                    return None;
                }
                to_value(ClaimResetResponse {
                    account_id: reset.account_id,
                    provider: reset.provider,
                    status: reset.status,
                    reason: None,
                    reason_code: reset.reason_code,
                    claim_url: None,
                    source: String::new(),
                })
                .ok()
            }
            // handle_incoming_text serializes this as MissionFuelPool.
            // Its string keys must also be safe routing IDs.
            Self::FuelPool => (body["host"] == access.host
                && body["id"].as_str().is_some_and(routing_id)
                && body["weights"].as_object()?.keys().all(|id| routing_id(id)))
            .then_some(body),
        }
    }
}
