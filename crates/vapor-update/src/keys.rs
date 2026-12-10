// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The release signing key ring: the Ed25519 public keys whose signature on
//! `vapor-release.json` this build accepts. Any one valid signature is enough, so a new
//! key can be added a release before the old one is retired.
//!
//! With no key, `vapor update` reports that updates are not yet
//! provisioned and installs nothing, and `vapord` never stages a release.
//!
//! To add a key:
//!
//! 1. Make a key pair once, offline, and keep the private half secret:
//!    `openssl genpkey -algorithm ed25519 -out release-signing.pem`.
//! 2. Store the 32-byte private seed, base64, as the secret `VAPOR_RELEASE_SIGNING_KEY` of
//!    the `release` environment in the GitHub repository settings:
//!    `openssl pkey -in release-signing.pem -outform DER | tail -c 32 | base64`.
//! 3. Add the 32-byte public key, base64, to [`RELEASE_KEYS`] below:
//!    `openssl pkey -in release-signing.pem -pubout -outform DER | tail -c 32 | base64`.
//!    The release workflow prints the same value when it signs a manifest, and warns
//!    when the key it signed with is not in this list.
//!
//! To rotate, add the new public key here, release, then switch the secret and remove
//! the old key in a later release.

/// Base64 Ed25519 public keys, 32 bytes each.
pub const RELEASE_KEYS: &[&str] = &[
    // Provisioned 2026-12-10; the private half is the `release` environment secret.
    "VBw6+Wnv4sI7hu7V9E1VjqyDOJrVm+ErKTi0va4YA2g=",
];
