// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only encrypted manifests are in SQLite. Staged or cached ciphertext lives
//! in a private directory per random transfer, under its own publication lock.
//! No SQLite transaction or live file-library lock spans transport calls.

use super::VerifiedFile;
use super::{
    Anchor, Authority, Digest, Epoch, Error, MAX_MANIFEST_BYTES, MAX_REFS, Object, ObjectTransport,
    Readback, ReplicaAuthority, Result, manifest::Manifest,
};
use crate::{
    Placement,
    objects::{hex, unique},
};
use std::io::{self, Read, Write};
use std::path::Path;
use vapor_os::{
    object_dir::{ObjectDir, is_read_only, read_only},
    rusqlite::{Connection, OptionalExtension, params},
};

mod staging;

pub struct Cache<'a> {
    db: &'a Connection,
    objects: ObjectDir,
}

#[derive(Clone, Copy)]
pub(super) struct Prior<'a> {
    pub anchor: &'a Anchor,
    pub reviewed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheState {
    Remote,
    Staged,
    Published,
    Receiving,
    Ready { pinned: bool },
    Evicted,
}

impl<'a> Cache<'a> {
    /// Use a dedicated local database. A receiver need not have the origin's
    /// file directory, manifests, or host-local name key.
    pub fn open(data: &Path, db: &'a Connection) -> Result<Self> {
        let objects = ObjectDir::open(data, "sealed-files")?;
        db.execute_batch(include_str!("cache.sql"))?;
        let cache = Self { db, objects };
        cache.recover_staging()?;
        Ok(cache)
    }

    pub(super) fn directory(&self, transfer: &Digest) -> Result<ObjectDir> {
        Ok(self.objects.child(hex(transfer).as_ref())?)
    }

