// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    Anchor, Authority, Cache, CacheState, Digest, Error, MAX_REFS, Object, ObjectTransport,
    PublishAuthority, Result, SYNC_BLOCK, Upload,
    cache::{Prior, cached, save},
    crypto::{Blocks, OVERHEAD, Scope, random},
    manifest::Manifest,
};
use crate::{FileId, library::Library, manifest::FileMeta};
use std::io::{self, Write};
use vapor_os::{object_dir::ObjectDir, rusqlite::Connection};
use zeroize::Zeroizing;

const TARGET: &[u8] = b"local-field-target";

// Before performing any remote mutation, recheck the authorization and the
// origin's current policy. The object transport must also enforce membership.
fn sending(auth: &impl PublishAuthority, anchor: &Anchor, meta: &FileMeta) -> Result<()> {
    anchor.allowed(auth)?;
    if !auth.may_publish_version(meta) {
        return Err(Error::Denied);
    }
    Ok(())
}

fn upload(
    entries: &[Upload],
    transport: &mut impl ObjectTransport,
    authorize: impl Fn() -> Result<()>,
    mut load: impl FnMut(Digest) -> Result<Object>,
) -> Result<()> {
    for batch in entries.chunks(MAX_REFS) {
        authorize()?;
        let mut requested: Vec<_> = batch.iter().map(|item| item.hash).collect();
        requested.sort_unstable();
        let mut missing = transport.missing(&requested)?;
        authorize()?;
        if missing.is_empty() {
            continue;
        }
        if missing.len() > requested.len() {
            return Err(Error::Invalid);
        }
        missing.sort_unstable();
        if missing.windows(2).any(|p| p[0] == p[1])
            || missing.iter().any(|h| requested.binary_search(h).is_err())
        {
            return Err(Error::Invalid);
        }
        let reservations: Vec<_> = batch
            .iter()
            .filter(|item| missing.binary_search(&item.hash).is_ok())
            .cloned()
            .collect();
        transport.reserve(&reservations)?;
        for item in reservations {
            authorize()?;
            let object = load(item.hash)?;
            if object.bytes.len() != item.bytes || object.refs != item.refs {
                return Err(Error::Invalid);
            }
            authorize()?;
            transport.put(item.hash, &object)?;
        }
    }
    Ok(())
}

