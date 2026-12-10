// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor-release.json`, the signed list of a release's archives, and its checks: the
//! signature over the exact bytes, then the product, then each archive's size and SHA-256.

use std::io::Read;
use std::path::Path;

use base64::Engine as _;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::UpdateError;
use crate::version::Version;

/// The product name this crate installs.
pub const PRODUCT: &str = "vapor";
/// The largest manifest or signature this client reads.
pub const MANIFEST_LIMIT: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub target: String,
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema: u32,
    pub product: String,
    pub version: String,
    pub tag: String,
    pub channel: String,
    pub published_at: String,
    pub daemon_protocol: ProtocolRange,
    pub artifacts: Vec<Artifact>,
}

impl Manifest {
    pub fn parsed_version(&self) -> Result<Version, UpdateError> {
        Version::parse(&self.version)
            .ok_or_else(|| UpdateError::Malformed(format!("version `{}`", self.version)))
    }

    /// The archive built for `target`.
    pub fn artifact_for(&self, target: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|a| a.target == target)
    }
}

/// Checks `signature` (base64 of a 64-byte Ed25519 signature, surrounding white space
/// allowed) over the exact `manifest` bytes against every key in `keys`, then parses the
/// manifest. Nothing in the manifest is read before a key accepts it.
pub fn verify_signed(
    manifest: &[u8],
    signature: &[u8],
    keys: &[&str],
) -> Result<Manifest, UpdateError> {
    if keys.is_empty() {
        return Err(UpdateError::NotProvisioned);
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let text = std::str::from_utf8(signature).map_err(|_| UpdateError::BadSignature)?;
    let signature = engine
        .decode(text.trim())
        .map_err(|_| UpdateError::BadSignature)?;
    if signature.len() != 64 {
        return Err(UpdateError::BadSignature);
    }
    let accepted = keys.iter().any(|key| {
        engine.decode(key.trim()).is_ok_and(|public| {
            public.len() == 32
                && UnparsedPublicKey::new(&ED25519, &public)
                    .verify(manifest, &signature)
                    .is_ok()
        })
    });
    if !accepted {
        return Err(UpdateError::BadSignature);
    }
    let parsed: Manifest = serde_json::from_slice(manifest)
        .map_err(|e| UpdateError::Malformed(format!("release manifest: {e}")))?;
    if parsed.schema != 1 {
        return Err(UpdateError::Malformed(format!(
            "release manifest schema {} (this build reads 1)",
            parsed.schema
        )));
    }
    if parsed.product != PRODUCT {
        return Err(UpdateError::Malformed(format!(
            "release manifest is for `{}`",
            parsed.product
        )));
    }
    parsed.parsed_version()?;
    Ok(parsed)
}

/// Checks that the file at `path` has the size and SHA-256 `artifact` lists.
pub fn verify_artifact(path: &Path, artifact: &Artifact) -> Result<(), UpdateError> {
    let mut file = std::fs::File::open(path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buffer[..n]);
    }
    let digest = hex(&hasher.finalize());
    if size != artifact.size || !digest.eq_ignore_ascii_case(artifact.sha256.trim()) {
        return Err(UpdateError::ChecksumMismatch {
            name: artifact.name.clone(),
        });
    }
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    pub(crate) fn key(seed: u8) -> (Ed25519KeyPair, String) {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let public = base64::engine::general_purpose::STANDARD.encode(pair.public_key().as_ref());
        (pair, public)
    }

    pub(crate) fn sign(pair: &Ed25519KeyPair, bytes: &[u8]) -> Vec<u8> {
        let mut text = base64::engine::general_purpose::STANDARD
            .encode(pair.sign(bytes).as_ref())
            .into_bytes();
        text.push(b'\n');
        text
    }

    pub(crate) fn manifest_json(version: &str, artifacts: &[(&str, &[u8])]) -> Vec<u8> {
        let artifacts: Vec<_> = artifacts
            .iter()
            .map(|(target, bytes)| {
                serde_json::json!({
                    "target": target,
                    "name": format!("vapor-v{version}-{target}.tar.gz"),
                    "url": format!("https://github.com/vaportown/vapor/releases/download/v{version}/vapor-v{version}-{target}.tar.gz"),
                    "sha256": hex(&Sha256::digest(bytes)),
                    "size": bytes.len(),
                })
            })
            .collect();
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1, "product": "vapor", "version": version, "tag": format!("v{version}"),
            "channel": "stable", "publishedAt": "2026-12-09T00:00:00Z",
            "daemonProtocol": {"min": 1, "max": 1}, "artifacts": artifacts,
        }))
        .unwrap()
    }

    #[test]
    fn a_good_signature_from_any_key_in_the_ring_is_accepted() {
        let (old, old_public) = key(1);
        let (_, new_public) = key(2);
        let bytes = manifest_json("0.8.0", &[("aarch64-apple-darwin", b"archive")]);
        let manifest =
            verify_signed(&bytes, &sign(&old, &bytes), &[&new_public, &old_public]).unwrap();
        assert_eq!(manifest.version, "0.8.0");
        assert_eq!(
            manifest.artifact_for("aarch64-apple-darwin").unwrap().size,
            7
        );
        assert!(manifest.artifact_for("x86_64-unknown-linux-gnu").is_none());
    }

    #[test]
    fn a_bad_signature_a_wrong_key_or_changed_bytes_are_refused() {
        let (pair, public) = key(1);
        let (other, other_public) = key(9);
        let bytes = manifest_json("0.8.0", &[]);
        let signature = sign(&pair, &bytes);
        // Signed by a key the ring does not hold.
        assert_eq!(
            verify_signed(&bytes, &sign(&other, &bytes), &[&public]),
            Err(UpdateError::BadSignature)
        );
        // The right signature checked against the wrong key.
        assert_eq!(
            verify_signed(&bytes, &signature, &[&other_public]),
            Err(UpdateError::BadSignature)
        );
        // One byte of the manifest changed after signing.
        let mut tampered = bytes.clone();
        let at = tampered.len() - 3;
        tampered[at] ^= 1;
        assert_eq!(
            verify_signed(&tampered, &signature, &[&public]),
            Err(UpdateError::BadSignature)
        );
        // Not base64, or the wrong length.
        assert_eq!(
            verify_signed(&bytes, b"not base64!", &[&public]),
            Err(UpdateError::BadSignature)
        );
        assert_eq!(
            verify_signed(&bytes, b"AAAA", &[&public]),
            Err(UpdateError::BadSignature)
        );
    }

    #[test]
    fn an_empty_ring_means_updates_are_not_provisioned() {
        let (pair, _) = key(1);
        let bytes = manifest_json("0.8.0", &[]);
        assert_eq!(
            verify_signed(&bytes, &sign(&pair, &bytes), &[]),
            Err(UpdateError::NotProvisioned)
        );
        assert!(crate::keys::RELEASE_KEYS.iter().all(|k| {
            base64::engine::general_purpose::STANDARD
                .decode(k)
                .is_ok_and(|b| b.len() == 32)
        }));
    }

    #[test]
    fn a_signed_manifest_for_another_product_or_schema_is_refused() {
        let (pair, public) = key(1);
        let other = br#"{"schema":1,"product":"vapor-mac","version":"1.0.0","tag":"v1.0.0","channel":"stable","publishedAt":"x","daemonProtocol":{"min":1,"max":1},"artifacts":[]}"#;
        assert!(matches!(
            verify_signed(other, &sign(&pair, other), &[&public]),
            Err(UpdateError::Malformed(_))
        ));
        let future = br#"{"schema":2,"product":"vapor","version":"1.0.0","tag":"v1.0.0","channel":"stable","publishedAt":"x","daemonProtocol":{"min":1,"max":1},"artifacts":[]}"#;
        assert!(matches!(
            verify_signed(future, &sign(&pair, future), &[&public]),
            Err(UpdateError::Malformed(_))
        ));
    }

    #[test]
    fn a_tampered_archive_fails_its_checksum() {
        let dir = crate::tests::temp("artifact");
        let bytes = manifest_json("0.8.0", &[("t", b"archive bytes")]);
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        let artifact = manifest.artifact_for("t").unwrap();
        let path = dir.join("a.tar.gz");
        std::fs::write(&path, b"archive bytes").unwrap();
        verify_artifact(&path, artifact).unwrap();
        std::fs::write(&path, b"archive bytez").unwrap();
        assert!(matches!(
            verify_artifact(&path, artifact),
            Err(UpdateError::ChecksumMismatch { .. })
        ));
        std::fs::write(&path, b"archive bytes and more").unwrap();
        assert!(verify_artifact(&path, artifact).is_err());
    }
}
