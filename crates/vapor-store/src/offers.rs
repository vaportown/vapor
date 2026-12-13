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

/// The sync envelope contains exactly one package column. Only that original
/// byte sequence and its verified metadata may leave this host.
pub(super) fn sendable(id: &str, envelope: &Value) -> bool {
    let Some(offer) = envelope
        .as_object()
        .filter(|v| v.len() == 1)
        .and_then(|v| v.get("package"))
        .and_then(Value::as_object)
        .filter(|v| v.len() == 4)
    else {
        return false;
    };
    let (Some(publisher), Some(sha), Some(len), Some(raw)) = (
        offer.get("publisher").and_then(Value::as_str),
        offer.get("sha256").and_then(Value::as_str),
        offer.get("bytes").and_then(Value::as_u64),
        offer.get("json").and_then(Value::as_str),
    ) else {
        return false;
    };
    raw.len() as u64 == len
        && registry_store::stored_package(id, sha, publisher, raw.as_bytes()).is_some()
        && shareable_contents(raw.as_bytes())
}

pub(super) fn queue(
    conn: &SqliteConn,
    package: &SignedPackage,
    publisher: &str,
    raw: &[u8],
    hlc: &str,
) -> Result<(), String> {
    let mut contents: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    if scrub_secrets(&mut contents) > 0 {
        return Ok(());
    }
    let sha = hex_encode(&Sha256::digest(raw));
    if !conn
        .query(
            "SELECT 1 FROM _vapor_plugin_offers WHERE id=?1 AND sha256=?2 AND publisher=?3",
            &[
                SqlVal::from(package.id.as_str()),
                SqlVal::from(sha.as_str()),
                SqlVal::from(publisher),
            ],
        )?
        .is_empty()
    {
        return Ok(());
    }
    // The common field transport externalizes large package columns to authenticated R2.
    // Preserve JSON whitespace and key order so preview and install identify the same bytes.
    let text = std::str::from_utf8(raw).map_err(|e| e.to_string())?;
    let env = json!({"package":{"publisher":publisher,"sha256":sha,"bytes":raw.len(),"json":text}})
        .to_string();
    conn.execute(
        "DELETE FROM _vapor_outbox WHERE namespace='core' AND table_name='core_plugins' AND pk=?1",
        &[SqlVal::from(package.id.as_str())],
    )?;
    conn.execute("INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,fence,changed_cols_json,envelope_json)
        VALUES('core','core_plugins',?1,'upsert',?2,0,'[\"package\"]',?3)",
        &[SqlVal::from(package.id.as_str()),SqlVal::from(hlc),SqlVal::from(env)])?;
    save(
        conn,
        &package.id,
        hlc,
        publisher,
        &sha,
        &package.signature,
        Some(raw),
    )
}

fn save(
    conn: &SqliteConn,
    id: &str,
    hlc: &str,
    publisher: &str,
    sha: &str,
    signature: &str,
    bytes: Option<&[u8]>,
) -> Result<(), String> {
    conn.execute("INSERT INTO _vapor_plugin_offers(id,hlc,publisher,sha256,signature,bundle) VALUES(?1,?2,?3,?4,?5,?6)
        ON CONFLICT(id) DO UPDATE SET hlc=excluded.hlc,publisher=excluded.publisher,sha256=excluded.sha256,
        signature=excluded.signature,bundle=excluded.bundle WHERE excluded.hlc > _vapor_plugin_offers.hlc",
        &[SqlVal::from(id),SqlVal::from(hlc),SqlVal::from(publisher),SqlVal::from(sha),SqlVal::from(signature),
        bytes.map(|b|SqlVal::from(b.to_vec())).unwrap_or(SqlVal::Null)])?;
    Ok(())
}

