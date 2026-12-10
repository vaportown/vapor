// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The release signing key ring: the public keys whose signature on
//! `vapor-release.json` this build accepts.
//!
//! Each entry is either:
//! - a bare base64 32-byte Ed25519 public key (legacy shorthand),
//! - `ed25519:<base64>` (32-byte Ed25519 public key), or
//! - `mldsa65:<base64>` (1,952-byte FIPS 204 ML-DSA-65 public key).
//!
//! When the ring holds only one algorithm family, any one valid signature from that
//! family is accepted (so a new key can be added a release before the old one is retired).
//! When the ring holds both `ed25519` and `mldsa65` keys, **hybrid verification** is
//! enforced: the manifest signature file must contain both a valid Ed25519 signature and
//! a valid ML-DSA-65 signature over the exact manifest bytes.
//!
//! With no key, `vapor update` reports that updates are not yet
//! provisioned and installs nothing, and `vapord` never stages a release.
//!
//! To add a key:
//!
//! 1. Make an Ed25519 key pair (and optionally an ML-DSA-65 key pair) offline:
//!    `openssl genpkey -algorithm ed25519 -out release-signing.pem`.
//! 2. Store the 32-byte private seed, base64, as the secret `VAPOR_RELEASE_SIGNING_KEY` of
//!    the `release` environment in the GitHub repository settings:
//!    `openssl pkey -in release-signing.pem -outform DER | tail -c 32 | base64`.
//! 3. Add the public key(s) to [`RELEASE_KEYS`] below (bare base64 or prefixed with
//!    `ed25519:` / `mldsa65:`).
//!
//! To rotate, add the new public key here, release, then switch the secret and remove
//! the old key in a later release.

/// Base64 public keys (`<b64>`, `ed25519:<b64>`, or `mldsa65:<b64>`).
pub const RELEASE_KEYS: &[&str] = &[
    // Provisioned 2026-12-10; the private half is the `release` environment secret.
    "VBw6+Wnv4sI7hu7V9E1VjqyDOJrVm+ErKTi0va4YA2g=",
];
