// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A peer supplies only ciphertext for a delivered file. Publication,
//! membership, retirement, and readback always use the authenticated relay.

use super::{
    Anchor, Client, Digest, Error, ObjectTransport, Reference, Result,
    http::{FilesHttp, RelayHttp},
};
use std::io::Write;
use vapor_files::sealed::{Object, Upload};

#[cfg(test)]
mod model;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Offline,
    Direct,
    Hosted,
    Mixed,
}

pub struct DirectRequest<'a> {
    pub head: &'a str,
    pub key: &'a str,
    pub item_hash: &'a str,
    pub anchor: &'a Anchor,
    pub hash: Digest,
    pub max_bytes: usize,
}

/// The channel authenticates its current peer independently of these
/// requests. Limit response bytes before buffering. Return Ok(None) only
/// when the peer is unavailable. Any error ends this open.
pub trait DirectSource {
    fn signer(&self) -> Digest;
    fn read(&mut self, request: &DirectRequest<'_>) -> Result<Option<Object>>;
}

impl Client<'_> {
    fn direct_link(&self, signer: &Digest, anchor: &Anchor) -> Result<()> {
        if anchor.epoch != self.epoch
            || !self.reader.other_full_replica(*signer)
            || !self.policy.may_transfer_direct(signer, anchor)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn direct_access(&self, signer: &Digest, reference: &Reference) -> Result<()> {
        self.direct_link(signer, reference.anchor())?;
        self.delivered(reference)?
            .then_some(())
            .ok_or(Error::Denied)
    }

    /// Supply a requested object to a paired full replica. Take its signing
    /// key from the authenticated connection, never from a request field.
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn serve_file(&self, peer_sign_key: Digest, request: &DirectRequest<'_>) -> Result<Object> {
        // Refuse an unpaired link before revealing whether a key exists.
        self.direct_link(&peer_sign_key, request.anchor)?;
        let reference = self.file(request.key)?;
        if self.reader.head() != request.head
            || reference.anchor() != request.anchor
            || reference.item.hash() != request.item_hash
        {
            return Err(Error::Changed);
        }
        self.direct_access(&peer_sign_key, &reference)?;
        let grant = self.grant(&reference)?;
        let object =
            self.cache
                .ciphertext(&grant, reference.anchor(), request.hash, request.max_bytes)?;
        self.direct_access(&peer_sign_key, &reference)?;
        Ok(object)
    }

    /// Reopen a complete copy without a network port or a service credential.
    pub fn open_file_offline(&self, key: &str, output: impl Write) -> Result<()> {
        let reference = self.file(key)?;
        self.cache
            .read(&self.grant(&reference)?, reference.anchor(), output)
    }

    /// A complete copy needs no network request. A missing object can come
    /// from an explicitly selected peer or the bound relay. The verified
    /// cache admits both sources through the same authenticated manifest.
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn open_file(
        &self,
        key: &str,
        http: &mut impl RelayHttp,
        direct: Option<&mut dyn DirectSource>,
        output: impl Write,
    ) -> Result<Route> {
        let reference = self.file(key)?;
        if !self.delivered(&reference)? {
            self.cache
                .read(&self.grant(&reference)?, reference.anchor(), output)?;
            return Ok(Route::Offline);
        }
        let mut download = Download {
            files: FilesHttp::new(http, reference.anchor(), self.reader, self.db)?,
            client: self,
            reference: &reference,
            direct,
            reads: Reads::Unused,
        };
        self.open(&reference, &mut download, output)?;
        Ok(download.reads.route())
    }
}

struct Download<'a, 'b, H> {
    files: FilesHttp<'a, H>,
    client: &'a Client<'a>,
    reference: &'a Reference,
    direct: Option<&'b mut dyn DirectSource>,
    reads: Reads,
}

/// Keep the selected peer for the duration of an open. A transition to the
/// relay is final, including when another peer subsequently appears.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reads {
    Unused,
    Direct(Digest),
    Hosted,
    Mixed,
}

impl Reads {
    fn route(self) -> Route {
        match self {
            Self::Unused => Route::Offline,
            Self::Direct(_) => Route::Direct,
            Self::Hosted => Route::Hosted,
            Self::Mixed => Route::Mixed,
        }
    }

    fn next(
        &mut self,
        source: Option<&mut dyn DirectSource>,
        authorize: impl Fn(&Digest) -> Result<()>,
        read: impl FnOnce(&mut dyn DirectSource) -> Result<Option<Object>>,
    ) -> Result<Option<Object>> {
        if matches!(self, Self::Hosted | Self::Mixed) {
            return Ok(None);
        }
        let Some(source) = source else {
            if *self != Self::Unused {
                return Err(Error::Denied);
            }
            *self = Self::Hosted;
            return Ok(None);
        };
        let key = source.signer();
        if matches!(*self, Self::Direct(previous) if previous != key) {
            return Err(Error::Denied);
        }
        authorize(&key)?;
        let response = read(source);
        if source.signer() != key {
            return Err(Error::Denied);
        }
        authorize(&key)?;
        let object = response?;
        *self = match (&object, *self) {
            (Some(_), _) => Self::Direct(key),
            (None, Self::Direct(_)) => Self::Mixed,
            (None, _) => Self::Hosted,
        };
        Ok(object)
    }
}

impl<H: RelayHttp> ObjectTransport for Download<'_, '_, H> {
    fn get(&mut self, hash: Digest, max_bytes: usize) -> Result<Object> {
        let object = self.reads.next(
            self.direct
                .as_mut()
                .map(|source| &mut **source as &mut dyn DirectSource),
            |signer| {
                self.files.check_binding()?;
                self.client.direct_access(signer, self.reference)
            },
            |source| {
                source.read(&DirectRequest {
                    head: &self.client.reader.head(),
                    key: &self.reference.field().pk,
                    item_hash: &self.reference.item.hash(),
                    anchor: self.reference.anchor(),
                    hash,
                    max_bytes,
                })
            },
        )?;
        match object {
            Some(object) => Ok(object),
            None => self.files.get(hash, max_bytes),
        }
    }
    fn missing(&mut self, _: &[Digest]) -> Result<Vec<Digest>> {
        Err(Error::Denied)
    }
    fn reserve(&mut self, _: &[Upload]) -> Result<()> {
        Err(Error::Denied)
    }
    fn put(&mut self, _: Digest, _: &Object) -> Result<()> {
        Err(Error::Denied)
    }
    fn commit(&mut self, _: &Anchor) -> Result<()> {
        Err(Error::Denied)
    }
}
