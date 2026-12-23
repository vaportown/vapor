// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Secrets in memory, random bytes, and the one login that Vapor keeps in the system's
//! password store ([`openrouter`]).

mod harden;
pub mod openrouter;

pub use harden::{Protection, protect_process};
pub use zeroize::Zeroizing;

/// Whether this is a build for tests. What the password store holds belongs to the person, so
/// such a build never opens it.
pub const TEST_BUILD: bool = cfg!(any(test, feature = "test-store"));

/// Fills `out` from the operating system's secure random source.
pub fn fill_random(out: &mut [u8]) -> std::io::Result<()> {
    use rand::TryRngCore as _;
    rand::rngs::OsRng
        .try_fill_bytes(out)
        .map_err(|_| std::io::Error::other("the system's random source failed"))
}
