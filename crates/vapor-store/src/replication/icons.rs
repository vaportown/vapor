// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Released clients could publish the icon facet before uploading its bytes
//! with the session record. Only an icon 404 permits a missing download.
//! Persist it before returning the page, without pinning the account's cursor.
use super::{ReplicaTransport, SyncChange, VaporStore, icon_digest, verify_bytes};
use crate::{SqliteConn, hex_encode};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const FIRST_DELAY_MS: u64 = 60_000;
const MISSING: &str = "relay returned HTTP 404";

#[derive(PartialEq, Eq)]
pub(super) struct Scope {
    source: Option<String>,
    generation: i64,
}

impl Scope {
    pub(super) fn read(db: &VaporStore) -> Result<Self, String> {
        let guard = db.inner.lock().unwrap_or_else(|p| p.into_inner());
        Self::current(&guard.conn)
    }

    fn current(conn: &SqliteConn) -> Result<Self, String> {
        let row = conn
            .query_cached(
                "SELECT (SELECT value FROM _vapor_meta WHERE key='sync_account'),
             (SELECT value FROM _vapor_meta WHERE key='paired_generation')",
                &[],
            )?
            .pop()
            .ok_or("missing replica binding")?;
        Ok(Self {
            source: row
                .get_opt_string(0)
                .map(|key| hex_encode(&Sha256::digest(key.as_bytes()))),
            generation: row
                .get_opt_string(1)
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "invalid paired generation")?,
        })
    }

    fn check(&self, conn: &SqliteConn) -> Result<(), String> {
        if &Self::current(conn)? != self {
            return Err("Paired access changed during sync".into());
        }
        Ok(())
    }

    fn is_pending(&self, db: &VaporStore, hash: &str) -> Result<bool, String> {
        let guard = db.inner.lock().unwrap_or_else(|p| p.into_inner());
        self.check(&guard.conn)?;
        let Some(source) = self.source.as_deref() else {
            return Ok(false);
        };
        Ok(!guard
            .conn
            .query_cached(
                "SELECT 1 FROM _vapor_icon_repairs WHERE source=?1 AND sha256=?2",
                &[source.into(), hash.into()],
            )?
            .is_empty())
    }

    fn record(&self, db: &VaporStore, hash: &str, now: u64, verified: bool) -> Result<(), String> {
        let guard = db.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(source) = self.source.as_deref() else {
            return if verified {
                Ok(())
            } else {
                Err(MISSING.into())
            };
        };
        guard.conn.with_tx(|conn| {
            self.check(conn)?;
            if verified {
                conn.execute_cached(
                    "DELETE FROM _vapor_icon_repairs WHERE source=?1 AND sha256=?2",
                    &[source.into(), hash.into()],
                )?;
            } else {
                conn.execute_cached(
                    "INSERT OR IGNORE INTO _vapor_icon_repairs(source,sha256,retry_at_ms)
                     VALUES(?1,?2,?3)",
                    &[
                        source.into(),
                        hash.into(),
                        now.saturating_add(FIRST_DELAY_MS).into(),
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Claim one due repair before I/O so a crash or overlapping poll cannot
    /// cause a retry loop. Double the delay on each miss, up to one day.
    fn claim(&self, db: &VaporStore, now: u64) -> Result<Option<String>, String> {
        let Some(source) = self.source.as_deref() else {
            return Ok(None);
        };
        let guard = db.inner.lock().unwrap_or_else(|p| p.into_inner());
        // An ordinary idle pull must not take the SQLite writer lock.
        if guard
            .conn
            .query_cached(
                "SELECT 1 FROM _vapor_icon_repairs WHERE source=?1 AND retry_at_ms<=?2 LIMIT 1",
                &[source.into(), now.into()],
            )?
            .is_empty()
        {
            return Ok(None);
        }
        guard.conn.with_tx(|conn| {
            self.check(conn)?;
            let next = conn.query_cached(
                "UPDATE _vapor_icon_repairs SET attempts=MIN(attempts+1,11),
                    retry_at_ms=?2+MIN(86400000,?3 << (attempts+1))
                 WHERE source=?1 AND sha256=(
                     SELECT sha256 FROM _vapor_icon_repairs WHERE source=?1 AND retry_at_ms<=?2
                     ORDER BY retry_at_ms,sha256 LIMIT 1
                 ) RETURNING sha256",
                &[source.into(), now.into(), FIRST_DELAY_MS.into()],
            )?;
            Ok(next.first().map(|r| r.get_string(0)))
        })
    }
}

async fn download(
    client: &impl ReplicaTransport,
    db: &VaporStore,
    scope: &Scope,
    hash: &str,
    now: u64,
) -> Result<(), String> {
    let bytes = client
        .call(
            "GET",
            &format!("/api/relay/v1/blobs/{hash}"),
            Vec::new(),
            "application/octet-stream",
        )
        .await?;
    verify_bytes(hash, None, &bytes)?;
    if &Scope::read(db)? != scope {
        return Err("Paired access changed during sync".into());
    }
    db.put_blob("image/png", &bytes, now / 1000)?;
    Ok(())
}

// spec[impl sync.facets.relay-same]
pub(super) async fn receive(
    client: &impl ReplicaTransport,
    db: &VaporStore,
    scope: &Scope,
    changes: &[SyncChange],
    now: u64,
) -> Result<(), String> {
    let page = changes
        .iter()
        .filter_map(|c| icon_digest(&c.namespace, &c.table, &c.pk, &c.envelope))
        .collect::<BTreeSet<_>>();
    for hash in page {
        let pending = scope.is_pending(db, hash)?;
        if let Some(blob) = db.get_blob(hash)? {
            verify_bytes(hash, None, &blob.data)?;
            if pending {
                scope.record(db, hash, now, true)?;
            }
        } else if !pending {
            match download(client, db, scope, hash, now).await {
                Err(error) if error == MISSING => scope.record(db, hash, now, false)?,
                result => result?,
            }
        }
    }
    // Retry only after a successful, authenticated pull, including an empty
    // page. Never let a failed background repair stall unrelated changes.
    for _ in 0..2 {
        let Some(hash) = scope.claim(db, now)? else {
            break;
        };
        let result = if let Some(blob) = db.get_blob(&hash)? {
            verify_bytes(&hash, None, &blob.data)
        } else {
            download(client, db, scope, &hash, now).await
        };
        match result {
            Ok(()) => scope.record(db, &hash, now, true)?,
            Err(e) if e == MISSING => continue,
            Err(e)
                if matches!(
                    e.as_str(),
                    "relay returned HTTP 401"
                        | "relay returned HTTP 402"
                        | "relay returned HTTP 403"
                ) =>
            {
                return Err(e);
            }
            Err(_) => break,
        }
    }
    Ok(())
}
