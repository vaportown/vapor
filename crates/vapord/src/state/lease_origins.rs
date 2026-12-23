// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Placement names are supplied by wrappers for account selection. Only the
//! listener knows whether a wrapper ran here. Persist that fact with the pool,
//! scoped to this installation and to the exact live fencing tokens.

use super::*;
use sha2::{Digest, Sha256};

const KEY: &str = "local_lease_tokens";

pub(super) fn summary_key(token: LeaseToken) -> String {
    format!("local_summary_owner.{}", token.0)
}

/// How long a session that moved counts as at work, whatever its record says. Its new client
/// shows an empty editor until Vapor has typed the handoff.
const ARRIVES: u64 = 30;

struct LocalLease {
    lease: Lease,
    owner: Option<String>,
    /// Whether the session came by a move, and not by a start or by opening again.
    moved: bool,
}

// Keep only a per-lease comparison with the original profile and payer.
// A renewal changes expiry. The other fields must survive a restart intact.
fn owner(lease: &Lease, binding: &crate::trail::Binding) -> Option<String> {
    if lease.provider != ProviderKind::Claude {
        return None;
    }
    let input = serde_json::to_vec(&(
        lease.token,
        &lease.session_id,
        &lease.host_id,
        &lease.account_id,
        lease.acquired_at_secs,
        binding.profile_key.as_ref()?,
        &binding.key,
    ))
    .ok()?;
    Some(format!("{:x}", Sha256::digest(input)))
}

#[derive(Default)]
pub(crate) struct LocalLeases(StdMutex<HashMap<LeaseToken, LocalLease>>);

impl LocalLeases {
    pub(crate) fn restore(&self, snapshot: &PoolSnapshot, host: &HostId) {
        let Some((origin, tokens)) = snapshot.metadata.get(KEY).and_then(|raw| {
            serde_json::from_str::<(HostId, std::collections::BTreeSet<LeaseToken>)>(raw).ok()
        }) else {
            return;
        };
        if origin == *host {
            let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
            for lease in &snapshot.leases {
                if tokens.contains(&lease.token) {
                    entries.insert(
                        lease.token,
                        LocalLease {
                            lease: lease.clone(),
                            owner: snapshot
                                .metadata
                                .get(&summary_key(lease.token))
                                .filter(|value| {
                                    value.len() == 64
                                        && value.bytes().all(|b| b.is_ascii_hexdigit())
                                })
                                .cloned(),
                            moved: false,
                        },
                    );
                }
            }
        }
    }

    pub(super) fn save(&self, snapshot: &mut PoolSnapshot, host: &HostId) -> io::Result<()> {
        let entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut local = Vec::new();
        for lease in &snapshot.leases {
            if let Some(entry) = entries.get(&lease.token)
                && entry.lease == *lease
            {
                local.push(lease.token);
                if let Some(owner) = &entry.owner {
                    snapshot
                        .metadata
                        .insert(summary_key(lease.token), owner.clone());
                }
            }
        }
        if !local.is_empty() {
            snapshot
                .metadata
                .insert(KEY.into(), serde_json::to_string(&(host, local))?);
        }
        Ok(())
    }

    pub(super) fn acquired(&self, ledger: &PoolLedger, lease: &Lease, local: bool) {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Limit memory to active entries even if an account removal or an
        // expiry reclaims a token outside the normal release path.
        entries.retain(|token, _| ledger.get_lease(*token).is_some());
        if local {
            entries.insert(
                lease.token,
                LocalLease {
                    lease: lease.clone(),
                    owner: None,
                    moved: false,
                },
            );
        }
    }

    pub(super) fn moved(&self, token: LeaseToken) {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get_mut(&token) {
            entry.moved = true;
        }
    }

    /// The leases of the sessions that have just moved.
    pub(crate) fn arriving(&self, now: u64) -> BTreeSet<LeaseToken> {
        let entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let arrives = |entry: &&LocalLease| {
            entry.moved && entry.lease.acquired_at_secs.saturating_add(ARRIVES) > now
        };
        let arriving = entries.values().filter(arrives);
        arriving.map(|entry| entry.lease.token).collect()
    }

    pub(super) fn bind_summary_owner(&self, lease: &Lease, binding: &crate::trail::Binding) {
        if let Ok(mut entries) = self.0.lock()
            && let Some(entry) = entries.get_mut(&lease.token)
            && entry.lease == *lease
        {
            entry.owner = owner(lease, binding);
        }
    }

    pub(super) fn same_summary_owner(
        &self,
        lease: &Lease,
        binding: &crate::trail::Binding,
    ) -> bool {
        self.0.lock().is_ok_and(|entries| {
            entries.get(&lease.token).is_some_and(|e| {
                e.lease == *lease && e.owner.is_some() && e.owner == owner(lease, binding)
            })
        })
    }

    /// Whether the saved profile and payer of `lease` name someone other than `binding`.
    /// False when nothing was saved, as for a lease acquired between meter refreshes.
    pub(super) fn saved_owner_differs(
        &self,
        lease: &Lease,
        binding: &crate::trail::Binding,
    ) -> bool {
        self.0.lock().is_ok_and(|entries| {
            entries.get(&lease.token).is_some_and(|e| {
                e.lease == *lease && e.owner.is_some() && e.owner != owner(lease, binding)
            })
        })
    }

    pub(super) fn renewed(&self, lease: &Lease) {
        if let Some(known) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&lease.token)
        {
            known.lease.expires_at_secs = lease.expires_at_secs;
        }
    }

    pub(super) fn forget(&self, token: LeaseToken) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
    }

    pub(crate) fn includes(&self, lease: &Lease) -> bool {
        self.0
            .lock()
            .is_ok_and(|entries| entries.get(&lease.token).is_some_and(|e| e.lease == *lease))
    }
}
