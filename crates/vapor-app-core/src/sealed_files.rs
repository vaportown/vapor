// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Device-group files for desktop and phone clients. A verified personal
//! field identifies an immutable root. The transport sees encrypted objects.
//! No native binding or background service enables this route.

mod delivery;
mod direct;
pub mod http;
mod journal;
mod preview;
pub mod sync;
#[cfg(test)]
mod tests;

pub use delivery::{Delivery, StagedFile};
pub use direct::{DirectRequest, DirectSource, Route};
pub use journal::Retirement;
pub use preview::{PreviewRange, PreviewReader, PreviewTransport};
use std::io::Write;
pub use vapor_files::sealed::{
    Anchor, Cache, CacheState, CopyChallenge, Digest, Error, FullCopy, ObjectTransport, Readback,
    Result, Role, VerifiedFile,
};
use vapor_files::sealed::{Authority, Epoch, PublishAuthority, ReplicaAuthority};
use vapor_files::{FileId, library::Library};
use vapor_os::rusqlite::Connection;
use vapor_store::{
    VaporStore,
    sealed::{Advertisement, Field, Item, Reader},
};
use zeroize::Zeroizing;

/// The host supplies the release gate, current host policy, and its device
/// role. A saved group key or relay capability cannot bypass these checks.
pub trait Policy {
    fn qualified(&self, reader: &Reader<'_>) -> bool;
    fn role(&self) -> Role;
    fn may_publish(&self, id: &FileId) -> bool;
    /// Opt in to an authenticated channel with this peer for this exact
    /// reference. Check current pairing and user policy on both ends.
    fn may_transfer_direct(&self, _peer_sign_key: &Digest, _anchor: &Anchor) -> bool {
        false
    }
    /// The person or enabled retention rule authorized this exact cycle.
    /// Reject a stale notice, mass pause, or unobserved competing reference.
    fn retirement_authorized(&self, _anchor: &Anchor, _cycle: i64) -> bool {
        false
    }
}

/// The admitted local library and a companion connection to this account's
/// primary file. An open transaction can retain stale placement information.
#[derive(Clone, Copy)]
pub struct Origin<'a> {
    pub library: &'a Library,
    pub source: &'a Connection,
}

/// Only a winning, authenticated, retained field can produce a reference.
pub struct Reference {
    anchor: Anchor,
    item: Item,
}
impl Reference {
    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }
    pub fn field(&self) -> &Field {
        &self.item.field
    }
}

pub struct Client<'a> {
    db: &'a VaporStore,
    cache: &'a Cache<'a>,
    reader: &'a Reader<'a>,
    policy: &'a dyn Policy,
    epoch: Epoch,
    key: Zeroizing<Digest>,
}

struct Sender<'a> {
    client: &'a Client<'a>,
    origin: Origin<'a>,
    prior: Option<(&'a Anchor, Zeroizing<Digest>)>,
    review: Option<Review<'a>>,
}
struct Review<'a> {
    writer: &'a vapor_store::sealed::Writer<'a>,
    digest: &'a str,
    file: &'a VerifiedFile,
}
impl Authority for Sender<'_> {
    fn current(&self) -> Option<(Epoch, &Digest)> {
        let active = self.client.origin_current(self.origin)?;
        if let Some(review) = &self.review {
            self.client
                .db
                .sealed_reissue_source(review.writer, review.digest)
                .ok()?;
        }
        Some(active)
    }
    fn historical(&self, anchor: &Anchor) -> Option<&Digest> {
        let (prior, key) = self.prior.as_ref()?;
        (*prior == anchor).then_some(key)
    }
}
impl PublishAuthority for Sender<'_> {
    fn may_publish(&self, id: &FileId) -> bool {
        self.client.policy.may_publish(id)
            && self
                .origin
                .library
                .transfer_metadata(self.origin.source, id)
                .is_ok()
    }

    fn may_publish_version(&self, meta: &vapor_files::manifest::FileMeta) -> bool {
        self.client.policy.may_publish(&meta.id)
            && self
                .review
                .as_ref()
                .is_none_or(|review| meta.same_transfer(review.file))
            && self
                .origin
                .library
                .transfer_metadata(self.origin.source, &meta.id)
                .is_ok_and(|source| meta.same_transfer(&source))
    }
}

/// Verify the account pin and winning version across network and local I/O
/// boundaries. A newer winner revokes an outstanding handle immediately.
struct Grant<'a> {
    client: &'a Client<'a>,
    reference: &'a Reference,
    previous: Option<Zeroizing<Digest>>,
}
impl Authority for Grant<'_> {
    fn current(&self) -> Option<(Epoch, &Digest)> {
        let key = self.client.current()?;
        let item = self
            .client
            .db
            .sealed_winner(self.client.reader, self.reference.field())
            .ok()??;
        (item == self.reference.item).then_some(key)
    }
    fn historical(&self, anchor: &Anchor) -> Option<&Digest> {
        if anchor != self.reference.anchor() {
            return None;
        }
        self.previous.as_deref()
    }
}
impl ReplicaAuthority for Grant<'_> {
    fn role(&self) -> Role {
        self.client.policy.role()
    }
    fn trusted_full_replica(&self, anchor: &Anchor, signer: &Digest) -> bool {
        anchor == self.reference.anchor()
            && self.current().is_some()
            && self.client.reader.other_full_replica(*signer)
    }
}

