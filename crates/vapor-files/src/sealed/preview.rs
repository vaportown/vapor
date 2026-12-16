// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Memory-only paired text and PNG previews. The host holds an immutable,
//! screened snapshot and the identity of the approved file, never a persistent
//! descriptor. Media with external tracks is outside the admitted formats.

use super::{
    Digest, Epoch, Error, Object, PREVIEW_BLOCK, Result,
    crypto::{Blocks, Scope, random, sha256},
};
use crate::{FileKind, objects::hex, open_for_import, screening};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use vapor_os::import_file::{FileVersion, file_version};
use zeroize::Zeroizing;

const MEMORY: u64 = 4 << 20;
const IDLE: u64 = 15 * 60;
const HARD: u64 = 2 * 60 * 60;
const REFERENCES: usize = 256;

#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    pub host: Digest,
    pub peer: Digest,
    pub session: Digest,
}

/// Only an authenticated current pairing can supply a preview secret.
pub trait PairAuthority {
    fn paired_key(&self, pair: &Pairing) -> Option<&Digest>;
}

/// Host policy checks this exact session and approved target on every read.
pub trait PreviewAuthority: PairAuthority {
    fn permitted(&self, pair: &Pairing, file: &Path) -> bool;
}

#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PreviewKind {
    Text,
    Png,
}

#[derive(Clone, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewTicket {
    pair: Pairing,
    reference: Digest,
    revision: Digest,
    kind: PreviewKind,
    bytes: u64,
    issued: u64,
}

pub struct PreviewBlock {
    pub expires: u64,
    pub object: Object,
}

/// One authenticated, volatile range. No printer or serializer is implemented.
pub struct PreviewBytes(Zeroizing<Vec<u8>>);
impl std::ops::Deref for PreviewBytes {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PreviewTicket {
    pub fn pairing(&self) -> &Pairing {
        &self.pair
    }

    pub fn reference(&self) -> String {
        format!("p_{}", hex(&self.reference))
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn kind(&self) -> PreviewKind {
        self.kind
    }

    // The random reference and random revision derive an independent key for
    // every preview. Bind the link, session, media type, issue time and expiry.
    fn scope(&self, expires: u64) -> Scope {
        let mut fields = b"vapor/paired-preview/v1".to_vec();
        fields.extend_from_slice(&self.pair.host);
        fields.extend_from_slice(&self.pair.peer);
        fields.extend_from_slice(&self.pair.session);
        fields.push(match self.kind {
            PreviewKind::Text => 0,
            PreviewKind::Png => 1,
        });
        fields.extend_from_slice(&self.issued.to_be_bytes());
        fields.extend_from_slice(&expires.to_be_bytes());
        Scope {
            epoch: Epoch {
                group: sha256(&fields),
                epoch: self.revision,
            },
            transfer: self.reference,
        }
    }

    /// The current time is in seconds on the paired session's time base.
    /// Return at most one authenticated range. No library or disk I/O.
    pub fn open(
        &self,
        auth: &impl PairAuthority,
        index: usize,
        now: u64,
        block: &PreviewBlock,
    ) -> Result<PreviewBytes> {
        let key = auth.paired_key(&self.pair).ok_or(Error::Denied)?;
        if self.bytes > MEMORY
            || now < self.issued
            || now >= block.expires
            || block.expires > self.issued.saturating_add(HARD)
            || block.expires - now > IDLE
        {
            return Err(Error::Expired);
        }
        Blocks::preview(self.scope(block.expires), &self.reference(), self.bytes)?
            .open(key, index, &block.object)
            .map(PreviewBytes)
    }
}

struct Entry {
    ticket: PreviewTicket,
    file: PathBuf,
    version: FileVersion,
    snapshot: Zeroizing<Vec<u8>>,
    last: u64,
}

impl Entry {
    fn active(&self, now: u64) -> bool {
        now >= self.last && now - self.last < IDLE && now - self.ticket.issued < HARD
    }

    fn check(&self, auth: &impl PreviewAuthority) -> Result<()> {
        if !auth.permitted(&self.ticket.pair, &self.file)
            || auth.paired_key(&self.ticket.pair).is_none()
        {
            return Err(Error::Denied);
        }
        if file_version(&self.file, MEMORY).map_err(|_| Error::Changed)? != self.version {
            return Err(Error::Changed);
        }
        Ok(())
    }

    fn range(
        &mut self,
        auth: &impl PreviewAuthority,
        index: usize,
        now: u64,
    ) -> Result<PreviewBlock> {
        if !self.active(now) {
            return Err(Error::Expired);
        }
        self.check(auth)?;
        let key = auth.paired_key(&self.ticket.pair).ok_or(Error::Denied)?;
        let expires = now
            .saturating_add(IDLE)
            .min(self.ticket.issued.saturating_add(HARD));
        let id = self.ticket.reference();
        let shape = Blocks::preview(self.ticket.scope(expires), &id, self.ticket.bytes)?;
        let length = shape.length(index)?;
        let start = index * PREVIEW_BLOCK;
        let object = shape.seal(key, index, &self.snapshot[start..start + length])?;
        self.check(auth)?;
        self.last = now;
        Ok(PreviewBlock { expires, object })
    }
}

#[derive(Default)]
pub struct Previews {
    entries: HashMap<Digest, Entry>,
}

impl Previews {
    // spec[impl files.preview.host-reference]
    // spec[impl files.preview.secret-held]
    pub fn mint(
        &mut self,
        auth: &impl PreviewAuthority,
        pair: Pairing,
        path: &Path,
        kind: PreviewKind,
        now: u64,
    ) -> Result<PreviewTicket> {
        self.snapshot(auth, pair, path, kind, None, now)
    }