    pub(super) fn remember(
        &self,
        anchor: &Anchor,
        manifest: &Manifest,
        state: &str,
        target: Option<Object>,
        prior: Option<Prior<'_>>,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        if state == "staged"
            && tx.execute(
                "DELETE FROM sealed_file_staging WHERE transfer=?1",
                [anchor.transfer],
            )? != manifest.hashes.len()
        {
            return Err(Error::Incomplete);
        }
        tx.execute(
            "INSERT INTO sealed_file_transfer(root,group_id,epoch,transfer,state) VALUES(?1,?2,?3,?4,?5)",
            params![anchor.root, anchor.epoch.group, anchor.epoch.epoch, anchor.transfer, state],
        )?;
        persist_manifest(&tx, anchor.root, manifest, false)?;
        if let Some(object) = target {
            tx.execute(
                "INSERT INTO sealed_file_target(root,ciphertext) VALUES(?1,?2)",
                params![anchor.root, object.bytes],
            )?;
        }
        if let Some(Prior {
            anchor: old,
            reviewed,
        }) = prior
        {
            let linked = tx.execute(
                "INSERT INTO sealed_file_restage(prior,replacement)
                 SELECT f.root,?5 FROM sealed_file_transfer f LEFT JOIN sealed_file_target t USING(root)
                 WHERE f.root=?1 AND f.group_id=?2 AND f.epoch=?3 AND f.transfer=?4
                   AND ((?6=0 AND f.state IN ('staged','published') AND t.linked=0)
                     OR (?6=1 AND f.state IN ('published','ready','evicted')))",
                params![
                    old.root,
                    old.epoch.group,
                    old.epoch.epoch,
                    old.transfer,
                    anchor.root,
                    reviewed
                ],
            )?;
            if linked != 1 {
                return Err(Error::Changed);
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A restored database can describe bytes that are missing from disk.
    /// Authenticate a complete copy before reporting it as available offline.
    pub fn state(&self, auth: &impl Authority, anchor: &Anchor) -> Result<CacheState> {
        anchor.readable(auth)?;
        let state = self.recorded_state(anchor)?;
        if !matches!(state, CacheState::Ready { .. } | CacheState::Published) {
            return Ok(state);
        }
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        let state = self.recorded_state(anchor)?;
        if matches!(state, CacheState::Ready { .. } | CacheState::Published) {
            self.load(auth, anchor)?
                .walk_cached(auth, anchor, &dir, io::sink())?;
        }
        anchor.readable(auth)?;
        Ok(state)
    }

    pub(super) fn recorded_state(&self, anchor: &Anchor) -> Result<CacheState> {
        let row: Option<(String, bool)> = self.db.query_row(
            "SELECT state,pinned FROM sealed_file_transfer WHERE root=?1 AND group_id=?2 AND epoch=?3 AND transfer=?4",
            params![anchor.root, anchor.epoch.group, anchor.epoch.epoch, anchor.transfer],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let Some((state, pinned)) = row else {
            return Ok(CacheState::Remote);
        };
        Ok(match state.as_str() {
            "staged" => CacheState::Staged,
            "published" => CacheState::Published,
            "receiving" => CacheState::Receiving,
            "evicted" => CacheState::Evicted,
            "ready" => CacheState::Ready { pinned },
            _ => return Err(Error::Invalid),
        })
    }

    fn object(&self, root: Digest, address: Digest) -> Result<Object> {
        let (bytes, refs): (Vec<u8>, Vec<u8>) = self
            .db
            .query_row(
                "SELECT ciphertext,refs FROM sealed_file_manifest WHERE root=?1 AND address=?2",
                params![root, address],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Incomplete)?;
        if refs.len() > MAX_REFS * 32 || !refs.len().is_multiple_of(32) {
            return Err(Error::Invalid);
        }
        let refs = refs.as_chunks::<32>().0.to_vec();
        Ok(Object { bytes, refs })
    }

    pub(super) fn load(&self, auth: &impl Authority, anchor: &Anchor) -> Result<Manifest> {
        let key = anchor.readable(auth)?;
        let root = self.object(anchor.root, anchor.root)?;
        Manifest::open(anchor, key, root, |hash| self.object(anchor.root, hash))
    }

    /// Release ciphertext only for a member of this authenticated graph.
    /// A caller must independently authorize the link and recipient.
    pub fn ciphertext(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        hash: Digest,
        max: usize,
    ) -> Result<Object> {
        anchor.allowed(auth)?;
        if !(super::crypto::OVERHEAD..=super::SYNC_BLOCK + super::crypto::OVERHEAD).contains(&max) {
            return Err(Error::Limit);
        }
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        if !matches!(
            self.recorded_state(anchor)?,
            CacheState::Published | CacheState::Ready { .. }
        ) {
            return Err(Error::Incomplete);
        }
        let manifest = self.load(auth, anchor)?;
        let object = if hash == anchor.root {
            manifest.root
        } else if let Some(page) = manifest.pages.into_iter().find(|p| p.digest() == hash) {
            page
        } else if manifest.hashes.contains(&hash) {
            cached(&dir, hash, max)?.ok_or(Error::Incomplete)?
        } else {
            return Err(Error::Denied);
        };
        object.validate(hash, max)?;
        anchor.allowed(auth)?;
        Ok(object)
    }

    /// Only a complete, authenticated manifest can repair the local rows.
    /// No transaction spans a transport call.
    pub(super) fn receive_manifest(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        transport: &mut impl ObjectTransport,
        state: CacheState,
    ) -> Result<Manifest> {
        let mut fetched = false;
        let mut cached_row = false;
        let mut open = |remote_only: bool, cached_row: &mut bool| {
            let mut get = |hash: Digest| {
                anchor.readable(auth)?;
                *cached_row = false;
                if !remote_only {
                    match self.object(anchor.root, hash) {
                        Ok(object) if object.validate(hash, MAX_MANIFEST_BYTES).is_ok() => {
                            *cached_row = true;
                            return Ok(object);
                        }
                        Ok(_) | Err(Error::Incomplete | Error::Invalid) => (),
                        Err(error) => return Err(error),
                    }
                }
                fetched = true;
                let object = transport.get(hash, MAX_MANIFEST_BYTES)?;
                anchor.readable(auth)?;
                Ok(object)
            };
            let root = get(anchor.root)?;
            Manifest::open(anchor, anchor.readable(auth)?, root, get)
        };
        let manifest = match open(state == CacheState::Remote, &mut cached_row) {
            // Each row's references are checked before the next get. A
            // cached page can have bad references even after a remote root.
            // Retry that case once. A bad remote row is terminal.
            Err(Error::Invalid) if cached_row => open(true, &mut cached_row)?,
            result => result?,
        };
        anchor.readable(auth)?;
        if state == CacheState::Remote {
            self.remember(anchor, &manifest, "receiving", None, None)?;
        } else if fetched {
            let tx = self.db.unchecked_transaction()?;
            persist_manifest(&tx, anchor.root, &manifest, true)?;
            tx.commit()?;
        }
        Ok(manifest)
    }

    /// Find unfinished uploads for this group, including earlier epochs.
    /// Discovery grants no authority to read or send their contents.
    pub fn pending(&self, auth: &impl Authority) -> Result<Vec<Anchor>> {
        self.pending_after(auth, None)
    }

    /// Follow replacements of an upload's original random transfer. The
    /// encrypted destination must independently confirm this lookup before
    /// use. UNION terminates even on a cycle in restored SQLite rows.
    pub fn upload_for(&self, auth: &impl Authority, transfer: Digest) -> Result<Anchor> {
        let (epoch, _) = auth.current().ok_or(Error::Denied)?;
        let anchor = self
            .db
            .query_row(
                "WITH RECURSIVE attempts(root) AS (
                 SELECT root FROM sealed_file_transfer WHERE group_id=?1 AND transfer=?2
                 UNION
                 SELECT replacement FROM sealed_file_restage JOIN attempts ON prior=attempts.root
             )
             SELECT f.root,f.transfer,f.epoch FROM attempts
             JOIN sealed_file_transfer f USING(root) JOIN sealed_file_target t USING(root)
             WHERE f.group_id=?1 AND f.state IN ('staged','published')
               AND NOT EXISTS(SELECT 1 FROM sealed_file_restage WHERE prior=f.root)",
                params![epoch.group, transfer],
                |row| {
                    Ok(Anchor {
                        epoch: Epoch {
                            group: epoch.group,
                            epoch: row.get(2)?,
                        },
                        root: row.get(0)?,
                        transfer: row.get(1)?,
                    })
                },
            )
            .optional()?
            .ok_or(Error::Incomplete)?;
        anchor.allowed(auth)?;
        Ok(anchor)
    }

    /// Fetch up to 64 uploads after the previous page's final root.
    pub fn pending_after(
        &self,
        auth: &impl Authority,
        after: Option<Digest>,
    ) -> Result<Vec<Anchor>> {
        let (epoch, _) = auth.current().ok_or(Error::Denied)?;
        let mut statement = self.db.prepare(
            "SELECT f.root,f.transfer,f.epoch FROM sealed_file_transfer f
             LEFT JOIN sealed_file_target t ON t.root=f.root
             WHERE f.group_id=?1 AND f.root>?2 AND f.state IN ('staged','published')
                AND (f.state='staged' OR t.linked=0)
                AND NOT EXISTS(SELECT 1 FROM sealed_file_restage WHERE prior=f.root)
             ORDER BY f.root LIMIT 64",
        )?;
        let rows = statement.query_map(
            params![epoch.group, after.as_slice().as_flattened()],
            |row| {
                Ok(Anchor {
                    epoch: Epoch {
                        group: epoch.group,
                        epoch: row.get(2)?,
                    },
                    root: row.get(0)?,
                    transfer: row.get(1)?,
                })
            },
        )?;
        Ok(rows.collect::<vapor_os::rusqlite::Result<_>>()?)
    }

    pub(super) fn replacement(&self, source: Prior<'_>) -> Result<Option<Anchor>> {
        let prior = source.anchor;
        self.db
            .query_row(
                "SELECT r.replacement,n.group_id,n.epoch,n.transfer
             FROM sealed_file_transfer f LEFT JOIN sealed_file_target t USING(root)
             LEFT JOIN sealed_file_restage r ON r.prior=f.root
             LEFT JOIN sealed_file_transfer n ON n.root=r.replacement
             WHERE f.root=?1 AND f.group_id=?2 AND f.epoch=?3 AND f.transfer=?4
               AND ((?5=0 AND f.state IN ('staged','published') AND t.linked=0)
                  OR (?5=1 AND f.state IN ('published','ready','evicted')))",
                params![
                    prior.root,
                    prior.epoch.group,
                    prior.epoch.epoch,
                    prior.transfer,
                    source.reviewed
                ],
                |row| {
                    let Some(root) = row.get(0)? else {
                        return Ok(None);
                    };
                    Ok(Some(Anchor {
                        root,
                        epoch: Epoch {
                            group: row.get(1)?,
                            epoch: row.get(2)?,
                        },
                        transfer: row.get(3)?,
                    }))
                },
            )
            .optional()?
            .ok_or(Error::Incomplete)
    }

    pub(super) fn destination(&self, root: Digest) -> Result<Object> {
        let bytes = self
            .db
            .query_row(
                "SELECT ciphertext FROM sealed_file_target WHERE root=?1",
                params![root],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Incomplete)?;
        Ok(Object {
            bytes,
            refs: Vec::new(),
        })
    }

    pub(super) fn require_current_transfer(&self, root: Digest) -> Result<()> {
        let replaced: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sealed_file_restage WHERE prior=?1)",
            params![root],
            |r| r.get(0),
        )?;
        if replaced {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub(super) fn finish_outbox(&self, root: Digest) -> Result<()> {
        let rows = self.db.execute(
            "UPDATE sealed_file_target SET linked=1 WHERE root=?1
            AND NOT EXISTS(SELECT 1 FROM sealed_file_restage WHERE prior=?1)
            AND EXISTS(SELECT 1 FROM sealed_file_transfer WHERE root=?1 AND state='published')",
            params![root],
        )?;
        if rows != 1 {
            return Err(Error::Incomplete);
        }
        Ok(())
    }

    pub(super) fn transition(&self, root: Digest, next: &str) -> Result<()> {
        let updated = self.db.execute(
            "UPDATE sealed_file_transfer SET state=?2 WHERE root=?1 AND (
             (?2='published' AND state IN ('staged','published')) OR
             (?2='ready' AND state IN ('receiving','ready','evicted')) OR
             (?2='evicted' AND state IN ('ready','evicted') AND pinned=0))",
            params![root, next],
        )?;
        if updated != 1 {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub fn metadata(&self, auth: &impl Authority, anchor: &Anchor) -> Result<VerifiedFile> {
        anchor.readable(auth)?;
        match self.recorded_state(anchor)? {
            CacheState::Ready { .. } | CacheState::Published | CacheState::Evicted => {
                Ok(VerifiedFile(self.load(auth, anchor)?.meta))
            }
            _ => Err(Error::Incomplete),
        }
    }

    /// A pin is local policy. A received manifest cannot set or clear it.
    pub fn pin(&self, auth: &impl Authority, anchor: &Anchor, pinned: bool) -> Result<()> {
        anchor.readable(auth)?;
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        if !matches!(self.recorded_state(anchor)?, CacheState::Ready { .. }) {
            return Err(Error::Incomplete);
        }
        let manifest = self.load(auth, anchor)?;
        if pinned {
            manifest.walk_cached(auth, anchor, &dir, io::sink())?;
        }
        self.save_pin(auth, anchor, pinned)
    }

    pub(super) fn save_pin(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        pinned: bool,
    ) -> Result<()> {
        anchor.readable(auth)?;
        if self.db.execute(
            "UPDATE sealed_file_transfer SET pinned=?2 WHERE root=?1 AND state='ready'",
            params![anchor.root, pinned],
        )? != 1
        {
            return Err(Error::Incomplete);
        }
        Ok(())
    }

    // spec[impl files.cache.eviction-not-deletion]
    pub fn evict(
        &self,
        auth: &impl ReplicaAuthority,
        anchor: &Anchor,
        remote: &mut impl Readback,
    ) -> Result<()> {
        anchor.readable(auth)?;
        let dir = self.directory(&anchor.transfer)?;
        let _guard = dir.lock()?;
        if !matches!(
            self.recorded_state(anchor)?,
            CacheState::Ready { pinned: false } | CacheState::Evicted
        ) {
            return Err(Error::Denied);
        }
        let manifest = self.load(auth, anchor)?;
        if manifest.meta.placement != Placement::OnOpen {
            return Err(Error::Denied);
        }
        super::recovery::verify(auth, anchor, remote)?;
        // Mark unavailable first. A crash leaves a recoverable partial cache,
        // never a ready row pointing at intentionally discarded bytes.
        self.transition(anchor.root, "evicted")?;
        for hash in manifest.hashes {
            anchor.readable(auth)?;
            discard_block(&dir, hash)?;
        }
        dir.sync()?;
        Ok(())
    }
}

fn persist_manifest(
    db: &Connection,
    root: Digest,
    manifest: &Manifest,
    repair: bool,
) -> Result<()> {
    for object in std::iter::once(&manifest.root).chain(&manifest.pages) {
        let args = params![
            root,
            object.digest(),
            object.bytes,
            object.refs.as_flattened()
        ];
        if repair {
            db.execute(
                "INSERT INTO sealed_file_damaged_manifest(root,address,ciphertext,refs)
                 SELECT root,address,ciphertext,refs FROM sealed_file_manifest
                 WHERE root=?1 AND address=?2 AND (ciphertext<>?3 OR refs<>?4)",
                args,
            )?;
        }
        db.execute(
            "INSERT INTO sealed_file_manifest(root,address,ciphertext,refs) VALUES(?1,?2,?3,?4)
             ON CONFLICT(root,address) DO UPDATE SET ciphertext=excluded.ciphertext,refs=excluded.refs
             WHERE ciphertext<>excluded.ciphertext OR refs<>excluded.refs",args,
        )?;
    }
    Ok(())
}

impl Manifest {
    pub(super) fn walk_cached(
        &self,
        auth: &impl Authority,
        anchor: &Anchor,
        dir: &ObjectDir,
        output: impl Write,
    ) -> Result<()> {
        self.walk(
            anchor.scope(),
            |hash, size| {
                anchor.readable(auth)?;
                cached(dir, hash, size)?.ok_or(Error::Incomplete)
            },
            output,
        )
    }
}

pub(super) fn cached(dir: &ObjectDir, hash: Digest, cap: usize) -> Result<Option<Object>> {
    Ok(open_cached(dir, hash, cap)?.map(|(_, object)| object))
}

/// The remote readback establishes recoverability. Only the immutable
/// ciphertext on this exact handle establishes which local file we can remove.
fn discard_block(dir: &ObjectDir, hash: Digest) -> Result<()> {
    let cap = super::SYNC_BLOCK + super::crypto::OVERHEAD;
    if let Some((file, _)) = open_cached(dir, hash, cap)? {
        dir.discard(hex(&hash).as_ref(), &file)?;
    }
    Ok(())
}

fn open_cached(
    dir: &ObjectDir,
    hash: Digest,
    cap: usize,
) -> Result<Option<(std::fs::File, Object)>> {
    let file = match dir.read(hex(&hash).as_ref()) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !is_read_only(&file)? || file.metadata()?.len() > cap as u64 {
        return Err(Error::Invalid);
    }
    let mut bytes = Vec::new();
    (&file).take(cap as u64 + 1).read_to_end(&mut bytes)?;
    let object = Object {
        bytes,
        refs: Vec::new(),
    };
    object.validate(hash, cap)?;
    Ok(Some((file, object)))
}

pub(super) fn save(dir: &ObjectDir, hash: Digest, object: &Object, damaged: bool) -> Result<()> {
    let temp = unique()?;
    let mut file = dir.create(temp.as_ref())?;
    let result = (|| {
        file.write_all(&object.bytes)?;
        read_only(&file)?;
        file.sync_all()?;
        // Preserve the damaged entry until the verified replacement is
        // durable. A crash between these moves leaves a resumable miss.
        if damaged {
            let retained = format!("damaged-{}", unique()?);
            dir.move_to(hex(&hash).as_ref(), dir, retained.as_ref())?;
            dir.sync()?;
        }
        dir.move_to(temp.as_ref(), dir, hex(&hash).as_ref())?;
        dir.sync()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = dir.discard(temp.as_ref(), &file);
    }
    result
}
