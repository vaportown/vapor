// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The root wraps a 32-byte random file key, a count and ordered page hashes,
//! then the private file metadata. Each sealed page holds up to 64 pairs of
//! (origin block ID, ciphertext hash). The outer references are sorted for
//! reachability. The encrypted lists retain order independently of those sets.

use super::{
    Anchor, Digest, Error, MAX_MANIFEST_BYTES, MAX_REFS, Object, Result,
    crypto::{Blocks, OVERHEAD, PAGE, ROOT, Scope},
};
use crate::{CROCKFORD, Placement, manifest::FileMeta, objects::hex};
use ring::digest::{Context, SHA256};
use std::io::{Read, Write};
use zeroize::Zeroizing;

const LOGICAL: usize = 34;
const PAIR: usize = LOGICAL + 32;

pub(super) struct Manifest {
    pub root: Object,
    pub pages: Vec<Object>,
    pub hashes: Vec<Digest>,
    pub meta: FileMeta,
    key: Zeroizing<Digest>,
}

fn validate(scope: Scope, meta: &FileMeta) -> Result<Blocks<'_>> {
    crate::check_name(&meta.name).map_err(|_| Error::Invalid)?;
    if meta.placement == Placement::OriginOnly || meta.trash.is_some() {
        return Err(Error::Denied);
    }
    if meta.sha256.len() != 64
        || !meta
            .sha256
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || meta.mime.is_empty()
        || meta.mime.len() > 128
        || !meta.mime.contains('/')
        || !meta
            .mime
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/.-+".contains(&b))
        || [&meta.made_by, &meta.origin]
            .into_iter()
            .any(|s| s.trim().is_empty() || s.len() > 1024 || s.chars().any(char::is_control))
        || meta.made_at < 0
    {
        return Err(Error::Invalid);
    }
    Blocks::file(scope, meta.id.as_str(), meta.bytes, meta.block_size)
}