impl Cache<'_> {
    /// Seal once and persist every byte before the first transport operation.
    /// Reuse this anchor on retry. The caller publishes it to other members
    /// only after the transport confirms the entire graph.
    pub fn stage(
        &self,
        auth: &impl PublishAuthority,
        library: &Library,
        source: &Connection,
        id: &FileId,
    ) -> Result<Anchor> {
        self.stage_for(auth, library, source, id, &[])
    }

    /// Persist an optional local field destination, including the allocated
    /// column stamp, atomically with the staged root. It never goes to R2.
    pub fn stage_for(
        &self,
        auth: &impl PublishAuthority,
        library: &Library,
        source: &Connection,
        id: &FileId,
        destination: &[u8],
    ) -> Result<Anchor> {
        self.stage_revision(auth, library, source, id, (random()?, destination), None)
    }

    /// Allocate a random transfer once. Use it as the initial record key
    /// inside the encrypted target so a crash needs no separate name index.
    pub fn stage_by_transfer(
        &self,
        auth: &impl PublishAuthority,
        library: &Library,
        source: &Connection,
        id: &FileId,
        encode: impl FnOnce(Digest) -> Result<Zeroizing<Vec<u8>>>,
    ) -> Result<Anchor> {
        let transfer = random()?;
        let destination = encode(transfer)?;
        if destination.is_empty() {
            return Err(Error::Invalid);
        }
        self.stage_revision(auth, library, source, id, (transfer, &destination), None)
    }

    /// Rotate an unlinked destination locally. Authenticate the prior root
    /// and field, then seal the same verified origin bytes under a fresh key.
    /// The transfer lock and durable receipt make a lost reply replayable.
    pub fn restage(
        &self,
        auth: &impl PublishAuthority,
        library: &Library,
        source: &Connection,
        prior: &Anchor,
        validate: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<Anchor> {
        self.stage_replacement(auth, library, source, prior, None, validate)
    }

    /// A reviewed, signed attachment needs a new writer's destination.
    /// Validate the encrypted prior destination before creating any bytes.
    pub fn stage_replacement(
        &self,
        auth: &impl PublishAuthority,
        library: &Library,
        source: &Connection,
        prior: &Anchor,
        reviewed_target: Option<&[u8]>,
        validate: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<Anchor> {
        let key = prior.readable(auth)?;
        if auth
            .current()
            .is_none_or(|(epoch, _)| epoch == prior.epoch && reviewed_target.is_none())
        {
            return Err(Error::Denied);
        }
        let dir = self.directory(&prior.transfer)?;
        let _guard = dir.lock()?;
        let source_revision = Prior {
            anchor: prior,
            reviewed: reviewed_target.is_some(),
        };
        let replacement = self.replacement(source_revision)?;
        let old = self.load(auth, prior)?;
        if !auth.may_publish_version(&old.meta) {
            return Err(Error::Denied);
        }
        // A restored cache may have received the authenticated original
        // graph from the relay. Only a reviewed signed destination can
        // replace that graph without the publisher's local target row.
        let previous = match self.destination(prior.root) {
            Ok(object) => {
                let target = prior.scope().open(key, TARGET, &prior.root, &object)?;
                validate(&target)?;
                Some(target)
            }
            Err(Error::Incomplete)
                if reviewed_target.is_some()
                    && matches!(
                        self.recorded_state(prior)?,
                        CacheState::Ready { .. } | CacheState::Evicted
                    ) =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        let target = reviewed_target
            .or_else(|| previous.as_ref().map(|v| v.as_slice()))
            .ok_or(Error::Incomplete)?;
        if target.is_empty() {
            return Err(Error::Invalid);
        }
        if let Some(anchor) = replacement {
            anchor.allowed(auth)?;
            if self.target(auth, &anchor)?.as_slice() != target
                || !old.meta.same_transfer(&self.load(auth, &anchor)?.meta)
            {
                return Err(Error::Changed);
            }
            return Ok(anchor);
        }
        self.stage_revision(
            auth,
            library,
            source,
            &old.meta.id,
            (random()?, target),
            Some((source_revision, &old.meta)),
        )
    }

    fn stage_revision(
        &self,
        auth: &impl PublishAuthority,
        library: &Library,
        source: &Connection,
        id: &FileId,
        (transfer, destination): (Digest, &[u8]),
        prior: Option<(Prior<'_>, &FileMeta)>,
    ) -> Result<Anchor> {
        if destination.len() > 2048 {
            return Err(Error::Limit);
        }
        let (epoch, epoch_key) = auth.current().ok_or(Error::Denied)?;
        if !auth.may_publish(id) {
            return Err(Error::Denied);
        }
        let (meta, input) = library.transfer_source(source, id)?;
        if prior.is_some_and(|(_, old)| !meta.same_transfer(old)) {
            return Err(Error::Changed);
        }
        let scope = Scope { epoch, transfer };
        let dir = self.directory(&scope.transfer)?;
        let _guard = dir.lock()?;
        let mut attempt = self.begin_staging(&dir, scope.transfer)?;
        let manifest = Manifest::seal(scope, epoch_key, meta, input, |hash, object| {
            if auth.current().is_none_or(|(active, _)| active != epoch) || !auth.may_publish(id) {
                return Err(Error::Denied);
            }
            attempt.write(hash, object)
        })?;
        dir.sync()?;
        let anchor = Anchor {
            epoch,
            transfer: scope.transfer,
            root: manifest.root.digest(),
        };
        sending(auth, &anchor, &manifest.meta)?;
        let target = if destination.is_empty() {
            None
        } else {
            Some(scope.seal(epoch_key, TARGET, &anchor.root, Vec::new(), destination)?)
        };
        self.remember(
            &anchor,
            &manifest,
            "staged",
            target,
            prior.map(|(old, _)| old),
        )?;
        attempt.committed();
        Ok(anchor)
    }

    pub fn target(
        &self,
        auth: &impl PublishAuthority,
        anchor: &Anchor,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let key = anchor.allowed(auth)?;
        self.require_current_transfer(anchor.root)?;
        let manifest = self.load(auth, anchor)?;
        sending(auth, anchor, &manifest.meta)?;
        anchor
            .scope()
            .open(key, TARGET, &anchor.root, &self.destination(anchor.root)?)
    }

    /// Call after the encrypted destination's durable outbox acknowledges the
    /// same field version. A crash before this point replays the target.
    pub fn linked(&self, auth: &impl PublishAuthority, anchor: &Anchor) -> Result<()> {
        self.target(auth, anchor)?;
        self.finish_outbox(anchor.root)
    }

    /// Recover only a committed graph's local receipt. The caller authenticates
    /// its encrypted destination against the exact signed journal revision.
    /// A historical read grant cannot publish, restage, or acknowledge a PUT.
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn recover_link<T>(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        receipt: impl FnOnce(&[u8]) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let key = anchor.readable(auth)?;
        if self.recorded_state(anchor)? != CacheState::Published {
            return Ok(None);
        }
        self.require_current_transfer(anchor.root)?;
        let target =
            anchor
                .scope()
                .open(key, TARGET, &anchor.root, &self.destination(anchor.root)?)?;
        let result = receipt(&target)?;
        if result.is_some() {
            anchor.readable(auth)?;
            // The conditional update rechecks publication and replacement.
            self.finish_outbox(anchor.root)?;
        }
        Ok(result)
    }

    /// Authenticate a staged file in full before sending a reviewed replacement.
    pub fn verify_staged(&self, auth: &impl PublishAuthority, anchor: &Anchor) -> Result<()> {
        anchor.allowed(auth)?;
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        self.require_current_transfer(anchor.root)?;
        if !matches!(
            self.recorded_state(anchor)?,
            CacheState::Staged | CacheState::Published
        ) {
            return Err(Error::Incomplete);
        }
        let manifest = self.load(auth, anchor)?;
        sending(auth, anchor, &manifest.meta)?;
        manifest.walk_cached(auth, anchor, &dir, io::sink())?;
        sending(auth, anchor, &manifest.meta)
    }

    /// Re-probe after an uncertain result, including a failed final commit.
    /// The same ciphertext is replayed only for objects the relay lacks.
    pub fn publish(
        &self,
        auth: &impl PublishAuthority,
        anchor: &Anchor,
        transport: &mut impl ObjectTransport,
    ) -> Result<()> {
        anchor.allowed(auth)?;
        if !matches!(
            self.recorded_state(anchor)?,
            CacheState::Staged | CacheState::Published
        ) {
            return Err(Error::Incomplete);
        }
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        self.require_current_transfer(anchor.root)?;
        let manifest = self.load(auth, anchor)?;
        let authorize = || sending(auth, anchor, &manifest.meta);
        let meta = &manifest.meta;
        let shape = Blocks::file(
            anchor.scope(),
            meta.id.as_str(),
            meta.bytes,
            meta.block_size,
        )?;
        let blocks = manifest
            .hashes
            .iter()
            .enumerate()
            .map(|(i, &hash)| {
                Ok(Upload {
                    hash,
                    bytes: shape.length(i)? + OVERHEAD,
                    refs: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        upload(&blocks, transport, authorize, |hash| {
            cached(&dir, hash, SYNC_BLOCK + OVERHEAD)?.ok_or(Error::Incomplete)
        })?;
        let pages: Vec<_> = manifest.pages.iter().map(Object::upload).collect();
        upload(&pages, transport, authorize, |hash| {
            manifest
                .pages
                .iter()
                .find(|page| page.digest() == hash)
                .cloned()
                .ok_or(Error::Invalid)
        })?;
        upload(&[manifest.root.upload()], transport, authorize, |_| {
            Ok(manifest.root.clone())
        })?;
        authorize()?;
        transport.commit(anchor)?;
        authorize()?;
        self.transition(anchor.root, "published")
    }

    /// Fetch from a trusted companion anchor, without contacting the origin.
    /// Never write plaintext to disk. An interrupted receive resumes from the
    /// encrypted pages and authenticated blocks that are present locally.
    pub fn receive(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        transport: &mut impl ObjectTransport,
    ) -> Result<()> {
        self.receive_with(auth, anchor, transport, |_, _| Ok(()))
    }

    /// Repair missing blocks and verify the entire file before emitting any
    /// plaintext. Keep the same transfer lock through the final read.
    pub fn receive_and_read(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        transport: &mut impl ObjectTransport,
        output: impl Write,
    ) -> Result<()> {
        self.receive_with(auth, anchor, transport, |manifest, dir| {
            manifest.walk_cached(auth, anchor, dir, output)
        })
    }

    /// Set a pin after verification under the same lock as any repairs.
    pub fn receive_and_pin(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        transport: &mut impl ObjectTransport,
    ) -> Result<()> {
        self.receive_with(auth, anchor, transport, |_, _| {
            self.save_pin(auth, anchor, true)
        })
    }

    fn receive_with(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        transport: &mut impl ObjectTransport,
        complete: impl FnOnce(&Manifest, &ObjectDir) -> Result<()>,
    ) -> Result<()> {
        anchor.readable(auth)?;
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        let state = self.recorded_state(anchor)?;
        if state == CacheState::Staged {
            return Err(Error::Incomplete);
        }
        let manifest = self.receive_manifest(auth, anchor, transport, state)?;
        manifest.walk(
            anchor.scope(),
            |hash, size| {
                anchor.readable(auth)?;
                let damaged = match cached(&dir, hash, size) {
                    Ok(Some(object)) => return Ok(object),
                    Ok(None) => false,
                    Err(Error::Invalid) => true,
                    Err(error) => return Err(error),
                };
                let object = transport.get(hash, size)?;
                anchor.readable(auth)?;
                object.validate(hash, size)?;
                if object.bytes.len() != size || !object.refs.is_empty() {
                    return Err(Error::Invalid);
                }
                save(&dir, hash, &object, damaged)?;
                Ok(object)
            },
            io::sink(),
        )?;
        anchor.readable(auth)?;
        if !matches!(state, CacheState::Ready { .. } | CacheState::Published) {
            self.transition(anchor.root, "ready")?;
        }
        complete(&manifest, &dir)
    }

    /// Verify the entire file before giving the caller its first byte, then
    /// authenticate each block again as it leaves the cache under the lock.
    pub fn read(&self, auth: &impl Authority, anchor: &Anchor, output: impl Write) -> Result<()> {
        anchor.readable(auth)?;
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        if !matches!(
            self.recorded_state(anchor)?,
            CacheState::Ready { .. } | CacheState::Published
        ) {
            return Err(Error::Incomplete);
        }
        let manifest = self.load(auth, anchor)?;
        manifest.walk_cached(auth, anchor, &dir, io::sink())?;
        manifest.walk_cached(auth, anchor, &dir, output)
    }
}
