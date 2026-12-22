// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::sync_worker::Transport;
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vapor_store::{FIRST_PARTY_PUBLISHER, SignedPackage, VaporStore, hex_encode};
use vapord::registry::{Reply, Request, Selector, valid_digest};
const ORIGIN: &str = "https://registry.vapor.town";
#[derive(Serialize, Deserialize)]
struct Index {
    schema: u8,
    packages: Vec<Entry>,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    id: String,
    version: String,
    publisher: String,
    sha256: String,
    bytes: usize,
}

fn parse_index(raw: &[u8]) -> Result<Index, (u16, String)> {
    let invalid = || (502, "Invalid public package index".into());
    if raw.len() > 512 * 1024 {
        return Err(invalid());
    }
    let index: Index = serde_json::from_slice(raw).map_err(|_| invalid())?;
    if index.schema != 1 || index.packages.len() > 1024 {
        return Err(invalid());
    }
    let mut versions = std::collections::BTreeSet::new();
    for e in &index.packages {
        if !e.id.starts_with("@vapor/")
            || e.id.len() > 128
            || !e.id[7..]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || e.id.len() == 7
            || e.version.split('.').count() != 3
            || !e
                .version
                .split('.')
                .all(|v| v.parse::<u32>().is_ok_and(|n| n.to_string() == v))
            || e.publisher != FIRST_PARTY_PUBLISHER.trim()
            || !valid_digest(&e.sha256)
            || !(1..=512 * 1024).contains(&e.bytes)
            || !versions.insert((&e.id, &e.version))
        {
            return Err(invalid());
        }
    }
    Ok(index)
}
fn verify(entry: &Entry, sel: &Selector, bytes: &[u8]) -> Result<SignedPackage, (u16, String)> {
    let invalid = || (422, "Package integrity verification failed".into());
    if bytes.len() != entry.bytes
        || sel.sha256 != entry.sha256
        || hex_encode(&Sha256::digest(bytes)) != entry.sha256
    {
        return Err(invalid());
    }
    let bundle: SignedPackage = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if bundle.id != entry.id || bundle.version != entry.version {
        return Err(invalid());
    }
    vapor_store::verify_plugin_bundle_ed25519(
        &entry.publisher,
        &bundle.signature,
        &bundle.id,
        &bundle.version,
        bundle.source.as_bytes(),
        &bundle.permissions,
    )
    .map_err(|_| invalid())?;
    vapor_app_core::TsPluginEngine::new()
        .register_ts_plugin(&bundle.id, &bundle.source)
        .map_err(|_| invalid())?;
    Ok(bundle)
}
async fn exchange(client: &Transport, request: Request) -> Reply {
    let unavailable = |_: String| (503, "Public package registry unavailable".to_owned());
    let db = request
        .database
        .as_deref()
        .map(|path| VaporStore::open(path, &request.host))
        .transpose()
        .map_err(|_| (503, "Workspace storage unavailable".into()))?;
    if request.action == "list" {
        let mut packages = match &db {
            Some(db) => db
                .shareable_registry_index()
                .map_err(|_| (503, "Cannot read local registry".into()))?,
            None => vec![],
        };
        match client
            .call("GET", "/index.json", Bytes::new(), "application/json")
            .await
        {
            Ok(raw) => {
                for entry in parse_index(&raw)?.packages {
                    if !packages
                        .iter()
                        .any(|p| p["id"] == entry.id && p["sha256"] == entry.sha256)
                    {
                        packages.push(
                            serde_json::to_value(entry)
                                .map_err(|_| (500, "Cannot render entry".into()))?,
                        );
                    }
                }
            }
            Err(e) if packages.is_empty() => return Err(unavailable(e)),
            Err(_) => {}
        }
        return Ok(serde_json::json!({"schema":1,"packages":packages}));
    }
    let db = db.ok_or((503, "Durable workspace unavailable".into()))?;
    let sel = request
        .selector
        .ok_or((400, "Missing package selector".into()))?;
    if request.action == "blob" {
        let (raw, publisher) = db
            .shareable_registry_blob(&sel.sha256)
            .map_err(|_| (422, "Invalid stored package".into()))?
            .ok_or((404, "Package unavailable".into()))?;
        use base64::Engine;
        return Ok(
            serde_json::json!({"sha256":sel.sha256,"bytes":raw.len(),"publisher":publisher,"encoding":"base64","data":base64::engine::general_purpose::STANDARD.encode(raw)}),
        );
    }
    let local = db
        .shareable_registry_blob(&sel.sha256)
        .map_err(|_| (503, "Cannot read local package".into()))?;
    let (entry, bytes) = if let Some((raw, publisher)) = local {
        (
            Entry {
                id: sel.id.clone(),
                version: sel.version.clone(),
                sha256: sel.sha256.clone(),
                publisher,
                bytes: raw.len(),
            },
            Bytes::from(raw),
        )
    } else {
        if !sel.id.starts_with("@vapor/") {
            return Err((404, "Package unavailable".into()));
        }
        let raw = client
            .call("GET", "/index.json", Bytes::new(), "application/json")
            .await
            .map_err(unavailable)?;
        let entry = parse_index(&raw)?
            .packages
            .into_iter()
            .find(|e| e.id == sel.id && e.version == sel.version && e.sha256 == sel.sha256)
            .ok_or((404, "Pinned package unavailable".into()))?;
        let bytes = client
            .call(
                "GET",
                &format!("/blobs/{}.vpkg", entry.sha256),
                Bytes::new(),
                "application/octet-stream",
            )
            .await
            .map_err(unavailable)?;
        (entry, bytes)
    };
    verify(&entry, &sel, &bytes)?;
    let token = match request.action.as_str() {
        "preview" => None,
        "install" if sel.approve_permissions => Some(
            sel.approval_token
                .as_deref()
                .ok_or((400, "Approval required".into()))?,
        ),
        _ => return Err((400, "Approval required".into())),
    };
    let preview = db
        .registry_package(
            &bytes,
            &entry.publisher,
            &entry.sha256,
            &request.host,
            token,
            vapord::DaemonState::now_secs(),
        )
        .map_err(|s| {
            if s == "stale approval" || s.contains("installed publisher") {
                (409, s)
            } else {
                (422, s)
            }
        })?;
    serde_json::to_value(preview).map_err(|_| (500, "Cannot render preview".into()))
}
pub(super) fn execute(input: &[u8]) -> Result<(), String> {
    let request = serde_json::from_slice(input).map_err(|_| "Invalid registry request")?;
    let client = Transport::new(ORIGIN, "")?;
    let reply = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(exchange(&client, request));
    serde_json::to_writer(std::io::stdout().lock(), &reply).map_err(|e| e.to_string())
}