fn logical(id: &str) -> Result<()> {
    if id.len() != LOGICAL
        || !id
            .strip_prefix("b_")
            .is_some_and(|s| s.bytes().all(|b| CROCKFORD.contains(&b)))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn page_fields(id: &str, index: usize, pages: usize) -> Vec<u8> {
    let mut fields = vec![index as u8, pages as u8];
    fields.extend_from_slice(id.as_bytes());
    fields
}

fn checked_refs(ordered: &[Digest], refs: &[Digest]) -> Result<()> {
    let mut expected = ordered.to_vec();
    expected.sort_unstable();
    if expected != refs {
        return Err(Error::Invalid);
    }
    Ok(())
}

impl Manifest {
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn seal(
        scope: Scope,
        epoch_key: &Digest,
        mut meta: FileMeta,
        mut source: impl Read,
        mut persist: impl FnMut(Digest, &Object) -> Result<()>,
    ) -> Result<Self> {
        let shape = validate(scope, &meta)?;
        if meta.blocks.len() != shape.count {
            return Err(Error::Invalid);
        }
        let key = super::crypto::file_key()?;
        let mut hashes = Vec::with_capacity(shape.count);
        let mut whole = Context::new(&SHA256);
        for (index, id) in meta.blocks.iter().enumerate() {
            logical(id)?;
            let mut bytes = Zeroizing::new(vec![0; shape.length(index)?]);
            source.read_exact(&mut bytes)?;
            whole.update(&bytes);
            let object = shape.seal(&key, index, &bytes)?;
            let hash = object.digest();
            persist(hash, &object)?;
            hashes.push(hash);
        }
        if source.read(&mut [0])? != 0 || hex(whole.finish().as_ref()) != meta.sha256 {
            return Err(Error::Invalid);
        }

        let total = hashes.len().div_ceil(MAX_REFS);
        let mut pages = Vec::with_capacity(total);
        let mut page_hashes = Vec::with_capacity(total);
        let mut root_body = Zeroizing::new(Vec::with_capacity(MAX_MANIFEST_BYTES));
        root_body.extend_from_slice(&*key);
        root_body.push(total as u8);
        for (index, children) in hashes.chunks(MAX_REFS).enumerate() {
            let mut payload = Zeroizing::new(Vec::with_capacity(children.len() * PAIR));
            for (offset, hash) in children.iter().enumerate() {
                payload.extend_from_slice(meta.blocks[index * MAX_REFS + offset].as_bytes());
                payload.extend_from_slice(hash);
            }
            let fields = page_fields(meta.id.as_str(), index, total);
            let page = scope.seal(&key, PAGE, &fields, children.to_vec(), &payload)?;
            let hash = page.digest();
            root_body.extend_from_slice(&hash);
            page_hashes.push(hash);
            pages.push(page);
        }
        // Holds and host pins are local policy. Never export them as authority.
        meta.held.clear();
        meta.pins.clear();
        let blocks = std::mem::take(&mut meta.blocks);
        serde_json::to_writer(&mut *root_body, &meta).map_err(|_| Error::Invalid)?;
        if root_body.len() > MAX_MANIFEST_BYTES - OVERHEAD {
            return Err(Error::Limit);
        }
        meta.blocks = blocks;
        let root = scope.seal(epoch_key, ROOT, &[], page_hashes, &root_body)?;
        Ok(Self {
            root,
            pages,
            hashes,
            meta,
            key,
        })
    }

    pub fn open(
        anchor: &Anchor,
        epoch_key: &Digest,
        root: Object,
        mut get_page: impl FnMut(Digest) -> Result<Object>,
    ) -> Result<Self> {
        root.validate(anchor.root, MAX_MANIFEST_BYTES)?;
        let scope = anchor.scope();
        let payload = scope.open(epoch_key, ROOT, &[], &root)?;
        let count = usize::from(*payload.get(32).ok_or(Error::Invalid)?);
        let end = 33 + count * 32;
        if !(1..=MAX_REFS).contains(&count) || end >= payload.len() {
            return Err(Error::Invalid);
        }
        let key = Zeroizing::new(<Digest>::try_from(&payload[..32]).map_err(|_| Error::Invalid)?);
        let page_hashes = payload[33..end].as_chunks::<32>().0;
        checked_refs(page_hashes, &root.refs)?;
        let mut meta: FileMeta =
            serde_json::from_slice(&payload[end..]).map_err(|_| Error::Invalid)?;
        let total = validate(scope, &meta)?.count;
        if total.div_ceil(MAX_REFS) != count
            || !meta.blocks.is_empty()
            || !meta.held.is_empty()
            || !meta.pins.is_empty()
        {
            return Err(Error::Invalid);
        }
        let mut pages = Vec::with_capacity(count);
        let mut hashes = Vec::with_capacity(total);
        for (index, &addr) in page_hashes.iter().enumerate() {
            let page = get_page(addr)?;
            page.validate(addr, MAX_MANIFEST_BYTES)?;
            let fields = page_fields(meta.id.as_str(), index, count);
            let plain = scope.open(&key, PAGE, &fields, &page)?;
            let expected = (total - index * MAX_REFS).min(MAX_REFS);
            if plain.len() != expected * PAIR {
                return Err(Error::Invalid);
            }
            for pair in plain.as_chunks::<PAIR>().0 {
                let id = std::str::from_utf8(&pair[..LOGICAL]).map_err(|_| Error::Invalid)?;
                logical(id)?;
                meta.blocks.push(id.to_owned());
                hashes.push(Digest::try_from(&pair[LOGICAL..]).map_err(|_| Error::Invalid)?);
            }
            checked_refs(&hashes[index * MAX_REFS..], &page.refs)?;
            pages.push(page);
        }
        Ok(Self {
            root,
            pages,
            hashes,
            meta,
            key,
        })
    }

    pub fn walk(
        &self,
        scope: Scope,
        mut get: impl FnMut(Digest, usize) -> Result<Object>,
        mut output: impl Write,
    ) -> Result<()> {
        let shape = validate(scope, &self.meta)?;
        let mut whole = Context::new(&SHA256);
        for (index, &hash) in self.hashes.iter().enumerate() {
            let size = shape.length(index)? + OVERHEAD;
            let object = get(hash, size)?;
            object.validate(hash, size)?;
            let bytes = shape.open(&self.key, index, &object)?;
            whole.update(&bytes);
            output.write_all(&bytes)?;
        }
        if hex(whole.finish().as_ref()) != self.meta.sha256 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
