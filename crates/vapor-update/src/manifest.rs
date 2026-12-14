// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor-release.json`, the signed list of a release's archives, and its checks: the
//! signature over the exact bytes, then the product, then each archive's size and SHA-256.

use std::io::Read;
use std::path::Path;

use base64::Engine as _;
use fips204::ml_dsa_65;
use fips204::traits::{SerDes, Verifier};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::UpdateError;
use crate::version::Version;

/// The product name this crate installs.
pub const PRODUCT: &str = "vapor";
/// Domain-separation context for FIPS 204 ML-DSA-65 release manifest signatures.
pub const MLDSA65_CONTEXT: &[u8] = b"vapor-release-manifest-v1";
/// The largest manifest or signature this client reads.
pub const MANIFEST_LIMIT: u64 = 256 * 1024;
/// Maximum number of non-empty signature lines accepted in a detached signature bundle.
const MAX_SIGNATURE_LINES: usize = 16;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SigAlg {
    Ed25519,
    MlDsa65,
}

fn parse_tagged(raw: &str) -> Option<(SigAlg, Vec<u8>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (alg, b64) = match trimmed.split_once(':') {
        Some(("ed25519", rest)) => (SigAlg::Ed25519, rest.trim()),
        Some(("mldsa65", rest)) => (SigAlg::MlDsa65, rest.trim()),
        Some(_) => return None,
        None => (SigAlg::Ed25519, trimmed),
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    Some((alg, bytes))
}

fn is_valid_unknown_tagged_signature(trimmed: &str) -> bool {
    let Some((alg, rest)) = trimmed.split_once(':') else {
        return false;
    };
    if matches!(alg, "ed25519" | "mldsa65")
        || alg.is_empty()
        || alg.len() > 32
        || !alg
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return false;
    }
    let b64 = rest.trim();
    !b64.is_empty()
        && base64::engine::general_purpose::STANDARD
            .decode(b64)
            .is_ok_and(|bytes| !bytes.is_empty())
}
/// Validates a single release key ring entry (`<b64>`, `ed25519:<b64>`, or `mldsa65:<b64>`).
pub fn is_valid_release_key(entry: &str) -> bool {
    match parse_tagged(entry) {
        Some((SigAlg::Ed25519, b)) => b.len() == 32,
        Some((SigAlg::MlDsa65, b)) => <[u8; ml_dsa_65::PK_LEN]>::try_from(b.as_slice())
            .ok()
            .and_then(|arr| ml_dsa_65::PublicKey::try_from_bytes(arr).ok())
            .is_some(),
        None => false,
    }
}

