// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Device-local review of signed packages delivered through the user's workspace.
//! Transport never copies a grant, enabled flag, or executable registry row.
use super::*;
use serde_json::json;

pub const MAX_PACKAGE_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedPackage {
    pub id: String,
    pub version: String,
    pub permissions: PluginPermissions,
    pub source: String,
    pub signature: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SignedPluginOffer {
    #[serde(flatten)]
    pub package: SignedPackage,
    pub publisher: String,
    pub sha256: String,
    pub bytes: usize,
}

pub fn verify_package_publisher(id: &str, publisher: &str) -> Result<(), String> {
    if personal_lens_parent(id).is_some_and(|(owner, _)| !owner.eq_ignore_ascii_case(publisher)) {
        return Err("ejected lens publisher mismatch".into());
    }
    if id.starts_with("@vapor/") && publisher != FIRST_PARTY_PUBLISHER.trim() {
        return Err("reserved first-party publisher".into());
    }
    Ok(())
}

impl SignedPackage {
    pub fn verify(&self, publisher: &str) -> Result<(), String> {
        verify_package_publisher(&self.id, publisher)?;
        verify_plugin_bundle_ed25519(
            publisher,
            &self.signature,
            &self.id,
            &self.version,
            self.source.as_bytes(),
            &self.permissions,
        )
    }
}

impl VaporStore {
    pub fn last_ejected_version(&self, name: &str) -> Result<Option<String>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard
            .conn
            .query(
                "SELECT value FROM _vapor_meta WHERE key=?1",
                &[SqlVal::from(format!("ejected_source:{name}"))],
            )?
            .first()
            .map(|row| row.get_string(0)))
    }

    /// The editor already runs the local file. Only its signed offer travels.
    pub fn publish_ejected_package(
        &self,
        package: &SignedPackage,
        publisher: &str,
        now: u64,
    ) -> Result<(), String> {
        let (owner, parent) =
            personal_lens_parent(&package.id).ok_or("invalid local lens identity")?;
        if owner != publisher {
            return Err("ejected lens publisher mismatch".into());
        }
        let name = parent.strip_prefix("@vapor/").ok_or("unknown parent")?;
        let raw = serde_json::to_vec(package).map_err(|e| e.to_string())?;
        if raw.len() > MAX_PACKAGE_BYTES {
            return Err("bundle too large".into());
        }
        package.verify(publisher)?;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn.with_tx(|conn| {
            conn.execute(
                "INSERT INTO _vapor_meta(key,value) VALUES('plugin_author',?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE value!=excluded.value",
                &[SqlVal::from(publisher)],
            )?;
            let stamp = guard.stamp(now.saturating_mul(1000))?;
            queue(conn, package, publisher, &raw, stamp.as_str())?;
            conn.execute(
                "INSERT INTO _vapor_meta(key,value) VALUES(?1,?2)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                &[
                    SqlVal::from(format!("ejected_source:{name}")),
                    SqlVal::from(package.version.as_str()),
                ],
            )?;
            Ok(())
        })
    }

    /// Preserves the exact reviewed artifact bytes, including JSON whitespace. A local install
    /// and its outgoing offer commit together. Source containing private material stays local.
    pub fn install_signed_package(
        &self,
        bytes: &[u8],
        publisher: &str,
        approve: bool,
        now: u64,
    ) -> Result<(RegisteredPluginRecord, PermissionDiff), String> {
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err("bundle too large".into());
        }
        let package: SignedPackage = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        package.verify(publisher)?;
        self.install_verified_package(&package, publisher, bytes, approve, now)
    }

    pub fn pending_plugin_offers(&self) -> Result<Vec<SignedPluginOffer>, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows=guard.conn.query(
            "SELECT o.publisher,o.sha256,o.bundle,o.id FROM _vapor_plugin_offers o
             LEFT JOIN _vapor_plugins p ON p.plugin_id = o.id
             WHERE o.bundle IS NOT NULL AND o.publisher != COALESCE((SELECT value FROM _vapor_meta WHERE key='plugin_author'),'') AND (p.signature_hex IS NULL OR (p.signer_pubkey_hex = o.publisher AND p.signature_hex != o.signature))
             ORDER BY o.id", &[])?;
        drop(guard);
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let (publisher, sha256, bytes, id) = (
                    row.get_string(0),
                    row.get_string(1),
                    row.get_blob(2),
                    row.get_string(3),
                );
                let package = registry_store::stored_package(&id, &sha256, &publisher, &bytes)?;
                Some(SignedPluginOffer {
                    package,
                    publisher,
                    sha256,
                    bytes: bytes.len(),
                })
            })
            .collect())
    }

    /// Preview/approval callers bind the digest to the reviewed package on this device.
    pub fn plugin_offer_bytes(&self, id: &str, sha256: &str) -> Result<Option<Vec<u8>>, String> {
        let rows=self.inner.lock().unwrap_or_else(|e| e.into_inner()).conn.query(
            "SELECT bundle,publisher FROM _vapor_plugin_offers WHERE id=?1 AND sha256=?2 AND length(bundle)<=?3",
            &[id.into(),sha256.into(),(MAX_PACKAGE_BYTES as u64).into()])?;
        Ok(rows.first().and_then(|row| {
            let raw = row.get_blob(0);
            registry_store::stored_package(id, sha256, &row.get_string(1), &raw)?;
            Some(raw)
        }))
    }
}

pub(super) fn shareable_contents(raw: &[u8]) -> bool {
    let Ok(mut contents) = serde_json::from_slice::<Value>(raw) else {
        return false;
    };
    scrub_secrets(&mut contents) == 0
}

/// Nothing sends packages without sync.
pub(super) fn sendable(_id: &str, _envelope: &Value) -> bool {
    false
}

pub(super) fn queue(
    _conn: &SqliteConn,
    _package: &SignedPackage,
    _publisher: &str,
    _raw: &[u8],
    _hlc: &str,
) -> Result<(), String> {
    Ok(())
}

pub(super) fn apply(_conn: &SqliteConn, _ch: &SyncChange) -> Result<(), String> {
    Ok(())
}
