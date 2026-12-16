// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Placement names are supplied by wrappers for account selection. Only the
//! listener knows whether a wrapper ran here. Persist that fact with the pool,
//! scoped to this installation and to the exact live fencing tokens.

use super::*;
const KEY: &str = "local_lease_tokens";

#[derive(Default)]
pub(crate) struct LocalLeases(StdMutex<BTreeMap<LeaseToken, Lease>>);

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
                    entries.insert(lease.token, lease.clone());
                }
            }
        }
    }

    pub(super) fn save(&self, snapshot: &mut PoolSnapshot, host: &HostId) -> io::Result<()> {
        let entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let local: Vec<_> = snapshot
            .leases
            .iter()
            .filter(|lease| entries.get(&lease.token) == Some(*lease))
            .map(|lease| lease.token)
            .collect();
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
            entries.insert(lease.token, lease.clone());
        }
    }

    pub(super) fn renewed(&self, lease: &Lease) {
        if let Some(known) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&lease.token)
        {
            known.expires_at_secs = lease.expires_at_secs;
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
            .is_ok_and(|entries| entries.get(&lease.token) == Some(lease))
    }
}