/// Checks `signature` over the exact `manifest` bytes against `keys`, then parses the
/// manifest. Nothing in the manifest is read before the signature policy accepts it.
///
/// `signature` may be a legacy single base64 64-byte Ed25519 signature or one or more
/// newline-separated algorithm-tagged signatures (`ed25519:<b64>`, `mldsa65:<b64>`).
/// When `keys` contains both Ed25519 and ML-DSA-65 keys, **both** families must verify
/// (hybrid post-quantum verification).
pub fn verify_signed(
    manifest: &[u8],
    signature: &[u8],
    keys: &[&str],
) -> Result<Manifest, UpdateError> {
    if keys.is_empty() {
        return Err(UpdateError::NotProvisioned);
    }
    let text = std::str::from_utf8(signature).map_err(|_| UpdateError::BadSignature)?;

    let mut ed_keys = Vec::new();
    let mut pq_keys = Vec::new();
    for key in keys {
        match parse_tagged(key) {
            Some((SigAlg::Ed25519, b)) if b.len() == 32 => ed_keys.push(b),
            Some((SigAlg::MlDsa65, b)) if b.len() == ml_dsa_65::PK_LEN => {
                if let Ok(arr) = <[u8; ml_dsa_65::PK_LEN]>::try_from(b.as_slice())
                    && let Ok(pk) = ml_dsa_65::PublicKey::try_from_bytes(arr)
                {
                    pq_keys.push(pk);
                }
            }
            _ => {}
        }
    }
    if ed_keys.is_empty() && pq_keys.is_empty() {
        return Err(UpdateError::BadSignature);
    }

    let mut ed_sigs = Vec::new();
    let mut pq_sigs = Vec::new();
    let mut seen_lines = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        seen_lines += 1;
        if seen_lines > MAX_SIGNATURE_LINES {
            return Err(UpdateError::BadSignature);
        }
        match parse_tagged(trimmed) {
            Some((SigAlg::Ed25519, b)) if b.len() == 64 => ed_sigs.push(b),
            Some((SigAlg::MlDsa65, b)) if b.len() == ml_dsa_65::SIG_LEN => {
                if let Ok(arr) = <[u8; ml_dsa_65::SIG_LEN]>::try_from(b.as_slice()) {
                    pq_sigs.push(arr);
                }
            }
            None if is_valid_unknown_tagged_signature(trimmed) => {}
            _ => return Err(UpdateError::BadSignature),
        }
    }

    let ed_ok = ed_keys.is_empty()
        || ed_sigs.iter().any(|sig| {
            ed_keys.iter().any(|pk| {
                UnparsedPublicKey::new(&ED25519, pk)
                    .verify(manifest, sig)
                    .is_ok()
            })
        });
    let pq_ok = pq_keys.is_empty()
        || pq_sigs.iter().any(|sig| {
            pq_keys
                .iter()
                .any(|pk| pk.verify(manifest, sig, MLDSA65_CONTEXT))
        });

    if !ed_ok || !pq_ok {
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
        assert!(
            crate::keys::RELEASE_KEYS
                .iter()
                .all(|k| is_valid_release_key(k))
        );
    }

    #[test]
    fn hybrid_ed25519_and_mldsa65_manifest_verification_enforces_both_signatures() {
        use fips204::traits::{KeyGen as _, Signer as _};
        let (ed_pair, ed_pub_raw) = key(9);
        let ed_key = format!("ed25519:{ed_pub_raw}");
        let (pq_pk, pq_sk) = ml_dsa_65::KG::keygen_from_seed(&[0x42u8; 32]);
        let pq_pub_b64 = base64::engine::general_purpose::STANDARD.encode(pq_pk.into_bytes());
        let pq_key = format!("mldsa65:{pq_pub_b64}");
        assert!(is_valid_release_key(&ed_key));
        assert!(is_valid_release_key(&pq_key));

        let bytes = manifest_json("0.9.0", &[("aarch64-apple-darwin", b"archive")]);
        let ed_sig_b64 = String::from_utf8(sign(&ed_pair, &bytes)).unwrap();
        let pq_sig = pq_sk
            .try_sign_with_seed(&[0x11u8; 32], &bytes, MLDSA65_CONTEXT)
            .expect("ml-dsa-65 sign");
        let pq_sig_b64 = base64::engine::general_purpose::STANDARD.encode(pq_sig);

        let hybrid_sig = format!("ed25519:{ed_sig_b64}\nmldsa65:{pq_sig_b64}\n");
        let parsed = verify_signed(&bytes, hybrid_sig.as_bytes(), &[&ed_key, &pq_key])
            .expect("hybrid verification should pass");
        assert_eq!(parsed.version, "0.9.0");

        // PQ-only ring accepts PQ-only signature.
        let pq_only_sig = format!("mldsa65:{pq_sig_b64}");
        assert!(verify_signed(&bytes, pq_only_sig.as_bytes(), &[&pq_key]).is_ok());

        // Hybrid ring rejects when either classical or PQ signature is missing.
        assert_eq!(
            verify_signed(&bytes, ed_sig_b64.as_bytes(), &[&ed_key, &pq_key]),
            Err(UpdateError::BadSignature)
        );
        assert_eq!(
            verify_signed(&bytes, pq_only_sig.as_bytes(), &[&ed_key, &pq_key]),
            Err(UpdateError::BadSignature)
        );

        // One-byte manifest tamper breaks hybrid verification.
        let mut tampered = bytes.clone();
        tampered[10] ^= 1;
        assert_eq!(
            verify_signed(&tampered, hybrid_sig.as_bytes(), &[&ed_key, &pq_key]),
            Err(UpdateError::BadSignature)
        );
    }

    #[test]
    fn unrecognized_signature_tags_are_ignored_up_to_the_line_cap() {
        let (ed_pair, ed_pub_raw) = key(5);
        let ed_key = format!("ed25519:{ed_pub_raw}");
        let bytes = manifest_json("0.9.1", &[("aarch64-apple-darwin", b"archive")]);
        let ed_sig_b64 = String::from_utf8(sign(&ed_pair, &bytes)).unwrap();
        let future_b64 = base64::engine::general_purpose::STANDARD.encode([0xABu8; 96]);

        let with_future_pq = format!(
            "mldsa87:{future_b64}\ned25519:{}\nslh-dsa-128s:{future_b64}\n",
            ed_sig_b64.trim()
        );
        let parsed = verify_signed(&bytes, with_future_pq.as_bytes(), &[&ed_key])
            .expect("unrecognized PQ co-signature tags should be ignored");
        assert_eq!(parsed.version, "0.9.1");

        // Unknown tags alone cannot satisfy a provisioned key family.
        let only_unknown = format!("mldsa87:{future_b64}\n");
        assert_eq!(
            verify_signed(&bytes, only_unknown.as_bytes(), &[&ed_key]),
            Err(UpdateError::BadSignature)
        );

        // Malformed base64 under an unknown tag is still rejected.
        let bad_unknown = format!("mldsa87:not base64!\ned25519:{ed_sig_b64}");
        assert_eq!(
            verify_signed(&bytes, bad_unknown.as_bytes(), &[&ed_key]),
            Err(UpdateError::BadSignature)
        );

        // Exceeding the 16-line signature cap is rejected even with a valid signature.
        let mut too_many = format!("ed25519:{}\n", ed_sig_b64.trim());
        for i in 0..16 {
            too_many.push_str(&format!("futurepq{i}:{future_b64}\n"));
        }
        assert_eq!(
            verify_signed(&bytes, too_many.as_bytes(), &[&ed_key]),
            Err(UpdateError::BadSignature)
        );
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
