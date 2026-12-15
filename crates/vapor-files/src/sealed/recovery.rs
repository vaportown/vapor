// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verify a recovery path before discarding a cache entry. Such a readback
//! establishes availability at this instant, never a promise of future access.

use super::{
    Anchor, Authority, Cache, CacheState, Digest, Error, MAX_MANIFEST_BYTES, Object, Result,
    crypto::random, manifest::Manifest,
};
use crate::Placement;
use ring::signature::{ED25519, UnparsedPublicKey};
use std::io;

/// The 16 bytes of the relay's physical generation UUID in network order.
pub type Generation = [u8; 16];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Desktop,
    Phone,
}

pub trait ReplicaAuthority: Authority {
    fn role(&self) -> Role;

    /// Require the verification key of another current, qualified, full
    /// replica in this group. No server-supplied key can confer this status.
    fn trusted_full_replica(&self, _anchor: &Anchor, _signer: &Digest) -> bool {
        false
    }
}

#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyChallenge {
    pub anchor: Anchor,
    pub generation: Generation,
    pub nonce: Digest,
}

impl CopyChallenge {
    pub fn message(&self) -> Vec<u8> {
        let mut bytes = b"vapor/sealed-files/full-replica/v1".to_vec();
        bytes.extend_from_slice(&self.anchor.epoch.group);
        bytes.extend_from_slice(&self.anchor.epoch.epoch);
        bytes.extend_from_slice(&self.anchor.transfer);
        bytes.extend_from_slice(&self.anchor.root);
        bytes.extend_from_slice(&self.generation);
        bytes.extend_from_slice(&self.nonce);
        bytes
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct FullCopy {
    pub signer: Digest,
    pub signature: [u8; 64],
}

/// These calls must bypass local caches. Each GET is conditional on the exact
/// root and physical incarnation identified by the generation response.
pub trait Readback {
    fn generation(&mut self, anchor: &Anchor) -> Result<Generation>;

    fn readback(
        &mut self,
        anchor: &Anchor,
        generation: Generation,
        hash: Digest,
        max_bytes: usize,
    ) -> Result<(Generation, Object)>;

    fn confirm(&mut self, _challenge: &CopyChallenge) -> Result<FullCopy> {
        Err(Error::Denied)
    }
}

impl Cache<'_> {
    /// A paired desktop signs the request only after checking its retained
    /// copy, while its publication lock prevents concurrent eviction.
    pub fn confirm_copy(
        &self,
        auth: &impl ReplicaAuthority,
        challenge: &CopyChallenge,
        sign: impl FnOnce(&CopyChallenge) -> Result<FullCopy>,
    ) -> Result<FullCopy> {
        let anchor = &challenge.anchor;
        anchor.readable(auth)?;
        if auth.role() != Role::Desktop {
            return Err(Error::Denied);
        }
        let dir = self.directory(&anchor.transfer)?;
        let _lock = dir.lock()?;
        let manifest = self.load(auth, anchor)?;
        match self.recorded_state(anchor)? {
            CacheState::Published | CacheState::Ready { pinned: true } => (),
            CacheState::Ready { pinned: false } if manifest.meta.placement == Placement::All => (),
            _ => return Err(Error::Denied),
        }
        manifest.walk_cached(auth, anchor, &dir, io::sink())?;
        anchor.readable(auth)?;
        sign(challenge)
    }
}

// spec[impl files.cache.eviction-not-deletion]
pub(super) fn verify(
    auth: &impl ReplicaAuthority,
    anchor: &Anchor,
    remote: &mut impl Readback,
) -> Result<()> {
    let generation = remote.generation(anchor)?;
    let mut read = |hash, size| {
        anchor.readable(auth)?;
        let (observed, object) = remote.readback(anchor, generation, hash, size)?;
        anchor.readable(auth)?;
        if observed != generation {
            return Err(Error::Changed);
        }
        Ok(object)
    };
    let root = read(anchor.root, MAX_MANIFEST_BYTES)?;
    let manifest = Manifest::open(anchor, anchor.readable(auth)?, root, |hash| {
        read(hash, MAX_MANIFEST_BYTES)
    })?;
    manifest.walk(anchor.scope(), read, io::sink())?;
    if auth.role() == Role::Phone {
        let challenge = CopyChallenge {
            anchor: *anchor,
            generation,
            nonce: random()?,
        };
        let answer = remote.confirm(&challenge)?;
        anchor.readable(auth)?;
        if !auth.trusted_full_replica(anchor, &answer.signer) {
            return Err(Error::Denied);
        }
        UnparsedPublicKey::new(&ED25519, answer.signer)
            .verify(&challenge.message(), &answer.signature)
            .map_err(|_| Error::Invalid)?;
    }
    if remote.generation(anchor)? != generation {
        return Err(Error::Changed);
    }
    anchor.readable(auth)?;
    Ok(())
}