fn hex(hash: Digest) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for byte in hash {
        write!(result, "{byte:02x}").expect("writing to String");
    }
    result
}

impl<'a> Client<'a> {
    pub fn new(
        db: &'a VaporStore,
        cache: &'a Cache<'a>,
        reader: &'a Reader<'a>,
        members: &[Advertisement],
        policy: &'a dyn Policy,
    ) -> Result<Self> {
        if !policy.qualified(reader)
            || !db.sealed_head_matches(reader)
            || !reader.all_support_sealing(members)
        {
            return Err(Error::Denied);
        }
        let (group, epoch) = reader.group_and_epoch();
        let key = reader.file_key(group, epoch).map_err(|_| Error::Denied)?;
        Ok(Self {
            db,
            cache,
            reader,
            policy,
            epoch: Epoch { group, epoch },
            key,
        })
    }

    fn current(&self) -> Option<(Epoch, &Digest)> {
        (self.policy.qualified(self.reader) && self.db.sealed_head_matches(self.reader))
            .then_some((self.epoch, &self.key))
    }

    fn origin_current(&self, origin: Origin<'_>) -> Option<(Epoch, &Digest)> {
        (self.policy.qualified(self.reader)
            && self.db.sealed_source_matches(self.reader, origin.source))
        .then_some((self.epoch, &self.key))
    }

    fn grant<'b>(&'b self, reference: &'b Reference) -> Result<Grant<'b>> {
        self.current().ok_or(Error::Denied)?;
        let target = reference.anchor.epoch;
        let previous = if target == self.epoch {
            None
        } else {
            Some(
                self.reader
                    .file_key(target.group, target.epoch)
                    .map_err(|_| Error::Denied)?,
            )
        };
        let grant = Grant {
            client: self,
            reference,
            previous,
        };
        grant.current().ok_or(Error::Denied)?;
        Ok(grant)
    }

    pub fn status(&self, reference: &Reference) -> Result<CacheState> {
        self.cache
            .state(&self.grant(reference)?, reference.anchor())
    }
    pub fn metadata(&self, reference: &Reference) -> Result<VerifiedFile> {
        self.cache
            .metadata(&self.grant(reference)?, reference.anchor())
    }

    /// An interrupted receive resumes from authenticated local ciphertext.
    /// Opening a complete copy does not contact the transport.
    pub fn fetch(&self, reference: &Reference, remote: &mut impl ObjectTransport) -> Result<()> {
        self.cache
            .receive(&self.grant(reference)?, reference.anchor(), remote)
    }
    pub fn open(
        &self,
        reference: &Reference,
        remote: &mut impl ObjectTransport,
        output: impl Write,
    ) -> Result<()> {
        self.cache
            .receive_and_read(&self.grant(reference)?, reference.anchor(), remote, output)
    }
    pub fn pin(
        &self,
        reference: &Reference,
        pinned: bool,
        remote: &mut impl ObjectTransport,
    ) -> Result<()> {
        let grant = self.grant(reference)?;
        if pinned {
            self.cache
                .receive_and_pin(&grant, reference.anchor(), remote)
        } else {
            self.cache.pin(&grant, reference.anchor(), false)
        }
    }
    pub fn evict(&self, reference: &Reference, remote: &mut impl Readback) -> Result<()> {
        self.cache
            .evict(&self.grant(reference)?, reference.anchor(), remote)
    }

    /// Called on a paired full replica after the requesting phone has read
    /// back the challenged generation. The signer verifies its own copy.
    pub fn confirm_copy(
        &self,
        reference: &Reference,
        challenge: &CopyChallenge,
        remote: &mut impl Readback,
    ) -> Result<FullCopy> {
        let grant = self.grant(reference)?;
        let a = reference.anchor();
        if challenge.anchor != *a || challenge.generation != remote.generation(a)? {
            return Err(Error::Changed);
        }
        self.cache.confirm_copy(&grant, challenge, |proof| {
            grant.current().ok_or(Error::Denied)?;
            let (signer, signature) = self
                .reader
                .sign_full_copy(
                    a.epoch.group,
                    a.epoch.epoch,
                    a.transfer,
                    a.root,
                    proof.generation,
                    proof.nonce,
                )
                .map_err(|_| Error::Denied)?;
            grant.current().ok_or(Error::Denied)?;
            Ok(FullCopy { signer, signature })
        })
    }
}