pub(super) fn apply(conn: &SqliteConn, ch: &SyncChange) -> Result<(), String> {
    if ch.pk.len() > 160 {
        return Ok(());
    }
    if ch.op == "delete" {
        return save(conn, &ch.pk, ch.hlc.as_str(), "", "", "", None);
    }
    let Some(offer) = ch.envelope.get("package") else {
        return Ok(());
    };
    let (Some(publisher), Some(sha), Some(len)) = (
        offer["publisher"].as_str(),
        offer["sha256"].as_str(),
        offer["bytes"].as_u64(),
    ) else {
        return Ok(());
    };
    if len > MAX_PACKAGE_BYTES as u64 || sha.len() != 64 || publisher.len() != 64 {
        return Ok(());
    }
    let Some(bytes) = offer["json"].as_str().map(str::as_bytes) else {
        return Ok(());
    };
    if bytes.len() as u64 != len || hex_encode(&Sha256::digest(bytes)) != sha {
        return Ok(());
    }
    let Ok(package) = serde_json::from_slice::<SignedPackage>(bytes) else {
        return Ok(());
    };
    if package.id != ch.pk || package.verify(publisher).is_err() {
        return Ok(());
    }
    let clock = ch.col_hlcs.get("package").unwrap_or(&ch.hlc);
    if clock.parse_parts().is_none() {
        return Ok(());
    }
    save(
        conn,
        &ch.pk,
        clock.as_str(),
        publisher,
        sha,
        &package.signature,
        Some(bytes),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(source: &str, key: &[u8]) -> Vec<u8> {
        signed_id("local/lens", source, key)
    }

    fn signed_id(id: &str, source: &str, key: &[u8]) -> Vec<u8> {
        let permissions = PluginPermissions {
            ui_slots: vec!["session.row.badges".into()],
            ..Default::default()
        };
        let signature =
            sign_plugin_bundle(key, id, "1.2.3", source.as_bytes(), &permissions).unwrap();
        serde_json::to_vec_pretty(&SignedPackage {
            id: id.into(),
            version: "1.2.3".into(),
            permissions,
            source: source.into(),
            signature,
        })
        .unwrap()
    }

    fn peer_change(op: SyncOp) -> SyncChange {
        SyncChange {
            server_seq: 1,
            namespace: op.namespace,
            table: op.table,
            pk: op.pk,
            op: op.op,
            hlc: op.hlc,
            fence: op.fence,
            changed_cols: vec!["package".into()],
            col_hlcs: Default::default(),
            envelope: op.envelope,
            device_id: None,
        }
    }

    #[test]
    fn package_review_and_sync_refuse_unrecognized_installation_data() {
        let (key, publisher) = generate_ed25519_keypair().unwrap();
        let package: serde_json::Value =
            serde_json::from_slice(&signed("export default {}", &key)).unwrap();
        let store = VaporStore::open_in_memory("left").unwrap();
        for pointer in ["/permissions", ""] {
            let mut input = package.clone();
            input.pointer_mut(pointer).unwrap()["local_state"] =
                serde_json::json!({"project":"private fixture"});
            let bytes = serde_json::to_vec(&input).unwrap();
            assert!(
                store.stage_signed_package(&bytes, &publisher).is_err(),
                "staged data at {pointer}"
            );
            assert!(
                store
                    .install_signed_package(&bytes, &publisher, true, 1)
                    .is_err()
            );
            assert!(store.shareable_registry_index().unwrap().is_empty());
            assert!(store.local_registry_index().unwrap().is_empty());
            assert!(store.list_registered_plugins().unwrap().is_empty());
            assert_eq!(store.outbox_len().unwrap(), 0);
        }
    }

    // An older reader ignored a permission field during verification and kept
    // every byte of the artifact. Simulate its disk state without going through
    // the decoder under test.
    fn legacy_offers() -> (VaporStore, Vec<u8>) {
        let store = VaporStore::open_in_memory("upgrade").unwrap();
        let (key, publisher) = generate_ed25519_keypair().unwrap();
        let valid = signed("return []", &key);
        {
            let guard = store.inner.lock().unwrap();
            for (id, index) in [("local/legacy", 1), ("local/lens", 2)] {
                let mut raw = signed_id(id, "return []", &key);
                let signed: SignedPackage = serde_json::from_slice(&raw).unwrap();
                if index == 1 {
                    let mut old: Value = serde_json::from_slice(&raw).unwrap();
                    old["permissions"]["private"] = json!("installation fixture");
                    raw = serde_json::to_vec(&old).unwrap();
                }
                let sha = hex_encode(&Sha256::digest(&raw));
                let envelope = json!({"package":{"publisher":publisher,"sha256":sha,"bytes":raw.len(),"json":std::str::from_utf8(&raw).unwrap()}});
                let hlc = guard.stamp(index).unwrap();
                guard.conn.execute("INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,fence,changed_cols_json,envelope_json)
                    VALUES('core','core_plugins',?1,'upsert',?2,0,'[\"package\"]',?3)",
                    &[id.into(),hlc.as_str().into(),envelope.to_string().into()]).unwrap();
                save(
                    &guard.conn,
                    id,
                    hlc.as_str(),
                    &publisher,
                    &sha,
                    &signed.signature,
                    Some(&raw),
                )
                .unwrap();
            }
        }
        (store, valid)
    }

    #[test]
    fn old_queued_package_cannot_leave_after_an_upgrade_or_starve_the_next_offer() {
        let (db, valid) = legacy_offers();
        let (batch, _) = legacy_offers();
        assert_eq!(batch.pending_outbox_ops(3).unwrap().len(), 1);
        let ops = db.pending_outbox_ops(1).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].pk, "local/lens");
        assert_eq!(
            ops[0].envelope["package"]["json"]
                .as_str()
                .unwrap()
                .as_bytes(),
            valid
        );
        assert_eq!(db.outbox_len().unwrap(), 2);
        assert_eq!(db.pending_outbox_ops(3).unwrap().len(), 1);
    }

    #[test]
    fn neither_registry_advertises_an_old_package_with_undeclared_fields() {
        let (db, valid) = legacy_offers();
        for index in [
            db.local_registry_index().unwrap(),
            db.shareable_registry_index().unwrap(),
        ] {
            assert_eq!(index.len(), 1);
            assert_eq!(index[0]["id"], "local/lens");
        }
        let old_sha = db
            .inner
            .lock()
            .unwrap()
            .conn
            .query(
                "SELECT sha256 FROM _vapor_plugin_offers WHERE id='local/legacy'",
                &[],
            )
            .unwrap()[0]
            .get_string(0);
        assert!(
            db.staged_package("local/legacy", &old_sha)
                .unwrap()
                .is_none()
        );
        assert!(db.shareable_registry_blob(&old_sha).unwrap().is_none());
        let sha = hex_encode(&Sha256::digest(&valid));
        assert_eq!(db.shareable_registry_blob(&sha).unwrap().unwrap().0, valid);
    }

    #[test]
    fn one_invalid_stored_offer_leaves_other_reviewable_packages_visible() {
        let (db, valid) = legacy_offers();
        let offers = db.pending_plugin_offers().unwrap();
        assert_eq!(offers.len(), 1);
        let offer = &offers[0];
        assert_eq!(offer.package.id, "local/lens");
        assert_eq!(
            db.plugin_offer_bytes("local/lens", &offer.sha256)
                .unwrap()
                .unwrap(),
            valid
        );
        let old_sha = db
            .inner
            .lock()
            .unwrap()
            .conn
            .query(
                "SELECT sha256 FROM _vapor_plugin_offers WHERE id='local/legacy'",
                &[],
            )
            .unwrap()[0]
            .get_string(0);
        assert!(
            db.plugin_offer_bytes("local/legacy", &old_sha)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn signed_offer_preserves_bytes_and_requires_local_approval() {
        let (key, publisher) = generate_ed25519_keypair().unwrap();
        for n in [8, 16_384] {
            let left = VaporStore::open_in_memory("left").unwrap();
            let right = VaporStore::open_in_memory("right").unwrap();
            let raw = signed(&"a".repeat(n), &key);
            left.install_signed_package(&raw, &publisher, true, 1)
                .unwrap();
            let expected_sha = hex_encode(&Sha256::digest(&raw));
            let op = left.pending_outbox_ops(4).unwrap().remove(0);
            assert_eq!(op.envelope["package"]["sha256"], expected_sha);
            assert_eq!(op.changed_cols.len(), 1);
            assert!(op.envelope["package"].get("enabled").is_none());
            let mut bad = peer_change(op.clone());
            bad.envelope["package"]["publisher"] = json!("00".repeat(32));
            right.apply_remote_changes(&[bad], 2).unwrap();
            assert!(right.pending_plugin_offers().unwrap().is_empty());
            let mut valid = peer_change(op);
            valid.server_seq = 2;
            right.apply_remote_changes(&[valid], 3).unwrap();
            assert!(right.list_registered_plugins().unwrap().is_empty());
            assert_eq!(
                right.pending_plugin_offers().unwrap()[0].sha256,
                expected_sha
            );
            assert!(
                right
                    .plugin_offer_bytes("local/lens", "stale-digest")
                    .unwrap()
                    .is_none()
            );
            let offered = right
                .plugin_offer_bytes("local/lens", &expected_sha)
                .unwrap()
                .unwrap();
            assert_eq!(offered, raw);
            assert!(
                right
                    .install_signed_package(&offered, &publisher, false, 4)
                    .is_err()
            );
            right
                .install_signed_package(&offered, &publisher, true, 5)
                .unwrap();
            assert!(right.pending_plugin_offers().unwrap().is_empty());
            assert_eq!(
                right.list_registered_plugins().unwrap()[0].signer_pubkey_hex,
                publisher
            );
            assert_eq!(right.outbox_len().unwrap(), 0);
        }
    }

    #[test]
    fn signed_source_containing_credentials_stays_on_its_device() {
        let (key, publisher) = generate_ed25519_keypair().unwrap();
        let raw = signed(
            "const example = 'Bearer synthetic_test_only_0000000000'",
            &key,
        );
        let store = VaporStore::open_in_memory("left").unwrap();
        store
            .install_signed_package(&raw, &publisher, true, 1)
            .unwrap();
        assert_eq!(store.list_registered_plugins().unwrap().len(), 1);
        assert_eq!(store.outbox_len().unwrap(), 0);
    }
}