    /// Bind the actual immutable snapshot to a version approved by the host.
    /// A successful manifest read can precede a change to the underlying file.
    pub fn mint_verified(
        &mut self,
        auth: &impl PreviewAuthority,
        pair: Pairing,
        path: &Path,
        kind: PreviewKind,
        expected_sha256: Digest,
        now: u64,
    ) -> Result<PreviewTicket> {
        self.snapshot(auth, pair, path, kind, Some(expected_sha256), now)
    }

    fn snapshot(
        &mut self,
        auth: &impl PreviewAuthority,
        pair: Pairing,
        path: &Path,
        kind: PreviewKind,
        expected_sha256: Option<Digest>,
        now: u64,
    ) -> Result<PreviewTicket> {
        if auth.paired_key(&pair).is_none() || !auth.permitted(&pair, path) {
            return Err(Error::Denied);
        }
        self.expire(now);
        let active = self
            .entries
            .values()
            .filter(|entry| {
                entry.ticket.pair.host == pair.host && entry.ticket.pair.peer == pair.peer
            })
            .count();
        if active >= REFERENCES {
            return Err(Error::Limit);
        }
        let version = file_version(path, MEMORY).map_err(|_| Error::Changed)?;
        let file = open_for_import(path, MEMORY).map_err(|_| Error::Changed)?;
        let bytes = file.byte_len();
        let used: u64 = self.entries.values().map(|entry| entry.ticket.bytes).sum();
        if bytes == 0 || bytes + used > MEMORY {
            return Err(Error::Limit);
        }
        let mut snapshot = Zeroizing::new(Vec::with_capacity(bytes as usize));
        file.write_to(&mut *snapshot).map_err(|_| Error::Changed)?;
        if expected_sha256.is_some_and(|expected| sha256(&snapshot) != expected) {
            return Err(Error::Changed);
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Error::Invalid)?;
        match kind {
            PreviewKind::Text => {
                if std::str::from_utf8(&snapshot).is_err() || snapshot.contains(&0) {
                    return Err(Error::Invalid);
                }
                if let Some(hold) = screening::screen(FileKind::Page, name, bytes, &snapshot[..])? {
                    return Err(Error::SecretHeld(hold));
                }
            }
            PreviewKind::Png => {
                if !snapshot.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                    || !snapshot.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
                {
                    return Err(Error::Invalid);
                }
            }
        }
        let ticket = PreviewTicket {
            pair,
            reference: random()?,
            revision: random()?,
            kind,
            bytes,
            issued: now,
        };
        let entry = Entry {
            ticket: ticket.clone(),
            file: path.to_owned(),
            version,
            snapshot,
            last: now,
        };
        entry.check(auth)?;
        self.entries.insert(ticket.reference, entry);
        Ok(ticket)
    }

    /// Revoke a reference on any drift. A request with substituted ticket
    /// fields cannot change an unrelated entry or extend its life.
    pub fn validate(
        &mut self,
        auth: &impl PreviewAuthority,
        ticket: &PreviewTicket,
        now: u64,
    ) -> Result<()> {
        let entry = self
            .entries
            .get_mut(&ticket.reference)
            .ok_or(Error::Expired)?;
        if entry.ticket != *ticket {
            return Err(Error::Denied);
        }
        let result = if entry.active(now) {
            entry.check(auth)
        } else {
            Err(Error::Expired)
        };
        match result {
            Ok(()) => entry.last = now,
            Err(_) => {
                self.entries.remove(&ticket.reference);
            }
        }
        result
    }

    // spec[impl files.preview.range-encrypted]
    // spec[impl files.preview.no-library-copy]
    pub fn range(
        &mut self,
        auth: &impl PreviewAuthority,
        ticket: &PreviewTicket,
        index: usize,
        now: u64,
    ) -> Result<PreviewBlock> {
        let entry = self
            .entries
            .get_mut(&ticket.reference)
            .ok_or(Error::Expired)?;
        if entry.ticket != *ticket {
            return Err(Error::Denied);
        }
        let result = entry.range(auth, index, now);
        if result.is_err() {
            self.entries.remove(&ticket.reference);
        }
        result
    }

    /// The host calls this on a timer or on wake to release expired snapshots.
    pub fn expire(&mut self, now: u64) {
        self.entries.retain(|_, entry| entry.active(now));
    }

    pub fn revoke(&mut self, pair: &Pairing) {
        self.entries.retain(|_, entry| &entry.ticket.pair != pair);
    }

    pub fn revoke_link(&mut self, host: Digest, peer: Digest) {
        self.entries
            .retain(|_, entry| entry.ticket.pair.host != host || entry.ticket.pair.peer != peer);
    }
}
