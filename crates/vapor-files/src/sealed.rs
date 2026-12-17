// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Encrypted file transfer primitives. No live route, account lookup, authority
//! implementation, or connection is installed by enabling this module.
//!
//! The companion field authenticates an [Anchor]. A relay only sees ciphertext,
//! random transfer identifiers, epochs, and bounded sets of ciphertext digests.
//! A downloaded file remains outside the local admission path. In particular
//! its origin's IDs must never be re-derived with the receiver's naming key.

use crate::{FileId, screening::Hold};

/// Only returned after the complete file has passed admission. Avoid deriving
/// Debug on private metadata, which can contain a file name and other labels.
pub struct VerifiedFile(crate::manifest::FileMeta);
impl std::ops::Deref for VerifiedFile {
    type Target = crate::manifest::FileMeta;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

mod cache;
mod crypto;
mod manifest;
mod preview;
mod recovery;
mod transfer;
pub use cache::{Cache, CacheState};
pub use preview::{
    PairAuthority, Pairing, PreviewAuthority, PreviewBlock, PreviewBytes, PreviewKind,
    PreviewTicket, Previews,
};
pub use recovery::{CopyChallenge, FullCopy, Generation, Readback, ReplicaAuthority, Role};

#[cfg(test)]
mod tests;

pub type Digest = [u8; 32];
pub type Result<T> = std::result::Result<T, Error>;
pub const MAX_REFS: usize = 64;
pub const MAX_MANIFEST_BYTES: usize = 8192;
pub const SYNC_BLOCK: usize = 1 << 20;
pub const PREVIEW_BLOCK: usize = crate::preview::BLOCK_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Denied,
    Invalid,
    Incomplete,
    Storage,
    Transport,
    Expired,
    Changed,
    Limit,
    SecretHeld(Hold),
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}

impl From<vapor_os::rusqlite::Error> for Error {
    fn from(_: vapor_os::rusqlite::Error) -> Self {
        Self::Storage
    }
}

#[derive(Clone, Copy, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Epoch {
    pub group: Digest,
    pub epoch: Digest,
}

/// A caller must source this from its authenticated, current companion field,
/// never from the object relay. The root hash pins the complete ordered tree.
#[derive(Clone, Copy, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub epoch: Epoch,
    pub transfer: Digest,
    pub root: Digest,
}

impl Anchor {
    fn scope(&self) -> crypto::Scope {
        crypto::Scope {
            epoch: self.epoch,
            transfer: self.transfer,
        }
    }

    fn allowed<'a>(&self, auth: &'a impl Authority) -> Result<&'a Digest> {
        auth.current()
            .filter(|(epoch, _)| epoch == &self.epoch)
            .map(|(_, key)| key)
            .ok_or(Error::Denied)
    }

    fn readable<'a>(&self, auth: &'a impl Authority) -> Result<&'a Digest> {
        let (current, key) = auth.current().ok_or(Error::Denied)?;
        if current == self.epoch {
            return Ok(key);
        }
        if current.group != self.epoch.group {
            return Err(Error::Denied);
        }
        auth.historical(self).ok_or(Error::Denied)
    }
}

/// Return None unless the chain, opened key, membership, and all required
/// capabilities are verified and current. Checks recur at every boundary.
pub trait Authority {
    fn current(&self) -> Option<(Epoch, &[u8; 32])>;

    /// A current member needs a separate read grant for this exact retained
    /// companion, backed by an authorized earlier file-wrapping key.
    fn historical(&self, _anchor: &Anchor) -> Option<&Digest> {
        None
    }
}

/// Recheck local holds, deletion, and the person's placement choice on resume
/// as well as immediately before a commit. A group key alone is insufficient.
pub trait PublishAuthority: Authority {
    fn may_publish(&self, id: &FileId) -> bool;

    /// Check the staged revision against a live origin when one is available.
    fn may_publish_version(&self, meta: &crate::manifest::FileMeta) -> bool {
        self.may_publish(&meta.id)
    }
}

impl crate::manifest::FileMeta {
    /// Compare every exported field. Pins and holds stay local to each host.
    pub fn same_transfer(&self, other: &Self) -> bool {
        self.id == other.id
            && self.kind == other.kind
            && self.way == other.way
            && self.placement == other.placement
            && self.mime == other.mime
            && self.bytes == other.bytes
            && self.sha256 == other.sha256
            && self.blocks == other.blocks
            && self.block_size == other.block_size
            && self.name == other.name
            && self.made_by == other.made_by
            && self.origin == other.origin
            && self.made_at == other.made_at
            && self.trash.is_none()
            && other.trash.is_none()
    }
}

/// The address covers the nonce, ciphertext, and tag in bytes. The encrypted
/// parent authenticates the sorted, unique refs as associated data.
#[derive(Clone, Eq, PartialEq)]
pub struct Object {
    pub bytes: Vec<u8>,
    pub refs: Vec<Digest>,
}

/// Reservation descriptor for ciphertext that has already been sealed.
#[derive(Clone, Eq, PartialEq)]
pub struct Upload {
    pub hash: Digest,
    pub bytes: usize,
    pub refs: Vec<Digest>,
}

impl Object {
    fn upload(&self) -> Upload {
        Upload {
            hash: self.digest(),
            bytes: self.bytes.len(),
            refs: self.refs.clone(),
        }
    }
}

/// Implementations must enforce account isolation, quota, and a 24-hour TTL on
/// uncommitted uploads. Scope the transport to one transfer before publishing.
/// Probe and reserve take up to MAX_REFS entries. Each conditional put fulfills
/// one immutable reservation with the same size and references. Commit must
/// atomically pin the entire reachable graph or refuse it, and be idempotent.
/// Get must enforce its byte budget before allocating a response.
pub trait ObjectTransport {
    fn missing(&mut self, hashes: &[Digest]) -> Result<Vec<Digest>>;
    fn reserve(&mut self, items: &[Upload]) -> Result<()>;
    fn put(&mut self, hash: Digest, object: &Object) -> Result<()>;
    fn get(&mut self, hash: Digest, max_bytes: usize) -> Result<Object>;
    fn commit(&mut self, anchor: &Anchor) -> Result<()>;
}
